//! Independent source/IR/B02 structure checks. Never choose branches by values.
use super::collections_locations::{calls, pcs, text};
use super::*;
use aside_compiler::byte_range;

fn descriptor(f: &bc::RuntimeFunction, pc: usize) -> &bc::CallDesc {
    let bc::Descriptor::Call(c) =
        &f.descriptors[f.code.instruction(pc).unwrap().operands[1] as usize]
    else {
        panic!("call descriptor")
    };
    c
}

#[test]
fn named_permutation_fits_the_argument_window() {
    let c = compiled("fn f(a,b,c,d){a} fn main(){f(d:4,c:3,b:2,a:1)}");
    let caller = function(c.program.package(), "main");
    assert_eq!(caller.register_count, 4);
    assert!(pcs(caller, bc::Opcode::Move).is_empty());
}

#[test]
fn shared_operand_metadata_keeps_calls_sources_and_fresh_container_constructions() {
    let c = compiled(
        "fn f(first=null,second=null){first}fn run(){f(first:1);f(first:2);f(second:3);f([1,2]);f([3,4]);f({a:1,b:2});f({a:3,b:4});}",
    );
    let package = c.program.package();
    let run = function(package, "run");
    assert_eq!(
        calls(package, run),
        [
            "f(first:1)",
            "f(first:2)",
            "f(second:3)",
            "f([1,2])",
            "f([3,4])",
            "f({a:1,b:2})",
            "f({a:3,b:4})"
        ]
    );
    let call_pcs = call_sites(run);
    let ids: Vec<_> = call_pcs
        .iter()
        .map(|&pc| run.code.instruction(pc).unwrap().operands[1])
        .collect();
    assert_eq!(ids[0], ids[1]);
    assert_ne!(ids[0], ids[2]);
    for opcode in [bc::Opcode::MakeConstArray, bc::Opcode::MakeConstTable] {
        let construction = pcs(run, opcode);
        assert_eq!(construction.len(), 2);
        assert_ne!(
            text(package, run, construction[0]),
            text(package, run, construction[1])
        );
    }
}
fn reachable(f: &bc::RuntimeFunction, start: usize) -> Vec<bool> {
    let mut seen = vec![false; f.code.end_pc()];
    let mut todo = vec![start];
    while let Some(pc) = todo.pop() {
        if std::mem::replace(&mut seen[pc], true) {
            continue;
        }
        match bc::instruction_spec(f.code.instruction(pc).unwrap().opcode)
            .unwrap()
            .flow
        {
            bc::Flow::Next => todo.push(f.code.next_pc(pc).unwrap()),
            bc::Flow::Jump | bc::Flow::Leave => {
                todo.push(f.code.instruction(pc).unwrap().operands[0] as usize)
            }
            bc::Flow::Branch => todo.extend([
                f.code.instruction(pc).unwrap().operands[1] as usize,
                f.code.next_pc(pc).unwrap(),
            ]),
            _ => (),
        }
    }
    seen
}

#[test]
fn source_mutation_follows_capture_and_no_spread_keeps_window() {
    let c = compiled(
        "fn change(xs){xs[0]=3;7}fn f(g,xs){g(...xs,change(xs))}fn take(...r){r}fn ordinary(){take(1,2)}",
    );
    let p = c.program.package();
    let f = function(p, "f");
    let cp = call_sites(f);
    let spread = pcs(f, bc::Opcode::ArgsSpread)[0];
    assert!(spread < cp[0]);
    assert_eq!(text(p, f, spread), "...xs");
    assert_eq!(calls(p, f), ["change(xs)", "g(...xs,change(xs))"]);
    let ordinary = function(p, "ordinary");
    assert!(pcs(ordinary, bc::Opcode::ArgsNew).is_empty());
    assert!(matches!(
        descriptor(ordinary, call_sites(ordinary)[0]).arguments,
        bc::Arguments::Window(bc::RegWindow { len: 2, .. })
    ));
    let take = function(p, "take");
    let sig = &p.signatures[take.signature.index()];
    assert!(sig.parameters.is_empty() && sig.rest.is_some());
}

