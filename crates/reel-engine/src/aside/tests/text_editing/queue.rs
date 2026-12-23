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
    widgets::{TextInput, TextInputReplayId, TextSelection},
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
    fn focused(vm: &SessionVm, node: NodeId) -> Self {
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
    fn sync(&mut self, vm: &SessionVm) {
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
    fn send(&mut self, vm: &mut SessionVm, session: &mut Session) {
        let events = std::mem::take(&mut *self.events.borrow_mut());
        for event in events {
            assert!(
                vm.text_input(
                    session,
                    &NodeText {
                        node: self.node,
                        event
                    }
                )
                .unwrap()
            );
        }
    }

    fn move_to_end(&mut self, vm: &mut SessionVm, session: &mut Session) {
        self.ui
            .handle_text_event(TextEvent::key_down(Key::Named(NamedKey::End)));
        self.send(vm, session);
    }

    fn paste_and_sync(&mut self, vm: &mut SessionVm, session: &mut Session, text: &str) {
        self.ui
            .handle_text_event(TextEvent::ClipboardPaste(text.into()));
        self.send(vm, session);
        drive(vm, session);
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
fn value(vm: &SessionVm, node: NodeId) -> &str {
    let NodeKind::TextInput { value, .. } = &vm.stage().node(node).unwrap().kind else {
        unreachable!()
    };
    value
}

#[track_caller]
fn replay_id(vm: &SessionVm, node: NodeId) -> TextInputReplayId {
    input_options(vm, node).replay.as_ref().unwrap().id
}

#[test]
fn replay_ack_and_composition_cancel_publish_without_heap_writes() {
    use reel_ui::widgets::TextInputIntent;
    for cancel in [false, true] {
        let (mut session, mut vm) = models::prepared(
            r#"fn opening(){
                stage.replace(column { text_input(value:"committed"); text("unchanged"); });
                narrator("wait");
            }"#,
            false,
        );
        drive(&mut vm, &mut session);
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
                vm.text_input(
                    &mut session,
                    &NodeText {
                        node,
                        event: TextInputEvent::Deferred {
                            intent: Arc::new(intent),
                            revision
                        },
                    }
                )
                .unwrap()
            );
        }
        let first = replay_id(&vm, node);
        let visits = vm.stage.projection_visits;
        let before = vm.vm.heap().mutation_revision();
        assert!(
            vm.text_input(
                &mut session,
                &NodeText {
                    node,
                    event: if cancel {
                        TextInputEvent::CompositionCancelled
                    } else {
                        TextInputEvent::ReplayCompleted(first)
                    },
                }
            )
            .unwrap()
        );
        assert_eq!(vm.vm.heap().mutation_revision(), before);
        assert_eq!(vm.stage.projection_visits - visits, 1);
        let projected = input_options(&vm, node).clone();
        assert!(projected.pending_edit);
        let next = projected.replay.unwrap();
        assert_ne!(next.id, first);
        assert_eq!(
            next.intent.as_ref(),
            &TextInputIntent::Paste("accepted".into())
        );
        let pool = vm.stage.text_queue_budget(node).unwrap();
        let retained = pool.usage();
        assert_eq!(retained.tickets, 1);
        assert!(retained.bytes > next.intent.text_bytes() as u64);
        assert!(
            vm.text_input(
                &mut session,
                &NodeText {
                    node,
                    event: TextInputEvent::ReplayCompleted(next.id),
                }
            )
            .unwrap()
        );
        assert_eq!(vm.vm.heap().mutation_revision(), before);
        assert!(!input_options(&vm, node).pending_edit);
        assert!(input_options(&vm, node).replay.is_none());
        assert_eq!(
            pool.usage(),
            retained,
            "the previous frame still owns the replay"
        );
        drop(next);
        assert_eq!(pool.usage().tickets, 0);
        assert_eq!(pool.usage().bytes, 0);
        assert_eq!(value(&vm, node), "committed");
    }
}
#[test]
fn accepted_typing_keeps_order_after_partial_undo_and_focus_loss() {
    let prefix = "A".repeat(300);
    let code = format!(
        r#"fn opening() {{
        let data = model({{body: "{prefix}"}});
        let status = text("status");
        let editor = text_input(value: bind(data.body), on_change: || {{ status.x += 1; }});
        stage.replace(column {{ editor; status; }});
        narrator("wait");
    }}"#
    );
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(&code, encoded);
        drive(&mut vm, &mut session);
        let node = editor_id(&vm);
        let mut editor = Editor::focused(&vm, node);
        editor.move_to_end(&mut vm, &mut session);
        editor.paste_and_sync(&mut vm, &mut session, "tail");
        assert_eq!(value(&vm, node), format!("{prefix}tail"));
        editor.ui.handle_text_event(command("z"));
        editor.send(&mut vm, &mut session);
        // Stop after the first actual undo native slice, with its builder rooted.
        let budget = SessionBudget::RetryMinimum(instructions(7));
        for _ in 0..1000 {
            match vm.step(&mut session, budget, || 0).unwrap() {
                SessionStep::Vm(RunOutcome::HostCall(ticket)) => {
                    vm.dispatch(&mut session, ticket, "en", NativeBudget::Exact(64))
                        .unwrap();
                    break;
                }
                SessionStep::Vm(RunOutcome::Fault(id)) => panic!("{id:?}"),
                _ => {}
            }
        }
        assert_eq!(value(&vm, node), format!("{prefix}tail"));
        for event in [
            TextEvent::key_down(Key::Character("A".into())),
            TextEvent::key_down(Key::Character("B".into())),
            TextEvent::ClipboardPaste("xy".into()),
            TextEvent::key_down(Key::Named(NamedKey::Backspace)),
            TextEvent::key_down(Key::Named(NamedKey::ArrowLeft)),
            TextEvent::key_down(Key::Character("C".into())),
            command("a"),
            TextEvent::ClipboardPaste("final".into()),
            TextEvent::Ime(reel_ui::core::Ime::Commit("IME".into())),
            TextEvent::Ime(reel_ui::core::Ime::Preedit("uncommitted".into(), None)),
        ] {
            editor.ui.handle_text_event(event);
        }
        assert!(
            editor
                .events
                .borrow()
                .iter()
                .all(|e| matches!(e, TextInputEvent::Deferred { .. }))
        );
        editor.send(&mut vm, &mut session);
        editor.ui.focus_on(None); // Accepted text survives losing focus.
        let mut observed = Vec::new();
        for _ in 0..64 {
            editor.send(&mut vm, &mut session);
            drive(&mut vm, &mut session);
            editor.sync(&vm);
            let current = value(&vm, node).to_owned();
            if observed.last() != Some(&current) {
                observed.push(current);
            }
            let options = input_options(&vm, node);
            if !options.pending_edit && editor.events.borrow().is_empty() {
                break;
            }
        }
        assert_eq!(value(&vm, node), "finalIME", "ASB={encoded}: {observed:?}");
        assert!(observed.contains(&format!("{prefix}AB")), "{observed:?}");
        assert!(observed.contains(&format!("{prefix}ABCx")), "{observed:?}");
        assert_eq!(text_x(&vm, "status"), 9.);
        assert!(editor.ui.focused_widget().is_none());
    }
}

