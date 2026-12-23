use aside_compiler::{editor::EditorModule, hir::*, semantic::*};

fn module(source: &str) -> aside_compiler::editor::EditorAnalysis {
    let parsed = aside_compiler::parse(source).unwrap();
    let analysis =
        aside_compiler::editor::analyze(&parsed, &AnalysisOptions::default(), &mut NoModules);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    analysis
}
fn expression<'a>(
    analysis: &'a aside_compiler::editor::EditorAnalysis,
    text: &str,
) -> &'a SourceType {
    expression_in(analysis.module().unwrap(), text)
}
fn expression_in<'a>(module: EditorModule<'a>, text: &str) -> &'a SourceType {
    let (index, _) = module
        .hir()
        .nodes
        .iter()
        .enumerate()
        .rev()
        .find(|(_, node)| module.hir().text(node.span) == text)
        .unwrap_or_else(|| panic!("missing {text}"));
    module
        .source_types()
        .value(NodeId(index as u32))
        .unwrap_or_else(|| panic!("untyped {text}"))
        .as_ref()
}

#[test]
fn byte_indexing_and_length_use_the_vm_declarations() {
    let module = module(
        "fn main(bytes: Bytes, index: int) { let count=bytes.len(); let sample=bytes[index]; }",
    );
    assert_eq!(expression(&module, "bytes.len()").ty, TypeHint::Int);
    assert_eq!(expression(&module, "bytes[index]").ty, TypeHint::Int);
    let members = builtin_catalog()
        .types
        .iter()
        .find(|group| group.receiver == TypeHint::Named("Bytes".into()))
        .unwrap();
    assert!(
        members
            .members
            .iter()
            .any(|member| member.symbol.name == "len")
    );
}

#[test]
fn ordinary_returns_parts_and_arrays_preserve_source_fields() {
    let module = module(
        r#"
fn number(flag: bool) { if flag { return 7; } 11 }
fn parts() -> dict { {root: {label: "Start"}, captions: ["one", "two"]} }
fn main() { let ui=parts(); let n=number(true); ui.root.label; ui.captions[0]; n }
"#,
    );
    assert_eq!(expression(&module, "ui.root.label").ty, TypeHint::String);
    assert_eq!(expression(&module, "ui.captions[0]").ty, TypeHint::String);
    assert_eq!(expression(&module, "number(true)").ty, TypeHint::Int);
    let module = module.module().unwrap();
    let (index, _) = module
        .hir()
        .nodes
        .iter()
        .enumerate()
        .find(|(_, node)| module.hir().text(node.span) == "ui.root.label")
        .unwrap();
    let definition = module
        .source_types()
        .definition(NodeId(index as u32))
        .unwrap();
    assert_eq!(module.hir().text(definition.range), "label");
    let function = module
        .functions()
        .iter()
        .find(|f| {
            module
                .hir()
                .text(module.hir().node(f.node).span)
                .starts_with("fn parts")
        })
        .unwrap();
    assert_eq!(module.types()[function.return_type.0 as usize], Type::Dict);
}

#[test]
fn generators_keep_yielded_fields_separate_from_final_return_contracts() {
    let analysis = module(
        r#"
gen fn rows() -> string {
    yield {title: "First", count: 1};
    yield {title: "Second", count: 2};
    return "done";
}
fn main() {
    let items = rows();
    for row in items { row.title; row.count; }
    let (done, value) = items.next();
    done; value;
    items.next()[0];
}
"#,
    );
    assert_eq!(expression(&analysis, "row.title").ty, TypeHint::String);
    assert_eq!(expression(&analysis, "row.count").ty, TypeHint::Int);
    assert_eq!(expression(&analysis, "done").ty, TypeHint::Bool);
    assert_eq!(expression(&analysis, "items.next()[0]").ty, TypeHint::Bool);
    let TypeHint::Union(types) = &expression(&analysis, "value").ty else {
        panic!("next value must include yielded, returned and completed values");
    };
    assert_eq!(types, &[TypeHint::Dict, TypeHint::String, TypeHint::Null]);
    let Some(SourceShape::Generator { element, result }) = &expression(&analysis, "rows()").shape
    else {
        panic!("generator call lost its source shape");
    };
    assert_eq!(element.member("title").unwrap().value.ty, TypeHint::String);
    assert_eq!(result.ty, TypeHint::String);
    let module = analysis.module().unwrap();
    let next = module
        .hir()
        .nodes
        .iter()
        .enumerate()
        .find_map(|(index, node)| {
            (node.kind == HirKind::Member && module.hir().text(node.span) == "items.next")
                .then_some(NodeId(index as u32))
        })
        .unwrap();
    let inferred = module
        .source_types()
        .external(next)
        .unwrap()
        .source_type
        .as_ref()
        .unwrap()
        .call_result
        .as_ref()
        .unwrap();
    assert_eq!(
        inferred.ty,
        TypeHint::Tuple(vec![
            TypeHint::Bool,
            TypeHint::Union(vec![TypeHint::Dict, TypeHint::String, TypeHint::Null]),
        ])
    );
}

