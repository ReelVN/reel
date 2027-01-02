use aside_compiler::{
    AnalysisOptions, DiagnosticCode, analyze_module,
    lowering::{self, Linkage, Options},
    parse,
    semantic::NoModules,
};

#[test]
fn non_identifier_class_field_patterns_report_diagnostic_without_panicking() {
    for source in [
        "class A { let _ = 1; }",
        "class B { let (a, b) = (1, 2); }",
        "class C { let { x } = { x: 1 }; }",
    ] {
        let parsed = parse(source).unwrap();
        assert!(
            parsed
                .diagnostics()
                .iter()
                .any(|d| d.code == DiagnosticCode::ExpectedPattern),
            "expected ExpectedPattern diagnostic for `{source}`, got: {:?}",
            parsed.diagnostics()
        );
        // Must never panic during analysis or compilation.
        let analyzed = analyze_module(source, &AnalysisOptions::default(), &mut NoModules).unwrap();
        if let Ok(module) = analyzed.into_module() {
            let _ = lowering::compile(&module, &Linkage::default(), Options::default());
        }
    }
}

#[test]
fn early_lowering_admission_checks_report_during_semantic_analysis() {
    let cases = [
        (
            "async fn f() { return 1; }",
            DiagnosticCode::InvalidControl,
            "async",
        ),
        (
            "fn f(xs: any) { for await x in xs { } }",
            DiagnosticCode::InvalidControl,
            "for await",
        ),
        (
            "fn f(x: int | null) { while let y = x { } }",
            DiagnosticCode::InvalidControl,
            "while let",
        ),
        (
            "fn f() { let [a, b] = [1, 2]; }",
            DiagnosticCode::ExpectedPattern,
            "array",
        ),
        (
            "fn f() { let { a = 1 } = { a: 2 }; }",
            DiagnosticCode::ExpectedPattern,
            "default",
        ),
        (
            "fn f() { let mut a = 0; let mut b = 0; (a, b) = (1, 2); }",
            DiagnosticCode::InvalidAssignment,
            "destructuring",
        ),
        (
            "fn f(a: any) { a?.b.c = 1; }",
            DiagnosticCode::InvalidAssignment,
            "optional chain",
        ),
        (
            "fn f() { let x = 1; let y = bind(x + 1); }",
            DiagnosticCode::InvalidCall,
            "bind",
        ),
        (
            "fn f() { let y = value_of(1, 2); }",
            DiagnosticCode::InvalidCall,
            "value_of",
        ),
    ];

    let options = AnalysisOptions {
        hosts: vec![
            aside_compiler::semantic::ExternalSymbol::intrinsic(
                "bind",
                aside_compiler::semantic::Intrinsic::Bind,
            ),
            aside_compiler::semantic::ExternalSymbol::intrinsic(
                "value_of",
                aside_compiler::semantic::Intrinsic::ValueOf,
            ),
        ]
        .into(),
        ..AnalysisOptions::default()
    };

    for (source, expected_code, expected_substring) in cases {
        let analyzed = analyze_module(source, &options, &mut NoModules).unwrap();
        assert!(
            analyzed.diagnostics.iter().any(|d| d.code == expected_code
                && d.message
                    .to_lowercase()
                    .contains(&expected_substring.to_lowercase())),
            "expected {expected_code:?} mentioning `{expected_substring}` for `{source}`, got: {:?}",
            analyzed.diagnostics
        );
    }
}

#[test]
fn async_fn_diagnostic_provides_structured_fix() {
    let source = "async fn play_scene() { return 1; }";
    let analyzed = analyze_module(source, &AnalysisOptions::default(), &mut NoModules).unwrap();
    let diag = analyzed
        .diagnostics
        .iter()
        .find(|d| d.code == DiagnosticCode::InvalidControl)
        .expect("expected InvalidControl for async fn");
    let fix = diag
        .fix
        .as_ref()
        .expect("expected structured fix for async fn");
    assert_eq!(fix.replacement, "");
    let start = u32::from(fix.range.start()) as usize;
    let end = u32::from(fix.range.end()) as usize;
    let mut fixed = source.to_owned();
    fixed.replace_range(start..end, &fix.replacement);
    assert_eq!(fixed, "fn play_scene() { return 1; }");
    let reanalyzed = analyze_module(&fixed, &AnalysisOptions::default(), &mut NoModules).unwrap();
    assert!(
        reanalyzed.diagnostics.is_empty(),
        "expected no diagnostics after applying async fix, got: {:?}",
        reanalyzed.diagnostics
    );
}

#[test]
fn match_arm_accepts_object_literal_directly() {
    let source = r#"
fn describe(n: int) {
    return match n {
        0 => { label: "zero", value: 0 },
        _ => { label: "other", value: n },
    };
}
"#;
    let analyzed = analyze_module(source, &AnalysisOptions::default(), &mut NoModules).unwrap();
    assert!(
        analyzed.is_ok(),
        "expected match arm object literal to analyze cleanly, got: {:?}",
        analyzed.diagnostics
    );
    let module = analyzed.into_module().unwrap();
    lowering::compile(&module, &Linkage::default(), Options::default())
        .expect("expected match arm object literal to lower cleanly");
}

#[test]
fn parser_diagnostics_use_human_readable_token_names() {
    let parsed = parse("fn f(a: int { return a; }").unwrap();
    assert!(
        !parsed.diagnostics().is_empty(),
        "expected syntax diagnostic for missing ')'"
    );
    for diag in parsed.diagnostics() {
        assert!(
            !diag.message.contains("RParen")
                && !diag.message.contains("LParen")
                && !diag.message.contains("RBrace")
                && !diag.message.contains("Semi"),
            "raw token enum name leaked into diagnostic: {}",
            diag.message
        );
    }
    assert!(
        parsed
            .diagnostics()
            .iter()
            .any(|d| d.message.contains("')'")),
        "expected human-readable `')'` in diagnostic, got: {:?}",
        parsed.diagnostics()
    );
}