#[test]
fn editing_queue_rejects_before_mutation_and_node_retirement_releases_accepted_payloads() {
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(
            r#"fn opening() {
            let editor = text_input();
            if editor.undo().redo() != editor { throw "no-op identity"; }
            if editor.can_undo || editor.can_redo || editor.selection_anchor != 0 || editor.selection_focus != 0 { throw "no-op state"; }
            stage.replace(column { editor; button("close", on_click: || stage.replace(stack())); });
            narrator("wait");
        }"#,
            encoded,
        );
        drive(&mut vm, &mut session);
        vm.set_text_input_editing_limits(reel_ui::widgets::TextInputEditingLimits {
            max_events: 2,
            max_text_bytes: 2,
        });
        let node = editor_id(&vm);
        assert_eq!(
            vm.stage.text_history_entries(node),
            None,
            "unused input has no journal"
        );
        let host = vm.stage.value(vm.vm.heap(), node).unwrap();
        assert!(
            vm.vm
                .bind_host_method(host, "not_registered")
                .unwrap()
                .is_none()
        );
        assert!(vm.vm.bind_host_method(Value::int(1), "undo").is_err());
        let mut editor = Editor::focused(&vm, node);
        editor.paste_and_sync(&mut vm, &mut session, "original");
        editor.ui.handle_text_event(command("z"));
        editor.send(&mut vm, &mut session);
        for key in ["A", "B"] {
            editor
                .ui
                .handle_text_event(TextEvent::key_down(Key::Character(key.into())));
        }
        editor.send(&mut vm, &mut session);
        let pool = vm.stage.text_queue_budget(node).unwrap();
        assert_eq!(pool.usage().tickets, 2);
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
            vm.text_input(&mut session, &NodeText { node, event }),
            Err(AdapterError::InputQueue(_))
        ));
        assert_eq!(value(&vm, node), "original");
        assert_eq!(
            pool.usage().tickets,
            2,
            "rejection preserves accepted queue"
        );
        vm.click(&mut session, button(&vm, "close")).unwrap();
        drive(&mut vm, &mut session);
        assert_eq!(vm.stage().nodes().count(), 1);
        assert_eq!(vm.stage.text_history_entries(node), None);
        drop(editor);
        assert_eq!(pool.usage().tickets, 0);
        assert_eq!(pool.usage().bytes, 0);
    }
}

