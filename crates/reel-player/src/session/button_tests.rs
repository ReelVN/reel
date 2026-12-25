mod focus;

use super::tests::{mount, mouse, session};
use super::*;
use crate::{
    session::{Game, StoryState},
};
use reel_core::identity::{FrameId, SurfaceEpoch};
use reel_engine::aside::{SliceBudget, VmLimits};
use reel_ui::{
    bridge::{NoticeResult, PresentationNotice, PresentationOutcome},
    stage::NodeKind,
};

#[test]
fn save_slot_survives_player_restart_rebuilds_callbacks_and_preserves_slot_on_write_failure() {
    use crate::saves::{DirectorySaves, SaveService, SaveStorage};
    use reel_core::{budget::QueueLimits, wake::WakeSignal};
    use std::sync::Arc;
    const SOURCE: &str = r#"
        fn main() {
            game.configure(text_speed:0);
            let data={stats:{count:1},cycle:null};data.cycle=data;story.play("panel",data);
        }
        fn panel(data) {let stats=data.stats;
            stage.replace(stack(width: 600, height: 400) {
                button("Save", x: 0, width: 90, height: 40, on_click: |e| {
                    stats.count+=1;await saves.save("slot/一",title:"Chapter One");
                });
                button("Load", x: 100, width: 90, height: 40, on_click: |e| { try { await saves.load("slot/一"); } catch e { return; } throw "old load callback resumed"; });
button("Change", x: 200, width: 90, height: 40, on_click: |e| { data.cycle.stats.count += 10; });
text(value: derive(|| f"count={stats.count}"), y: 100);
            });
            narrator("saved input");
        }
    "#;
    let folder = tempfile::tempdir().unwrap();
    let storage = Arc::new(DirectorySaves::new(folder.path(), 16 << 20));
    let create = || {
        let wake = WakeSignal::new(|| {});
        let service = SaveService::new(
            storage.clone(),
            QueueLimits {
                max_requests: 1,
                max_bytes: 16 << 20,
            },
            wake,
        );
        story_driver(SOURCE).with_storage(Some(service))
    };
    let wait = |runtime: &mut Game| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while runtime.needs_tick() && !runtime.session.jump_ready() {
            assert!(
                std::time::Instant::now() < deadline,
                "save/load did not settle"
            );
            runtime
                .tick(SliceBudget::default(), || 5_000_000_000)
                .unwrap();
            std::thread::yield_now();
        }
    };
    let activate = |runtime: &mut Game, bridge: &mut PresentationBridge, x: f64| {
        for kind in ["move", "down", "up"] {
            runtime
                .handle_pointer(bridge, mouse(kind, (x, 20.)))
                .unwrap();
        }
        runtime.wake_input();
        wait(runtime);
    };
    let has_count = |runtime: &Game, expected: &str| {
        assert!(
            runtime
                .session
                .stage()
                .nodes()
                .any(|node| matches!(&node.kind,NodeKind::Text(t) if t.as_ref()==expected)),
            "missing {expected}"
        );
    };
    let mut first = create();
    wait(&mut first);
    let (mut bridge, root) = mount(&first);
    present(&mut first, &mut bridge, root, 1);
    activate(&mut first, &mut bridge, 40.);
    has_count(&first, "count=2");
    let slots = storage.list().unwrap();
    assert_eq!(slots.len(), 1);
    assert_eq!(slots[0].title, "Chapter One");
    first.close().unwrap();
    wait(&mut first);
    drop(first);
    drop(bridge);

    let mut second = create();
    wait(&mut second);
    let (mut bridge, root) = mount(&second);
    present(&mut second, &mut bridge, root, 1);
    activate(&mut second, &mut bridge, 240.);
    has_count(&second, "count=11");
    present(&mut second, &mut bridge, root, 2);
    let identity = second.session.reader().identity();
    activate(&mut second, &mut bridge, 140.);
    assert!(second.session.jump_ready());
    let driver = &mut second;
    driver.sync(&mut bridge, root).unwrap();
    let (rejected, stamp) = driver
        .record(&mut bridge, root, FrameId(3))
        .unwrap()
        .unwrap();
    bridge.resolve(PresentationNotice::new(
        rejected.key(),
        SurfaceEpoch(1),
        PresentationOutcome::Error,
    ));
    driver.presented_frame(&bridge, &stamp, None, 0).unwrap();
    assert!(driver.session.jump_ready());
    second
        .fail_jump(5_000_000_000, "frame refused".into())
        .unwrap();
    wait(&mut second);
    has_count(&second, "count=11");
    present(&mut second, &mut bridge, root, 4);
    activate(&mut second, &mut bridge, 140.);
    present(&mut second, &mut bridge, root, 5);
    assert!(!second.session.jumping());
    assert_eq!(second.session.reader().identity(), identity);
    has_count(&second, "count=2");
    activate(&mut second, &mut bridge, 240.);
    has_count(&second, "count=12");

    let record = storage.read("slot/一").unwrap();
    let mut original = Vec::new();
    record.write_to(&mut original).unwrap();
    let too_small = DirectorySaves::new(folder.path(), 1);
    assert!(too_small.write(slots[0].clone(), &record, None).is_err());
    let mut after = Vec::new();
    storage
        .read("slot/一")
        .unwrap()
        .write_to(&mut after)
        .unwrap();
    assert_eq!(after, original);
    second.close().unwrap();
    wait(&mut second);
    storage.delete("slot/一").unwrap();
    assert!(storage.list().unwrap().is_empty());
    assert!(folder.path().read_dir().unwrap().next().is_none());
}

