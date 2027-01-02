use aside_compiler::{hir::*, semantic::*, *};

mod call_arguments;
mod contextual_callables;
mod refinement;
mod result_use;
fn analyze_code(source: &str) -> Analysis {
    analyze_module(source, &AnalysisOptions::default(), &mut NoModules).unwrap()
}
fn valid(source: &str) -> AnalyzedModule {
    let r = analyze_code(source);
    assert!(r.is_ok(), "{source}\n{:?}", r.diagnostics);
    r.into_module().unwrap()
}
fn rejects(source: &str, code: DiagnosticCode) {
    let r = analyze_code(source);
    assert!(
        r.diagnostics.iter().any(|d| d.code == code),
        "{source}\n{:?}",
        r.diagnostics
    );
    assert!(r.module().is_none());
}

#[test]
fn enum_cases_report_unknown_missing_and_typed_payloads() {
    rejects(
        "enum Menu { Back, Load(slot: int) } fn pick(v: Menu) { match v { Menu.Back => 0, Menu.Load {slot} if slot > 1 => slot } }",
        DiagnosticCode::NonExhaustiveMatch,
    );
    rejects(
        "enum Menu { Back } fn pick(v: Menu) { match v { Menu.Bcak => 0, _ => 1 } }",
        DiagnosticCode::UnknownMember,
    );
    rejects(
        "enum Menu { Load(slot: int) } fn pick() { Menu.Load(slot: \"four\") }",
        DiagnosticCode::TypeMismatch,
    );
    valid(
        "enum Menu { Back, Load(slot: int, details: string) } fn pick(v: Menu) -> int { if let Menu.Load {slot, ..} = v { slot } else { 0 } }",
    );
    rejects(
        "enum Menu { Load(slot: int, details: string) } fn pick(v: Menu) { if let Menu.Load {slto, ..} = v { slto; } }",
        DiagnosticCode::UnknownMember,
    );
}

