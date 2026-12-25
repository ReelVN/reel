use super::*;
use reel_ui::stage::NodeKind;

fn shown(vm: &Session) -> String {
    vm.stage()
        .nodes()
        .find_map(|node| {
            if node.props.visible
                && let NodeKind::Image { source, .. } = &node.kind
            {
                return Some(source.key().to_owned());
            }
            None
        })
        .unwrap()
}

#[test]
fn frame_animation_waits_for_presentation_and_preserves_pause_and_retirement() {
    let code = r#"fn opening() {
        let frames=["frame-a.png","frame-b.png"];
        let owner=stack(width:64,height:64);
        let timer=clock(interval:0.125,paused:true,owner:owner);
        owner.add(image(source:derive(||frames[timer.ticks%frames.len()]),width:64,height:64));
        stage.replace(owner);
        await stage.presented(owner:owner);timer.resume();
        narrator("started");timer.pause();narrator("paused");
        timer.resume();narrator("resumed");timer.stop();narrator("stopped");
        let retiring=clock(interval:0.125,owner:owner);owner.remove();
        let mut cancelled=false;try {await retiring;}catch error {cancelled=true;}
        if !cancelled {throw "clock owner survived retirement";}
        narrator("done");
    }"#;
    let mut vm = models::prepared(code);
    models::drive(&mut vm, false);
    let node = vm
        .stage()
        .nodes()
        .find(|n| matches!(n.kind, NodeKind::Image { .. }))
        .unwrap()
        .id;
    activities::advance_clock(&mut vm, 5., 1);
    models::drive(&mut vm, false);
    assert_eq!(shown(&vm), "frame-a.png");
    assert!(!vm.activities_need_time());
    vm.accept_presentation(vm.presentation_request()).unwrap();
    models::drive(&mut vm, false);
    activities::advance_clock(&mut vm, 5.375, 1);
    models::drive(&mut vm, false);
    assert_eq!(shown(&vm), "frame-b.png");
    assert!(
        vm.stage().node(node).is_some(),
        "the image node must retain its identity"
    );
    models::advance_dialogue(&mut vm);
    assert!(!vm.activities_need_time());
    activities::advance_clock(&mut vm, 50., 1);
    models::drive(&mut vm, false);
    assert_eq!(shown(&vm), "frame-b.png");
    models::advance_dialogue(&mut vm);
    activities::advance_clock(&mut vm, 50.125, 1);
    models::drive(&mut vm, false);
    assert_eq!(shown(&vm), "frame-a.png");
    models::advance_dialogue(&mut vm);
    activities::advance_clock(&mut vm, 100., 1);
    models::drive(&mut vm, false);
    assert_eq!(shown(&vm), "frame-a.png");
    models::advance_dialogue(&mut vm);
    assert!(
        matches!(vm.reading.view().interaction,Some(crate::InteractionView::Dialogue(d)) if d.text()=="done")
    );
    assert!(!vm.activities_need_time());
}
