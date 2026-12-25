//! Compiler-only contracts. These tests never dispatch bytecode or invoke a host.
use aside_compiler::{
    AnalysisOptions, analyze_module, hir,
    lowering::{self, Linkage, Options},
    semantic::NoModules,
};
use aside_vm::bytecode as bc;

#[path = "lowering/host_constants.rs"]
mod host_constants;
#[path = "lowering/optional_chains.rs"]
mod optional_chains;

fn analyzed(source: &str) -> hir::AnalyzedModule {
    let result = analyze_module(source, &AnalysisOptions::default(), &mut NoModules).unwrap();
    assert!(result.is_ok(), "{:#?}", result.diagnostics);
    result.into_module().unwrap()
}
fn compiled(source: &str) -> lowering::Compilation {
    lowering::compile(&analyzed(source), &Linkage::default(), Options::default()).unwrap()
}

fn source_span(f: &bc::RuntimeFunction, pc: usize) -> bc::SourceSpan {
    f.source_map.source_at(bc::Pc(pc as u32)).unwrap()
}

#[test]
fn source_runs_preserve_computation_and_control_flow_locations() {
    let source = r#"fn repeat(value = "same") { try { if value == "same" { return value + "same"; } throw value; } finally { let cleanup = "same"; } } let result = repeat();"#;
    let compiled = compiled(source);
    let f = function(compiled.program.package(), "repeat");
    for (opcode, expected) in [
        (bc::Opcode::Eq, r#"value == "same""#),
        (bc::Opcode::Add, r#"value + "same""#),
        (bc::Opcode::Throw, "throw value;"),
    ] {
        let (pc, _) = f
            .code
            .indexed_iter()
            .find(|(_, op)| op.opcode == opcode as u16)
            .unwrap();
        let span = source_span(f, pc);
        assert_eq!(&source[span.start as usize..span.end as usize], expected);
    }
    assert_eq!(
        compiled
            .program
            .package()
            .constants
            .iter()
            .filter(|c| matches!(c, bc::Const::Utf8(s) if s.as_ref() == "same"))
            .count(),
        1
    );
}

#[test]
fn repeated_value_constants_share_slots_without_merging_object_constants() {
    let compiled =
        compiled("fn f(){[null,null,true,true,false,false,100042,100042,1.25,1.25,(1,),(1,)]}");
    let constants = &compiled.program.package().constants;
    for expected in [
        bc::Const::Null,
        bc::Const::Bool(true),
        bc::Const::Bool(false),
        bc::Const::Int(100042),
        bc::Const::FloatBits(1.25f64.to_bits()),
    ] {
        assert_eq!(
            constants
                .iter()
                .filter(|constant| **constant == expected)
                .count(),
            1
        );
    }
    let function = function(compiled.program.package(), "f");
    assert_eq!(
        function
            .code
            .iter()
            .filter(|instruction| instruction.opcode == bc::Opcode::MakeTuple as u16)
            .count(),
        2
    );
}
fn pcs(f: &bc::RuntimeFunction, opcode: bc::Opcode) -> Vec<usize> {
    f.code
        .indexed_iter()
        .filter_map(|(pc, i)| (i.opcode == opcode as u16).then_some(pc))
        .collect()
}

fn function<'a, C, S, D>(
    p: &'a bc::BytecodePackage<C, S, D>,
    name: &str,
) -> &'a bc::FunctionDef<C, S, D> {
    p.functions
        .iter()
        .find(|f| p.symbols[f.name.index()] == name)
        .unwrap()
}

#[test]
fn register_limit_is_a_source_error_even_with_a_larger_host_budget() {
    let source = |n| {
        let names = (0..n).map(|i| format!("p{i}")).collect::<Vec<_>>();
        format!("fn f({}) {{ 42 }}", names.join(","))
    };
    let ok = compiled(&source(254));
    assert_eq!(
        function(ok.program.package(), "f").register_count,
        bc::MAX_REGISTERS
    );
    let text = source(255);
    let mut options = Options::default();
    options.limits.max_registers = u32::MAX;
    let error = lowering::lower(&analyzed(&text), &Linkage::default(), options).unwrap_err();
    assert_eq!(error.kind, lowering::ErrorKind::Limit);
    assert_eq!(&text[aside_compiler::byte_range(error.span)], "42");
}