#[test]
fn value_contracts_diagnose_wrong_literals_and_record_fields() {
    for source in [
        r#"fn menu() -> "back" | "title" { "tile" }"#,
        r#"fn menu(flag:bool) -> "back" | "title" { if flag { "back" } else { "tile" } }"#,
        r#"fn menu() { let mut result: "back" | "title" = "back"; result = "tile"; }"#,
        r#"fn close(result: "back" | "title") {} fn run() { close(result: "tile"); }"#,
        r#"fn view() -> {node:int, caption:string} { {node:1} }"#,
        r#"fn view() -> {node:int, caption:"title"} { {caption:"tile", node:1} }"#,
        r#"fn view() -> {node:int} { {node:1, extra:2} }"#,
        r#"fn view(v:{node:int}) { v.node = "wrong"; }"#,
    ] {
        rejects(source, DiagnosticCode::TypeMismatch);
    }
    rejects(
        "fn view(v:{node:int}) { v.nod; }",
        DiagnosticCode::UnknownMember,
    );
    rejects(
        "fn view(v:{node:int,node:string}) {}",
        DiagnosticCode::InvalidType,
    );
    rejects(
        r#"fn menu() -> f"{value}" { "back" }"#,
        DiagnosticCode::InvalidType,
    );
    valid(r#"fn view() -> {node:int, caption:"title"} { {caption:"tit\u{6c}e", node:1} }"#);
}

fn symbols<'a>(m: &'a AnalyzedModule, name: &str) -> Vec<(SymbolId, &'a Symbol)> {
    m.symbols()
        .iter()
        .enumerate()
        .filter(|(_, s)| m.hir().name(s.name) == name)
        .map(|(i, s)| (SymbolId(i as u32), s))
        .collect()
}
#[test]
fn finally_await_is_lexically_forbidden_even_on_short_circuit_paths() {
    for source in [
        "fn f(p){try{}finally{false && await p;}}",
        "fn f(p){try{}finally{true || await p;}}",
        "fn f(p){try{}finally{1 ?? await p;}}",
        "fn f(p){try{}finally{null?[await p];}}",
    ] {
        rejects(source, DiagnosticCode::NoWait);
    }
    rejects(
        "fn f(p){try{}finally{if false {await p;}}}",
        DiagnosticCode::NoWait,
    );
    rejects(
        "fn f(xs){try{}finally{if false {for await x in xs {}}}}",
        DiagnosticCode::NoWait,
    );
    valid("fn f(p){try{}finally{let callback=||{await p;};}}");
    valid(
        "fn f(callback){try{}finally{false && callback(); true || callback(); 1 ?? callback(); null?[callback()];}}",
    );
}
#[test]
fn pattern_alternatives_and_nonmatching_arms_are_valid_source() {
    rejects(
        "let (x,_) | (x,_,_) = (1,2); let y:int=x;",
        DiagnosticCode::ExpectedPattern,
    );
    valid("match 1 {(a,b)=>0,_=>1,}");
}
#[test]
fn forward_return_contracts_reach_bodies_defaults_and_locals() {
    for source in [
        "fn f()->int{g()} fn g()->bool{true}",
        "fn g()->bool{true} fn f()->int{g()}",
        "fn f(x:int=g()){} fn g()->bool{true}",
        "fn f(){let x:int=g();} fn g()->bool{true}",
        "fn f()->int{g()} fn g()->bool{f()==0}",
    ] {
        rejects(source, DiagnosticCode::TypeMismatch);
    }
    valid("fn f()->int{g()} fn g()->int{f()}");
    valid("fn f(x:int=g())->int{x} fn g()->int{1}");
    valid("fn f(){let x:int=g();} fn g()->int{1}");
}
#[test]
fn declaration_work_is_admitted_before_symbol_allocation() {
    let mut source = String::from("fn consumer()->int{last()} ");
    for i in 0..10_000 {
        source.push_str(&format!("fn unused_{i}(){{}} "));
    }
    source.push_str("fn last()->int{1}");
    for max_work in [0, 1, 5, 100, 10_004, 10_010, 20_000] {
        let options = AnalysisOptions {
            limits: AnalysisLimits {
                max_work,
                ..Default::default()
            },
            ..Default::default()
        };
        let result = analyze_module(&source, &options, &mut NoModules).unwrap();
        assert!(result.exhausted);
        assert!(result.module().is_none());
        assert!(
            result.stats.symbols <= max_work,
            "work={max_work}, stats={:?}",
            result.stats
        );
        if max_work <= 10_004 {
            assert_eq!(result.stats.symbol_bytes, 0);
        }
        // After seeded names, each named declaration admits its own metadata
        // work and symbol work separately before either allocation.
        assert!(
            result.stats.symbols <= max_work.saturating_sub(10_004) / 2,
            "predeclaration admission: {max_work}, {:?}",
            result.stats
        );
    }
}
#[test]
fn short_circuit_effects_inherit_conditional_execution() {
    let options = AnalysisOptions {
        hosts: [ExternalSymbol::function(
            "effect",
            ExternalSignature {
                result_parameter: None,
                result_cases: Vec::new(),
                parameters: vec![],
                result: TypeHint::Bool,
                effect: CallEffect::NoWait,
                init_safe: Some(false),
                derived_safe: Some(false),
            },
        )]
        .into(),
        ..Default::default()
    };
    for source in [
        "false && effect();",
        "true || effect();",
        "1 ?? effect();",
        "null?[effect()];",
    ] {
        let result = analyze_module(source, &options, &mut NoModules).unwrap();
        assert!(result.is_ok(), "{source}: {:?}", result.diagnostics);
        assert!(
            result
                .module()
                .unwrap()
                .facts()
                .iter()
                .any(|facts| facts.checks.0 & RuntimeChecks::INIT_SAFE != 0)
        );
    }
    let result = analyze_module("true && effect();", &options, &mut NoModules).unwrap();
    assert!(
        result
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == DiagnosticCode::InvalidEffect)
    );
}