fn runtime(source: &str) -> Game {
    story_driver(source)
}

fn story_driver(source: &str) -> Game {
    Game::from_source(
        session(),
        source,
        "buttons",
        1,
        "main",
        "en",
        VmLimits::default(),
    )
    .unwrap()
}

#[test]
fn radio_group_keyboard_navigation_updates_the_shared_selection_once() {
    let mut story = runtime(
        r#"
        fn main(){
            let state=model({value:0,changes:0});
            let changed=||{state.changes+=1;};
            stage.replace(column{
                radio(0,"zero",value:bind(state.value),height:40,width:120,on_change:changed);
                radio(1,"one",value:bind(state.value),height:40,width:120,on_change:changed);
                text(derive(||f"selection:{state.value}:{state.changes}"));
            });
        }
    "#,
    );
    drain(&mut story);
    let (mut bridge, root) = mount(&story);
    present(&mut story, &mut bridge, root, 1);
    let press = |story: &mut Game, bridge: &mut PresentationBridge, named| {
        for state in [keyboard::KeyState::Down, keyboard::KeyState::Up] {
            story
                .handle_text(bridge, key(state, keyboard::Key::Named(named)))
                .unwrap();
        }
        story.wake_input();
        drain(story);
    };
    let state = |story: &Game| {
        story
            .session
            .stage()
            .nodes()
            .find_map(|node| match &node.kind {
                NodeKind::Text(text) if text.as_ref().starts_with("selection:") => {
                    Some(text.to_string())
                }
                _ => None,
            })
            .unwrap()
    };
    press(&mut story, &mut bridge, keyboard::NamedKey::Tab);
    press(&mut story, &mut bridge, keyboard::NamedKey::ArrowDown);
    assert_eq!(state(&story), "selection:1:1");
    present(&mut story, &mut bridge, root, 2);
    press(&mut story, &mut bridge, keyboard::NamedKey::ArrowDown);
    assert_eq!(
        state(&story),
        "selection:0:2",
        "the shared selection wraps and emits one change"
    );
}
fn drain(runtime: &mut Game) {
    for _ in 0..10_000 {
        if !runtime.needs_tick() {
            return;
        }
        runtime
            .tick(
                SliceBudget {
                    instructions: 5,
                    ..Default::default()
                },
                || 0,
            )
            .unwrap();
    }
    panic!("button runtime did not sleep");
}
fn present(runtime: &mut Game, bridge: &mut PresentationBridge, root: WidgetId, frame: u64) {
    runtime.sync(bridge, root).unwrap();
    let (recording, stamp) = runtime
        .record(bridge, root, FrameId(frame))
        .unwrap()
        .expect("settled frame");
    assert_eq!(
        bridge.resolve(PresentationNotice::new(
            recording.key(),
            SurfaceEpoch(1),
            PresentationOutcome::Accepted(FrameId(frame))
        )),
        NoticeResult::Accepted
    );
    runtime.presented_frame(bridge, &stamp, None, 0).unwrap();
}
fn click(runtime: &mut Game, bridge: &mut PresentationBridge) {
    for kind in ["move", "down", "up"] {
        runtime
            .handle_pointer(bridge, mouse(kind, (50., 30.)))
            .unwrap();
    }
    runtime.wake_input();
    drain(runtime);
}
fn key(state: keyboard::KeyState, key: keyboard::Key) -> TextEvent {
    TextEvent::Keyboard(keyboard::KeyboardEvent {
        state,
        key,
        code: keyboard::Code::Unidentified,
        location: keyboard::Location::Standard,
        modifiers: Default::default(),
        repeat: false,
        is_composing: false,
    })
}

