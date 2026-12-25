use super::*;

fn panel(vm: &Session) -> &reel_ui::stage::StageNode {
    vm.stage()
        .nodes()
        .find(|node| node.kind == NodeKind::Text("offset".into()))
        .unwrap()
}

#[test]
fn scope_offset_motion_is_independent_and_exit_exposes_continuing_base_motion() {
    let source = r#"fn opening() {
        let panel=text("offset",x:0);stage.replace(panel);
        let moving=tween(panel,x:100,duration:10).run();
        scope(body: |s| {
            let shake=s.offset(panel,x:10,y:-3);
            let shaking=tween(shake,x:30,duration:10).run();
            narrator("both moving");
            if panel.x!=50 || shake.x!=20 {throw "independent motion";}
        });
        narrator("base moving");
        moving.finish();await moving;
        narrator("base finished");
    }"#;

    let mut vm = prepared(source);
    drive(&mut vm, false);
    super::super::activities::advance_clock(&mut vm, 2., 1);
    vm.sync_stage().unwrap();
    assert_eq!((panel(&vm).props.x, panel(&vm).props.y), (34., -3.));
    super::super::activities::advance_clock(&mut vm, 5., 1);
    vm.sync_stage().unwrap();
    assert_eq!((panel(&vm).props.x, panel(&vm).props.y), (70., -3.));
    models::advance_dialogue(&mut vm);
    assert_eq!((panel(&vm).props.x, panel(&vm).props.y), (50., 0.));
    super::super::activities::advance_clock(&mut vm, 8., 1);
    vm.sync_stage().unwrap();
    assert_eq!(panel(&vm).props.x, 80.);
    models::advance_dialogue(&mut vm);
    assert_eq!(panel(&vm).props.x, 100.);
}