#[test]
fn derived_helpers_report_a_forbidden_host_call_without_rejecting_guarded_paths() {
    let host_signature = |derived_safe| ExternalSignature {
        result_parameter: None,
        result_cases: Vec::new(),
        parameters: vec![],
        result: TypeHint::Int,
        effect: CallEffect::NoWait,
        init_safe: Some(false),
        derived_safe: Some(derived_safe),
    };
    let mut derive = ExternalSymbol::function("derive", host_signature(true));
    derive.intrinsic = Some(Intrinsic::Derive);
    derive
        .signature
        .as_mut()
        .unwrap()
        .parameters
        .push(ExternalParameter {
            name: "expression".into(),
            ty: TypeHint::Closure,
            mutable: false,
            default: false,
            rest: false,
        });
    let options = AnalysisOptions {
        hosts: [
            derive,
            ExternalSymbol::function("read_host", host_signature(false)),
        ]
        .into(),
        ..Default::default()
    };
    let source = "fn read(active) { if active { read_host() } else { read_host() } }
                  fn build() { derive(|| read(true)) }";
    let result = analyze_module(source, &options, &mut NoModules).unwrap();
    assert!(
        result
            .diagnostics
            .iter()
            .any(|d| { d.code == DiagnosticCode::InvalidEffect && d.related.len() == 1 }),
        "{:?}",
        result.diagnostics
    );
    let source = "fn read(active) { if active { read_host() } else { 0 } }
                  fn build() { derive(|| read(false)) }";
    let result = analyze_module(source, &options, &mut NoModules).unwrap();
    assert!(result.is_ok(), "{:?}", result.diagnostics);
}

#[test]
fn await_diagnoses_inferred_ordinary_results_and_accepts_unknown_or_future_results() {
    let source =
        "fn read() { 4 } fn helper() { read() } fn main() { await /* result */ helper(); }";
    let result = analyze_code(source);
    let diagnostic = result
        .diagnostics
        .iter()
        .find(|d| d.code == DiagnosticCode::TypeMismatch)
        .unwrap();
    assert_eq!(
        &source[usize::from(diagnostic.range.start())..usize::from(diagnostic.range.end())],
        "await"
    );
    let fix = diagnostic.fix.as_ref().unwrap();
    let mut corrected = source.to_owned();
    corrected.replace_range(
        usize::from(fix.range.start())..usize::from(fix.range.end()),
        &fix.replacement,
    );
    assert!(corrected.contains("/* result */ helper()"));
    valid(&corrected);
    valid("fn obtain(callback) { callback() } fn main(callback) { await obtain(callback); }");
    rejects(
        "async fn read() { 4 } fn helper() { read() } fn main() { await helper(); }",
        DiagnosticCode::InvalidControl,
    );
}
#[test]
fn lexical_scope_shadowing_and_precise_reads() {
    let m = valid("let x=1; fn f(){ let x=2; { let y=x; } x } f();");
    assert_eq!(symbols(&m, "x").len(), 2);
    for (i, n) in m.hir().nodes.iter().enumerate() {
        if n.kind == HirKind::Name && m.hir().text(n.span).trim() == "x" {
            assert!(m.facts()[i].symbol.is_some());
        }
    }
    rejects("let x=x;", DiagnosticCode::UninitializedBinding);
    rejects(
        "fn f(){ y; let y=1; }",
        DiagnosticCode::UninitializedBinding,
    );
    rejects("{ let private=1; } private;", DiagnosticCode::UnknownName);
    rejects("let x=1; let x=2;", DiagnosticCode::DuplicateBinding);
    rejects("let x=1; x=2;", DiagnosticCode::ImmutableBinding);
    valid("let t={x:1}; t.x=2;");
}