fn caption(runtime: &Game) -> String {
    runtime
        .session
        .stage()
        .nodes()
        .find_map(|node| match &node.kind {
            NodeKind::Button { label, .. } => label.clone(),
            _ => None,
        })
        .unwrap()
}

#[test]
fn text_input_ime_selection_cancel_submit_and_focus_use_the_real_stage() {
    use keyboard::{Key, KeyState, Modifiers, NamedKey};
    use reel_ui::core::Ime;
    let font = crate::TEST_LATIN_FONT.to_vec();
    let mut runtime = runtime(
        r#"fn main() {
        game.configure(text_speed: 0);
        let data = model({name: "start", changes: 0, submits: 0});
        stage.replace(column() {
            text_input(value: bind(data.name), width: 240, height: 50,
                on_change: |event| { data.changes += 1; },
                on_submit: |event| { data.submits += 1; });
            text(value: derive(|| f"{data.name}:{data.changes}:{data.submits}"));
            button("other", width: 240, height: 50);
        });
        narrator("do not advance");
    }"#,
    );
    // Reveal scheduling is part of the pending narrative; settle it once.
    drain(&mut runtime);
    let (mut bridge, root) = super::tests::mount_with_font(&runtime, Some(font.into()));
    let mut frame = 1;
    present(&mut runtime, &mut bridge, root, frame);
    let interaction = runtime.session.reader().view().interaction.unwrap().id();
    let state = |runtime: &Game| {
        runtime
            .session
            .stage()
            .nodes()
            .find_map(|node| match &node.kind {
                NodeKind::Text(value) => Some(value.to_string()),
                _ => None,
            })
            .unwrap()
    };
    let mut send = |runtime: &mut Game, bridge: &mut PresentationBridge, event| {
        runtime.handle_text(bridge, event).unwrap();
        runtime.wake_input();
        // One clock value; no real-time sleeps or native window/GPU dependency.
        drain(runtime);
        assert_eq!(runtime.session.state(), StoryState::Running);
        frame += 1;
        present(runtime, bridge, root, frame);
    };
    send(
        &mut runtime,
        &mut bridge,
        key(KeyState::Down, Key::Named(NamedKey::Tab)),
    );
    let focus = bridge.root().focused_widget().unwrap();
    let mut all = key(KeyState::Down, Key::Character("a".into()));
    if let TextEvent::Keyboard(event) = &mut all {
        event.modifiers = if cfg!(target_os = "macos") {
            Modifiers::META
        } else {
            Modifiers::CONTROL
        };
    }
    send(&mut runtime, &mut bridge, all.clone());
    send(
        &mut runtime,
        &mut bridge,
        TextEvent::Ime(Ime::Preedit("zhong".into(), Some((5, 5)))),
    );
    assert_eq!(state(&runtime), "start:0:0");
    send(
        &mut runtime,
        &mut bridge,
        key(KeyState::Down, Key::Named(NamedKey::Enter)),
    );
    assert_eq!(
        state(&runtime),
        "start:0:0",
        "IME confirmation must not submit the form"
    );
    send(
        &mut runtime,
        &mut bridge,
        TextEvent::Ime(Ime::Preedit("".into(), None)),
    );
    send(
        &mut runtime,
        &mut bridge,
        TextEvent::Ime(Ime::Commit("中文".into())),
    );
    assert_eq!(state(&runtime), "中文:1:0");
    assert_eq!(
        bridge.root().focused_widget(),
        Some(focus),
        "value echo preserves widget identity"
    );
    send(&mut runtime, &mut bridge, all.clone());
    send(
        &mut runtime,
        &mut bridge,
        TextEvent::Ime(Ime::Preedit("cancel".into(), None)),
    );
    send(
        &mut runtime,
        &mut bridge,
        TextEvent::Ime(Ime::Preedit("".into(), None)),
    );
    send(
        &mut runtime,
        &mut bridge,
        TextEvent::ClipboardPaste("first\r\nsecond".into()),
    );
    assert_eq!(
        state(&runtime),
        "first second:2:0",
        "cancel restores the original selection"
    );
    send(
        &mut runtime,
        &mut bridge,
        key(KeyState::Down, Key::Named(NamedKey::Enter)),
    );
    assert_eq!(state(&runtime), "first second:2:1");
    send(&mut runtime, &mut bridge, all);
    send(
        &mut runtime,
        &mut bridge,
        TextEvent::Ime(Ime::Preedit("discard".into(), Some((7, 7)))),
    );
    send(
        &mut runtime,
        &mut bridge,
        TextEvent::WindowFocusChange(false),
    );
    send(
        &mut runtime,
        &mut bridge,
        TextEvent::WindowFocusChange(true),
    );
    send(
        &mut runtime,
        &mut bridge,
        TextEvent::Ime(Ime::Commit("戻る".into())),
    );
    assert_eq!(state(&runtime), "戻る:3:1");
    let mut alt_graph = key(KeyState::Down, Key::Character("€".into()));
    if let TextEvent::Keyboard(event) = &mut alt_graph {
        event.modifiers = Modifiers::ALT_GRAPH;
    }
    send(&mut runtime, &mut bridge, alt_graph);
    assert_eq!(state(&runtime), "戻る€:4:1");
    send(
        &mut runtime,
        &mut bridge,
        key(KeyState::Down, Key::Named(NamedKey::Backspace)),
    );
    assert_eq!(state(&runtime), "戻る:5:1");
    assert_eq!(
        runtime.session.reader().view().interaction.unwrap().id(),
        interaction
    );
}

