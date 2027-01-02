use super::*;

#[test]
fn waiting_scope_parks_until_input_finishes_it() {
    let code = r#"fn opening() {
        let root = stack(); stage.replace(root);
        let result = scope(body: |page| {
            page.add(root, button("Close", on_click: || page.finish("closed")));
            page.wait();
            throw "parked body resumed";
        });
        if result != "closed" { throw "lost scope result"; }
        root.add(text(result));
    }"#;

    let mut vm = prepared(code);
    drive(&mut vm, true);
    let button = stage_driver::button(&vm, "Close");
    assert!(vm.click(button).unwrap());
    drive(&mut vm, true);
    assert!(vm.fg.scopes.live.is_empty());
    assert!(
        vm.stage()
            .nodes()
            .any(|node| node.kind == NodeKind::Text("closed".into()))
    );
}

#[test]
fn stage_show_cleans_up_on_early_finish_builder_fault_failed_mount_and_parent_removal() {
    let code = r#"fn opening() {
        let root = stack();
        stage.replace(root);
        let permanent = root.add(text("permanent"));
        let early = stage.show(root, |page| {
            page.finish("early");
            stack()
        });
        if early != "early" { throw "early result mounted as a node"; }
        let original = {reason: "builder failed"};
        let mut caught = false;
        try {
            stage.show(root, |page| {
                page.add(root, text("before fault"));
                throw original;
            });
        } catch error { caught = error == original; }
        if !caught { throw "lost builder fault"; }
        let mut rejected = false;
        try {
            stage.show(root, |page| {
                page.add(root, text("before bad mount"));
                permanent
            });
        } catch error { rejected = true; }
        if !rejected { throw "mounted an attached node"; }
        let parent = root.add(stack());
        try {
            stage.show(parent, |page| button("Remove", on_click: || parent.remove()));
            throw "parent removal returned normally";
        } catch error {
            if error != "ScopeCancelled" { throw; }
        }
        permanent.x = 42;
    }"#;

    let mut vm = prepared(code);
    drive(&mut vm, true);
    assert_eq!(vm.stage().nodes().count(), 4);
    assert_eq!(vm.fg.scopes.live.len(), 1);
    let button = stage_driver::button(&vm, "Remove");
    assert!(vm.click(button).unwrap());
    drive(&mut vm, true);
    assert!(vm.fg.scopes.live.is_empty());
    assert_eq!(vm.stage().nodes().count(), 2);
    assert!(
        vm.stage()
            .nodes()
            .any(|node| { node.kind == NodeKind::Text("permanent".into()) && node.props.x == 42. })
    );
}