#[test]
fn defaults_capture_definition_environment_and_previous_parameters() {
    let m = valid("fn outer(){let value=2; fn f(a=value,b=a){b} return f;}");
    let value = symbols(&m, "value")[0].0;
    let f = m
        .functions()
        .iter()
        .find(|f| f.parameters.len() == 2)
        .unwrap();
    assert!(
        f.captures
            .iter()
            .any(|c| c.symbol == value && c.used_in_default)
    );
    rejects("fn f(a=b,b=1){a}", DiagnosticCode::InvalidDefault);
    rejects("fn f(a=a){a}", DiagnosticCode::InvalidDefault);
    rejects("fn f(a=await null){a}", DiagnosticCode::NoWait);
    valid("fn f(children=[]){children} f();");
}
#[test]
fn shared_cells_and_forward_readonly_capture_initialization() {
    let m = valid("fn outer(){fn read(){x} let x=1; return read;}");
    let (x, s) = symbols(&m, "x")[0];
    assert!(!s.mutable);
    assert_eq!(s.storage, Storage::SharedCell);
    assert!(m.functions().iter().any(|f| {
        f.captures
            .iter()
            .any(|c| c.symbol == x && c.mode == CaptureMode::Cell)
    }));
    let m = valid("fn outer(){let mut x=0; let a=||{x+=1;}; let b=||x; return (a,b);}");
    let (x, s) = symbols(&m, "x")[0];
    assert!(s.mutable);
    assert_eq!(
        m.functions()
            .iter()
            .flat_map(|f| &f.captures)
            .filter(|c| c.symbol == x && c.mode == CaptureMode::Cell)
            .count(),
        2
    );
    let m = valid("fn outer(){fn a(){b()} fn b(){a()} return a;}");
    assert!(
        m.functions()
            .iter()
            .flat_map(|f| &f.captures)
            .all(|c| c.mode == CaptureMode::Cell)
    );
    valid("fn outer(){let x=1; let read=||x; return read;}");
}
#[test]
fn loop_iteration_bindings_and_nested_capture_chain() {
    let m = valid("fn f(){for i in 0..4 {let mut n=i; let x=|| {||{n+=1; n}};}} ");
    let (_, n) = symbols(&m, "n")[0];
    assert!(n.per_iteration);
    assert_eq!(n.storage, Storage::SharedCell);
    assert!(symbols(&m, "i")[0].1.per_iteration);
    assert_eq!(
        m.functions()
            .iter()
            .flat_map(|f| &f.captures)
            .filter(|c| m.hir().name(m.symbols()[c.symbol.0 as usize].name) == "n")
            .count(),
        2
    );
}
#[test]
fn patterns_or_atomic_defaults_and_assignment() {
    valid("fn f(event){match event {(x,_)|(_,x)=>x,_=>null,}}");
    rejects(
        "fn f(v){match v {(x,_)|(_,y)=>x,_=>null,}}",
        DiagnosticCode::PatternBindings,
    );
    rejects("let (x,x)=(1,2);", DiagnosticCode::PatternBindings);
    rejects("let (a,b)=(1,);", DiagnosticCode::TypeMismatch);
    rejects(
        "let mut a=0; let mut b=0; (a,b)=(1,2);",
        DiagnosticCode::InvalidAssignment,
    );
    rejects(
        "let a=0; let mut b=0; (a,b)=(1,2);",
        DiagnosticCode::ImmutableBinding,
    );
    rejects(
        "let {name, score:points=0,...rest}={name:1};",
        DiagnosticCode::ExpectedPattern,
    );
    valid("fn f(v){if let (x,y)=v {x+y;}else{null;}}");
    rejects(
        "fn f(v){while let (a,b)=v {break;}}",
        DiagnosticCode::InvalidControl,
    );
    rejects(
        "fn f(v){if let x=v {} else {x;}}",
        DiagnosticCode::UnknownName,
    );
}
#[test]
fn finally_transfers_and_dynamic_no_wait() {
    let m = valid("fn f(){outer:loop{try {return 1;} finally {loop{break;}}}}");
    assert!(
        m.facts()
            .iter()
            .filter_map(|f| f.control.as_ref())
            .any(|c| !c.finally.is_empty())
    );
    let m = valid("fn f(){outer:loop{try {try {break outer;} finally {1;}} finally {2;}}}");
    let leaving = m
        .facts()
        .iter()
        .filter_map(|fact| fact.control.as_ref())
        .find(|transfer| transfer.finally.len() == 2)
        .expect("the labelled break exits both cleanup regions");
    assert!(
        m.hir()
            .text(m.hir().node(leaving.finally[0]).span)
            .contains("1;")
    );
    assert!(
        m.hir()
            .text(m.hir().node(leaving.finally[1]).span)
            .contains("2;")
    );
    rejects(
        "fn f(){try {} finally {return;}}",
        DiagnosticCode::InvalidControl,
    );
    rejects(
        "fn f(){outer:loop{try {} finally {break outer;}}}",
        DiagnosticCode::InvalidControl,
    );
    rejects("throw;", DiagnosticCode::InvalidControl);
    valid("fn f(){try {throw 1;}catch e{throw;}finally{1;}}");
    rejects(
        "fn f(){try {} finally {await null;}}",
        DiagnosticCode::NoWait,
    );
    // A possibility summary must never reject a concrete nonwaiting path.
    let m =
        valid("fn maybe(wait,p){if wait {await p;}} fn f(p){try {} finally {maybe(false,p);}} ");
    assert!(m.functions().iter().any(|f| f.known_wait));
    assert!(
        m.facts()
            .iter()
            .any(|f| f.checks.0 & RuntimeChecks::NO_WAIT != 0)
    );
    valid("fn f(callback){try{}finally{callback();}}");
    // Defining a callback in a restricted context does not execute its body.
    valid("fn create(p){try{}finally{let callback=||{await p; return 1;}; fn local(){return 2;}}}");
    rejects(
        "fn f(){outer:loop{try{let callback=||{break outer;};}finally{} break outer;}}",
        DiagnosticCode::InvalidControl,
    );
}
#[test]
fn bound_method_aliases_constructor_arguments_and_inherited_receivers() {
    valid(
        "class A{fn init(self,x:int){} fn get(self,x:int){x}} class B:A{} let obj=B(1); let method=obj.get; method(2);",
    );
    rejects(
        "class A{fn init(self,x:int){}} A(true);",
        DiagnosticCode::TypeMismatch,
    );
    rejects(
        "class A{fn init(self,x:int){}} A();",
        DiagnosticCode::InvalidCall,
    );
    valid("class A{fn get(self,x:int){x}} let a=A(); let bound:fn(int)->int=a.get; bound(2);");
}
#[test]
fn async_generator_yield_and_for_await_keep_distinct_function_roles() {
    let m = valid(
        "gen fn values(n){let received=yield n; return received;} let generator=values(1);",
    );
    assert!(
        m.functions()
            .iter()
            .any(|f| f.kind == FunctionKind::Generator)
    );
    rejects("async fn task(p){await p}", DiagnosticCode::InvalidControl);
    rejects(
        "fn consume(source){for await item in source{item;}}",
        DiagnosticCode::InvalidControl,
    );
    rejects("fn f(){yield 1;}", DiagnosticCode::InvalidControl);
    rejects("gen fn f(p){await p;}", DiagnosticCode::NoWait);
    rejects(
        "gen fn f(){try{}finally{yield 1;}}",
        DiagnosticCode::InvalidControl,
    );
    let r = analyze_source(
        "let input=yield 1;",
        ParseOptions {
            entry: EntryPoint::Block,
            ..Default::default()
        },
        &AnalysisOptions {
            context: AnalysisContext::Generator,
            ..Default::default()
        },
        &mut NoModules,
    )
    .unwrap();
    assert!(r.is_ok(), "{:?}", r.diagnostics);
    assert_eq!(
        r.module().unwrap().functions()[0].kind,
        FunctionKind::Generator
    );
}

