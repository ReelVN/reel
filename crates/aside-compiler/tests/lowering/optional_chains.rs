use super::collections_locations::pcs;
use super::*;
use aside_compiler::{DiagnosticCode, byte_range, semantic::*};

#[test]
fn invalid_optional_assignments_are_located() {
    for (source, expected) in [
        ("fn f(a){a?.b.c=1;}", "a?.b.c"),
        ("fn f(a){a?[0][1]+=1;}", "a?[0][1]"),
        ("fn f(a){((a?.b.c))=1;}", "a?.b.c"),
        ("fn f(a){let mut x=0;x=a?.b.c=1;}", "a?.b.c"),
    ] {
        let e = lowering::lower(&analyzed(source), &Linkage::default(), Options::default())
            .unwrap_err();
        assert_eq!(e.kind, lowering::ErrorKind::Unsupported);
        assert!(e.detail.contains("assignment target"));
        assert_eq!(&source[byte_range(e.span)], expected);
        assert_eq!(e.stats.capacity_bytes, 0);
    }
    for source in [
        "fn f(a){a?.b=1;}",
        "fn f(a){a?[0]=1;}",
        "fn f(a){let x=(a?.b.c=1);}",
    ] {
        let a = analyze_module(source, &AnalysisOptions::default(), &mut NoModules).unwrap();
        assert!(!a.is_ok());
        assert!(
            a.diagnostics
                .iter()
                .any(|d| d.code == DiagnosticCode::InvalidAssignment)
        );
    }
}

#[test]
fn flat_chains_use_depth_only_for_nested_operands() {
    for source in [
        format!("fn f(a){{a?.x{}}}", ".x".repeat(20)),
        format!("fn f(a){{a?.x{}?[a?.y{}]}}", ".x".repeat(8), ".z".repeat(8)),
    ] {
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
        assert!(minimum <= 6, "flat chain consumed depth {minimum}");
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
        assert!(e.detail.contains("depth"));
        assert!(byte_range(e.span).len() < source.len());
    }
}

#[test]
fn trusted_native_values_calls_and_optional_chains_share_the_registry() {
    let reference = SymbolReference {
        module: "registry::test".into(),
        version: "native-v19".into(),
        export: Some("run".into()),
    };
    let external = ExternalSymbol::function(
        "run",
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
    let mut resolver = MemoryResolver::default();
    resolver.insert(ModuleInterface {
        canonical_path: "reg::exports".into(),
        version: "metadata-2".into(),
        exports: vec![external.clone()],
    });
    let seed = native_seed();
    for expression in ["((native.run))(a:1)?.中文", "((native.run(a:1)))?.中文"] {
        let source = format!("use reg::exports as native;fn f(){{{expression}}}");
        let m = analyze_module(&source, &AnalysisOptions::default(), &mut resolver)
            .unwrap()
            .into_module()
            .unwrap();
        let node = external_member(&m);
        let link = lowering::NativeLink {
            source_signature: None,
            target: hir::ExternalTarget::Node(node),
            native: bc::NativeId(0),
            reference: &reference,
        };
        let c = lowering::compile(
            &m,
            &Linkage {
                package: Some(&seed),
                natives: &[link],
                expansions: &[],
            },
            &[],
            Options::default(),
        )
        .unwrap();
        let p = c.program.package();
        let f = function(p, "f");
        let cp = call_sites(f);
        assert_eq!(cp.len(), 1);
        assert_eq!(p.natives[0], seed.package().natives[0]);
        let bc::Descriptor::Call(v) =
            &f.descriptors[f.code.instruction(cp[0]).unwrap().unwrap().operands[1] as usize]
        else {
            panic!()
        };
        assert_eq!(v.target, bc::CallTarget::Native(bc::NativeId(0)));
        let g = pcs(f, bc::Opcode::BranchNull);
        assert_eq!(g.len(), 1);
        assert!(cp[0] < g[0]);
        assert_eq!(pcs(f, bc::Opcode::GetFieldIC).len(), 1);
        let e = lowering::lower(&m, &Linkage::default(), Options::default()).unwrap_err();
        assert_eq!(e.kind, lowering::ErrorKind::MissingLink);
        assert_eq!(e.stats.capacity_bytes, 0);
        let wrong = SymbolReference {
            version: "wrong".into(),
            ..reference.clone()
        };
        let e = lowering::lower(
            &m,
            &Linkage {
                package: Some(&seed),
                natives: &[lowering::NativeLink {
                    source_signature: None,
                    reference: &wrong,
                    ..link
                }],
                expansions: &[],
            },
            Options::default(),
        )
        .unwrap_err();
        assert_eq!(e.kind, lowering::ErrorKind::LinkContract);
    }
    for expr in [
        "native.run?()",
        "((native.run))?()",
        "native?.run()",
        "(native)?.run()",
        "native.run?.x",
        "((native.run)).x()",
    ] {
        let source = format!("use reg::exports as native;fn f(){{{expr}}}");
        let m = analyze_module(&source, &AnalysisOptions::default(), &mut resolver)
            .unwrap()
            .into_module()
            .unwrap();
        let node = external_member(&m);
        let c = lowering::compile(
            &m,
            &Linkage {
                package: Some(&seed),
                natives: &[lowering::NativeLink {
                    source_signature: None,
                    target: hir::ExternalTarget::Node(node),
                    native: bc::NativeId(0),
                    reference: &reference,
                }],
                expansions: &[],
            },
            &[],
            Options::default(),
        )
        .unwrap();
        assert!(!pcs(function(c.program.package(), "f"), bc::Opcode::MakeClosure).is_empty());
    }
    for expr in ["host?()", "((host))?()"] {
        let options = AnalysisOptions {
            hosts: [ExternalSymbol {
                name: "host".into(),
                ..external.clone()
            }]
            .into(),
            ..Default::default()
        };
        let m = analyze_module(&format!("fn f(){{{expr}}}"), &options, &mut NoModules)
            .unwrap()
            .into_module()
            .unwrap();
        let symbol = external_symbol(&m);
        let c = lowering::compile(
            &m,
            &Linkage {
                package: Some(&seed),
                natives: &[lowering::NativeLink {
                    source_signature: None,
                    target: hir::ExternalTarget::Symbol(symbol),
                    native: bc::NativeId(0),
                    reference: &reference,
                }],
                expansions: &[],
            },
            &[],
            Options::default(),
        )
        .unwrap();
        assert_eq!(
            pcs(function(c.program.package(), "f"), bc::Opcode::BranchNull).len(),
            1
        );
    }
}
