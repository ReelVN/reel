use super::{
    models::{drive, prepared},
    stage_driver::button,
    *,
};
use reel_ui::stage::NodeKind;

mod pending;

fn click(vm: &mut Session, label: &str) {
    vm.click(button(vm, label)).unwrap();
    drive(vm, true);
}

#[test]
fn removing_a_hovered_control_freezes_its_pending_skin_derivations() {
    use reel_ui::stage::{InteractionState, NodeEvent, NodeInteraction};
    let code = r#"fn opening() {
        let data = model({caption: "hovered"});
        let control = button("dismiss", on_click: |event| event.target.remove());
        let skin = derive(|| if control.hover { data.caption } else { "idle" });
        control.add(text(skin));
        let extra = column();
        stage.replace(column() {
            control; extra;
            text(skin);
            button("change", on_click: |event| { data.caption = "changed"; });
            button("reuse", on_click: |event| extra.add(text(skin)));
        });
    }"#;

    let mut vm = prepared(code);
    drive(&mut vm, true);
    let control = button(&vm, "dismiss");
    vm.interactions(&[NodeEvent::Interaction(NodeInteraction {
        node: control,
        state: InteractionState {
            hover: true,
            ..Default::default()
        },
    })])
    .unwrap();
    drive(&mut vm, true);
    click(&mut vm, "dismiss");
    collect(&mut vm);
    click(&mut vm, "change");
    click(&mut vm, "reuse");
    assert!(vm.stage().node(control).is_none());
    assert!(
        vm.stage()
            .nodes()
            .any(|node| node.kind == NodeKind::Text("hovered".into()))
    );
    assert!(
        !vm.stage()
            .nodes()
            .any(|node| node.kind == NodeKind::Text("changed".into()))
    );
}

#[test]
fn shared_results_survive_waiter_cancellation_and_bounded_delivery_rounds() {
    let code = r#"fn opening() {
        let root = column();
        let result = completion(owner: root);
        let data = model({count: 0, seen: {}, tail: false});
        let waiters = column();
        let cancelled = button("cancelled", on_click: |event| {
            await result;
            throw "cancelled waiter resumed";
        });
        root.add(cancelled);
        root.add(button("remove waiter", on_click: |event| cancelled.remove()));
        root.add(waiters);
        let tail_owner = stack();
        root.add(tail_owner);
        let tail = completion(owner: tail_owner);
        root.add(button("tail", on_click: |event| {
            try { await tail; } catch error { data.tail = true; }
        }));
        root.add(button("remove tail", on_click: |event| tail_owner.remove()));
        for i in 0..130 {
            waiters.add(button(f"wait {i}", on_click: |event| {
                let answer = await result;
                if answer.score != 42 || data.seen.has_own(i) { throw "wrong or duplicate result"; }
                data.seen[i] = true;
                data.count += 1;
            }));
        }
        let resolve = result["resolve"];
        root.add(button("resolve", on_click: |event| {
            if !resolve({score: 42}) || result.resolve(9) || result.cancel() || result.reject("late") {
                throw "settlement replaced";
            }
        }));
        root.add(button("verify", on_click: |event| {
            if !data.tail || data.count != 130 || (await result).score != 42 { throw "lost subscription"; }
            root.remove();
        }));
        stage.replace(root);
    }"#;
    let mut vm = prepared(code);
    drive(&mut vm, true);
    click(&mut vm, "cancelled");
    click(&mut vm, "remove waiter");
    collect(&mut vm);
    for i in 0..130 {
        click(&mut vm, &format!("wait {i}"));
    }
    collect(&mut vm);
    click(&mut vm, "tail");
    click(&mut vm, "remove tail");
    click(&mut vm, "resolve");
    click(&mut vm, "verify");
}

#[test]
fn embedded_puzzle_source_pauses_and_returns_to_dialogue() {
    let code = concat!(
        include_str!("../../../tests/fixtures/scripts/author_embedded_puzzle.aside"),
        "\nfn opening() { main(); }"
    );
    for leave in [false, true] {
        let mut vm = prepared(code);
        drive(&mut vm, false);
        let intro = vm.reading.view().interaction.unwrap().id();
        for _ in 0..2 {
            vm.reading
                .handle_local_input(vm.reading.root_owner(), InputAction::Advance(intro))
                .unwrap();
        }
        drive(&mut vm, false);
        click(&mut vm, "A");
        super::activities::advance_clock(&mut vm, 0.3, 1);
        drive(&mut vm, false);
        click(&mut vm, "Pause");
        let hint = |vm: &Session| {
            vm.stage().nodes().find(|n| matches!(&n.kind, NodeKind::Text(t) if t.as_ref().starts_with("Match the pattern:"))).unwrap().props.opacity
        };
        let frozen = hint(&vm);
        assert_eq!(
            vm.activities_poll_after(),
            None,
            "paused puzzle does not request frames"
        );
        super::activities::advance_clock(&mut vm, 30., 1);
        drive(&mut vm, false);
        assert_eq!(hint(&vm), frozen);
        drive(&mut vm, false);
        assert_eq!(hint(&vm), frozen);
        assert_eq!(vm.activities_poll_after(), None);
        if leave {
            click(&mut vm, "Leave puzzle");
        } else {
            click(&mut vm, "Resume");
            assert!(vm.activities_poll_after().is_some());
            click(&mut vm, "B");
        }
        let crate::InteractionView::Dialogue(dialogue) = vm.reading.view().interaction.unwrap()
        else {
            panic!("story must resume");
        };
        assert_eq!(
            dialogue.text(),
            if leave {
                "We leave the puzzle for another day."
            } else {
                "The door opens after 2 moves."
            }
        );
        assert!(
            vm.stage()
                .nodes()
                .all(|n| !matches!(n.kind, NodeKind::Button { .. })),
            "component tree retired"
        );
        assert_eq!(
            vm.activities_poll_after(),
            None,
            "clock and animation retired with the component"
        );
    }
}