#[test]
fn generators_keep_final_return_types_and_resume_yields_with_null() {
    valid("gen fn values() -> int { let resumed: null = yield 1; yield; return 7; }");
    valid("class Source { gen fn values(self) { yield 1; } } let items = Source().values();");
    rejects(
        "class Source { gen fn init(self) { yield 1; } }",
        DiagnosticCode::InvalidControl,
    );
    valid(
        "gen fn values() -> int { yield 1; return 7; } let factory: fn() -> generator = values; let items: generator = factory();",
    );
    rejects(
        "gen fn values() -> int { yield 1; return 7; } let factory: fn() -> int = values;",
        DiagnosticCode::TypeMismatch,
    );
    rejects(
        "gen fn values() -> int { yield 1; return \"wrong\"; }",
        DiagnosticCode::TypeMismatch,
    );
    rejects(
        "gen fn values(value = yield 1) { yield value; }",
        DiagnosticCode::InvalidControl,
    );
    rejects(
        "gen fn values() { try {} finally { if true { yield 1; } } }",
        DiagnosticCode::InvalidControl,
    );
    rejects(
        "gen fn values(p) { if true { await p; } }",
        DiagnosticCode::NoWait,
    );
    rejects(
        "gen fn values(p, flag: bool) { if flag { await p; } }",
        DiagnosticCode::NoWait,
    );
    rejects(
        "gen fn values(p) { if false { await p; } }",
        DiagnosticCode::NoWait,
    );
    rejects(
        "gen fn values(p, flag: bool) { if flag { for await item in p { yield item; } } }",
        DiagnosticCode::NoWait,
    );
}

