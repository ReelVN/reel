//! Real portable editor input is replayed through the original layout-aware widget.
use super::*;
use reel_ui::{
    app::{RenderRoot, RenderRootOptions, RenderRootSignal, WindowSizePolicy},
    core::{
        DefaultProperties, TextEvent, Widget, WidgetId,
        keyboard::{Key, Modifiers, NamedKey},
    },
    dpi::PhysicalSize,
    properties::Dimensions,
    widgets::{TextInput, TextInputReplayId},
};
use std::{cell::RefCell, rc::Rc, sync::Arc};

type Events = Rc<RefCell<Vec<TextInputEvent>>>;
struct Editor {
    ui: RenderRoot,
    widget: WidgetId,
    node: NodeId,
    events: Events,
}
impl Editor {
    fn focused(vm: &Session, node: NodeId) -> Self {
        let NodeKind::TextInput { value, options, .. } = &vm.stage().node(node).unwrap().kind
        else {
            unreachable!()
        };
        let input = TextInput::new(value.clone())
            .with_style(reel_ui::reel_text::StyleProperty::FontFamily(
                reel_ui::reel_text::FontFamily::from("Reel Weight Fixture").into_owned(),
            ))
            .with_selection(options.selection, options.selection_revision)
            .with_edit_filter(options.filter_edits)
            .with_editing(options.pending_edit, options.replay.clone())
            .prepare()
            .with_props(Dimensions::MAX);
        let widget = input.id();
        let events: Events = Default::default();
        let output = events.clone();
        let mut ui = RenderRoot::new(
            input,
            move |signal| {
                if let RenderRootSignal::Action(action, _) = signal
                    && let Some(event) = action.downcast_ref::<TextInputEvent>()
                {
                    output.borrow_mut().push(event.clone());
                }
            },
            RenderRootOptions {
                default_properties: Arc::new(DefaultProperties::new()),
                use_system_fonts: false,
                size_policy: WindowSizePolicy::User,
                size: PhysicalSize::new(400, 50),
                scale_factor: 1.,
                default_font: Some(reel_ui::peniko::Blob::new(Arc::new(
                    include_bytes!(concat!(
                        env!("CARGO_MANIFEST_DIR"),
                        "/../../tests/fixtures/font-weight/400.ttf"
                    ))
                    .to_vec(),
                ))),
            },
        );
        ui.redraw();
        ui.focus_on(Some(widget));
        Self {
            ui,
            widget,
            node,
            events,
        }
    }
    fn sync(&mut self, vm: &Session) {
        let NodeKind::TextInput { value, options, .. } = &vm.stage().node(self.node).unwrap().kind
        else {
            unreachable!()
        };
        self.ui.edit_widget(self.widget, |mut widget| {
            let mut input = widget.downcast::<TextInput>();
            TextInput::set_value(&mut input, value.clone());
            TextInput::set_selection(&mut input, options.selection, options.selection_revision);
            TextInput::set_edit_filter(&mut input, options.filter_edits);
            TextInput::set_editing(&mut input, options.pending_edit, options.replay.as_deref());
        });
        self.ui.redraw();
    }
    fn send(&mut self, vm: &mut Session) {
        let events = std::mem::take(&mut *self.events.borrow_mut());
        for event in events {
            assert!(
                vm.text_input(&NodeText {
                    node: self.node,
                    event
                })
                .unwrap()
            );
        }
    }

    fn paste_and_sync(&mut self, vm: &mut Session, text: &str) {
        self.ui
            .handle_text_event(TextEvent::ClipboardPaste(text.into()));
        self.send(vm);
        drive(vm);
        self.sync(vm);
    }
}
fn command(key: &str) -> TextEvent {
    let TextEvent::Keyboard(mut e) = TextEvent::key_down(Key::Character(key.into())) else {
        unreachable!()
    };
    e.modifiers = if cfg!(target_os = "macos") {
        Modifiers::META
    } else {
        Modifiers::CONTROL
    };
    TextEvent::Keyboard(e)
}
fn value(vm: &Session, node: NodeId) -> &str {
    let NodeKind::TextInput { value, .. } = &vm.stage().node(node).unwrap().kind else {
        unreachable!()
    };
    value
}