#[test]
fn author_buttons_route_accepted_pointer_and_keyboard_without_desktop_backend() {
    let mut runtime = runtime(
        r#"fn main() {
        let mut n = 0;
        let box = column();
        box.add(button("Ready", width: 180, height: 60, on_click: |event| {
            n += 1;
            if n == 1 { event.target.label = "Pointer"; }
            if n == 2 { event.target.label = "Keyboard"; }
            if n == 3 { event.target.label = "Space"; box.enabled = false; }
            if n > 3 { throw "disabled ancestor accepted a click"; }
        }));
        stage.replace(box);
    }"#,
    );
    drain(&mut runtime);
    assert_eq!(runtime.session.state(), StoryState::Running);
    let (mut bridge, root) = mount(&runtime);
    click(&mut runtime, &mut bridge);
    assert_eq!(caption(&runtime), "Ready", "unpresented input");
    present(&mut runtime, &mut bridge, root, 1);
    runtime
        .handle_text(
            &mut bridge,
            key(
                keyboard::KeyState::Down,
                keyboard::Key::Named(keyboard::NamedKey::Tab),
            ),
        )
        .unwrap();
    let focus = bridge
        .root()
        .focused_widget()
        .expect("Tab enters the button");
    // Release without a matching Down must not activate.
    runtime
        .handle_pointer(&mut bridge, mouse("up", (50., 30.)))
        .unwrap();
    drain(&mut runtime);
    assert_eq!(caption(&runtime), "Ready");
    click(&mut runtime, &mut bridge);
    assert_eq!(caption(&runtime), "Pointer");
    assert_eq!(bridge.root().focused_widget(), Some(focus));
    runtime.sync(&mut bridge, root).unwrap();
    click(&mut runtime, &mut bridge);
    assert_eq!(
        caption(&runtime),
        "Pointer",
        "changed projection must be presented"
    );
    present(&mut runtime, &mut bridge, root, 2);
    assert_eq!(
        bridge.root().focused_widget(),
        Some(focus),
        "stable button identity"
    );
    for state in [keyboard::KeyState::Down, keyboard::KeyState::Up] {
        runtime
            .handle_text(
                &mut bridge,
                key(state, keyboard::Key::Named(keyboard::NamedKey::Enter)),
            )
            .unwrap();
    }
    runtime.wake_input();
    drain(&mut runtime);
    assert_eq!(caption(&runtime), "Keyboard");
    present(&mut runtime, &mut bridge, root, 3);
    for state in [keyboard::KeyState::Down, keyboard::KeyState::Up] {
        runtime
            .handle_text(
                &mut bridge,
                key(state, keyboard::Key::Character(" ".into())),
            )
            .unwrap();
    }
    runtime.wake_input();
    drain(&mut runtime);
    assert_eq!(caption(&runtime), "Space");
    present(&mut runtime, &mut bridge, root, 4);
    click(&mut runtime, &mut bridge);
    assert_eq!(caption(&runtime), "Space");
    assert!(!runtime.needs_tick());
    runtime
        .tick(SliceBudget::default(), || {
            panic!("idle host must not sample VM clock")
        })
        .unwrap();
    runtime.close().unwrap();
    drain(&mut runtime);
    assert!(runtime.close_complete());
}