mod builtin_methods {
    use super::*;

    #[test]
    fn definite_builtin_calls_report_static_argument_errors_and_readonly_members() {
        for body in [
            "[1].find();",
            "[1].contains(other:1);",
            "[1].find(1,2);",
            "(1,2).contains();",
            "\"abc\".starts_with(null);",
            "[1].insert(value:2);",
            "[1].resize(unknown:2);",
            "[1].contains=||true;",
        ] {
            let code = format!("fn main(){{{body}}}");
            let analysis =
                analyze_module(&code, &AnalysisOptions::default(), &mut NoModules).unwrap();
            assert!(!analysis.is_ok(), "must diagnose {body}");
            assert!(!analysis.diagnostics.is_empty());
            assert!(
                analysis
                    .diagnostics
                    .iter()
                    .all(|d| usize::from(d.range.end()) <= code.len())
            );
        }
    }

    #[test]
    fn misspelled_builtin_members_report_the_member_name() {
        for (parameter, access) in [
            ("value:array", "value.apend(1)"),
            ("value:string", "value.strats_with(\"a\")"),
            ("value:tuple", "value.lenght()"),
            ("value:array|null", "value?.apend(1)"),
        ] {
            let code = format!("fn main({parameter}){{{access};}}");
            let analysis =
                analyze_module(&code, &AnalysisOptions::default(), &mut NoModules).unwrap();
            assert_eq!(analysis.diagnostics.len(), 1, "{:?}", analysis.diagnostics);
            let diagnostic = &analysis.diagnostics[0];
            assert_eq!(
                diagnostic.code,
                aside_compiler::DiagnosticCode::UnknownMember
            );
            assert_eq!(
                &code[diagnostic.range],
                access.split('.').nth(1).unwrap().split('(').next().unwrap()
            );
        }
        let code =
            "fn main(value:dict, dynamic:any){value.apend=||null; value.apend(); dynamic.apend();}";
        assert!(
            analyze_module(code, &AnalysisOptions::default(), &mut NoModules)
                .unwrap()
                .is_ok()
        );
    }
}

mod semantic_defaults {
    //! Real source regressions for the parameter-default lexical control boundary.
    use super::*;

    #[test]
    fn default_return_diagnostic_has_the_exact_source_statement_and_default_boundary() {
        let source = "fn 外层(x=if false{return \"错误\";}else{1})->int{1}";
        let result = analyze_code(source);
        assert!(result.module().is_none());
        let diagnostic = result
            .diagnostics
            .iter()
            .find(|d| d.code == DiagnosticCode::InvalidDefault)
            .unwrap();
        let start = source.find("return").unwrap();
        let end = source[start..].find(';').unwrap() + start + 1;
        assert_eq!(
            diagnostic.range,
            TextRange::new(
                TextSize::try_from(start).unwrap(),
                TextSize::try_from(end).unwrap()
            )
        );
        assert_eq!(diagnostic.related.len(), 1);
        assert_eq!(
            &source[usize::from(diagnostic.related[0].range.start())
                ..usize::from(diagnostic.related[0].range.end())],
            "if false{return \"错误\";}else{1}"
        );
        assert!(
            !result
                .diagnostics
                .iter()
                .any(|d| d.code == DiagnosticCode::TypeMismatch),
            "invalid default return must not be checked against the outer return contract"
        );
    }

    #[test]
    fn bounded_default_diagnostics_do_not_relabel_an_earlier_error() {
        let source = "fn f(x=if true{missing;return 1;}else{2}){}";
        let options = AnalysisOptions {
            limits: AnalysisLimits {
                max_diagnostics: 1,
                ..Default::default()
            },
            ..Default::default()
        };
        let result = analyze_module(source, &options, &mut NoModules).unwrap();
        assert!(result.module().is_none());
        assert_eq!(result.diagnostics.len(), 1);
        assert_eq!(result.diagnostics[0].code, DiagnosticCode::UnknownName);
        assert!(result.diagnostics[0].related.is_empty());
    }
}
