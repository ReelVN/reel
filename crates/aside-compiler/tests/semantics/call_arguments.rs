//! L09 source contracts; no bytecode execution.
use super::*;

#[test]
fn misspelled_arguments_offer_a_single_local_edit() {
    for (source, typo, expected) in [
        (
            "fn panel(width: int) {} panel(widht: 42);",
            "widht",
            "width",
        ),
        (
            "fn panel(height = 40) {} panel(heigt: 10);",
            "heigt",
            "height",
        ),
        (r#""abc".starts_with(prefiix: "a");"#, "prefiix", "prefix"),
        ("fn 画(宽度: int) {} 画(宽高: 42);", "宽高", "宽度"),
    ] {
        let analysis = analyze_code(source);
        assert!(analysis.module().is_none());
        let [diagnostic] = analysis.diagnostics.as_slice() else {
            panic!("{source}: {:?}", analysis.diagnostics);
        };
        assert_eq!(diagnostic.code, DiagnosticCode::InvalidCall);
        assert_eq!(&source[byte_range(diagnostic.range)], typo);
        assert!(diagnostic.message.contains(typo) && diagnostic.message.contains(expected));
        let fix = diagnostic.fix.as_ref().unwrap();
        assert_eq!(fix.range, diagnostic.range);
        assert_eq!(fix.replacement, expected);
        let mut corrected = source.to_owned();
        corrected.replace_range(byte_range(fix.range), &fix.replacement);
        valid(&corrected);
    }
}

#[test]
fn uncertain_or_conflicting_argument_names_do_not_offer_edits() {
    for source in [
        "fn f(top, tap) {} f(tip: 1);",
        "fn f(width) {} f(widht: 1, width: 2);",
        "fn f(width) {} f(1, widht: 2);",
        "fn f(width) {} f(widht: 1, wdith: 2);",
        "fn f(width) {} fn g(xs) { f(...xs, widht: 1); }",
        "fn f(...items) {} f(itmes: 1);",
        "fn f(childen = []) {} f() { null; };",
        "fn f(children = []) {} f(childen: []) { null; };",
    ] {
        let analysis = analyze_code(source);
        assert!(
            analysis
                .diagnostics
                .iter()
                .any(|d| d.code == DiagnosticCode::InvalidCall),
            "{source}: {:?}",
            analysis.diagnostics
        );
        assert!(
            analysis.diagnostics.iter().all(|d| d.fix.is_none()),
            "{source}: {:?}",
            analysis.diagnostics
        );
    }
    let analysis = analyze_code("fn f(width, height) {} f(widht: 42);");
    assert_eq!(analysis.diagnostics.len(), 2);
    assert!(analysis.diagnostics[0].fix.is_some());
    assert!(analysis.diagnostics[1].message.contains("height"));
}

#[test]
fn explicit_callable_types_satisfy_the_unspecialized_closure_category() {
    valid("fn take(value:closure){}fn forward(value:fn()->null){take(value);}");
    valid("fn take(value:closure){}fn forward(value:fn(int)->string){take(value);}");
    valid("fn forward(value:closure){let exact:fn()->null=value;}");
    rejects(
        "fn take(value:closure){}take(1);",
        DiagnosticCode::TypeMismatch,
    );
}

#[test]
fn callable_contracts_check_positional_arguments_and_actual_signatures() {
    for source in [
        "fn use_it(f:fn(int)->int){f(1)}fn plus(n:int,add:int=1)->int{n+add}use_it(plus);",
        "fn use_it(f:fn(int,string)->int){f(1,\"x\")}fn count(...items){items.len()}use_it(count);",
        "fn forward(f:fn(any)->int){let g:fn(int)->any=f;g(2)}",
    ] {
        valid(source);
    }
    for source in [
        "fn f(run:fn(int)->int){run();}",
        "fn f(run:fn(int)->int){run(1,2);}",
        "fn f(run:fn(int)->int){run(value:1);}",
        "fn f(run:fn(int)->int){run(...(1,2));}",
    ] {
        rejects(source, DiagnosticCode::InvalidCall);
    }
    for source in [
        "fn f(run:fn(int)->int){run(\"bad\");}",
        "fn f(run:fn(int)->int){run(...(\"bad\",));}",
        "fn wrong(n:int)->string{\"bad\"}let f:fn(int)->int=wrong;",
        "fn wrong(n:int,other:int)->int{n}let f:fn(int)->int=wrong;",
    ] {
        rejects(source, DiagnosticCode::TypeMismatch);
    }
}

#[test]
fn rest_annotation_describes_array_binding_and_names_cannot_supply_rest() {
    for source in [
        "fn f(...r:array){r}f();f(1,\"two\",null);",
        "fn f(...mut r:array){r=[];r}f(1,2);",
        "fn f(...r:array|null){r}f();",
        "fn f(...r:any){r}f(true);",
    ] {
        valid(source);
    }
    for annotation in ["int", "bool", "table", "(int,)", "int|string"] {
        let source = format!("fn f(...r:{annotation}){{r}}");
        let a = analyze_code(&source);
        let d = a
            .diagnostics
            .iter()
            .find(|d| d.code == DiagnosticCode::TypeMismatch)
            .unwrap();
        assert!(d.message.contains("rest array binding"));
        assert_eq!(&source[byte_range(d.range)], format!("...r:{annotation}"));
    }
    for source in [
        "fn f(...r){}f(r:[]);",
        "fn f(...r){}f(1,r:[]);",
        "fn f(a=1,...r){}fn g(xs){f(...xs,r:[]);}",
    ] {
        rejects(source, DiagnosticCode::InvalidCall);
    }
}

#[test]
fn sequences_tables_or_uncertain_types_can_spread_into_calls() {
    for value in ["1", "true", "null", "\"text\"", "||1"] {
        let source = format!("fn f(g){{g(...{value})}}");
        let a = analyze_code(&source);
        let d = a
            .diagnostics
            .iter()
            .find(|d| d.code == DiagnosticCode::TypeMismatch)
            .unwrap();
        assert!(d.message.contains("array, tuple or table"));
        assert_eq!(&source[byte_range(d.range)], format!("...{value}"));
    }
    rejects(
        "fn f(g,x:int|string){g(...x)}",
        DiagnosticCode::TypeMismatch,
    );
    for source in [
        "fn f(g){g(...[],...(),...(1,2));}",
        "fn f(g,x){g(...x);}",
        "fn f(g){g(...{x:1});g(x:1,...{y:2});}",
        "fn f(g,x:table|null){g(...x);}",
        "fn f(g,x:array|null){g(...x);}",
        "fn f(g,x:any){g?(...x);}",
    ] {
        valid(source);
    }
    let m = valid("fn f(g,x:array|null){g(...x);}");
    let spread = m
        .hir()
        .nodes
        .iter()
        .position(|n| n.kind == HirKind::Spread)
        .unwrap();
    assert_ne!(m.facts()[spread].checks.0 & RuntimeChecks::TYPE, 0);
}

#[test]
fn spread_checks_apply_only_when_its_source_can_continue_with_a_value() {
    for expression in [
        "if flag{return [];}else{return [];}",
        "(if flag{return [];}else{return [];})",
        "if flag{throw 1;}else{throw 2;}",
        "if flag{try{throw 1;}finally{0;}}else{try{throw 2;}finally{0;}}",
        "if flag{return [];}else{[]}",
        "if flag{[]}else{return [];}",
        "if flag{throw 1;}else{()}",
        "if flag{()}else{throw 2;}",
    ] {
        valid(&format!(
            "fn target(...rest){{rest}}fn f(flag){{target(1,...{expression},2)}}"
        ));
    }
    for expression in [
        "null",
        "1",
        "true",
        "\"bad\"",
        "if flag{null}else{null}",
        "if flag{1}else{2}",
        "if flag{return [];}else{null}",
        "if flag{null}else{return [];}",
        "if flag{throw 1;}else{null}",
        "if flag{null}else{throw 2;}",
    ] {
        let source = format!("fn target(...rest){{rest}}fn f(flag){{target(1,...{expression},2)}}");
        let a = analyze_code(&source);
        let d = a
            .diagnostics
            .iter()
            .find(|d| d.code == DiagnosticCode::TypeMismatch)
            .unwrap();
        assert!(d.message.contains("array, tuple or table"));
        assert_eq!(&source[byte_range(d.range)], format!("...{expression}"));
        assert!(a.module().is_none());
    }
}

#[test]
fn external_rest_names_follow_the_same_positional_only_rule() {
    let host = ExternalSymbol::function(
        "host",
        ExternalSignature {
            result_parameter: None,
            result_cases: Vec::new(),
            parameters: vec![ExternalParameter {
                name: "r".into(),
                ty: TypeHint::Array,
                mutable: false,
                default: false,
                rest: true,
            }],
            result: TypeHint::Any,
            effect: CallEffect::Unknown,
            init_safe: Some(true),
            derived_safe: None,
        },
    );
    let options = AnalysisOptions {
        hosts: vec![host],
        ..Default::default()
    };
    assert!(
        analyze_module("host(1,2);", &options, &mut NoModules)
            .unwrap()
            .is_ok()
    );
    let a = analyze_module("host(r:[]);", &options, &mut NoModules).unwrap();
    assert!(
        a.diagnostics
            .iter()
            .any(|d| d.code == DiagnosticCode::InvalidCall)
    );
}
