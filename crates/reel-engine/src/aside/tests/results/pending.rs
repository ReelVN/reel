use super::*;

fn has_text(vm: &Session, text: &str) -> bool {
    vm.stage()
        .nodes()
        .any(|n| n.kind == NodeKind::Text(text.into()))
}

#[test]
fn pending_results_survive_gc_and_cancel_when_their_owner_leaves() {
    for count in [65, 1024] {
        let code = r#"fn opening() {
                let root=column(); stage.replace(root);
                let owner=root.add(stack());
                let requests=[];
                for i in 0..COUNT {requests.append(completion(owner:owner));}
                root.add(button("live",on_click:|| {
                    for request in requests {
                        if !request.pending {throw "live request ended";}
                    }
                }));
                root.add(button("remove",on_click:owner.remove));
                root.add(button("retired",on_click:|| {
                    for request in requests {
                        if request.pending {throw "owner did not cancel request";}
                    }
                    root.add(text("all cancelled"));
                }));
            }"#
        .replace("COUNT", &count.to_string());
        let mut vm = prepared(&code);
        drive(&mut vm, false);
        collect(&mut vm);
        drive(&mut vm, false);
        click(&mut vm, "live");
        click(&mut vm, "remove");
        click(&mut vm, "retired");
        assert!(has_text(&vm, "all cancelled"));
        assert!(
            !vm.fg.results
                .needs_work(vm.fg.stage.scene.revision(), vm.fg.stage.retirement_revision)
        );
    }
}

#[test]
fn result_pending_publishes_terminals_and_owner_exit_without_await() {
    let code = r#"fn dynamic(value) {value} fn opening() {
        let root=column(); stage.replace(root);
        let owner=root.add(stack());
        let result=completion(owner:owner);
        root.add(text(derive(|| if result.pending {"pending"} else {"settled"})));
        root.add(button("finish",on_click: || {
            if !result.resolve(42) || result.pending || result.resolve(99) {
                throw "settlement did not publish";
            }
        },enabled:bind(result.pending)));
        root.add(button("remove",on_click:owner.remove));
        root.add(button("readonly",on_click: || {
            let mut rejected=false;
            try {dynamic(result).pending=false;} catch error {rejected=true;}
            if !rejected {throw "pending is writable";}
        }));
    }"#;

    for finish in [false, true] {
        let mut vm = prepared(code);
        drive(&mut vm, true);
        assert!(has_text(&vm, "pending"));
        click(&mut vm, "readonly");
        click(&mut vm, if finish { "finish" } else { "remove" });
        assert!(has_text(&vm, "settled"));
        assert!(
            !vm.stage()
                .node(button(&vm, "finish"))
                .unwrap()
                .props
                .enabled
        );
    }
}