#[test]
fn defaults_and_rest_closures_capture_the_declared_parameters() {
    let c = compiled(
        "fn outer(){let mut x=[];fn take(mut a:int=0,b=||{a+=1;x},...mut r:array){let c=||r;(b,c)}take(...x)}fn readonly(...r:array){||r}",
    );
    let p = c.program.package();
    let take = function(p, "take");
    let sig = &p.signatures[take.signature.index()];
    assert_eq!(sig.parameters.len(), 2);
    let rest = sig.rest.as_ref().unwrap();
    assert_eq!(p.symbols[rest.name.index()], "r");
    assert!(rest.mutable && rest.default.is_none());
    assert_eq!(
        p.types[rest.ty.index()],
        bc::TypeDef::Builtin(bc::BuiltinType::Array)
    );
    let binding = take
        .bindings
        .iter()
        .find(|b| b.initialization == bc::BindingInitialization::Parameter(2))
        .unwrap();
    assert_eq!(binding.storage, bc::BindingStorage::Cell(bc::Reg(2)));
    assert_eq!(
        (binding.name, binding.ty, binding.mutable),
        (rest.name, rest.ty, rest.mutable)
    );
    assert!(pcs(take, bc::Opcode::CellNew).iter().all(|&pc| {
        take.code.instruction(pc).unwrap().operands[0] as usize
            != take
                .bindings
                .iter()
                .position(|b| std::ptr::eq(b, binding))
                .unwrap()
    }));
    assert_eq!(pcs(take, bc::Opcode::BranchProvided).len(), 2);
    let rest_id = bc::BindingId(
        take.bindings
            .iter()
            .position(|b| std::ptr::eq(b, binding))
            .unwrap() as u32,
    );
    assert!(take.descriptors.iter().any(|d|matches!(d,bc::Descriptor::Closure{captures,..}if captures.contains(&bc::CaptureSource::Binding(rest_id)))));
    let readonly = function(p, "readonly");
    assert_eq!(
        readonly.bindings[0].storage,
        bc::BindingStorage::Value(bc::Reg(0))
    );
}