#[test]
fn concurrent_touch_callbacks_keep_their_own_presented_down_stamp() {
    let mut runtime = runtime(
        r#"fn main() {
        let caption = text("none");
        let left = button("Left", width: 80, height: 50, on_click: |event| { caption.value = "left"; event.target.label = "Pressed"; });
        let right = button("Right", width: 80, height: 50, on_click: |event| { caption.value = "right"; event.target.label = "Pressed"; });
        stage.replace(column() { row() { left; right; }; caption; });
    }"#,
    );
    drain(&mut runtime);
    let (mut bridge, root) = mount(&runtime);
    present(&mut runtime, &mut bridge, root, 1);
    let touch = |kind, id, x| {
        let mut e = mouse(kind, (x, 25.));
        let info = PointerInfo {
            pointer_id: PointerId::new(id),
            persistent_device_id: None,
            pointer_type: PointerType::Touch,
        };
        match &mut e {
            PointerEvent::Down(e) | PointerEvent::Up(e) => {
                e.pointer = info;
                e.button = None;
            }
            PointerEvent::Cancel(p) => *p = info,
            _ => unreachable!(),
        }
        e
    };
    // Cancelling the second touch must leave the first touch's stamp intact.
    for e in [
        touch("down", 2, 25.),
        touch("down", 3, 125.),
        touch("cancel", 3, 125.),
        touch("up", 2, 25.),
    ] {
        runtime.handle_pointer(&mut bridge, e).unwrap();
    }
    runtime.wake_input();
    drain(&mut runtime);
    assert!(
        runtime
            .session
            .stage()
            .nodes()
            .any(|n| n.kind == NodeKind::Text("left".into()))
    );
    present(&mut runtime, &mut bridge, root, 2);
    for e in [
        touch("down", 2, 25.),
        touch("down", 3, 125.),
        touch("up", 2, 25.),
        touch("up", 3, 125.),
    ] {
        runtime.handle_pointer(&mut bridge, e).unwrap();
    }
    runtime.wake_input();
    drain(&mut runtime);
    assert_eq!(runtime.session.stage().nodes().filter(|n| matches!(&n.kind, NodeKind::Button { label: Some(label), .. } if label == "Pressed")).count(), 2);
}