#[test]
fn replacing_history_keeps_old_acknowledgement_out_of_new_replay_queue() {
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(
            r#"fn opening(){
        let data=model({body:"original"});
        let editor=text_input(value:bind(data.body));
        stage.replace(column{editor;button("replace",on_click:||{data.body="replacement";});});
        narrator("wait");
    }"#,
            encoded,
        );
        drive(&mut vm, &mut session);
        let node = editor_id(&vm);
        let mut editor = Editor::focused(&vm, node);
        editor.move_to_end(&mut vm, &mut session);
        editor.paste_and_sync(&mut vm, &mut session, "!");
        editor.ui.handle_text_event(command("z"));
        editor.send(&mut vm, &mut session);
        editor
            .ui
            .handle_text_event(TextEvent::key_down(Key::Character("A".into())));
        editor.send(&mut vm, &mut session);
        drive(&mut vm, &mut session);
        editor.sync(&vm);
        let events = std::mem::take(&mut *editor.events.borrow_mut());
        let old_id = events
            .iter()
            .find_map(|e| {
                if let TextInputEvent::ReplayCompleted(id) = e {
                    Some(*id)
                } else {
                    None
                }
            })
            .unwrap();
        for event in events
            .into_iter()
            .filter(|e| !matches!(e, TextInputEvent::ReplayCompleted(_)))
        {
            assert!(
                vm.text_input(&mut session, &NodeText { node, event })
                    .unwrap()
            );
        }
        drive(&mut vm, &mut session);
        editor.sync(&vm);
        assert_eq!(value(&vm, node), "originalA");
        vm.click(&mut session, button(&vm, "replace")).unwrap();
        drive(&mut vm, &mut session);
        editor.sync(&vm);
        assert_eq!(vm.stage.text_history_entries(node), None);
        editor.move_to_end(&mut vm, &mut session);
        editor.paste_and_sync(&mut vm, &mut session, "!");
        editor.ui.handle_text_event(command("z"));
        editor.send(&mut vm, &mut session);
        editor
            .ui
            .handle_text_event(TextEvent::key_down(Key::Character("B".into())));
        editor.send(&mut vm, &mut session);
        drive(&mut vm, &mut session);
        let new_id = replay_id(&vm, node);
        assert_eq!(old_id.sequence, 1);
        assert_eq!(new_id.sequence, 1);
        assert_ne!(
            old_id.generation, new_id.generation,
            "new queue keeps a unique generation"
        );
        assert!(
            vm.text_input(
                &mut session,
                &NodeText {
                    node,
                    event: TextInputEvent::ReplayCompleted(old_id)
                }
            )
            .unwrap()
        );
        assert_eq!(
            replay_id(&vm, node),
            new_id,
            "late acknowledgement cannot consume a new queue head"
        );
        editor.sync(&vm);
        editor.send(&mut vm, &mut session);
        drive(&mut vm, &mut session);
        editor.sync(&vm);
        assert_eq!(value(&vm, node), "replacementB", "ASB={encoded}");
        let options = input_options(&vm, node);
        assert!(!options.pending_edit);
    }
}

