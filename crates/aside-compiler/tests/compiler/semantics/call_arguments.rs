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
fn sequences_dicts_or_uncertain_types_can_spread_into_calls() {
    for value in ["1", "true", "null", "\"text\"", "||1"] {
        let source = format!("fn f(g){{g(...{value})}}");
        let a = analyze_code(&source);
        let d = a
            .diagnostics
            .iter()
            .find(|d| d.code == DiagnosticCode::TypeMismatch)
            .unwrap();
        assert!(d.message.contains("array, tuple or dict"));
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
        "fn f(g,x:dict|null){g(...x);}",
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
        assert!(d.message.contains("array, tuple or dict"));
        assert_eq!(&source[byte_range(d.range)], format!("...{expression}"));
        assert!(a.module().is_none());
    }
}