#[test]
fn control_acceptance_tracks_its_content_and_cancels_replaced_press_pairs() {
    use reel_ui::stage::{NodeEvent, NodeProps, Stage};
    let mut stage = Stage::default();
    let label = stage
        .create(NodeKind::Text("first".into()), NodeProps::default(), vec![])
        .unwrap();
    let control = stage
        .create(
            NodeKind::Button {
                label: None,
                listening: true,
                focus_on_pointer: true,
                focusable: true,
            },
            NodeProps {
                width: Some(180.),
                height: Some(60.),
                ..Default::default()
            },
            vec![label],
        )
        .unwrap();
    let other = stage
        .create(
            NodeKind::Text("background".into()),
            NodeProps {
                x: 250.,
                ..Default::default()
            },
            vec![],
        )
        .unwrap();
    let root = stage
        .create(NodeKind::Stack, NodeProps::default(), vec![control, other])
        .unwrap();
    stage.replace(root).unwrap();
    let mut ui = Game::empty(
        session(),
        crate::assets::tests::cwd_assets(Default::default()),
    )
    .unwrap();
    ui.set_stage(&stage);
    let (mut bridge, root) = mount(&ui);
    ui.sync_view(&mut bridge, root).unwrap();
    super::tests::accept(&mut ui, &mut bridge, root, 1);
    let clicks = |dispatch: UiDispatch| {
        dispatch
            .events
            .into_iter()
            .filter(|event| matches!(event, NodeEvent::Click(_)))
            .count()
    };
    let edit = |stage: &mut Stage, id, text: &str| {
        let props = stage.node(id).unwrap().props.clone();
        stage
            .update(id, NodeKind::Text(text.into()), props)
            .unwrap();
    };
    let mut frame = 1;
    for keyboard in [false, true] {
        let send = |ui: &mut Game, bridge: &mut PresentationBridge, down| {
            if keyboard {
                ui.route_text(
                    bridge,
                    key(
                        if down {
                            keyboard::KeyState::Down
                        } else {
                            keyboard::KeyState::Up
                        },
                        keyboard::Key::Named(keyboard::NamedKey::Enter),
                    ),
                )
                .unwrap()
            } else {
                ui.route_pointer(bridge, mouse(if down { "down" } else { "up" }, (50., 30.)))
                    .unwrap()
            }
        };
        for published in [false, true] {
            send(&mut ui, &mut bridge, true);
            edit(
                &mut stage,
                other,
                &format!("animation {keyboard} {published}"),
            );
            ui.set_stage(&stage);
            ui.sync_view(&mut bridge, root).unwrap();
            if published {
                frame += 1;
                super::tests::accept(&mut ui, &mut bridge, root, frame);
            }
            assert_eq!(
                clicks(send(&mut ui, &mut bridge, false)),
                1,
                "unrelated animation must retain the press"
            );
        }
        send(&mut ui, &mut bridge, true);
        edit(&mut stage, label, &format!("new choice {keyboard}"));
        ui.set_stage(&stage);
        // Feedback can arrive before the queued semantic update is applied.
        let mut props = stage.node(control).unwrap().props.clone();
        props.color = [255, 0, 0, if keyboard { 255 } else { 128 }];
        stage
            .update(control, stage.node(control).unwrap().kind.clone(), props)
            .unwrap();
        ui.set_feedback_stage(&stage);
        ui.sync_view(&mut bridge, root).unwrap();
        assert_eq!(clicks(send(&mut ui, &mut bridge, false)), 0);
        // Pressing an unpresented replacement cannot turn into a valid release
        // just because a frame arrives while the button is held.
        send(&mut ui, &mut bridge, true);
        frame += 1;
        super::tests::accept(&mut ui, &mut bridge, root, frame);
        assert_eq!(
            clicks(send(&mut ui, &mut bridge, false)),
            0,
            "press began before replacement was presented"
        );
        send(&mut ui, &mut bridge, true);
        assert_eq!(clicks(send(&mut ui, &mut bridge, false)), 1);
        send(&mut ui, &mut bridge, true);
        edit(&mut stage, label, &format!("replacement {keyboard}"));
        ui.set_stage(&stage);
        ui.sync_view(&mut bridge, root).unwrap();
        frame += 1;
        super::tests::accept(&mut ui, &mut bridge, root, frame);
        assert_eq!(
            clicks(send(&mut ui, &mut bridge, false)),
            0,
            "newly presented content cancels the old press"
        );
    }
}

