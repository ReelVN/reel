use super::{stage_driver::button, *};
mod queue;
use reel_ui::{
    stage::{NodeId, NodeKind, NodeText, TextInputOptions},
    widgets::TextInputEvent,
};

#[track_caller]
fn editor_id(vm: &SessionVm) -> NodeId {
    vm.stage()
        .nodes()
        .find(|node| matches!(node.kind, NodeKind::TextInput { .. }))
        .expect("missing text input")
        .id
}

#[track_caller]
fn input_options(vm: &SessionVm, node: NodeId) -> &TextInputOptions {
    let NodeKind::TextInput { options, .. } = &vm.stage().node(node).unwrap().kind else {
        panic!("expected a text input at {node:?}")
    };
    options
}

#[test]
fn editing_policy_uses_shared_schema_bindings_from_source_and_asb() {
    let code = r##"fn opening() {
        let data = model({body: "", locked: false, hint: "A hint", hidden: false});
        let status = text("status");
        let editor = text_area(value: bind(data.body), placeholder: bind(data.hint),
            read_only: bind(data.locked), selection_color: "#10203040", caret_color: "#aabbcc",
            password: true, text_outline: 1, text_shadow_x: 2, on_change: |e| {
                if data.body != e.value || e.target.value != e.value { throw "binding"; }
                status.x += 1;
            }, on_submit: |e| {
                if e.value != data.body { throw "submit"; } status.y += 1;
            }).with(password: bind(data.hidden));
        stage.replace(column { editor; status;
            button("lock", on_click: || { data.locked = true; });
            button("author", on_click: || {
                data.body = "author\nvalue";
                data.hint = "changed";
                editor.password = true;
                editor.with(selection_color: "#506070", caret_color: null,
                    text_outline: 2, text_shadow_y: 3);
            });
            button("unlock", on_click: || { data.locked = false; data.hint = ""; data.hidden = false; });
        });
        let mut rejected = 0;
        try { editor.selection_color = "bad"; } catch _ { rejected += 1; }
        try { editor.caret_color = "#nope00"; } catch _ { rejected += 1; }
        try { editor.with(password: true, caret_color: "bad"); } catch _ { rejected += 1; }
        if rejected != 3 || editor.password || data.hidden { throw "invalid configuration accepted"; }
        narrator("waiting");
    }"##;
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(code, encoded);
        drive(&mut vm, &mut session);
        let editor = editor_id(&vm);
        let edit = |before: &str, after: &str, revision: u64| NodeText {
            node: editor,
            event: TextInputEvent::replace_all(before, after, revision),
        };
        assert!(vm.text_input(&mut session, &edit("", "user", 0)).unwrap());
        drive(&mut vm, &mut session);
        vm.click(&mut session, button(&vm, "lock")).unwrap();
        drive(&mut vm, &mut session);
        assert!(
            !vm.text_input(&mut session, &edit("user", "queued edit", 0))
                .unwrap()
        );
        assert!(
            vm.text_input(
                &mut session,
                &NodeText {
                    node: editor,
                    event: TextInputEvent::Submitted {
                        value: "user".into(),
                        replay: None
                    }
                }
            )
            .unwrap()
        );
        drive(&mut vm, &mut session);
        vm.click(&mut session, button(&vm, "author")).unwrap();
        drive(&mut vm, &mut session);
        let assert_config = |vm: &SessionVm| {
            let node = vm.stage().node(editor).unwrap();
            let NodeKind::TextInput { value, options, .. } = &node.kind else {
                panic!()
            };
            assert_eq!(value.as_ref(), "author\nvalue");
            assert!(options.read_only);
            assert!(options.password);
            assert_eq!(options.placeholder.as_deref(), Some("changed"));
            assert_eq!(options.selection_color, [0x50, 0x60, 0x70, 0xff]);
            assert_eq!(options.caret_color, None);
            assert_eq!(node.props.text_outline, 2.);
            assert_eq!(node.props.text_shadow_x, 2.);
            assert_eq!(node.props.text_shadow_y, 3.);
            assert_eq!(text_x(vm, "status"), 1.);
            assert_eq!(node_y(vm, "status"), 1.);
        };
        assert_config(&vm);
        vm.click(&mut session, button(&vm, "unlock")).unwrap();
        drive(&mut vm, &mut session);
        assert!(
            vm.text_input(&mut session, &edit("author\nvalue", "new", 1))
                .unwrap()
        );
        drive(&mut vm, &mut session);
        assert_eq!(text_x(&vm, "status"), 2.);
        let options = input_options(&vm, editor);
        assert!(options.placeholder.is_none());
        assert!(!options.password);
    }
}