#[test]
fn direct_concurrent_undo_rejects_without_spinning_and_the_accepted_queue_still_finishes() {
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(
            r#"fn opening(){
            let status=text("status");
            let editor=text_input(value:"original");
            stage.replace(column{editor;status;
                button("concurrent",on_click:||{
                    let before=editor.value;
                    let mut rejected=0;
                    try{editor.undo();}catch _{rejected+=1;}
                    try{editor.redo();}catch _{rejected+=1;}
                    if rejected!=2||editor.value!=before{throw "concurrent edit changed state";}
                    status.x=rejected;
                });
            });narrator("wait");
        }"#,
            encoded,
        );
        drive(&mut vm, &mut session);
        let node = editor_id(&vm);
        let mut editor = Editor::focused(&vm, node);
        editor.move_to_end(&mut vm, &mut session);
        editor.paste_and_sync(&mut vm, &mut session, "!");
        editor.ui.handle_text_event(command("z"));
        editor.send(&mut vm, &mut session);
        editor
            .ui
            .handle_text_event(TextEvent::key_down(Key::Character("A".into())));
        editor.send(&mut vm, &mut session);
        drive(&mut vm, &mut session);
        assert_eq!(value(&vm, node), "original");
        vm.click(&mut session, button(&vm, "concurrent")).unwrap();
        drive(&mut vm, &mut session);
        assert_eq!(text_x(&vm, "status"), 2.);
        assert_eq!(value(&vm, node), "original");
        editor.sync(&vm);
        editor.send(&mut vm, &mut session);
        drive(&mut vm, &mut session);
        editor.sync(&vm);
        assert_eq!(value(&vm, node), "originalA");
    }
}

#[test]
fn exact_editor_retries_charge_queue_and_history_at_commit() {
    use aside_vm::PropertyBatch;
    use reel_ui::widgets::TextInputIntent;

    // Force the journal reservation into its own slice after preparation.
    let replacement = "更改".repeat(256);
    let code = r#"fn opening() {
        let status = text("status");
        let editor = text_input(value: "old",
            edit_filter: |edit: TextEdit| { status.y += 1; return "replacement"; },
            on_change: || { status.x += 1; });
        stage.replace(column { editor; status;
            button("undo", on_click: || editor.undo());
            button("reset", on_click: || { editor.value = "语"; editor.select_all(); });
        });
        narrator("waiting");
    }"#
    .replace("replacement", &replacement);
    let (mut session, mut vm) = models::prepared(&code, true);
    drive(&mut vm, &mut session);
    let node = editor_id(&vm);
    let edit = NodeText {
        node,
        event: TextInputEvent::replace_all("old", "x", 0),
    };
    assert!(vm.text_input(&mut session, &edit).unwrap());
    let selection = NodeText {
        node,
        event: TextInputEvent::Deferred {
            intent: Arc::new(TextInputIntent::Selection {
                selection: TextSelection {
                    anchor: 0,
                    focus: 3,
                },
            }),
            revision: 0,
        },
    };
    assert!(vm.text_input(&mut session, &selection).unwrap());

    let run = |vm: &mut SessionVm, session: &mut Session| {
        for _ in 0..1000 {
            let RunOutcome::HostCall(ticket) = next(vm, session) else {
                panic!("expected editor call")
            };
            let filter = native_symbol(vm, ticket) == stage::text_input::filter::SYMBOL;
            let blocked = vm
                .dispatch(session, ticket, "en", NativeBudget::Exact(0))
                .unwrap();
            let NativeDispatch::BudgetYield {
                work: 0,
                required_work,
            } = blocked
            else {
                panic!(
                    "editor failed to report a minimum for {:?}: {blocked:?}",
                    ticket.input
                );
            };
            let RunOutcome::HostCall(retry) = next(vm, session) else {
                panic!("missing retry ticket")
            };
            if ticket != retry {
                assert!(
                    vm.dispatch(session, ticket, "en", NativeBudget::Exact(required_work))
                        .is_err()
                );
            }
            let filter_plan =
                if filter && matches!(retry.input, NativeInput::Continue { stage: 3, .. }) {
                    let root = vm.vm.host_continuation(retry).unwrap()[3];
                    if root.same_bits(Value::NULL) {
                        assert_eq!(u64::from(required_work), PropertyBatch::INITIAL_WORK);
                        None
                    } else {
                        Some(
                            vm.vm
                                .heap()
                                .property_batch_required_work(PropertyBatch::from_value(root))
                                .unwrap(),
                        )
                    }
                } else {
                    None
                };
            let progress = vm
                .dispatch(session, retry, "en", NativeBudget::Exact(required_work))
                .unwrap();
            let work = match progress {
                NativeDispatch::Ready { work }
                | NativeDispatch::BudgetYield { work, .. }
                | NativeDispatch::Decoding { work } => work,
                other => panic!("unexpected editor progress {other:?}"),
            };
            assert!(
                work > 0 && work <= required_work,
                "{progress:?}, grant {required_work}"
            );
            if let Some(base) = filter_plan {
                // Copying both fragments and remapping one selection are commit-only.
                let extra = if matches!(progress, NativeDispatch::Ready { .. }) {
                    ("old".len() + replacement.len()) as u64 * 2 + 8 + 16
                } else {
                    0
                };
                assert_eq!(u64::from(required_work), base + extra);
            }
            if matches!(progress, NativeDispatch::Ready { .. })
                && !(filter && ticket.input == NativeInput::Entry)
            {
                drive(vm, session);
                return;
            }
        }
        panic!("editor did not finish at the advertised minimum");
    };
    run(&mut vm, &mut session);
    assert_eq!(value(&vm, node), replacement);
    assert_eq!(vm.stage.text_history_entries(node), Some(1));
    let replay = input_options(&vm, node).replay.as_ref().unwrap();
    assert_eq!(
        replay.intent.as_ref(),
        &TextInputIntent::Selection {
            selection: TextSelection {
                anchor: 0,
                focus: replacement.len()
            }
        }
    );
    let completed = NodeText {
        node,
        event: TextInputEvent::ReplayCompleted(replay.id),
    };
    assert!(vm.text_input(&mut session, &completed).unwrap());
    vm.click(&mut session, button(&vm, "undo")).unwrap();
    run(&mut vm, &mut session);
    assert_eq!(value(&vm, node), "old");
    vm.click(&mut session, button(&vm, "reset")).unwrap();
    run(&mut vm, &mut session);
    assert_eq!(value(&vm, node), "语");
    assert_eq!(
        input_options(&vm, node).selection,
        TextSelection {
            anchor: 0,
            focus: 3
        }
    );
    assert_eq!(vm.stage.text_history_entries(node), None);
    assert_eq!(text_x(&vm, "status"), 2.);
    assert_eq!(node_y(&vm, "status"), 1.);
}