#[test]
fn state_images_keep_press_origin_across_callbacks_and_delayed_resources() {
    use reel_core::{
        budget::{Domain, BudgetPool, OwnedBytes, QueueLimits},
        identity::{AssetKey, ContentVersion, ResourceVersion},
        test_support::{MemoryAsset, MemoryAssetIo},
    };
    use std::{cell::RefCell, rc::Rc, sync::Arc, time::Duration};
    const PNG: &[u8] = include_bytes!("../../../../tests/fixtures/assets/panels.png");
    for encoded in [false, true] {
        for replace_content in [false, true] {
            let mut host = None;
            let assets = crate::assets::tests::with_reader(Default::default(), |wake| {
                let limits = QueueLimits {
                    max_requests: 8,
                    max_bytes: 768 << 20,
                };
                let storage = BudgetPool::new(limits.max_bytes);
                let mut io = MemoryAssetIo::new(limits, wake.clone());
                for (index, name) in ["off.png", "over.png", "down.png"].into_iter().enumerate() {
                    io.insert_asset(
                        ResourceVersion {
                            key: AssetKey(name.into()),
                            version: ContentVersion([index as u8; 32]),
                        },
                        MemoryAsset {
                            bytes: OwnedBytes::new(PNG.to_vec(), &storage, Domain::Archive)
                                .unwrap(),
                            media_type: None,
                        },
                    )
                    .unwrap();
                }
                let io = Rc::new(RefCell::new(io));
                host = Some(io.clone());
                Box::new(crate::images::tests::ControlledIo(io))
            });
            let source = r#"fn main() {
                let state=model({hover:false,calls:0});
                let caption=text("first",y:40);
                let control=button(width:180,height:60,decorated:false,padding:0,
                    on_click:||{state.calls+=1;});
                control.on_interaction=||{
                    state.hover=control.hover;
                    if REPLACE && control.pressed {caption.value="replacement";}
                };
                control.add(image(source:derive(||if control.pressed {"down.png"}
                    else if control.hover {"over.png"} else {"off.png"}),
                IMAGE_SIZE));
                control.add(caption);
                stage.replace(stack{control;text(derive(||f"calls:{state.calls}"),y:100);});
                await completion();
            }"#
            .replace(
                "IMAGE_SIZE",
                if encoded {
                    "width:180,height:40"
                } else {
                    "height:40"
                },
            )
            .replace("REPLACE", if replace_content { "true" } else { "false" });
            let mut compiled =
                reel_engine::aside::source::compile_story(&source, "state_images", 1, "main")
                    .unwrap();
            if encoded {
                use aside_vm::bytecode as bc;
                let bytes = bc::encode(compiled.program.package(), bc::Limits::default()).unwrap();
                compiled.program = bc::verify(
                    bc::decode(&bytes, bc::Limits::default()).unwrap(),
                    bc::Limits::default(),
                )
                .unwrap();
            }
            let driver = Game::from_compiled(
                session(),
                compiled,
                "en",
                VmLimits::default(),
                assets,
                Default::default(),
            )
            .unwrap();
            let mut runtime = driver;
            let host = host.unwrap();
            let (send, receive) = std::sync::mpsc::channel();
            runtime.set_resource_waker(Arc::new(move || {
                let _ = send.send(());
            }));
            drain(&mut runtime);
            let (mut bridge, root) = mount(&runtime);
            let finish_images = |runtime: &mut Game, bridge: &mut PresentationBridge| {
                let deadline = std::time::Instant::now() + Duration::from_secs(10);
                loop {
                    while host.borrow_mut().complete_next_read() {}
                    runtime.sync(bridge, root).unwrap();
                    runtime.wake_input();
                    drain(runtime);
                    runtime.sync(bridge, root).unwrap();
                    if !runtime.images_pending() && runtime.session.stage_ready() {
                        break;
                    }
                    assert!(
                        std::time::Instant::now() < deadline,
                        "state image did not load: queued={:?}, state={:?}, ready={}, source={:?}",
                        host.borrow().read_usage(),
                        runtime.session.state(),
                        runtime.session.stage_ready(),
                        runtime.session.stage().nodes().find_map(|node| {
                            if let NodeKind::Image { source, .. } = &node.kind {
                                Some(source)
                            } else {
                                None
                            }
                        })
                    );
                    let _ = receive.recv_timeout(Duration::from_millis(1));
                }
            };
            finish_images(&mut runtime, &mut bridge);
            present(&mut runtime, &mut bridge, root, 1);
            for (index, kind) in ["move", "down"].into_iter().enumerate() {
                runtime
                    .handle_pointer(&mut bridge, mouse(kind, (50., 20.)))
                    .unwrap();
                runtime.wake_input();
                // Finish both derivations and ordinary callbacks before publishing.
                drain(&mut runtime);
                runtime.sync(&mut bridge, root).unwrap();
                assert!(runtime.images_pending(), "withhold the new state's IO");
                assert!(
                    runtime
                        .record(&mut bridge, root, FrameId(9))
                        .unwrap()
                        .is_none()
                );
                if kind == "down" && !encoded {
                    break; // Release while the naturally sized image is still pending.
                }
                runtime.sync(&mut bridge, root).unwrap();
                finish_images(&mut runtime, &mut bridge);
                present(&mut runtime, &mut bridge, root, index as u64 + 2);
            }
            runtime
                .handle_pointer(&mut bridge, mouse("up", (50., 20.)))
                .unwrap();
            runtime.wake_input();
            drain(&mut runtime);
            let expected = if replace_content {
                "calls:0"
            } else {
                "calls:1"
            };
            assert!(
                runtime.session.stage().nodes().any(
                    |node| matches!(&node.kind,NodeKind::Text(text) if text.as_ref()==expected)
                ),
                "asb={encoded} replacement={replace_content}: release must follow its accepted content"
            );
        }
    }
}