#[test]
fn generator_yields_join_branches_and_exclude_nested_function_bodies() {
    let analysis = module(
        r#"
gen fn values(flag: bool) {
    gen fn nested() { yield "nested"; }
    if flag { yield 1; } else { yield 2; }
    yield;
    return false;
}
fn main() { let items = values(true); for item in items { item; } }
"#,
    );
    let Some(SourceShape::Generator { element, result }) =
        &expression(&analysis, "values(true)").shape
    else {
        panic!("generator call lost its source shape");
    };
    assert_eq!(
        element.ty,
        TypeHint::Union(vec![TypeHint::Int, TypeHint::Null])
    );
    assert_eq!(result.ty, TypeHint::Bool);
}

#[test]
fn alias_writes_and_dynamic_keys_do_not_keep_stale_field_types() {
    let module = module(
        r#"
fn use_dynamic(value: dict) {}
fn main(key: string) {
    let parts={label:"old", count:1}; let alias=parts;
    alias.label=12; let updated=parts.label;
    parts[key]=false; let dynamic=parts.count;
    let next={name:"next"}; use_dynamic(next); let escaped=next.name;
    let computed={count:1, [f"{key}"]:false};
    (updated,dynamic,escaped,computed.count)
}
"#,
    );
    assert_eq!(expression(&module, "parts.label").ty, TypeHint::Int);
    assert_eq!(expression(&module, "parts.count").ty, TypeHint::Any);
    assert_eq!(expression(&module, "next.name").ty, TypeHint::Any);
    assert_eq!(expression(&module, "computed.count").ty, TypeHint::Any);
}

#[test]
fn imported_factory_propagates_fields_without_changing_runtime_contracts() {
    let parsed = [
        (
            "main",
            r#"use ui::parts; fn main(){let view=parts();view.label;view.names[0]}"#,
        ),
        (
            "ui",
            r#"pub fn parts()->dict{{label:"Ready",names:["first"]}}"#,
        ),
    ]
    .map(|(module, source)| (module, aside_compiler::parse(source).unwrap()));
    let inputs = parsed.each_ref().map(|(module, parsed)| SourceModule {
        canonical_path: (*module).into(),
        source_path: None,
        version: "v1".into(),
        source: parsed,
    });
    let analysis = aside_compiler::editor::analyze_project(
        &inputs,
        &AnalysisOptions::default(),
        &mut NoModules,
    )
    .unwrap();
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let modules: Vec<_> = analysis.modules().collect();
    let main = modules
        .iter()
        .find(|module| module.canonical_path() == "main")
        .unwrap();
    assert_eq!(expression_in(*main, "view.label").ty, TypeHint::String);
    assert_eq!(expression_in(*main, "view.names[0]").ty, TypeHint::String);
    let (index, _) = main
        .hir()
        .nodes
        .iter()
        .enumerate()
        .find(|(_, node)| main.hir().text(node.span) == "view.label")
        .unwrap();
    let definition = main
        .source_types()
        .definition(NodeId(index as u32))
        .unwrap();
    assert_eq!(definition.module.as_ref(), "ui");
    let ui = modules
        .iter()
        .find(|module| module.canonical_path() == "ui")
        .unwrap();
    assert_eq!(ui.hir().text(definition.range), "label");
}

#[test]
fn container_access_preserves_shallow_aliases_and_compound_operation_types() {
    let module = module(
        r#"
fn parts(){let child={name:"old"};{child:child,rows:[child]}}
fn main(){
 let first={child:{name:"old"}};let alias=first["ch\u{69}ld"];alias["name"]=12;let indexed=first.child.name;
 let child={name:"old"};let entries=[child];entries[0x0].name=12;let array=child.name;
 let original={child:{name:"old"}};let copy={...original};copy.child.name=12;let spread=original.child.name;
 let view=parts();view.rows[0].name=12;let returned=view.child.name;
 let number={value:1.5};number.value+=1;let compound=number.value;
 (indexed,array,spread,returned,compound)
}
"#,
    );
    for text in [
        "first.child.name",
        "child.name",
        "original.child.name",
        "view.child.name",
    ] {
        assert_eq!(expression(&module, text).ty, TypeHint::Int, "{text}");
    }
    assert_eq!(expression(&module, "number.value").ty, TypeHint::Float);
}

