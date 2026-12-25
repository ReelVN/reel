use aside_compiler::{hir::*, semantic::*, *};
fn input(path: &str, source: &str) -> SourceModule {
    SourceModule {
        source_path: None,
        canonical_path: path.into(),
        version: "test-v1".into(),
        source: source.into(),
    }
}

#[test]
fn effect_proof_preserves_reexport_origin_and_match_exit_paths() {
    let options = AnalysisOptions {
        hosts: [ExternalSymbol::function(
            "launch",
            ExternalSignature {
                parameters: vec![],
                result: TypeHint::Null,
                result_cases: Vec::new(),
                result_parameter: None,
                effect: CallEffect::StartsTask,
                init_safe: Some(false),
                derived_safe: Some(false),
            },
        )]
        .into(),
        ..Default::default()
    };
    let main = "use facade::{choose}; gen fn preview() { choose(true); yield 0; }";
    let facade = "pub use logic::{helper as choose};";
    for (body, starts_task) in [
        ("match value { true => launch(), _ => launch() }", true),
        (
            "match value { true if value => launch(), _ => null }",
            false,
        ),
        ("match value { true => launch() }", false),
        ("match value { _ => launch(), true => null }", true),
        ("match value { true => { return; }, _ => launch() }", false),
    ] {
        let source = format!("pub fn helper(value) {{ {body} }}");
        let logic = SourceModule {
            source_path: Some("src/logic.aside".into()),
            ..input("logic", &source)
        };
        let result = analyze_project(
            &[input("main", main), input("facade", facade), logic],
            &options,
            &mut NoModules,
        )
        .unwrap();
        if starts_task {
            assert_eq!(
                result.diagnostics.len(),
                1,
                "{body}: {:?}",
                result.diagnostics
            );
            let report = &result.diagnostics[0];
            assert_eq!(report.module, "main");
            assert_eq!(report.diagnostic.code, DiagnosticCode::NoWait);
            assert_eq!(&main[report.diagnostic.range], "choose(true)");
            let related = &report.diagnostic.related[0];
            assert_eq!(related.source.as_deref(), Some("src/logic.aside"));
            assert_eq!(&source[related.range], "launch()");
        } else {
            assert!(result.is_ok(), "{body}: {:?}", result.diagnostics);
        }
    }

    let result = analyze_project(
        &[
            input("main", "use logic::{Mode, choose}; gen fn preview() { choose(Mode.Left); yield 0; }"),
            input("logic", "pub enum Mode { Left, Right(x: int) } pub fn choose(mode: Mode) { match mode { Mode.Left => launch(), Mode.Right { .. } => launch() } }"),
        ],
        &options,
        &mut NoModules,
    )
    .unwrap();
    assert_eq!(result.diagnostics.len(), 1, "{:?}", result.diagnostics);
    assert_eq!(
        result.diagnostics[0].diagnostic.code,
        DiagnosticCode::NoWait
    );
}