#[test]
fn accepted_explicit_selection_maps_once_and_late_old_geometry_is_rejected() {
    use reel_ui::widgets::{TextInputIntent, TextSelection};
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(
            r#"fn opening(){stage.replace(text_input(value:"abcdef"));narrator("wait");}"#,
            encoded,
        );
        drive(&mut vm, &mut session);
        let node = editor_id(&vm);
        let mut editor = Editor::focused(&vm, node);
        editor.move_to_end(&mut vm, &mut session);
        editor.paste_and_sync(&mut vm, &mut session, "XYZ");
        editor.ui.handle_text_event(command("z"));
        editor.send(&mut vm, &mut session);
        let select = |anchor, focus, revision| NodeText {
            node,
            event: TextInputEvent::Deferred {
                intent: Arc::new(TextInputIntent::Selection {
                    selection: TextSelection { anchor, focus },
                }),
                revision,
            },
        };
        assert!(vm.text_input(&mut session, &select(8, 9, 0)).unwrap());
        drive(&mut vm, &mut session);
        editor.sync(&vm);
        editor.send(&mut vm, &mut session);
        drive(&mut vm, &mut session);
        editor.sync(&vm);
        let options = input_options(&vm, node);
        assert_eq!(
            options.selection,
            TextSelection {
                anchor: 6,
                focus: 6
            }
        );
        assert_eq!(options.selection_revision, 1);
        assert!(
            !vm.text_input(&mut session, &select(1, 2, 0)).unwrap(),
            "old displayed byte coordinates are rejected before acceptance"
        );
        assert!(
            vm.text_input(
                &mut session,
                &NodeText {
                    node,
                    event: TextInputEvent::Deferred {
                        intent: Arc::new(TextInputIntent::Character {
                            text: "A".into(),
                            modifiers: 0,
                            repeat: false
                        }),
                        revision: 0
                    }
                }
            )
            .unwrap(),
            "relative accepted input still resolves after preceding edits"
        );
        editor.sync(&vm);
        editor.send(&mut vm, &mut session);
        drive(&mut vm, &mut session);
        editor.sync(&vm);
        assert_eq!(value(&vm, node), "abcdefA");
        assert!(
            vm.text_input(&mut session, &select(0, 2, 1)).unwrap(),
            "current explicit byte selection is accepted"
        );
        editor.sync(&vm);
        editor.send(&mut vm, &mut session);
        drive(&mut vm, &mut session);
        editor.sync(&vm);
        let options = input_options(&vm, node);
        assert_eq!(
            options.selection,
            TextSelection {
                anchor: 0,
                focus: 2
            }
        );
    }
}