#[test]
fn filtered_typing_merges_and_restores_utf8_selection_on_redo() {
    let mut vm = models::prepared(
        r#"fn opening() {
        let editor=text_input(edit_filter:|e:TextEdit|{
            if e.text=="a" { return "甲"; }
            if e.text=="!" { return null; }
            return e.text;
        });
        stage.replace(column { editor; button("redo", on_click:||editor.redo());
            button("replace",on_click:||{editor.value="xy";}); });
        narrator("wait");
    }"#,
    );
    drive(&mut vm);
    let node = editor_id(&vm);
    let mut editor = Editor::focused(&vm, node);
    for key in ["a", "b", "!"] {
        editor
            .ui
            .handle_text_event(TextEvent::key_down(Key::Character(key.into())));
        editor.send(&mut vm);
        drive(&mut vm);
        editor.sync(&vm);
    }
    assert_eq!(value(&vm, node), "甲b");
    editor.ui.handle_text_event(command("z"));
    editor.send(&mut vm);
    drive(&mut vm);
    assert_eq!(value(&vm, node), "");
    vm.click(button(&vm, "redo")).unwrap();
    drive(&mut vm);
    assert_eq!(value(&vm, node), "甲b");
    assert_eq!(input_options(&vm, node).selection.focus, 4);
    vm.click(button(&vm, "replace")).unwrap();
    drive(&mut vm);
    assert_eq!(value(&vm, node), "xy");
    assert_eq!(input_options(&vm, node).selection.focus, 2);
}

#[track_caller]
fn replay_id(vm: &Session, node: NodeId) -> TextInputReplayId {
    input_options(vm, node).replay.as_ref().unwrap().id
}

#[test]
fn replay_ack_and_composition_cancel_publish_without_heap_writes() {
    use reel_ui::widgets::TextInputIntent;
    for cancel in [false, true] {
        let mut vm = models::prepared(
            r#"fn opening(){
                let editor = text_input(value:"committed");
                stage.replace(column { editor; button("disable",on_click:||{editor.enabled=false;}); });
                narrator("wait");
            }"#,
        );
        drive(&mut vm);
        let node = editor_id(&vm);
        let revision = input_options(&vm, node).selection_revision;
        for intent in [
            TextInputIntent::Preedit {
                text: "uncommitted".into(),
                cursor: None,
            },
            TextInputIntent::Paste("accepted".into()),
        ] {
            assert!(
                vm.text_input(&NodeText {
                    node,
                    event: TextInputEvent::Deferred {
                        intent: Arc::new(intent),
                        revision
                    },
                })
                .unwrap()
            );
        }
        let first = replay_id(&vm, node);
        vm.click(button(&vm, "disable")).unwrap();
        drive(&mut vm);
        let before = vm.vm.heap().mutation_revision();
        assert!(
            vm.text_input(&NodeText {
                node,
                event: if cancel {
                    TextInputEvent::CompositionCancelled
                } else {
                    TextInputEvent::ReplayCompleted(first)
                },
            })
            .unwrap()
        );
        assert_eq!(vm.vm.heap().mutation_revision(), before);
        let projected = input_options(&vm, node).clone();
        assert!(projected.pending_edit);
        let next = projected.replay.unwrap();
        assert_ne!(next.id, first);
        assert_eq!(
            next.intent.as_ref(),
            &TextInputIntent::Paste("accepted".into())
        );
        let pending = Arc::downgrade(&next);
        assert!(
            vm.text_input(&NodeText {
                node,
                event: TextInputEvent::ReplayCompleted(next.id),
            })
            .unwrap()
        );
        assert_eq!(vm.vm.heap().mutation_revision(), before);
        assert!(!input_options(&vm, node).pending_edit);
        assert!(input_options(&vm, node).replay.is_none());
        drop(next);
        assert!(pending.upgrade().is_none());
        assert_eq!(value(&vm, node), "committed");
    }
}

