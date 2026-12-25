use super::*;

fn marker(vm: &Session, label: &str) -> f64 {
    vm.stage()
        .nodes()
        .find_map(|node| match &node.kind {
            reel_ui::stage::NodeKind::Text(value) if value.as_ref() == label => Some(node.props.x),
            _ => None,
        })
        .unwrap()
}

#[test]
fn clock_next_pause_resume_and_stop_settle_waits() {
    let mut vm = models::prepared(
        r#"
            fn opening() {
                let root=stack();stage.replace(root);
                let position=root.add(text("position"));
                let cancelled=root.add(text("cancelled"));
                let timer=clock(interval:0.1,owner:root);
                spawn(||{try {loop {position.x=timer.next();}} catch error {cancelled.x=1;}},owner:root);
                root.add(button("pause",on_click:||timer.pause()));
                root.add(button("resume",on_click:||timer.resume()));
                root.add(button("stop",on_click:||timer.stop()));
                narrator("running");
            }
        "#,
    );
    models::drive(&mut vm, false);
    let click = |label: &str, vm: &mut Session| {
        let id = vm
            .stage()
            .nodes()
            .find_map(|node| match &node.kind {
                reel_ui::stage::NodeKind::Button {
                    label: Some(caption),
                    ..
                } if caption == label => Some(node.id),
                _ => None,
            })
            .unwrap();
        vm.click(id).unwrap();
        models::drive(vm, false);
    };
    activities::advance_clock(&mut vm, 0.2, 64);
    models::drive(&mut vm, false);
    assert_eq!(marker(&vm, "position"), 2.);
    click("pause", &mut vm);
    activities::advance_clock(&mut vm, 3., 64);
    models::drive(&mut vm, false);
    assert_eq!(marker(&vm, "position"), 2.);
    click("resume", &mut vm);
    activities::advance_clock(&mut vm, 3.1, 64);
    models::drive(&mut vm, false);
    assert_eq!(marker(&vm, "position"), 3.);
    click("stop", &mut vm);
    assert_eq!(marker(&vm, "cancelled"), 1.);
    assert!(!vm.activities_need_time());
}
