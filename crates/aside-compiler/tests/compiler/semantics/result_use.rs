use super::*;

fn constructor() -> ExternalSymbol {
    ExternalSymbol {
        must_use_result: true,
        ..ExternalSymbol::dynamic("make")
    }
}

fn check(source: &str) -> Analysis {
    analyze_module(
        source,
        &AnalysisOptions {
            hosts: [constructor(), ExternalSymbol::dynamic("effect")].into(),
            ..Default::default()
        },
        &mut NoModules,
    )
    .unwrap()
}

#[test]
fn unused_results_point_to_the_discarded_constructor_call() {
    for (source, expression) in [
        ("fn heading(){make();}", "make()"),
        ("make();", "make()"),
        ("make {}", "make {}"),
        ("fn f(){(make());}", "make()"),
        ("fn f(){make {} effect();}", "make {}"),
        ("fn f(){if true {make()} else {null};}", "make()"),
        ("fn f(){while false {make()}}", "make()"),
        ("fn f(){for x in [] {make()}}", "make()"),
        ("fn f(){try{make()}catch e{}}", "make()"),
        ("fn f(){try{}finally{make()}}", "make()"),
        ("fn f(){match 1 {1=>make(),_=>null};}", "make()"),
        ("fn f(){let fn_value=||{make();};}", "make()"),
    ] {
        let result = check(source);
        assert_eq!(
            result.diagnostics.len(),
            1,
            "{source}: {:?}",
            result.diagnostics
        );
        let diagnostic = &result.diagnostics[0];
        assert_eq!(
            diagnostic.code,
            DiagnosticCode::UnusedResult,
            "{source}: {diagnostic:?}"
        );
        assert_eq!(&source[byte_range(diagnostic.range)], expression);
        assert!(result.module().is_none());
    }
}

#[test]
fn used_results_and_explicit_discard_keep_existing_value_semantics() {
    for source in [
        "fn heading(){make()}",
        "fn heading(){return make();}",
        "fn heading(){let x=make();x}",
        "fn heading(){let _=make();}",
        "fn heading(){effect(make());}",
        "fn heading(){let xs=[make()];let t={node:make()};}",
        "fn heading(){if true {make()} else {null}}",
        "fn heading(){match 1 {1=>make(),_=>null}}",
        "fn heading(){||make()}",
        "fn heading(){let x=if true {make()}else{null};x}",
        "fn heading(){let _=if true {make()}else{null};}",
        "fn heading(){let x=effect {make();};x}",
        "fn heading(){effect();null}",
        "fn heading(){return null;}",
        "fn make(){42} fn heading(){make();}",
        "fn f(make){make();}",
    ] {
        let result = check(source);
        assert!(result.is_ok(), "{source}: {:?}", result.diagnostics);
    }
    let result = analyze_module(
        "{make()}",
        &AnalysisOptions {
            context: AnalysisContext::Function,
            hosts: [constructor()].into(),
            ..Default::default()
        },
        &mut NoModules,
    )
    .unwrap();
    assert!(result.is_ok(), "{:?}", result.diagnostics);
}

#[test]
fn direct_constructor_analysis_is_linear_and_charged_to_the_work_budget() {
    let mut extra_work = Vec::new();
    for count in [1_000, 10_000] {
        let source = format!("fn f(){{effect {{{}}}}}", "make();".repeat(count));
        let analyze_with = |required| {
            analyze_module(
                &source,
                &AnalysisOptions {
                    hosts: [
                        ExternalSymbol {
                            must_use_result: required,
                            ..constructor()
                        },
                        ExternalSymbol::dynamic("effect"),
                    ]
                    .into(),
                    ..Default::default()
                },
                &mut NoModules,
            )
            .unwrap()
        };
        let baseline = analyze_with(false);
        let checked = analyze_with(true);
        assert!(baseline.is_ok() && checked.is_ok());
        let extra = checked.stats.work_units - baseline.stats.work_units;
        assert!(extra <= checked.stats.nodes * 3);
        assert_eq!(baseline.stats.retained_bytes, checked.stats.retained_bytes);
        eprintln!(
            "calls={count}, nodes={}, extra_work={extra}, retained_bytes={}",
            checked.stats.nodes, checked.stats.retained_bytes
        );
        extra_work.push(extra);
        let limited = analyze_module(
            &source,
            &AnalysisOptions {
                hosts: [constructor(), ExternalSymbol::dynamic("effect")].into(),
                limits: AnalysisLimits {
                    max_work: baseline.stats.work_units,
                    ..Default::default()
                },
                ..Default::default()
            },
            &mut NoModules,
        )
        .unwrap();
        assert!(limited.exhausted);
        assert_eq!(limited.diagnostics[0].code, DiagnosticCode::BudgetExceeded);
    }
    assert!(extra_work[1] <= 10 * extra_work[0]);
}