#[test]
fn type_only_dependencies_preserve_value_reexports_and_unused_imports() {
    for (source, expected) in [
        ("use z::{Item}; fn accept(x:Item){}", vec!["a", "z"]),
        ("use z::{Item}; fn accept(x:Item){Item()}", vec!["z", "a"]),
        ("pub use z::{Item}; fn accept(x:Item){}", vec!["z", "a"]),
        ("use z::{Item};", vec!["z", "a"]),
        (
            "use z::{Item,make}; fn accept(x:Item){make()}",
            vec!["z", "a"],
        ),
    ] {
        let result = analyze_project(
            &[
                input("a", source),
                input("z", "pub class Item{} pub fn make(){Item()}"),
            ],
            &AnalysisOptions::default(),
            &mut NoModules,
        )
        .unwrap();
        assert!(result.is_ok(), "{:?}", result.diagnostics);
        assert_eq!(result.plan.initialization_order, expected, "{source}");
        assert_eq!(
            result.modules().unwrap().len(),
            2,
            "type sources remain linked"
        );
    }
}
#[test]
fn source_modules_link_public_signatures_reexports_and_namespaces() {
    let inputs = [
        input(
            "game::a",
            "let secret=7; pub fn add(mut x:int,y:int=1,...rest)->int{x+y}",
        ),
        input("game::b", "pub use game::a::{add as sum};"),
        input("game::c", "use game::b as api; let n=api.sum(1,y:2);"),
    ];
    let result = analyze_project(&inputs, &AnalysisOptions::default(), &mut NoModules).unwrap();
    assert!(result.is_ok(), "{:?}", result.diagnostics);
    assert_eq!(
        result.plan.initialization_order,
        ["game::a", "game::b", "game::c"]
    );
    let m = &result.modules().unwrap()[2];
    assert!(
        m.external_bindings()
            .iter()
            .filter_map(|e| e.descriptor.signature.as_ref())
            .any(|s| s.parameters[0].mutable && s.parameters[1].default && s.parameters[2].rest)
    );
    let invalid = [
        inputs[0].clone(),
        input("game::c", "use game::a::{secret};"),
    ];
    let result = analyze_project(&invalid, &AnalysisOptions::default(), &mut NoModules).unwrap();
    assert!(!result.is_ok());
    assert!(
        result
            .diagnostics
            .iter()
            .any(|d| d.diagnostic.code == DiagnosticCode::ModuleResolution)
    );
    let invalid = [
        inputs[0].clone(),
        input("game::c", "use game::a::{add}; add(z:2);"),
    ];
    let result = analyze_project(&invalid, &AnalysisOptions::default(), &mut NoModules).unwrap();
    assert!(!result.is_ok());
    assert!(
        result
            .diagnostics
            .iter()
            .any(|d| d.diagnostic.code == DiagnosticCode::InvalidCall)
    );
}
#[test]
fn function_scc_and_global_initialization_cycles_keep_runtime_checks() {
    let inputs = [
        input("game::b", "use game::a::{a}; pub fn b(){a()} pub let bv=1;"),
        input(
            "game::a",
            "use game::b::{b,bv}; pub fn a(){b()} pub let av=bv;",
        ),
    ];
    let result = analyze_project(&inputs, &AnalysisOptions::default(), &mut NoModules).unwrap();
    assert!(result.is_ok(), "{:?}", result.diagnostics);
    assert_eq!(result.plan.components, vec![vec!["game::a", "game::b"]]);
    assert!(
        result
            .modules()
            .unwrap()
            .iter()
            .flat_map(|m| m.facts())
            .any(|f| f.checks.0 & RuntimeChecks::INITIALIZED != 0)
    );
}
#[test]
fn wildcard_collisions_and_explicit_symbol_ambiguity() {
    let mut r = MemoryResolver::default();
    r.insert(ModuleInterface {
        canonical_path: "lib".into(),
        version: "v".into(),
        exports: vec![ExternalSymbol::dynamic("x"), ExternalSymbol::dynamic("m")],
    });
    r.insert(ModuleInterface {
        canonical_path: "lib::m".into(),
        version: "v".into(),
        exports: vec![],
    });
    let result =
        analyze_module("use lib::*; let x=1;", &AnalysisOptions::default(), &mut r).unwrap();
    assert!(
        result
            .diagnostics
            .iter()
            .any(|d| d.code == DiagnosticCode::DuplicateBinding)
    );
    let result = analyze_module("use lib::m;", &AnalysisOptions::default(), &mut r).unwrap();
    assert!(
        result
            .diagnostics
            .iter()
            .any(|d| d.code == DiagnosticCode::ModuleResolution)
    );
    let result = analyze_module("use lib::{m}; m();", &AnalysisOptions::default(), &mut r).unwrap();
    assert!(result.is_ok(), "{:?}", result.diagnostics);

    // A full-path alias can change the possible namespace, never the export name.
    r.aliases.insert("short".into(), "lib".into());
    r.aliases.insert("short::m".into(), "lib".into());
    let ambiguous = analyze_module("use short::m;", &AnalysisOptions::default(), &mut r).unwrap();
    assert!(
        ambiguous
            .diagnostics
            .iter()
            .any(|d| d.code == DiagnosticCode::ModuleResolution && d.message.contains("short::m"))
    );
    let explicit =
        analyze_module("use short::{m}; m();", &AnalysisOptions::default(), &mut r).unwrap();
    assert!(explicit.is_ok(), "{:?}", explicit.diagnostics);
}
#[test]
fn public_destructuring_exports_only_its_own_names() {
    let inputs = [
        input(
            "game::a",
            "pub let {x}={x:1}; pub let callback=||{let hidden=1;hidden};",
        ),
        input("game::b", "use game::a::{x,callback}; callback();"),
    ];
    let r = analyze_project(&inputs, &AnalysisOptions::default(), &mut NoModules).unwrap();
    assert!(r.is_ok(), "{:?}", r.diagnostics);
    let invalid = [
        inputs[0].clone(),
        input("game::b", "use game::a::{hidden};"),
    ];
    let r = analyze_project(&invalid, &AnalysisOptions::default(), &mut NoModules).unwrap();
    assert!(
        r.diagnostics
            .iter()
            .any(|d| d.diagnostic.code == DiagnosticCode::ModuleResolution)
    );
}
#[test]
fn project_resource_budgets_are_total_across_modules() {
    let inputs = [input("a", "let a=1; // 字"), input("b", "let b=1;")];
    let options = AnalysisOptions {
        limits: AnalysisLimits {
            max_symbols: 1,
            ..Default::default()
        },
        ..Default::default()
    };
    let r = analyze_project(&inputs, &options, &mut NoModules).unwrap();
    assert!(r.exhausted);
    assert!(!r.is_ok());
    let bytes = inputs
        .iter()
        .map(|module| module.source.len())
        .sum::<usize>();
    let parsed = inputs
        .each_ref()
        .map(|module| parse(&module.source).unwrap());
    let documents = [0, 1].map(|i| SourceModule {
        canonical_path: inputs[i].canonical_path.clone(),
        source_path: None,
        version: inputs[i].version.clone(),
        source: &parsed[i],
    });
    for (max_total_source_bytes, exhausted) in [(bytes - 1, true), (bytes, false)] {
        let options = AnalysisOptions {
            limits: AnalysisLimits {
                max_total_source_bytes,
                ..Default::default()
            },
            ..Default::default()
        };
        let strict = analyze_project(&inputs, &options, &mut NoModules).unwrap();
        let preview = editor::analyze_project(&documents, &options, &mut NoModules).unwrap();
        assert_eq!(strict.exhausted, exhausted);
        assert_eq!(preview.exhausted, exhausted);
        assert_eq!(
            preview.modules().count(),
            if exhausted { 0 } else { inputs.len() }
        );
    }
}
#[test]
fn qualified_native_or_class_types_follow_resolved_namespace_identity() {
    let inputs = [
        input("game::types", "pub class C{}"),
        input(
            "game::main",
            "use local; fn f(x:local::C){x} let c=local.C(); f(c);",
        ),
    ];
    let mut resolver = MemoryResolver::default();
    resolver
        .aliases
        .insert("local".into(), "game::types".into());
    resolver
        .aliases
        .insert("game::types".into(), "unrelated".into());
    let r = analyze_project(&inputs, &AnalysisOptions::default(), &mut resolver).unwrap();
    assert!(r.is_ok(), "{:?}", r.diagnostics);
}