#[test]
fn editing_queue_rejects_before_mutation_and_node_retirement_releases_accepted_payloads() {
    let mut vm = models::prepared(
        r#"fn opening() {
            let editor = text_input();
            if editor.undo().redo() != editor { throw "no-op identity"; }
            if editor.can_undo || editor.can_redo || editor.selection_anchor != 0 || editor.selection_focus != 0 { throw "no-op state"; }
            stage.replace(column { editor; button("close", on_click: || stage.replace(stack())); });
            narrator("wait");
        }"#,
    );
    drive(&mut vm);
    vm.set_text_input_editing_limits(reel_ui::widgets::TextInputEditingLimits {
        max_events: 2,
        max_text_bytes: 2,
    });
    let node = editor_id(&vm);
    let host = vm.fg.stage.value(vm.vm.heap(), node).unwrap();
    assert!(
        vm.vm
            .bind_host_method(host, "not_registered")
            .unwrap()
            .is_none()
    );
    assert!(vm.vm.bind_host_method(Value::int(1), "undo").is_err());
    let mut editor = Editor::focused(&vm, node);
    editor.paste_and_sync(&mut vm, "original");
    editor.ui.handle_text_event(command("z"));
    editor.send(&mut vm);
    for key in ["A", "B"] {
        editor
            .ui
            .handle_text_event(TextEvent::key_down(Key::Character(key.into())));
    }
    let accepted = editor
        .events
        .borrow()
        .iter()
        .find_map(|e| match e {
            TextInputEvent::Deferred { intent, .. } => Some(Arc::downgrade(intent)),
            _ => None,
        })
        .unwrap();
    editor.send(&mut vm);
    let payload: Arc<str> = "too large".into();
    editor
        .ui
        .handle_text_event(TextEvent::ClipboardPaste(payload.clone()));
    let event = editor.events.borrow_mut().pop().unwrap();
    let TextInputEvent::Deferred { intent, .. } = &event else {
        panic!()
    };
    let reel_ui::widgets::TextInputIntent::Paste(queued) = intent.as_ref() else {
        panic!()
    };
    assert!(
        Arc::ptr_eq(queued, &payload),
        "portable event, intent and replay share one payload"
    );
    assert!(matches!(
        vm.text_input(&NodeText { node, event }),
        Err(AdapterError::InputQueue(_))
    ));
    assert_eq!(value(&vm, node), "original");
    assert!(accepted.upgrade().is_some());
    vm.click(button(&vm, "close")).unwrap();
    drive(&mut vm);
    assert_eq!(vm.stage().nodes().count(), 1);
    drop(editor);
    assert!(accepted.upgrade().is_none());
}