#[test]
fn script_value_write_discards_the_invalidated_journal_before_projection() {
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(
            r#"fn opening(){
            let editor=text_input(value:"initial");
            stage.replace(column{editor;button("replace",on_click:||{editor.value="é"; if !editor.can_redo {throw "readonly outputs advanced before maintenance";} editor.undo().redo(); if editor.can_undo || editor.can_redo {throw "native edit did not see invalidation";} });});
            narrator("wait");
        }"#,
            encoded,
        );
        drive(&mut vm, &mut session);
        let node = editor_id(&vm);
        let mut editor = Editor::focused(&vm, node);
        editor
            .ui
            .handle_text_event(TextEvent::key_down(Key::Named(NamedKey::ArrowRight)));
        editor.send(&mut vm, &mut session);
        editor.paste_and_sync(&mut vm, &mut session, "!");
        editor.ui.handle_text_event(command("z"));
        editor.send(&mut vm, &mut session);
        editor
            .ui
            .handle_text_event(TextEvent::key_down(Key::Character("A".into())));
        editor.send(&mut vm, &mut session);
        drive(&mut vm, &mut session);
        let old_id = replay_id(&vm, node);
        let host = vm.stage.value(vm.vm.heap(), node).unwrap();
        vm.click(&mut session, button(&vm, "replace")).unwrap();
        let mut found = false;
        let budget = SessionBudget::RetryMinimum(instructions(1));
        for _ in 0..1000 {
            vm.step(&mut session, budget, || 0).unwrap();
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
        drive(&mut vm, &mut session);
        assert_eq!(value(&vm, node), "é");
        assert_eq!(vm.stage.text_history_entries(node), None);
        let options = input_options(&vm, node);
        assert_eq!(
            options.selection,
            reel_ui::widgets::TextSelection::default(),
            "invalid UTF-8 midpoint normalizes to the preceding boundary"
        );
        let host = vm.stage.value(vm.vm.heap(), node).unwrap();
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
        editor.paste_and_sync(&mut vm, &mut session, "B");
        editor.ui.handle_text_event(command("z"));
        editor.send(&mut vm, &mut session);
        editor
            .ui
            .handle_text_event(TextEvent::key_down(Key::Character("C".into())));
        editor.send(&mut vm, &mut session);
        drive(&mut vm, &mut session);
        let new_id = replay_id(&vm, node);
        assert_eq!(new_id.sequence, old_id.sequence);
        assert_ne!(new_id.generation, old_id.generation);
        assert!(
            vm.text_input(
                &mut session,
                &NodeText {
                    node,
                    event: TextInputEvent::ReplayCompleted(old_id)
                }
            )
            .unwrap()
        );
        editor.sync(&vm);
        editor.send(&mut vm, &mut session);
        drive(&mut vm, &mut session);
        editor.sync(&vm);
        assert_eq!(
            value(&vm, node),
            "Cé",
            "invalidated old input is gone; new input survives an old acknowledgement"
        );
    }
}

#[test]
fn external_value_write_then_native_noop_resets_once_without_a_prior_journal() {
    for encoded in [false, true] {
        for (roundtrip, expected, revision) in [(false, "after", 1), (true, "before", 2)] {
            let code = format!(
                r#"fn opening() {{
                let editor=text_input(value:"before");
                let original=editor.value;
                stage.replace(editor);
                editor.value="after";
                if editor.undo().redo() != editor {{throw "identity";}}
                if editor.can_undo || editor.can_redo {{throw "no history";}}
                if {roundtrip} {{
                    editor.value=original;
                    editor.undo().redo();
                }}
                narrator("wait");
            }}"#
            );
            let (mut session, mut vm) = models::prepared(&code, encoded);
            drive(&mut vm, &mut session);
            let node = editor_id(&vm);
            assert_eq!(value(&vm, node), expected);
            assert_eq!(vm.stage.text_history_entries(node), None);
            assert_eq!(
                input_options(&vm, node).selection_revision,
                revision,
                "each model replacement resets once, even when it returns to the displayed value"
            );
        }
    }
}

impl Editor {
    fn settle(&mut self, vm: &mut SessionVm, session: &mut Session) {
        for _ in 0..32 {
            self.send(vm, session);
            drive(vm, session);
            self.sync(vm);
            let options = input_options(vm, self.node);
            if !options.pending_edit && self.events.borrow().is_empty() {
                return;
            }
        }
        panic!("filtered edit queue did not settle");
    }
}

