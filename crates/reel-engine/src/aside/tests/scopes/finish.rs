use super::*;

#[test]
fn scope_finish_returns_original_value_and_retires_nested_work_before_continuing() {
    let code = r#"fn opening() {
        let root=stack();stage.replace(root);
        let expected={page:"title",visits:1};
        let state={finish:null,cancel:null,child:null,motion:null,after:false,cleanup:false};
        let returned=scope(body:|page| {
            state.finish=page.finish;state.cancel=page.cancel;
            let node=page.add(root,stack(){text("temporary");});
            state.child=page.spawn(||await completion());
            state.motion=tween(node,x:100,duration:10).run(owner: page);
            scope(body:|inner| {
                inner.add(node,text("nested"));
                try {page.finish(expected);state.after=true;await completion();}
                finally {state.cleanup=true;}
            });
            throw "finished body continued";
        });
        if returned!=expected || state.after || state.cleanup {throw "finish boundary";}
        returned.visits+=1;
        if expected.visits!=2 || state.finish("late") || state.cancel() {throw "result identity";}
        let mut cancelled=0;
        for task in [state.child,state.motion] {try {await task;}catch error{cancelled+=1;}}
        if cancelled!=2 {throw "owned work survived";}
        root.add(text("returned to title"));
    }"#;
    for encoded in [false, true] {
        for slice_exit_request in [false, true] {
            let (mut session, mut vm) = prepared(code, encoded);
            if slice_exit_request {
                for _ in 0..10_000 {
                    if vm.scopes.live.iter().any(|scope| {
                        matches!(scope.exit, Some(crate::aside::scopes::ScopeExit::Finish))
                    }) {
                        break;
                    }
                    match vm
                        .step(
                            &mut session,
                            SessionBudget::Exact(SliceBudget {
                                instructions: 1,
                                ..Default::default()
                            }),
                            || 0,
                        )
                        .unwrap()
                    {
                        SessionStep::Vm(RunOutcome::HostCall(ticket)) => {
                            vm.dispatch(&mut session, ticket, "en", NativeBudget::Exact(32))
                                .unwrap();
                        }
                        SessionStep::Vm(RunOutcome::Returned(_)) => {
                            vm.discard_delivery(&mut session).unwrap()
                        }
                        SessionStep::Vm(RunOutcome::Fault(id)) => {
                            panic!("before finish: {:?}", vm.vm.delivery_fault(id))
                        }
                        _ => {}
                    }
                }
                assert!(vm.scopes.live.iter().any(|scope| {
                    matches!(scope.exit, Some(crate::aside::scopes::ScopeExit::Finish))
                }));
                collect(&mut vm);
            }
            drive(&mut vm, &mut session, true);
            collect(&mut vm);
            assert!(vm.scopes.live.is_empty());
            assert!(vm.tasks.is_empty());
            assert!(!vm.activities.has_active());
            assert_eq!(vm.stage().nodes().count(), 2);
            assert!(
                vm.stage()
                    .nodes()
                    .any(|node| node.kind == NodeKind::Text("returned to title".into()))
            );
        }
    }
}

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
    for encoded in [false, true] {
        let (mut session, mut vm) = prepared(code, encoded);
        drive(&mut vm, &mut session, true);
        let button = buttons::button(&vm, "Close");
        assert!(vm.click(&mut session, button).unwrap());
        drive(&mut vm, &mut session, true);
        assert!(vm.scopes.live.is_empty());
        assert!(
            vm.stage()
                .nodes()
                .any(|node| node.kind == NodeKind::Text("closed".into()))
        );
    }
}

#[test]
fn stage_show_waits_for_input_and_retires_the_page_before_returning() {
    let code = r#"fn opening() {
        let root = stack();
        stage.replace(root);
        let expected = {choice: "next"};
        let result = stage.show(root, |page| {
            page.add(root, text("temporary"));
            page.spawn(|| await completion());
            button("Choose", on_click: || page.finish(expected))
        });
        if result != expected { throw "lost result identity"; }
        root.add(text(result.choice));
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = prepared(code, encoded);
        drive(&mut vm, &mut session, true);
        collect(&mut vm);
        assert_eq!(vm.stage().nodes().count(), 3);
        let button = buttons::button(&vm, "Choose");
        assert!(vm.click(&mut session, button).unwrap());
        drive(&mut vm, &mut session, true);
        collect(&mut vm);
        assert!(vm.scopes.live.is_empty());
        assert!(vm.tasks.is_empty());
        assert_eq!(vm.stage().nodes().count(), 2);
        assert!(
            vm.stage()
                .nodes()
                .any(|node| node.kind == NodeKind::Text("next".into()))
        );
    }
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
    for encoded in [false, true] {
        let (mut session, mut vm) = prepared(code, encoded);
        drive(&mut vm, &mut session, true);
        assert_eq!(vm.stage().nodes().count(), 4);
        assert_eq!(vm.scopes.live.len(), 1);
        let button = buttons::button(&vm, "Remove");
        assert!(vm.click(&mut session, button).unwrap());
        drive(&mut vm, &mut session, true);
        assert!(vm.scopes.live.is_empty());
        assert_eq!(vm.stage().nodes().count(), 2);
        assert!(vm.stage().nodes().any(|node| {
            node.kind == NodeKind::Text("permanent".into()) && node.props.x == 42.
        }));
    }
}

#[test]
fn scope_finish_from_ui_replaces_a_waiting_dialogue_and_preserves_the_outer_flow() {
    let code = r#"fn opening() {
        let root=stack();stage.replace(root);
        let state={visits:0};
        for visit in 0..3 {
            let destination=scope(body:|page| {
                state.visits+=1;
                page.add(root,button("Leave",on_click:||page.finish("title")));
                narrator("A story line is waiting.");
                throw "retired dialogue resumed";
            });
            if destination!="title" || state.visits!=visit+1 {throw "page return";}
        }
        root.add(text("three returns"));
        narrator("The outer flow can speak again.");
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = prepared(code, encoded);
        for _ in 0..3 {
            drive(&mut vm, &mut session, true);
            assert!(session.view().interaction.is_some());
            let button = buttons::button(&vm, "Leave");
            assert!(vm.click(&mut session, button).unwrap());
        }
        drive(&mut vm, &mut session, true);
        collect(&mut vm);
        assert!(vm.scopes.live.is_empty());
        assert!(vm.tasks.is_empty());
        assert_eq!(vm.stage().nodes().count(), 2);
        assert!(
            vm.stage()
                .nodes()
                .any(|node| node.kind == NodeKind::Text("three returns".into()))
        );
        assert!(session.view().interaction.is_some());
    }
}
