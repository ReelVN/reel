use super::*;

use reel_ui::stage::{NodeKind, NodeLink};

#[test]
fn protected_reveal_consumes_input_and_preserves_its_timing() {
    use std::time::Duration;

    let code = r#"
    fn opening() {
        let a = character("A");
        a(rich("[speed=10]A[pause=1]B[/speed]"), reveal_skippable: false);
        say([a.line("C"), a.line(rich("D[pause=1]"))], reveal_skippable: false);
        narrator("E", reveal_skippable: false);
        narrator("default");
    }
    "#;

    let mut vm = models::prepared(code);
    models::drive(&mut vm, true);
    let id = vm.reading.view().interaction.unwrap().id();
    let owner = vm.reading.root_owner();
    vm.reading
        .advance_reveal(owner, id, Duration::from_millis(100), 10.)
        .unwrap();
    assert_eq!(
        vm.reading
            .handle_local_input(owner, InputAction::Advance(id))
            .unwrap(),
        crate::InputOutcome::Pending
    );
    let Some(crate::InteractionView::Dialogue(d)) = vm.reading.view().interaction else {
        panic!()
    };
    assert_eq!(d.reveal().revealed_count, 1);
    assert!(!d.reveal_skippable());

    let vm = &mut vm;
    for expected in ["A", "C", "E"] {
        models::drive(vm, true);
        let owner = vm.reading.root_owner();
        let Some(crate::InteractionView::Dialogue(d)) = vm.reading.view().interaction else {
            panic!()
        };
        assert!(d.text().starts_with(expected));
        assert!(!d.reveal_skippable());
        let id = d.id();
        assert_eq!(
            vm.reading
                .handle_local_input(owner, InputAction::Advance(id))
                .unwrap(),
            crate::InputOutcome::Pending
        );
        // Completing characters alone cannot skip the rich tail pause.
        vm.reading
            .advance_reveal(owner, id, Duration::from_millis(100), 10.)
            .unwrap();
        if expected == "C" {
            assert_eq!(
                vm.reading
                    .handle_local_input(owner, InputAction::Advance(id))
                    .unwrap(),
                crate::InputOutcome::Pending
            );
        }
        vm.reading
            .advance_reveal(owner, id, Duration::from_secs(2), 10.)
            .unwrap();
        assert_eq!(
            vm.reading
                .handle_local_input(owner, InputAction::Advance(id))
                .unwrap(),
            crate::InputOutcome::Completed
        );
    }
    models::drive(vm, true);
    let Some(crate::InteractionView::Dialogue(d)) = vm.reading.view().interaction else {
        panic!()
    };
    assert!(d.reveal_skippable());
    let id = d.id();
    assert_eq!(
        vm.reading
            .handle_local_input(vm.reading.root_owner(), InputAction::Advance(id))
            .unwrap(),
        crate::InputOutcome::Revealed
    );
}

#[test]
fn published_rich_nvl_example_retains_styled_lines_and_activates_the_glossary() {
    let code = include_str!("../../../tests/fixtures/scripts/author_rich_text.aside")
        .replace("fn main()", "fn opening()");

    let mut vm = models::prepared(&code);
    for count in 1..=4 {
        models::drive(&mut vm, true);
        assert_eq!(vm.reading.view().history.len(), count);
        let id = vm.reading.view().interaction.unwrap().id();
        vm.reading
            .reveal_more(vm.reading.root_owner(), id, usize::MAX)
            .unwrap();
        vm.sync_narrative().unwrap();
        models::drive(&mut vm, true);
        vm.reading
            .handle_local_input(vm.reading.root_owner(), InputAction::Advance(id))
            .unwrap();
    }
    models::drive(&mut vm, true);
    assert!(vm.has_live_work());
    let node = vm
        .stage()
        .nodes()
        .find(|n| matches!(&n.kind, NodeKind::Text(t) if t.has_links()))
        .unwrap();
    let NodeKind::Text(text) = &node.kind else {
        unreachable!()
    };
    let link = NodeLink {
        node: node.id,
        id: "star-map".into(),
        text: text.clone(),
    };
    assert!(vm.text_link(&link).unwrap());
    models::drive(&mut vm, true);
    assert!(
        vm.stage()
            .nodes()
            .any(|n| matches!(&n.kind, NodeKind::Text(t) if t.contains("记录恒星的位置")))
    );
    assert!(
        vm.reading.view().history[2].lines()[0]
            .content()
            .styled()
            .ruby()
            .len()
            == 1
    );
}