#[test]
fn edit_filter_uses_real_typing_paste_and_ime_with_one_history_publication() {
    let code = r#"use reel::types::TextEdit;
    fn opening() {
        let data=model({body:""});
        let status=text("status");
        let editor=text_input(value:bind(data.body), edit_filter:|e:TextEdit| {
            status.y+=1;
            if e.value != e.previous.slice_bytes(0..e.start)+e.text+e.previous.slice_bytes(e.end..e.previous.byte_len()) {throw "proposal";}
            if e.text=="reject" {return null;}
            if e.text=="xy" {return "XY";}
            if e.text=="中" {return "語";}
            return e.text;
        },on_change:|e| {if data.body!=e.value {throw "publication";} status.x+=1;});
        stage.replace(column{editor;status;
            button("author",on_click:||{editor.value="author";});
        });
        narrator("wait");
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(code, encoded);
        drive(&mut vm, &mut session);
        let node = editor_id(&vm);
        let mut editor = Editor::focused(&vm, node);
        // A second character in the same presentation already uses Deferred.
        editor
            .ui
            .handle_text_event(TextEvent::key_down(Key::Character("a".into())));
        editor
            .ui
            .handle_text_event(TextEvent::key_down(Key::Character("b".into())));
        assert!(matches!(
            editor.events.borrow()[1],
            TextInputEvent::Deferred { .. }
        ));
        editor.settle(&mut vm, &mut session);
        assert_eq!(value(&vm, node), "ab");
        editor
            .ui
            .handle_text_event(TextEvent::ClipboardPaste("xy".into()));
        editor.settle(&mut vm, &mut session);
        assert_eq!(value(&vm, node), "abXY");
        let options = input_options(&vm, node);
        assert_eq!(
            options.selection,
            TextSelection {
                anchor: 4,
                focus: 4
            }
        );
        editor
            .ui
            .handle_text_event(TextEvent::ClipboardPaste("reject".into()));
        editor.settle(&mut vm, &mut session);
        assert_eq!(value(&vm, node), "abXY");
        assert_eq!(text_x(&vm, "status"), 3.);
        editor
            .ui
            .handle_text_event(TextEvent::Ime(reel_ui::core::Ime::Preedit(
                "preedit".into(),
                None,
            )));
        editor.send(&mut vm, &mut session);
        assert_eq!(node_y(&vm, "status"), 4.);
        editor
            .ui
            .handle_text_event(TextEvent::Ime(reel_ui::core::Ime::Commit("中".into())));
        editor.settle(&mut vm, &mut session);
        assert_eq!(value(&vm, node), "abXY語");
        assert_eq!(text_x(&vm, "status"), 4.);
        assert_eq!(node_y(&vm, "status"), 5.);
        editor.ui.handle_text_event(command("z"));
        editor.settle(&mut vm, &mut session);
        assert_eq!(value(&vm, node), "abXY");
        editor.ui.handle_text_event(command("y"));
        editor.settle(&mut vm, &mut session);
        assert_eq!(value(&vm, node), "abXY語");
        assert_eq!(node_y(&vm, "status"), 5., "undo/redo bypass filtering");
        vm.click(&mut session, button(&vm, "author")).unwrap();
        drive(&mut vm, &mut session);
        assert_eq!(value(&vm, node), "author");
        assert_eq!(
            node_y(&vm, "status"),
            5.,
            "script assignment bypasses filtering"
        );
        let options = input_options(&vm, node);
        let revision = options.selection_revision;
        assert!(
            vm.text_input(
                &mut session,
                &NodeText {
                    node,
                    event: TextInputEvent::Changed {
                        previous: "author".into(),
                        value: "Qauthor".into(),
                        edit: reel_ui::widgets::TextEdit {
                            range: 0..0,
                            before: TextSelection {
                                anchor: 0,
                                focus: 0
                            },
                            after: TextSelection {
                                anchor: 1,
                                focus: 0
                            },
                            kind: reel_ui::widgets::TextEditKind::Transaction,
                            revision,
                            replay: None,
                        }
                    }
                }
            )
            .unwrap()
        );
        drive(&mut vm, &mut session);
        let options = input_options(&vm, node);
        assert_eq!(
            options.selection,
            TextSelection {
                anchor: 1,
                focus: 0
            },
            "unchanged replacement preserves the proposal selection direction"
        );
    }
}