#[test]
fn optional_calls_guard_builder_and_all_argument_operations() {
    for expr in ["g?(...xs)", "g?.run?(...xs,touch(xs)).x", "(g?(...xs))?.x"] {
        let c = compiled(&format!("fn touch(x){{x}}fn f(g,xs){{{expr}}}"));
        let p = c.program.package();
        let f = function(p, "f");
        let new = pcs(f, bc::Opcode::ArgsNew)[0];
        let guards = pcs(f, bc::Opcode::BranchNull);
        let guard = *guards.iter().filter(|&&pc| pc < new).max().unwrap();
        let null = reachable(f, f.code.instruction(guard).unwrap().operands[1] as usize);
        let nonnull = reachable(f, f.code.next_pc(guard).unwrap());
        for pc in pcs(f, bc::Opcode::ArgsNew)
            .into_iter()
            .chain(pcs(f, bc::Opcode::ArgsSpread))
            .chain(pcs(f, bc::Opcode::ArgsPush))
            .chain(call_sites(f))
        {
            assert!(
                !null[pc] && nonnull[pc],
                "argument outside null guard at {pc}"
            );
        }
    }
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

#[test]
fn rest_functions_in_initializer_scopes_preserve_binding_identity() {
    let m = analyzed(
        "let mut x=[];if true{let mut local=[];fn take(a=||local,...mut rest:array){let c=||{rest=[];rest};(a,c)}take(...x);} ",
    );
    let c = lowering::compile(&m, &Linkage::default(), &[], Options::default()).unwrap();
    super::initializer_locals::assert_local_structure(&m, &c);
    let take = function(c.program.package(), "take");
    assert_eq!(take.captures, [bc::CaptureKind::Cell]);
    assert_eq!(
        take.bindings
            .iter()
            .filter(|b| matches!(b.initialization, bc::BindingInitialization::Parameter(_)))
            .count(),
        2
    );
}

fn exact_limits(s: lowering::Stats) -> lowering::Limits {
    lowering::Limits {
        max_work: s.work_units,
        max_capacity_bytes: s.capacity_peak_bytes,
        max_records: s.records,
        max_blocks: s.blocks,
        max_instructions: s.instructions,
        max_registers: s.max_function_registers,
        ..Default::default()
    }
}

#[test]
fn packed_calls_and_rest_have_exact_budget_and_absolute_depth_boundaries() {
    let source = "fn take(a=1,...mut rest:array){||rest}fn f(g,xs){g?(...xs,中文:take(...xs))}";
    let m = analyzed(source);
    for emitted in [false, true] {
        let run = |limits| {
            let options = Options {
                limits,
                ..Default::default()
            };
            if emitted {
                lowering::compile(&m, &Linkage::default(), &[], options).map(|c| c.stats)
            } else {
                lowering::lower(&m, &Linkage::default(), options).map(|ir| ir.stats())
            }
        };
        let s = run(lowering::Limits::default()).unwrap();
        let exact = exact_limits(s);
        assert_eq!(run(exact).unwrap(), s);
        eprintln!(
            "call-budget emitted={emitted} work={} capacity_peak={} records={} blocks={} instructions={} registers={}",
            s.work_units,
            s.capacity_peak_bytes,
            s.records,
            s.blocks,
            s.instructions,
            s.max_function_registers
        );
        for limits in [
            lowering::Limits {
                max_work: s.work_units - 1,
                ..exact
            },
            lowering::Limits {
                max_capacity_bytes: s.capacity_peak_bytes - 1,
                ..exact
            },
            lowering::Limits {
                max_records: s.records - 1,
                ..exact
            },
            lowering::Limits {
                max_blocks: s.blocks - 1,
                ..exact
            },
            lowering::Limits {
                max_instructions: s.instructions - 1,
                ..exact
            },
            lowering::Limits {
                max_registers: s.max_function_registers - 1,
                ..exact
            },
        ] {
            let e = run(limits).unwrap_err();
            assert_eq!(e.kind, lowering::ErrorKind::Limit);
            let range = byte_range(e.span);
            assert!(
                !range.is_empty()
                    && source.is_char_boundary(range.start)
                    && source.is_char_boundary(range.end)
            );
        }
    }
    let source = format!("fn f(g,xs){{{}xs{}}}", "g(...".repeat(12), ")".repeat(12));
    let m = analyzed(&source);
    let minimum = (1..64)
        .find(|&depth| {
            lowering::lower(
                &m,
                &Linkage::default(),
                Options {
                    limits: lowering::Limits {
                        max_depth: depth,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )
            .is_ok()
        })
        .unwrap();
    assert!(minimum > 12);
    let e = lowering::lower(
        &m,
        &Linkage::default(),
        Options {
            limits: lowering::Limits {
                max_depth: minimum - 1,
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap_err();
    assert_eq!(e.kind, lowering::ErrorKind::Limit);
    assert!(e.detail.contains("depth") && byte_range(e.span).len() < source.len());
}

#[test]
fn native_packed_calls_preserve_trusted_rest_defaults_abi_and_identity() {
    use aside_compiler::semantic::{
        CallEffect, ExternalParameter, ExternalSignature, ExternalSymbol, MemoryResolver,
        ModuleInterface, SymbolReference, TypeHint,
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
            parameters: vec![
                ExternalParameter {
                    name: "a".into(),
                    ty: TypeHint::Int,
                    mutable: false,
                    default: true,
                    rest: false,
                },
                ExternalParameter {
                    name: "rest".into(),
                    ty: TypeHint::Array,
                    mutable: false,
                    default: false,
                    rest: true,
                },
            ],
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
    let source = "fn f(xs){host(...xs)+(host)(...xs)}";
    let m = analyze_module(source, &options, &mut NoModules)
        .unwrap()
        .into_module()
        .unwrap();
    let mut package = native_seed().to_unpacked().unwrap();
    let rest_name = bc::SymbolId(package.symbols.len() as u32);
    package.symbols.push("rest".into());
    let rest_type = bc::TypeId(package.types.len() as u32);
    package
        .types
        .push(bc::TypeDef::Builtin(bc::BuiltinType::Array));
    package.signatures[0].rest = Some(bc::Parameter {
        name: rest_name,
        ty: rest_type,
        mutable: false,
        default: None,
    });
    let seed = bc::verify(package, bc::Limits::default()).unwrap();
    let target = hir::ExternalTarget::Symbol(external_symbol(&m));
    let links = [lowering::NativeLink {
        source_signature: None,
        target,
        native: bc::NativeId(0),
        reference: &reference,
    }];
    let linkage = Linkage {
        package: Some(&seed),
        natives: &links,
        expansions: &[],
    };
    let c = lowering::compile(&m, &linkage, &[], Options::default()).unwrap();
    let p = c.program.package();
    assert_eq!(p.natives, seed.package().natives);
    assert_eq!(p.capabilities, seed.package().capabilities);
    assert_eq!(p.signatures[0], seed.package().signatures[0]);
    assert_eq!(p.content_version, seed.package().content_version);
    assert_eq!(
        lowering::compile(
            &m,
            &linkage,
            &[],
            Options {
                content_version: 77,
                ..Default::default()
            }
        )
        .unwrap_err()
        .kind,
        lowering::ErrorKind::LinkContract
    );
    for pc in call_sites(function(p, "f")) {
        let d = descriptor(function(p, "f"), pc);
        assert_eq!(d.target, bc::CallTarget::Native(bc::NativeId(0)));
        assert!(matches!(d.arguments, bc::Arguments::Packed(_)) && d.names.is_empty());
    }
    assert!(std::sync::Arc::ptr_eq(
        &m.external_bindings()[0].descriptor,
        &c.metadata.external_bindings[0].descriptor
    ));
    let bytes = bc::encode(p, bc::Limits::default()).unwrap();
    assert_eq!(
        bc::VerifiedProgram::decode(&bytes, bc::Limits::default())
            .unwrap()
            .package(),
        p
    );
    let mut asm = String::new();
    bc::disassemble(&c.program, &mut asm).unwrap();
    assert!(asm.contains("ArgsSpread"));
    for changed in [
        SymbolReference {
            module: "other".into(),
            ..reference.clone()
        },
        SymbolReference {
            version: "other".into(),
            ..reference.clone()
        },
        SymbolReference {
            export: Some("other".into()),
            ..reference.clone()
        },
    ] {
        let links = [lowering::NativeLink {
            source_signature: None,
            reference: &changed,
            ..links[0]
        }];
        let e = lowering::compile(
            &m,
            &Linkage {
                package: Some(&seed),
                natives: &links,
                expansions: &[],
            },
            &[],
            Options::default(),
        )
        .unwrap_err();
        assert_eq!(e.kind, lowering::ErrorKind::LinkContract);
        let hir::ExternalTarget::Symbol(symbol) = target else {
            unreachable!()
        };
        assert_eq!(e.span, m.symbols()[symbol.0 as usize].declaration);
        assert!(!byte_range(e.span).is_empty());
    }
    let mut package = seed.to_unpacked().unwrap();
    package.signatures[0].rest = None;
    let missing_rest = bc::verify(package, bc::Limits::default()).unwrap();
    assert_eq!(
        lowering::compile(
            &m,
            &Linkage {
                package: Some(&missing_rest),
                natives: &links,
                expansions: &[],
            },
            &[],
            Options::default()
        )
        .unwrap_err()
        .kind,
        lowering::ErrorKind::LinkContract
    );
    let optional = analyze_module("fn f(xs){host?(...xs)}", &options, &mut NoModules)
        .unwrap()
        .into_module()
        .unwrap();
    let links = [lowering::NativeLink {
        source_signature: None,
        target: hir::ExternalTarget::Symbol(external_symbol(&optional)),
        ..links[0]
    }];
    let e = lowering::compile(
        &optional,
        &Linkage {
            package: Some(&seed),
            natives: &links,
            expansions: &[],
        },
        &[],
        Options::default(),
    )
    .unwrap();
    assert_eq!(
        pcs(function(e.program.package(), "f"), bc::Opcode::BranchNull).len(),
        1
    );

    // Resolver-native members use node identities rather than host symbols.
    let mut export = options.hosts[0].clone();
    export.name = "run".into();
    let mut resolver = MemoryResolver::default();
    resolver.insert(ModuleInterface {
        canonical_path: "reg::exports".into(),
        version: "metadata-2".into(),
        exports: vec![export],
    });
    for expression in ["native.run(...xs)", "((native.run))(...xs)"] {
        let source = format!("use reg::exports as native;fn f(xs){{{expression}}}");
        let m = analyze_module(&source, &AnalysisOptions::default(), &mut resolver)
            .unwrap()
            .into_module()
            .unwrap();
        let node = external_member(&m);
        let links = [lowering::NativeLink {
            source_signature: None,
            target: hir::ExternalTarget::Node(node),
            native: bc::NativeId(0),
            reference: &reference,
        }];
        let c = lowering::compile(
            &m,
            &Linkage {
                package: Some(&seed),
                natives: &links,
                expansions: &[],
            },
            &[],
            Options::default(),
        )
        .unwrap();
        let p = c.program.package();
        assert_eq!(p.natives, seed.package().natives);
        assert_eq!(p.signatures[0], seed.package().signatures[0]);
        let f = function(p, "f");
        assert!(pcs(f, bc::Opcode::GetFieldIC).is_empty());
        let pc = call_sites(f)[0];
        assert_eq!(text(p, f, pc), expression);
        let d = descriptor(f, pc);
        assert_eq!(d.target, bc::CallTarget::Native(bc::NativeId(0)));
        assert!(matches!(d.arguments, bc::Arguments::Packed(_)) && d.names.is_empty());
        let e = lowering::compile(&m, &Linkage::default(), &[], Options::default()).unwrap_err();
        assert_eq!(e.kind, lowering::ErrorKind::MissingLink);
        assert_eq!(&source[byte_range(e.span)], "native.run");
    }
}
