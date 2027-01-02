use super::{
    models::{drive, prepared},
    *,
};
use reel_ui::stage::{NodeKind, NodeSemantics};

#[test]
fn native_page_workers_are_registered_without_author_exports() {
    for symbol in [
        "reel::page_stack::produce",
        "reel::page_stack::commit_selection",
        "reel::tab_bar::observe_label",
    ] {
        assert!(
            source::contracts()
                .iter()
                .any(|contract| contract.symbol == symbol)
        );
        assert!(
            !source::documentation()
                .iter()
                .any(|entry| entry.contract.symbol == symbol)
        );
        assert!(
            !source::api()
                .functions
                .iter()
                .any(|entry| aside_host::source::canonical(&entry.symbol) == symbol)
        );
        let code = format!("use {symbol}; fn main(){{}}");
        assert!(source::compile_module(&code, "private", "private.aside", 1).is_err());
    }
    for field in ["key", "label", "selected", "control"] {
        assert!(
            source::environment()
                .member("reel::types::TabItem", field)
                .unwrap()
                .write_type
                .is_none()
        );
        let code = format!(
            "use reel::types::TabItem; fn change(item:TabItem){{item.{field}=item.{field};}}"
        );
        assert!(source::compile_module(&code, "readonly", "readonly.aside", 1).is_err());
    }
}

fn click(vm: &mut Session, label: &str) {
    let id = stage_driver::button(vm, label);
    assert!(vm.click(id).unwrap());
    drive(vm, false);
}
fn text_id(vm: &Session, label: &str) -> reel_ui::stage::NodeId {
    vm.stage()
        .nodes()
        .find(|n| n.kind == NodeKind::Text(label.into()))
        .unwrap()
        .id
}

#[test]
fn latest_page_selection_commits_after_shared_construction() {
    let code = r#"fn opening() {
        let settings = model({page: "one"});
        let pages = page_stack(value: bind(settings.page), items: [
            {key: "one", build: || text("One")},
            {key: "two", build: || text("Two")},
            {key: "three", build: || text("Three")}
        ]);
        stage.replace(pages);
        let first = pages.select("two");
        let shared = pages.ensure("three");
        let newest = pages.select("three");
        let current = await newest;
        if current != await shared || settings.page != "three" { throw "selection not committed"; }
        await first;
        if settings.page != "three" { throw "stale selection replaced the current page"; }
    }"#;

    let mut vm = prepared(code);
    drive(&mut vm, true);
    assert!(vm.task().is_none());
    text_id(&vm, "Three");
}

#[test]
fn selecting_a_large_tab_bar_publishes_only_the_two_changed_item_records() {
    let code = r#"fn opening() {
        let data=model({key:0}); let count={built:0}; let items=[];
        for i in 0..384 {items.append({key:i,label:f"tab {i}"});}
        let bar=tab_bar(value:bind(data.key),items:items,build:|item| {count.built+=1;text(item.label)});
        stage.replace(column {bar;button("select",on_click:|| {data.key=197;if count.built!=384 {throw "rebuilt content";}});});
    }"#;
    let mut vm = prepared(code);
    drive(&mut vm, true);
    let bar = vm
        .stage()
        .nodes()
        .find(|n| n.props.semantics == NodeSemantics::TabList)
        .unwrap()
        .id;
    let heap = vm.vm.heap();
    let host = vm.fg.stage.value(heap, bar).unwrap();
    let state = heap
        .derived_state(heap.host_payload(host, 3).unwrap())
        .unwrap();
    let entries = heap.sequence_get(state, 2).unwrap();
    let records = (0..384)
        .map(|i| {
            let e = heap.sequence_get(entries, i).unwrap();
            let row = heap.sequence_get(e, 3).unwrap();
            let fields = heap.host_fields(row).unwrap();
            (fields, heap.info(fields).unwrap().content_version)
        })
        .collect::<Vec<_>>();
    let nodes = vm
        .stage()
        .nodes()
        .filter(|n| matches!(n.kind, NodeKind::Text(_)))
        .map(|n| n.id)
        .collect::<Vec<_>>();
    click(&mut vm, "select");
    for (i, (fields, version)) in records.into_iter().enumerate() {
        assert_eq!(
            vm.vm.heap().info(fields).unwrap().content_version != version,
            i == 0 || i == 197,
            "row {i}"
        );
    }
    assert!(nodes.into_iter().all(|id| vm.stage().node(id).is_some()));
}

#[test]
fn failed_tab_factories_retire_exposed_controls_without_restarting() {
    let code = r#"fn invalid_result() {42}
    fn opening() {
        stage.replace(stack());
        let saved={control:null,built:0};let selected=model({value:0});let original={message:"factory fault"};
        for mode in [0,1,2] {
            selected.value=0;let mut caught=false;
            try {
                let _=tab_bar(value:bind(selected.value),items:[{key:0,label:"First"},{key:1,label:"Second"}],build:|item| {
                    saved.built+=1;saved.control=item.control;
                    if mode==0 {throw original;}
                    if mode==1 {return invalid_result();}
                    item.control.remove();text("detached")
                });
            } catch e {
                if mode==0 && e!=original {throw "factory fault identity";}
                caught=true;
            }
            if !caught {throw "invalid content factory completed";}
            let mut retired=false;try {let _=saved.control.visible;} catch e {retired=true;}
            if !retired {throw "failed factory left control live";}
            selected.value=1;await delay(0).run();
            if saved.built!=mode+1 {throw "failed factory restarted";}
        }
    }"#;

    let mut vm = prepared(code);
    drive(&mut vm, true);
    collect(&mut vm);
    vm.sync_stage().unwrap();
    assert!(
        !vm.stage()
            .nodes()
            .any(|node| matches!(node.kind, NodeKind::Radio { .. }))
    );
}