#[test]
fn edit_filter_pending_callback_keeps_queue_order_and_can_retire_without_committing() {
    let code = r#"fn opening(){
        let status=text("status");
        let editor=text_input(value:"old",edit_filter:|e:TextEdit|{
            status.y+=1;
            let mut i=0;while i<300 {i+=1;}
            if e.text.byte_len()>32 {return e.text+"!";}
            return e.text;
        },on_change:||{status.x+=1;});
        stage.replace(column{editor;status;});
        narrator("wait");
    }"#;
    for encoded in [false, true] {
        for cancel in [false, true] {
            let (mut session, mut vm) = models::prepared(code, encoded);
            drive(&mut vm, &mut session);
            let node = editor_id(&vm);
            let mut editor = Editor::focused(&vm, node);
            editor.move_to_end(&mut vm, &mut session);
            editor
                .ui
                .handle_text_event(TextEvent::ClipboardPaste("B".repeat(256).into()));
            editor
                .ui
                .handle_text_event(TextEvent::key_down(Key::Character("q".into())));
            editor.send(&mut vm, &mut session);
            let budget = SessionBudget::RetryMinimum(instructions(7));
            for _ in 0..3000 {
                match vm.step(&mut session, budget, || 0).unwrap() {
                    SessionStep::Vm(RunOutcome::HostCall(t)) => {
                        vm.dispatch(&mut session, t, "en", NativeBudget::RetryMinimum(64))
                            .unwrap();
                    }
                    SessionStep::Vm(RunOutcome::Fault(id)) => panic!("{id:?}"),
                    _ => {}
                }
                let status = vm
                    .stage()
                    .nodes()
                    .find(|n| matches!(&n.kind, NodeKind::Text(text) if text.as_ref()=="status"))
                    .unwrap()
                    .id;
                let status = vm.stage.value(vm.vm.heap(), status).unwrap();
                let started = vm
                    .vm
                    .heap()
                    .host_property(aside_vm::PropertyId {
                        host: status,
                        field: 2 + stage::NodeProperty::Y.index() as u32,
                    })
                    .unwrap();
                if started.as_float() == Some(1.) || started.as_int() == Some(1) {
                    break;
                }
            }
            let target = vm.stage.value(vm.vm.heap(), node).unwrap();
            let committed = vm
                .vm
                .heap()
                .host_property(aside_vm::PropertyId {
                    host: target,
                    field: 0,
                })
                .unwrap();
            assert_eq!(
                text::read_string(vm.vm.heap(), committed).unwrap(),
                "old",
                "filter has not published midway"
            );
            if cancel {
                let host = vm.stage.value(vm.vm.heap(), node).unwrap();
                vm.stage.remove_node(vm.vm.heap_mut(), host).unwrap();
                drive(&mut vm, &mut session);
                assert!(vm.stage().node(node).is_none());
                assert_eq!(
                    text_x(&vm, "status"),
                    0.,
                    "retirement cancels before publication"
                );
                assert_eq!(vm.stage.text_history_entries(node), None);
                assert!(vm.scheduler.callbacks().is_empty());
            } else {
                editor.settle(&mut vm, &mut session);
                assert_eq!(value(&vm, node), format!("old{}!q", "B".repeat(256)));
                assert_eq!(text_x(&vm, "status"), 2.);
                assert_eq!(node_y(&vm, "status"), 2.);
            }
        }
    }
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
        let (mut session, mut vm) = models::prepared(&code, false);
        drive(&mut vm, &mut session);
        let node = editor_id(&vm);
        assert!(
            vm.text_input(
                &mut session,
                &NodeText {
                    node,
                    event: TextInputEvent::replace_all("old", "new", 0)
                }
            )
            .unwrap()
        );
        let mut faulted = false;
        let budget = SessionBudget::RetryMinimum(instructions(7));
        for _ in 0..3000 {
            match vm.step(&mut session, budget, || 0).unwrap() {
                SessionStep::Vm(RunOutcome::HostCall(t)) => {
                    vm.dispatch(&mut session, t, "en", NativeBudget::RetryMinimum(64))
                        .unwrap();
                }
                SessionStep::Vm(RunOutcome::Fault(_)) => {
                    faulted = true;
                    vm.discard_delivery(&mut session).unwrap();
                    break;
                }
                _ => {}
            }
        }
        assert!(faulted);
        drive(&mut vm, &mut session);
        assert_eq!(value(&vm, node), "old");
        assert_eq!(vm.stage.text_history_entries(node), Some(0));
        let options = input_options(&vm, node);
        assert!(!options.pending_edit);
    }
}