#[test]
fn injectable_resolver_identity_uses_returned_canonical_module() {
    struct Resolver;
    impl ModuleResolver for Resolver {
        fn resolve_canonical(
            &mut self,
            _: &CanonicalImport,
        ) -> Result<ResolvedImport, ResolveError> {
            Ok(ResolvedImport {
                module: "canonical::actual".into(),
                version: "locked-42".into(),
                bindings: vec![ExternalSymbol::value("item", TypeHint::Int)],
            })
        }
    }
    let m = analyze_module(
        "use alias::{item as local}; let x:int=local;",
        &AnalysisOptions::default(),
        &mut Resolver,
    )
    .unwrap()
    .into_module()
    .unwrap();
    for binding in m.external_bindings() {
        let reference = binding.descriptor.reference.as_ref().unwrap();
        assert_eq!(
            (
                &*reference.module,
                &*reference.version,
                reference.export.as_deref()
            ),
            ("canonical::actual", "locked-42", Some("item"))
        );
    }
}

#[test]
fn canonical_references_follow_aliases_groups_and_shadowing() {
    let inputs = [
        input("origin", "pub fn f(){0}"),
        input(
            "user",
            "use origin as api; use origin::{f as named}; let alias=named; fn invoke(f){((api.f))(); alias(); f();}",
        ),
    ];
    let result = analyze_project(&inputs, &AnalysisOptions::default(), &mut NoModules).unwrap();
    assert!(result.is_ok(), "{:?}", result.diagnostics);
    let module = result
        .modules()
        .unwrap()
        .iter()
        .find(|module| module.canonical_path() == "user")
        .unwrap();
    let mut calls = 0;
    for node in &module.hir().nodes {
        let aside_compiler::hir::Form::Call { callee, .. } = node.form else {
            continue;
        };
        calls += 1;
        let expression = module.hir().text(module.hir().node(callee).span);
        match expression {
            "((api.f))" | "alias" => {
                let reference = module.canonical_reference(callee).unwrap();
                assert_eq!(
                    (
                        reference.module.as_str(),
                        reference.version.as_str(),
                        reference.export.as_deref()
                    ),
                    ("origin", "test-v1", Some("f"))
                );
            }
            "f" => assert!(module.canonical_reference(callee).is_none()),
            _ => panic!("unexpected source call: {expression}"),
        }
    }
    assert_eq!(calls, 3);
}

#[test]
fn import_projection_does_not_replace_complete_module_admission() {
    let source = "use remote::value; fn main(){let a=(1,2,3,4,5,6); a}";
    let limits = AnalysisLimits {
        max_nodes: 8,
        ..Default::default()
    };
    let found = discover_imports(source, "current", limits).unwrap();
    assert!(found.diagnostics.is_empty());
    assert_eq!(found.requests.len(), 1);
    let analysis = analyze_module(
        source,
        &AnalysisOptions {
            limits,
            ..Default::default()
        },
        &mut NoModules,
    )
    .unwrap();
    assert!(analysis.exhausted);
    assert_eq!(analysis.diagnostics[0].code, DiagnosticCode::BudgetExceeded);

    let inputs = [input("current", source)];
    let mut prepared = PreparedProjectSources::new(limits);
    let found = prepared.push(&inputs[0]).unwrap();
    assert!(found.diagnostics.is_empty());
    assert_eq!(found.requests.len(), 1);
    let options = AnalysisOptions {
        limits,
        ..Default::default()
    };
    let raw = analyze_project(&inputs, &options, &mut NoModules).unwrap();
    let prepared =
        analyze_prepared_project_with_progress(prepared, &options, &mut NoModules, &mut |_| {})
            .unwrap();
    assert!(prepared.exhausted);
    assert_eq!(prepared.diagnostics[0].module, raw.diagnostics[0].module);
    assert_eq!(
        prepared.diagnostics[0].diagnostic,
        raw.diagnostics[0].diagnostic
    );
}