#[test]
fn input_history_coalesces_typed_edits_and_keeps_typed_methods_and_selection() {
    use reel_ui::widgets::{TextEdit, TextEditKind, TextSelection};
    let code = r#"fn opening() {
        let data = model({body: ""});
        let status = text("status");
        let editor = text_input(value: bind(data.body), password: true, on_change: |e| {
            if data.body != e.value || editor_value(e.target) != e.value { throw "commit"; }
            status.x += 1;
        });
        stage.replace(column { editor; status;
            button("undo", on_click: || { if editor.undo() != editor { throw "identity"; } });
            button("redo", on_click: || { if editor.redo() != editor { throw "identity"; } });
            button("select", on_click: || {
                editor.password = false;
                editor.with(password: true);
                if editor.select_bytes(3, focus: 1).select_all() != editor { throw "selection identity"; }
                let mut rejected = 0;
                try { editor.select_bytes(2); } catch _ { rejected += 1; }
                try { editor.select_bytes(-1); } catch _ { rejected += 1; }
                if rejected != 2 { throw "UTF-8 validation"; }
                if editor.selection_anchor != 0 || editor.selection_focus != 6 { throw "selection"; }
            });
            button("replace", on_click: || { data.body = "author"; });
        });
        narrator("wait");
    }
    fn editor_value(input: TextInputNode) -> string { return input.value; }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(code, encoded);
        drive(&mut vm, &mut session);
        let editor = editor_id(&vm);
        let mut previous = String::new();
        for text in ["A", "é", "中"] {
            let value = format!("{previous}{text}");
            let before = TextSelection {
                anchor: previous.len(),
                focus: previous.len(),
            };
            let after = TextSelection {
                anchor: value.len(),
                focus: value.len(),
            };
            assert!(
                vm.text_input(
                    &mut session,
                    &NodeText {
                        node: editor,
                        event: TextInputEvent::Changed {
                            previous: previous.clone().into(),
                            value: value.clone().into(),
                            edit: TextEdit {
                                range: previous.len()..previous.len(),
                                before,
                                after,
                                kind: TextEditKind::Insert,
                                revision: 0,
                                replay: None,
                            },
                        }
                    }
                )
                .unwrap()
            );
            drive(&mut vm, &mut session);
            previous = value;
        }
        let host = vm.stage.value(vm.vm.heap(), editor).unwrap();
        assert_eq!(vm.stage.text_history_entries(editor), Some(1));
        assert_eq!(text_x(&vm, "status"), 3.);
        vm.click(&mut session, button(&vm, "select")).unwrap();
        drive(&mut vm, &mut session);
        assert_eq!(
            vm.vm.heap().host_payload(host, 4).unwrap().as_int(),
            Some(2)
        );

        let options = input_options(&vm, editor);
        assert_eq!(
            options.selection,
            TextSelection {
                anchor: 0,
                focus: 6
            }
        );
        assert_eq!(options.selection_revision, 2);
        vm.click(&mut session, button(&vm, "undo")).unwrap();
        drive(&mut vm, &mut session);
        let NodeKind::TextInput { value, options, .. } = &vm.stage().node(editor).unwrap().kind
        else {
            unreachable!()
        };
        assert_eq!(value.as_ref(), "");
        assert_eq!(options.selection, TextSelection::default());
        assert_eq!(text_x(&vm, "status"), 4.);
        vm.click(&mut session, button(&vm, "redo")).unwrap();
        drive(&mut vm, &mut session);
        let NodeKind::TextInput { value, .. } = &vm.stage().node(editor).unwrap().kind else {
            unreachable!()
        };
        assert_eq!(value.as_ref(), "Aé中");
        assert_eq!(text_x(&vm, "status"), 5.);
        vm.click(&mut session, button(&vm, "replace")).unwrap();
        drive(&mut vm, &mut session);
        assert!(vm.stage.text_history_entries(editor).is_none());
    }
}