#[test]
fn sequential_temporaries_are_reused_and_limits_fail_before_growth() {
    let mut source = String::from("fn f() {");
    for _ in 0..500 {
        source.push_str("1+2;");
    }
    source.push_str("3 }");
    let result = compiled(&source);
    assert!(function(result.program.package(), "f").register_count <= 4);
    let module = analyzed(&source);
    for limits in [
        lowering::Limits {
            max_work: 1,
            ..Default::default()
        },
        lowering::Limits {
            max_capacity_bytes: 64,
            ..Default::default()
        },
        lowering::Limits {
            max_instructions: 5,
            ..Default::default()
        },
        lowering::Limits {
            max_registers: 1,
            ..Default::default()
        },
        lowering::Limits {
            max_blocks: 0,
            ..Default::default()
        },
        lowering::Limits {
            max_records: 0,
            ..Default::default()
        },
        lowering::Limits {
            max_depth: 0,
            ..Default::default()
        },
    ] {
        let error = lowering::lower(
            &module,
            &Linkage::default(),
            Options {
                limits,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(error.kind, lowering::ErrorKind::Limit);
        assert!(error.stats.capacity_peak_bytes <= limits.max_capacity_bytes);
        assert!(error.stats.work_units <= limits.max_work);
        assert!(error.stats.records <= limits.max_records);
        assert!(error.stats.blocks <= limits.max_blocks);
        assert!(error.stats.instructions <= limits.max_instructions);
    }
}

#[test]
fn invalid_default_control_and_shared_emission_limits_are_located() {
    let source = "fn f(x=if true{return 1;}else{2}){x}";
    let analysis = analyze_module(source, &AnalysisOptions::default(), &mut NoModules).unwrap();
    let error = analysis
        .diagnostics
        .iter()
        .find(|d| d.code == aside_compiler::DiagnosticCode::InvalidDefault)
        .unwrap();
    assert_eq!(
        &source[aside_compiler::byte_range(error.range)],
        "return 1;"
    );
    assert!(analysis.into_module().is_err());

    let source = "fn f(){1}";
    let module = analyzed(source);
    // A tighter lowering budget must not relabel a separate package quota.
    let peak = lowering::compile(&module, &Linkage::default(), Options::default())
        .unwrap()
        .stats
        .capacity_peak_bytes;
    for bytecode_limits in [
        bc::Limits {
            max_records: 1,
            ..Default::default()
        },
        bc::Limits {
            max_allocation_bytes: 1024,
            ..Default::default()
        },
    ] {
        let error = lowering::compile(
            &module,
            &Linkage::default(),
            Options {
                limits: lowering::Limits {
                    max_capacity_bytes: peak,
                    ..Default::default()
                },
                bytecode_limits,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(error.kind, lowering::ErrorKind::Bytecode);
        assert_eq!(&source[aside_compiler::byte_range(error.span)], source);
    }
}

#[test]
fn default_closures_capture_the_function_parameters_and_lexical_environment() {
    let module = analyzed(
        "fn outer() { let mut captured=1; fn f(mut x=2, y=if true { x+=captured; || { x+=1; x } } else { ||x }) { y(); x } f }",
    );
    let ir = lowering::lower(&module, &Linkage::default(), Options::default()).unwrap();
    let p = ir.tables();
    let f = function(p, "f");
    assert_eq!(f.bindings[0].storage, bc::BindingStorage::Cell(bc::Reg(0)));
    let s = &p.signatures[f.signature.index()];
    assert_eq!(s.parameters[1].default, Some(bc::ParameterDefault::Inline));
    let body_identity = ir
        .metadata()
        .bindings
        .iter()
        .find(|i| {
            i.function
                == p.functions
                    .iter()
                    .position(|a| std::ptr::eq(a, f))
                    .map(|i| bc::FunctionId(i as u32))
                    .unwrap()
                && i.binding == bc::BindingId(0)
        })
        .unwrap();
    assert_eq!(
        ir.metadata()
            .symbol_reference(body_identity.source)
            .unwrap(),
        module.symbol_reference(body_identity.source).unwrap()
    );
    let result = ir.emit().unwrap();
    let f = function(result.program.package(), "f");
    assert_eq!(pcs(f, bc::Opcode::CellNew).len(), 1);
    assert_eq!(pcs(f, bc::Opcode::BranchProvided).len(), 2);
}

fn external_symbol(module: &hir::AnalyzedModule) -> hir::SymbolId {
    module
        .external_bindings()
        .iter()
        .find_map(|binding| match binding.target {
            hir::ExternalTarget::Symbol(symbol) => Some(symbol),
            _ => None,
        })
        .expect("host symbol")
}

#[test]
fn named_permutation_fits_the_argument_window() {
    let c = compiled("fn f(a,b,c,d){a} fn main(){f(d:4,c:3,b:2,a:1)}");
    let caller = function(c.program.package(), "main");
    assert_eq!(caller.register_count, 4);
    assert!(pcs(caller, bc::Opcode::Move).is_empty());
}

#[test]
fn sequential_builders_reuse_registers_without_argument_windows() {
    let statement = "g(1,...xs,中文:2);g?(...xs);";
    let once = compiled(&format!("fn f(g,xs){{{statement}}}"));
    let repeated = compiled(&format!("fn f(g,xs){{{}}}", statement.repeat(300)));
    let f = function(repeated.program.package(), "f");
    assert_eq!(
        f.register_count,
        function(once.program.package(), "f").register_count
    );
    assert_eq!(pcs(f, bc::Opcode::ArgsNew).len(), 600);
    let many = compiled(&format!("fn f(g,xs){{g(...xs,{})}}", "1,".repeat(300)));
    let single = compiled("fn f(g,xs){g(...xs,1)}");
    assert_eq!(
        function(many.program.package(), "f").register_count,
        function(single.program.package(), "f").register_count
    );
}
fn native_seed() -> bc::VerifiedProgram {
    let p: bc::BytecodePackage = bc::BytecodePackage {
        symbols: vec![
            "registered.native".into(),
            "a".into(),
            "io.test".into(),
            "native_module".into(),
        ],
        types: vec![bc::TypeDef::Builtin(bc::BuiltinType::Int)],
        constants: vec![bc::Const::Int(17)],
        signatures: vec![bc::Signature {
            parameters: vec![bc::Parameter {
                name: bc::SymbolId(1),
                ty: bc::TypeId(0),
                mutable: false,
                default: Some(bc::ParameterDefault::Constant(bc::ConstId(0))),
            }],
            rest: None,
            return_type: bc::TypeId(0),
            effects: bc::Effects(bc::Effects::HOST),
            property_bag_tail: None,
        }],
        natives: vec![bc::NativeDef {
            symbol: bc::SymbolId(0),
            signature: bc::SignatureId(0),
            abi_version: 1,
            capabilities: vec![bc::SymbolId(2)],
        }],
        capabilities: vec![bc::SymbolId(2)],
        modules: vec![bc::ModuleDef {
            path: bc::SymbolId(3),
            imports: vec![],
            exports: vec![],
            globals: vec![],
            initializer: None,
        }],
        ..Default::default()
    };
    bc::verify(p, bc::Limits::default()).unwrap()
}
#[test]
fn direct_native_uses_trusted_identity_abi_capabilities_and_real_default() {
    use aside_compiler::semantic::{
        CallEffect, ExternalParameter, ExternalSignature, ExternalSymbol, SymbolReference, TypeHint,
    };
    let reference = SymbolReference {
        module: "registry::test".into(),
        version: "native-v19".into(),
        export: Some("run".into()),
    };
    let host = ExternalSymbol::function(
        "host",
        ExternalSignature {
            result_parameter: None,
            result_cases: Vec::new(),
            parameters: vec![ExternalParameter {
                name: "a".into(),
                ty: TypeHint::Int,
                mutable: false,
                default: true,
                rest: false,
            }],
            result: TypeHint::Int,
            effect: CallEffect::NoWait,
            init_safe: Some(true),
            derived_safe: Some(false),
        },
    )
    .with_reference(reference.clone());
    let options = AnalysisOptions {
        hosts: [host].into(),
        ..Default::default()
    };
    let source = "fn f() { host() + (host)(a: 3) }";
    let analysis = analyze_module(source, &options, &mut NoModules).unwrap();
    assert!(analysis.is_ok(), "{:?}", analysis.diagnostics);
    let module = analysis.into_module().unwrap();
    let symbol = external_symbol(&module);
    let seed = native_seed();
    let native_links = [lowering::NativeLink {
        source_signature: None,
        target: hir::ExternalTarget::Symbol(symbol),
        native: bc::NativeId(0),
        reference: &reference,
    }];
    let linkage = Linkage {
        package: Some(&seed),
        natives: &native_links,
        expansions: &[],
    };
    let result = lowering::compile(&module, &linkage, Options::default()).unwrap();
    let p = result.program.package();
    assert_eq!(p.natives[0], seed.package().natives[0]);
    assert_eq!(p.natives[0].abi_version, 1);
    assert_eq!(
        p.signatures[0].parameters[0].default,
        Some(bc::ParameterDefault::Constant(bc::ConstId(0)))
    );
    let f = function(p, "f");
    let calls: Vec<_> = f
        .descriptors
        .iter()
        .filter_map(|d| match d {
            bc::Descriptor::Call(c) => Some(c),
            _ => None,
        })
        .collect();
    assert_eq!(calls.len(), 2);
    assert!(
        calls
            .iter()
            .all(|c| c.target == bc::CallTarget::Native(bc::NativeId(0)))
    );
    assert!(std::sync::Arc::ptr_eq(
        &module.external_bindings()[0].descriptor,
        &result.metadata.external_bindings[0].descriptor
    ));
    // A host's complete registration list can name both the imported/host
    // symbol and each resolved use. They must agree, not become ambiguous just
    // because the same NativeId is encountered more than once.
    let mut aliases: Vec<_> = module
        .external_bindings()
        .iter()
        .map(|binding| lowering::NativeLink {
            target: binding.target,
            ..native_links[0]
        })
        .collect();
    assert!(
        aliases
            .iter()
            .any(|l| matches!(l.target, hir::ExternalTarget::Node(_)))
    );
    let aliased = lowering::compile(
        &module,
        &Linkage {
            package: Some(&seed),
            natives: &aliases,
            expansions: &[],
        },
        Options::default(),
    )
    .unwrap();
    assert_eq!(aliased.program.package(), p);
    for invalid in [[aliases[0], aliases[0]], [aliases[1], aliases[0]]] {
        let error = lowering::lower(
            &module,
            &Linkage {
                package: Some(&seed),
                natives: &invalid,
                expansions: &[],
            },
            Options::default(),
        )
        .unwrap_err();
        assert_eq!(error.kind, lowering::ErrorKind::LinkContract);
        let hir::ExternalTarget::Node(node) = invalid[1].target else {
            unreachable!()
        };
        assert_eq!(error.span, module.hir().node(node).span);
        assert_eq!(error.stats.capacity_bytes, 0);
    }
    let mut conflicting = seed.to_unpacked().unwrap();
    let mut other = conflicting.natives[0].clone();
    other.symbol = bc::SymbolId(conflicting.symbols.len() as u32);
    conflicting.symbols.push("different::native".into());
    conflicting.natives.push(other);
    let conflicting = bc::verify(conflicting, bc::Limits::default()).unwrap();
    aliases.last_mut().unwrap().native = bc::NativeId(1);
    let conflict = lowering::compile(
        &module,
        &Linkage {
            package: Some(&conflicting),
            natives: &aliases,
            expansions: &[],
        },
        Options::default(),
    )
    .unwrap_err();
    assert_eq!(conflict.kind, lowering::ErrorKind::LinkContract);
    assert!(conflict.detail.contains("ambiguous native binding"));
    let no_link = lowering::compile(&module, &Linkage::default(), Options::default()).unwrap_err();
    assert_eq!(no_link.kind, lowering::ErrorKind::MissingLink);
    assert_eq!(&source[aside_compiler::byte_range(no_link.span)], "host");
    let changed = SymbolReference {
        version: "wrong-version".into(),
        ..reference.clone()
    };
    let wrong_links = [lowering::NativeLink {
        source_signature: None,
        reference: &changed,
        ..native_links[0]
    }];
    let wrong = lowering::compile(
        &module,
        &Linkage {
            package: Some(&seed),
            natives: &wrong_links,
            expansions: &[],
        },
        Options::default(),
    )
    .unwrap_err();
    assert_eq!(wrong.kind, lowering::ErrorKind::LinkContract);
    let mut missing_default = seed.to_unpacked().unwrap();
    missing_default.signatures[0].parameters[0].default = None;
    let missing_default = bc::verify(missing_default, bc::Limits::default()).unwrap();
    let mismatch = lowering::compile(
        &module,
        &Linkage {
            package: Some(&missing_default),
            natives: &native_links,
            expansions: &[],
        },
        Options::default(),
    )
    .unwrap_err();
    assert_eq!(mismatch.kind, lowering::ErrorKind::LinkContract);

    let value_analysis = analyze_module(
        "fn f() { let value=host; value() }",
        &options,
        &mut NoModules,
    )
    .unwrap()
    .into_module()
    .unwrap();
    let value_symbol = external_symbol(&value_analysis);
    let value_links = [lowering::NativeLink {
        source_signature: None,
        target: hir::ExternalTarget::Symbol(value_symbol),
        ..native_links[0]
    }];
    let value = lowering::compile(
        &value_analysis,
        &Linkage {
            package: Some(&seed),
            natives: &value_links,
            expansions: &[],
        },
        Options::default(),
    )
    .unwrap();
    assert!(
        value
            .program
            .package()
            .functions
            .iter()
            .any(|f| f.kind == bc::FunctionKind::Native(bc::NativeId(0))
                && f.name == value.program.package().natives[0].symbol)
    );
}

#[test]
fn cleanup_aware_loop_edges_stay_in_their_lexical_regions() {
    let result = compiled(
        "fn f(x) { outer: while x { try { if x { break outer; } continue outer; } finally { loop { break; } } } }",
    );
    let f = function(result.program.package(), "f");
    assert!(
        f.code
            .iter()
            .filter(|i| i.opcode == bc::Opcode::Leave as u16)
            .count()
            >= 2
    );
}

#[test]
fn imported_script_bindings_fail_instead_of_skipping_module_initialization() {
    use aside_compiler::semantic::{ExternalSymbol, MemoryResolver, ModuleInterface, TypeHint};
    let mut resolver = MemoryResolver::default();
    resolver.insert(ModuleInterface {
        canonical_path: "game::dependency".into(),
        version: "revision-2".into(),
        exports: vec![ExternalSymbol::value("value", TypeHint::Int)],
    });
    let source = "use game::dependency::{value}; fn f(){1}";
    let m = analyze_module(source, &AnalysisOptions::default(), &mut resolver)
        .unwrap()
        .into_module()
        .unwrap();
    let error = lowering::compile(&m, &Linkage::default(), Options::default()).unwrap_err();
    assert_eq!(error.kind, lowering::ErrorKind::MissingLink);
    assert_eq!(
        &source[aside_compiler::byte_range(error.span)],
        "use game::dependency::{value};"
    );
}

#[test]
fn source_and_constants_use_the_package_budget() {
    let source = format!("fn f(){{\"{}\"}}", "x".repeat(1024 * 1024 + 1));
    let module = analyzed(&source);
    let limits = bc::Limits::default();
    let compiled = lowering::compile(
        &module,
        &Linkage::default(),
        Options {
            bytecode_limits: limits,
            ..Default::default()
        },
    )
    .unwrap();
    let bytes = bc::encode(compiled.program.package(), limits).unwrap();
    let decoded = bc::VerifiedProgram::decode(&bytes, limits).unwrap();
    assert_eq!(decoded.package().sources[0].text, source);
    let extension = analyze_module(
        "fn extend(){null}",
        &AnalysisOptions {
            module: "extension".into(),
            ..Default::default()
        },
        &mut NoModules,
    )
    .unwrap()
    .into_module()
    .unwrap();
    let links = Linkage {
        package: Some(&compiled.program),
        ..Default::default()
    };
    let cost = compiled.program.editable_clone_cost().unwrap();
    assert!(cost.scratch_peak_bytes > 0);
    for limits in [
        lowering::Limits {
            max_capacity_bytes: cost.retained_capacity_bytes + cost.scratch_peak_bytes - 1,
            ..Default::default()
        },
        lowering::Limits {
            max_work: cost.work_units - 1,
            ..Default::default()
        },
    ] {
        let error = lowering::lower(
            &extension,
            &links,
            Options {
                limits,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(error.kind, lowering::ErrorKind::Limit);
        assert_eq!(
            error.stats.capacity_bytes, 0,
            "the editable clone was allocated before admission"
        );
    }
}