#[test]
fn virtual_images_cannot_settle_new_geometry_or_presentation_waits() {
    for wait in ["stage.geometry(viewport)", "stage.presented()"] {
        let source = r#"fn main() {
            let state=model({pending:false,message:"waiting"});
            let values=[];for i in 0..100 {values.append(i);}
            let rows=list(||values,key:|i|i,virtual:true,build:|row|column(height:40){
                image("withheld.png",width:40,height:40,visible:derive(||state.pending && row.value==3));
            });
            let viewport=scroll(width:200,height:100){rows};
            stage.replace(stack{
                viewport;
                button(x:220,width:50,height:40,on_click:||{state.pending=true;await WAIT;state.message="done";});
                button(x:280,width:50,height:40,on_click:||{state.pending=false;});
                text(bind(state.message),y:200);
            });
        }"#.replace("WAIT",wait);
        let mut runtime = runtime(&source);
        runtime.set_assets(crate::assets::tests::with_reader(
            Default::default(),
            |wake| {
                let limits = reel_core::budget::QueueLimits {
                    max_requests: 32,
                    max_bytes: 768 << 20,
                };
                Box::new(reel_core::test_support::MemoryAssetIo::new(limits, wake))
            },
        ));
        let (mut bridge, root) = mount(&runtime);
        let mut serial = 0;
        let draw = |runtime: &mut Game, bridge: &mut PresentationBridge, serial: &mut u64| {
            runtime.sync(bridge, root).unwrap();
            *serial += 1;
            let (source, receipt) = runtime.record(bridge, root, FrameId(*serial)).unwrap()?;
            assert_eq!(
                bridge.resolve(PresentationNotice::new(
                    source.key(),
                    SurfaceEpoch(1),
                    PresentationOutcome::Accepted(FrameId(*serial))
                )),
                NoticeResult::Accepted
            );
            runtime.presented_frame(bridge, &receipt, None, 0).unwrap();
            Some(receipt)
        };
        for _ in 0..12 {
            runtime.wake_input();
            drain(&mut runtime);
            draw(&mut runtime, &mut bridge, &mut serial);
        }
        // The 25px overscan after this 100px viewport includes row 3 at y=120.
        // Its missing image must block fresh receipts while visible rows remain drawable.
        let buffered_row = runtime
            .session
            .stage()
            .nodes()
            .find_map(|node| match &node.kind {
                NodeKind::VirtualList(list) => list.rows.iter().find(|row| row.index == 3).copied(),
                _ => None,
            })
            .expect("the image row is mounted in the virtual buffer");
        assert!(buffered_row.offset >= 100. && buffered_row.offset < 125.);
        let activate = |runtime: &mut Game, bridge: &mut PresentationBridge, x| {
            for kind in ["move", "down", "up"] {
                runtime
                    .handle_pointer(bridge, mouse(kind, (x, 20.)))
                    .unwrap();
            }
            runtime.wake_input();
            drain(runtime);
        };
        let state = |runtime: &Game| {
            runtime
                .session
                .stage()
                .nodes()
                .find_map(|n| {
                    if let NodeKind::Text(t) = &n.kind {
                        Some(t.to_string())
                    } else {
                        None
                    }
                })
                .unwrap()
        };
        activate(&mut runtime, &mut bridge, 240.);
        let mut retained = 0;
        for _ in 0..12 {
            if let Some(receipt) = draw(&mut runtime, &mut bridge, &mut serial) {
                assert!(!receipt.current, "{wait}");
                assert!(receipt.geometry.is_none());
                retained += 1;
            }
            runtime.wake_input();
            drain(&mut runtime);
            assert_eq!(state(&runtime), "waiting", "{wait}");
        }
        assert!(
            retained > 0,
            "a complete visible window must remain presentable"
        );
        assert!(runtime.images_pending());
        activate(&mut runtime, &mut bridge, 300.);
        for _ in 0..12 {
            draw(&mut runtime, &mut bridge, &mut serial);
            runtime.wake_input();
            drain(&mut runtime);
        }
        assert_eq!(state(&runtime), "done", "{wait}");
    }
}