#[test]
fn resumed_undo_respects_the_exact_budget_and_keeps_its_ticket() {
    let (mut session, mut vm) = models::prepared(
        r#"fn opening() {
            let status = text("status");
            let editor = text_input(value: "甲乙丙丁戊己", on_change: || { status.x += 1; });
            stage.replace(column { editor; status;
                button("undo", on_click: || editor.undo());
                button("redo", on_click: || editor.redo());
                button("interrupted", on_click: || {
                    try { editor.undo(); } catch _ { status.y = 1; }
                });
            });
            narrator("waiting");
        }"#,
        false,
    );
    drive(&mut vm, &mut session);
    let node = editor_id(&vm);
    let edit = NodeText {
        node,
        event: TextInputEvent::replace_all("甲乙丙丁戊己", "", 0),
    };
    assert!(vm.text_input(&mut session, &edit).unwrap());
    drive(&mut vm, &mut session);

    let next_call = |vm: &mut SessionVm, session: &mut Session| {
        let RunOutcome::HostCall(ticket) = next(vm, session) else {
            panic!("expected an editor native call")
        };
        ticket
    };
    vm.click(&mut session, button(&vm, "undo")).unwrap();
    let entry = next_call(&mut vm, &mut session);
    assert_eq!(
        vm.dispatch(&mut session, entry, "en", NativeBudget::Exact(64))
            .unwrap(),
        NativeDispatch::Decoding { work: 64 }
    );
    // The first 16 bytes end inside the last character. Both remaining bytes
    // must be copied once, even if the same ticket is retried several times.
    let resumed = next_call(&mut vm, &mut session);
    for grant in [0, 31, 32, 48] {
        assert_eq!(
            vm.dispatch(&mut session, resumed, "en", NativeBudget::Exact(grant))
                .unwrap(),
            NativeDispatch::BudgetYield {
                work: 0,
                required_work: 49
            }
        );
        assert_eq!(next_call(&mut vm, &mut session), resumed);
    }
    assert_eq!(
        vm.dispatch(&mut session, resumed, "en", NativeBudget::Exact(49))
            .unwrap(),
        NativeDispatch::Decoding { work: 49 }
    );
    let last = next_call(&mut vm, &mut session);
    assert_eq!(
        vm.dispatch(&mut session, last, "en", NativeBudget::RetryMinimum(0))
            .unwrap(),
        NativeDispatch::Decoding { work: 49 }
    );
    drive(&mut vm, &mut session);
    assert!(matches!(&vm.stage().node(node).unwrap().kind,
        NodeKind::TextInput { value, .. } if value.as_ref() == "甲乙丙丁戊己"));
    assert_eq!(text_x(&vm, "status"), 2.);

    vm.click(&mut session, button(&vm, "redo")).unwrap();
    let empty = next_call(&mut vm, &mut session);
    assert_eq!(
        vm.dispatch(&mut session, empty, "en", NativeBudget::Exact(64))
            .unwrap(),
        NativeDispatch::Decoding { work: 32 }
    );
    drive(&mut vm, &mut session);
    assert!(matches!(&vm.stage().node(node).unwrap().kind,
        NodeKind::TextInput { value, .. } if value.is_empty()));
    assert_eq!(text_x(&vm, "status"), 3.);

    // A replacement published between slices retires the old journal. Its
    // suspended undo must report a conflict, even if the new journal is empty.
    vm.click(&mut session, button(&vm, "interrupted")).unwrap();
    let entry = next_call(&mut vm, &mut session);
    assert_eq!(
        vm.dispatch(&mut session, entry, "en", NativeBudget::Exact(64))
            .unwrap(),
        NativeDispatch::Decoding { work: 64 }
    );
    let host = vm.stage.value(vm.vm.heap(), node).unwrap();
    let heap = vm.vm.heap_mut();
    let replacement = heap.alloc_string("new").unwrap();
    heap.publish_host_properties(&[(aside_vm::PropertyId { host, field: 0 }, replacement)])
        .unwrap();
    vm.stage.sync(heap).unwrap();
    drive(&mut vm, &mut session);
    assert!(matches!(&vm.stage().node(node).unwrap().kind,
        NodeKind::TextInput { value, .. } if value.as_ref() == "new"));
    assert_eq!(node_y(&vm, "status"), 1.);
    assert_eq!(text_x(&vm, "status"), 3.);
}

fn node_y(vm: &SessionVm, caption: &str) -> f64 {
    vm.stage()
        .nodes()
        .find(|n| matches!(&n.kind, NodeKind::Text(t) if t.as_ref() == caption))
        .unwrap()
        .props
        .y
}

fn text_x(vm: &SessionVm, caption: &str) -> f64 {
    vm.stage()
        .nodes()
        .find(|n| matches!(&n.kind, NodeKind::Text(t) if t.as_ref() == caption))
        .unwrap()
        .props
        .x
}

#[track_caller]
fn drive(vm: &mut SessionVm, session: &mut Session) {
    drive_stage(vm, session, 100_000, 1, StageGc::AfterProjection);
}
