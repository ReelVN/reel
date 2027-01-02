use super::*;
use aside_compiler::{DiagnosticCode, byte_range};

#[test]
fn invalid_optional_assignments_are_located() {
    for (source, expected) in [
        ("fn f(a){a?.b.c=1;}", "a?.b.c"),
        ("fn f(a){a?[0][1]+=1;}", "a?[0][1]"),
        ("fn f(a){((a?.b.c))=1;}", "a?.b.c"),
        ("fn f(a){let mut x=0;x=a?.b.c=1;}", "a?.b.c"),
    ] {
        let a = analyze_module(source, &AnalysisOptions::default(), &mut NoModules).unwrap();
        assert!(!a.is_ok(), "{source}");
        let d = a
            .diagnostics
            .iter()
            .find(|d| d.code == aside_compiler::DiagnosticCode::InvalidAssignment)
            .expect("optional chain assignment diagnostic");
        assert!(d.message.contains("optional chain"), "{}", d.message);
        assert_eq!(&source[byte_range(d.range)], expected);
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