#[test]
fn mutations_through_receiver_captures_and_branches_widen_actual_aliases() {
    let module = module(
        r#"
fn invoke(method) { method("new"); }
fn consume(value) {}
fn main(flag:bool){
 let values=[1];values.append("new");let appended=values[1];
 let state={name:"old"};let change=||{state.name=12;};change();let captured=state.name;
 let child={name:"old"};let root={child:child};if flag{child.name=12;}child.name=true;let branched=root.child.name;

 let forwarded = [1];
 invoke(forwarded.append);
 let through_argument = forwarded[0];

 let numbers = [2];
 let append = numbers.append;
 let later = || { append("new"); };
 let before_call = numbers[0];
 later();
 let through_closure = numbers[0];

 let left = [3];
 let right = [4];
 let selected = if flag { left.append } else { right.append };
 selected("new");
 let plain = { count: 5 };
 consume(plain.count);
 (appended,captured,branched,through_argument,before_call,through_closure,left[0],right[0],plain.count)
}
"#,
    );
    assert_eq!(expression(&module, "values[1]").ty, TypeHint::Any);
    assert_eq!(expression(&module, "state.name").ty, TypeHint::Any);
    assert_eq!(expression(&module, "root.child.name").ty, TypeHint::Bool);
    assert_eq!(expression(&module, "before_call").ty, TypeHint::Int);
    assert_eq!(expression(&module, "plain.count").ty, TypeHint::Int);
    for value in ["through_argument", "through_closure", "left[0]", "right[0]"] {
        assert_eq!(expression(&module, value).ty, TypeHint::Any, "{value}");
    }
}

#[test]
fn loops_keep_zero_iteration_returns_and_array_child_aliases() {
    let module = module(
        r#"
fn conditional(flag:bool){while flag{return 1;} "done"}
fn broken(){loop {break;} "after"}
fn returning(){loop {return 1;} "unreachable"}
fn main(flag:bool){
 let child={name:"old"};let rows=[child];for row in rows {row.name=12;}let iterated=child.name;
 conditional(flag);broken();returning();iterated
}
"#,
    );
    let result = &expression(&module, "conditional(flag)").ty;
    assert!(
        matches!(result,TypeHint::Union(types) if types.contains(&TypeHint::Int)&&types.contains(&TypeHint::String)),
        "{result:?}"
    );
    assert_eq!(expression(&module, "broken()").ty, TypeHint::String);
    assert_eq!(expression(&module, "returning()").ty, TypeHint::Int);
    assert_ne!(expression(&module, "child.name").ty, TypeHint::String);
}

#[test]
fn shared_closure_captures_and_tuple_types_stay_bounded() {
    let mut source =
        String::from("fn main(flag:bool){let state={value:1};let cb=||state.value;let t0=(1,1);");
    for i in 1..40 {
        source.push_str(&format!("let t{i}=(t{},t{});if flag{{}};", i - 1, i - 1));
    }
    source.push_str("cb();state.value}");
    let module = module(&source);
    assert_eq!(expression(&module, "state.value").ty, TypeHint::Any);
    assert!(
        module.stats.work_units < 20_000,
        "{}",
        module.stats.work_units
    );
}

#[test]
fn summary_budget_falls_back_without_changing_strict_compilation() {
    let mut source = String::from("fn parts(flag:bool){let value={");
    for i in 0..1600 {
        source.push_str(&format!("field{i}:{i},"));
    }
    source.push_str("};if flag{value.field0=1;}else{value.field0=2;}value}");
    let strict =
        aside_compiler::analyze_module(&source, &AnalysisOptions::default(), &mut NoModules)
            .unwrap();
    assert!(strict.is_ok(), "{:?}", strict.diagnostics);
    assert_eq!(strict.module().unwrap().source_types().work_units(), 0);
    let parsed = aside_compiler::parse(&source).unwrap();
    let analysis =
        aside_compiler::editor::analyze(&parsed, &AnalysisOptions::default(), &mut NoModules);
    assert!(
        !analysis.exhausted,
        "the optional summary cap preserves bound HIR"
    );
    assert_eq!(analysis.module().unwrap().source_types().work_units(), 0);
    assert!(analysis.stats.work_units < strict.stats.work_units + 1_002_000);
    let options = AnalysisOptions {
        limits: AnalysisLimits {
            max_work: strict.stats.work_units + 1000,
            ..Default::default()
        },
        ..Default::default()
    };
    let limited = aside_compiler::editor::analyze(&parsed, &options, &mut NoModules);
    assert!(
        limited.exhausted,
        "the caller's real shared analysis budget still applies"
    );
}