#[test]
fn script_value_write_discards_the_invalidated_journal_before_projection() {
    let mut vm = models::prepared(
        r#"fn opening(){
            let editor=text_input(value:"initial");
            stage.replace(column{editor;button("replace",on_click:||{editor.value="é"; if !editor.can_redo {throw "readonly outputs advanced before maintenance";} editor.undo().redo(); if editor.can_undo || editor.can_redo {throw "native edit did not see invalidation";} });});
            narrator("wait");
        }"#,
    );
    drive(&mut vm);
    let node = editor_id(&vm);
    let mut editor = Editor::focused(&vm, node);
    editor
        .ui
        .handle_text_event(TextEvent::key_down(Key::Named(NamedKey::ArrowRight)));
    editor.send(&mut vm);
    editor.paste_and_sync(&mut vm, "!");
    editor.ui.handle_text_event(command("z"));
    editor.send(&mut vm);
    editor
        .ui
        .handle_text_event(TextEvent::key_down(Key::Character("A".into())));
    editor.send(&mut vm);
    drive(&mut vm);
    let old_id = replay_id(&vm, node);
    let host = vm.fg.stage.value(vm.vm.heap(), node).unwrap();
    vm.click(button(&vm, "replace")).unwrap();
    let mut found = false;
    let budget = SessionBudget::RetryMinimum(instructions(1));
    for _ in 0..1000 {
        vm.run_slice(&mut None, budget, || 0).unwrap();
        let current = vm
            .vm
            .heap()
            .host_property(aside_vm::PropertyId { host, field: 0 })
            .unwrap();
        if text::read_string(vm.vm.heap(), current).unwrap() == "é" {
            found = true;
            break;
        }
    }
    assert!(found);
    assert_ne!(
        value(&vm, node),
        "é",
        "pause at the script budget boundary before stage maintenance"
    );
    drive(&mut vm);
    assert_eq!(value(&vm, node), "é");
    let options = input_options(&vm, node);
    assert_eq!(
        options.selection,
        reel_ui::widgets::TextSelection::default(),
        "invalid UTF-8 midpoint normalizes to the preceding boundary"
    );
    let host = vm.fg.stage.value(vm.vm.heap(), node).unwrap();
    let fields = vm.vm.heap().host_fields(host).unwrap();
    for name in ["can_undo", "can_redo"] {
        let field = (0..vm.vm.heap().dict_len(fields).unwrap())
            .find(|&index| {
                let (key, _) = vm.vm.heap().dict_entry(fields, index).unwrap();
                text::read_string(vm.vm.heap(), key).unwrap() == name
            })
            .unwrap();
        assert_eq!(
            vm.vm
                .heap()
                .host_property(aside_vm::PropertyId { host, field })
                .unwrap()
                .as_bool(),
            Some(false)
        );
    }
    let mut editor = Editor::focused(&vm, node);
    editor.paste_and_sync(&mut vm, "B");
    editor.ui.handle_text_event(command("z"));
    editor.send(&mut vm);
    editor
        .ui
        .handle_text_event(TextEvent::key_down(Key::Character("C".into())));
    editor.send(&mut vm);
    drive(&mut vm);
    let new_id = replay_id(&vm, node);
    assert_eq!(new_id.sequence, old_id.sequence);
    assert_ne!(new_id.generation, old_id.generation);
    assert!(
        vm.text_input(&NodeText {
            node,
            event: TextInputEvent::ReplayCompleted(old_id)
        })
        .unwrap()
    );
    editor.sync(&vm);
    editor.send(&mut vm);
    drive(&mut vm);
    editor.sync(&vm);
    assert_eq!(
        value(&vm, node),
        "Cé",
        "invalidated old input is gone; new input survives an old acknowledgement"
    );
}

#[test]
fn edit_filter_fault_and_wait_rejection_preserve_value_and_history() {
    for (setup, body) in [
        ("", "throw \"filter failed\";"),
        (
            "let pending=delay(0.1).run();",
            "await pending;return e.text;",
        ),
    ] {
        let code = format!(
            r#"fn opening(){{{setup}let editor=text_input(value:"old",edit_filter:|e:TextEdit|{{{body}}});stage.replace(editor);narrator("wait");}}"#
        );
        let mut vm = models::prepared(&code);
        drive(&mut vm);
        let node = editor_id(&vm);
        assert!(
            vm.text_input(&NodeText {
                node,
                event: TextInputEvent::replace_all("old", "new", 0)
            })
            .unwrap()
        );
        let mut faulted = false;
        let budget = SessionBudget::RetryMinimum(instructions(7));
        for _ in 0..3000 {
            match vm.run_slice(&mut None, budget, || 0).unwrap() {
                SessionStep::Vm(RunOutcome::HostCall(t)) => {
                    vm.dispatch(&mut None, t, "en", NativeBudget::RetryMinimum(64))
                        .unwrap();
                }
                SessionStep::Vm(RunOutcome::Fault(_)) => {
                    faulted = true;
                    vm.discard_delivery().unwrap();
                    break;
                }
                _ => {}
            }
        }
        assert!(faulted);
        drive(&mut vm);
        assert_eq!(value(&vm, node), "old");
        let options = input_options(&vm, node);
        assert!(!options.pending_edit);
    }
}