#[test]
fn function_and_global_initializer_chains_share_the_depth_bound() {
    let mut source = String::new();
    for i in 0..160 {
        source.push_str(&format!("fn f{i}(){{f{}()}}", i + 1));
    }
    source.push_str("fn f160(){7} fn main(){f0()}");
    let analysis = module(&source);
    assert_eq!(expression(&analysis, "f0()").ty, TypeHint::Any);
    assert!(analysis.module().unwrap().source_types().work_units() < 20_000);
    let mut source = String::new();
    for i in 0..80 {
        source.push_str(&format!("let g{i}=f{i}();fn f{i}(){{g{}}}", i + 1));
    }
    source.push_str("let g80=7;fn main(){g0}");
    let analysis = module(&source);
    assert_eq!(expression(&analysis, "g0").ty, TypeHint::Any);
}

#[test]
fn exported_global_records_keep_shared_aliases_through_module_interfaces() {
    let parsed =
        aside_compiler::parse(r#"pub let child={name:"old"};pub let alias=child;"#).unwrap();
    let ui = aside_compiler::editor::analyze(
        &parsed,
        &AnalysisOptions {
            module: "ui".into(),
            ..Default::default()
        },
        &mut NoModules,
    );
    assert!(ui.diagnostics.is_empty(), "{:?}", ui.diagnostics);
    let mut resolver = MemoryResolver::default();
    resolver.insert(
        ui.module()
            .unwrap()
            .source_types()
            .module_interface()
            .unwrap()
            .clone(),
    );
    let parsed =
        aside_compiler::parse(r#"use ui::{child,alias};fn main(){alias.name=12;child.name}"#)
            .unwrap();
    let analysis =
        aside_compiler::editor::analyze(&parsed, &AnalysisOptions::default(), &mut resolver);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    assert_eq!(expression(&analysis, "child.name").ty, TypeHint::Int);
}

#[test]
fn escaped_function_results_remain_dynamic_after_known_writes_and_imports() {
    let source = r#"fn opaque(value:dict){} pub fn make(){let r={name:"old"};opaque(r);r}
fn main(){let r=make();r.name="new";opaque({});r.name}"#;
    let analysis = module(source);
    assert_eq!(expression(&analysis, "r.name").ty, TypeHint::Any);
    let mut resolver = MemoryResolver::default();
    resolver.insert(
        analysis
            .module()
            .unwrap()
            .source_types()
            .module_interface()
            .unwrap()
            .clone(),
    );
    let parsed =
        aside_compiler::parse(r#"use main::make;fn consumer(){let r=make();r.name="new";r.name}"#)
            .unwrap();
    let analysis = aside_compiler::editor::analyze(
        &parsed,
        &AnalysisOptions {
            module: "other".into(),
            ..Default::default()
        },
        &mut resolver,
    );
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    assert_eq!(expression(&analysis, "r.name").ty, TypeHint::Any);
}

#[test]
fn unproven_handler_and_match_returns_remain_dynamic() {
    let analysis = module(
        r#"fn recover(){try{return 1;}catch error{return "caught";}}
fn choose(flag:bool){match flag{true=>{return 1;},false=>{return "other";}}}
fn main(){recover();choose(true)}"#,
    );
    assert_eq!(expression(&analysis, "recover()").ty, TypeHint::Any);
    assert_eq!(expression(&analysis, "choose(true)").ty, TypeHint::Any);
}

#[test]
fn loop_carried_field_changes_are_not_limited_to_one_iteration() {
    let analysis = module(
        r#"fn inspect(flag:bool){let state={a:1,b:"x",c:true};while flag{state.a=state.b;state.b=state.c;}state.a}"#,
    );
    assert_eq!(expression(&analysis, "state.a").ty, TypeHint::Any);
}

#[test]
fn contextual_lambda_parameters_keep_bound_types_in_editor_summaries() {
    let analysis = module(
        r#"
        class Item{let label:string="item";}
        fn use_it(build:fn(Item)->string){}
        fn main(){use_it(|item|item.label);let render:fn(string)->int=|label|label.byte_len();}
    "#,
    );
    assert_eq!(expression(&analysis, "item.label").ty, TypeHint::String);
    assert_eq!(expression(&analysis, "label.byte_len()").ty, TypeHint::Int);
    let m = analysis.module().unwrap();
    let parameter = m
        .symbols()
        .iter()
        .find(|s| m.hir().name(s.name) == "item")
        .unwrap();
    assert!(matches!(
        m.types()[parameter.ty.0 as usize],
        Type::Instance(_)
    ));
    let parameter = m
        .symbols()
        .iter()
        .find(|s| m.hir().name(s.name) == "label" && s.kind == SymbolKind::Parameter)
        .unwrap();
    assert_eq!(m.types()[parameter.ty.0 as usize], Type::String);
}
