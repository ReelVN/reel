use super::*;
use aside_vm::snapshot::SnapshotBudget;
fn restore(session: &Session, vm: &mut SessionVm) -> (Session, SessionVm) {
    let program = vm.vm.program().clone();
    let mut capture = vm.snapshot_begin(session).unwrap();
    while !capture.step(SnapshotBudget { units: 1 }).unwrap().complete {}
    let mut image =
        snapshot::SessionSnapshot::decode(&capture.finish().unwrap().encode().unwrap()).unwrap();
    let mut restore = SessionVm::restore_begin(
        &mut image,
        program,
        VmLimits::default(),
        SessionIdentity {
            session_id: SessionId(42),
            epoch: Epoch(21),
        },
        crate::ReadProgress::default(),
        None,
        None,
    )
    .unwrap();
    while !restore.step(SnapshotBudget { units: 1 }).unwrap().complete {}
    restore.finish().unwrap()
}
fn props(vm: &mut SessionVm, session: &Session) -> (Option<f64>, usize, f64) {
    vm.sync_stage(session).unwrap();
    let p = &vm.stage().node(vm.stage().root().unwrap()).unwrap().props;
    (p.reveal_fade, p.reveal_fade_from, p.reveal_fade_step)
}
fn advance(vm: &mut SessionVm, session: &mut Session) {
    let id = session.view().interaction.unwrap().id();
    for _ in 0..2 {
        session
            .handle_local_input(session.root_owner(), InputAction::Advance(id))
            .unwrap();
    }
    models::drive(vm, session, false);
}
#[test]
fn text_fade_scalar_source_asb_binding_tween_cancel_and_snapshot() {
    let code = r##"fn dynamic(value) {value} fn opening() {
        let state=model({step:0.25});
        let node=text("雪AB",reveal_fade:0,reveal_fade_from:3,reveal_fade_step:bind(state.step),
            text_shadow_x:-1,text_shadow_y:2,text_shadow_color:"#123456");
        stage.replace(node);
        let mut rejected=0;
        try {node.reveal_fade=dynamic("bad");}catch error{rejected+=1;}
        try {node.reveal_fade_step=-1;}catch error{rejected+=1;}
        try {node.reveal_fade_from=-1;}catch error{rejected+=1;}
        try {let _ = text("雪",reveal_fade_from:1);}catch error{rejected+=1;}
        if rejected!=4 {throw "fade input contract";}
        let moving=tween(node,reveal_fade:1,reveal_fade_step:0.5,duration:2).run();
        narrator("moving");
        moving.stop();
        if await moving!="Stopped" || node.reveal_fade!=0.5 {throw "fade stop must preserve progress";}
        narrator("stopped");
        node.reveal_fade=null;
        narrator("disabled");
    }"##;
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(code, encoded);
        models::drive(&mut vm, &mut session, false);
        activities::advance_clock(&mut vm, &session, 1., 64);
        assert_eq!(props(&mut vm, &session), (Some(0.5), 3, 0.375));
        (session, vm) = restore(&session, &mut vm);
        assert_eq!(props(&mut vm, &session), (Some(0.5), 3, 0.375));
        let p = &vm.stage().node(vm.stage().root().unwrap()).unwrap().props;
        assert_eq!(
            (p.text_shadow_x, p.text_shadow_y, p.text_shadow_color),
            (-1., 2., [0x12, 0x34, 0x56, 255])
        );
        advance(&mut vm, &mut session);
        activities::advance_clock(&mut vm, &session, 5., 64);
        assert_eq!(props(&mut vm, &session), (Some(0.5), 3, 0.375));
        advance(&mut vm, &mut session);
        assert_eq!(props(&mut vm, &session), (None, 3, 0.375));
    }
}

#[test]
fn text_fade_origin_is_not_an_animation_target() {
    assert!(
        source::compile_story(
            "fn opening(){let node=text(\"x\");let _ = tween(node,reveal_fade_from:0,duration:1);}",
            "invalid",
            1,
            "opening"
        )
        .is_err()
    );
}

#[test]
fn text_fade_ranges_source_asb_validation_activity_and_snapshot() {
    let code = r##"fn opening() {
        let driver=stack(width:0,height:0);
        let state=model({enabled:true});
        let inputs=text("雪AB");
        let node=text("雪AB", reveal:3, reveal_fades:derive(|| if state.enabled { [
            {from:0,to:3,progress:driver.x,step:0},
            {from:3,to:5,progress:driver.y,step:0.5}
        ] } else { null }));
        stage.replace(node);
        let mut rejected=0;
        try {inputs.reveal_fades=[{from:0,to:1,progress:0,step:-1}];}catch error{rejected+=1;}
        try {inputs.reveal_fades=[{from:1,to:0,progress:0,step:0}];}catch error{rejected+=1;}
        try {inputs.reveal_fades=[{from:0,to:0,progress:"bad",step:0}];}catch error{rejected+=1;}
        try {inputs.reveal_fades=[{from:0,to:0,progress:0,other:0}];}catch error{rejected+=1;}
        let many=[];
        for i in 0..33 {many.append({from:0,to:0,progress:0,step:0});}
        try {inputs.reveal_fades=many;}catch error{rejected+=1;}
        try {let _=text("雪",reveal_fades:[{from:1,to:3,progress:0,step:0}]);}catch error{rejected+=1;}
        try {let _=text("雪",reveal_fades:[{from:0,to:4,progress:0,step:0}]);}catch error{rejected+=1;}
        if rejected!=7 {throw "range validation contract";}
        let moving=tween(driver,x:1,y:2,duration:2).run();
        narrator("moving");
        moving.pause();
        narrator("paused");
        moving.resume();
        narrator("resumed");
        moving.stop();
        let terminal=await moving;
        if terminal!="Stopped" {throw "range driver terminal contract";}
        state.enabled=false;
        narrator("cleared");
    }"##;
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(code, encoded);
        models::drive(&mut vm, &mut session, false);
        activities::advance_clock(&mut vm, &session, 0.5, 64);
        models::drive(&mut vm, &mut session, false);
        vm.sync_stage(&session).unwrap();
        let root = vm.stage().root().unwrap();
        let initial = vm.stage().node(root).unwrap().props.reveal_fades.clone();
        assert_eq!(initial.len(), 2);
        assert_eq!((initial[0].progress, initial[1].progress), (0.25, 0.5));
        assert_eq!(vm.stage().node(root).unwrap().props.reveal, Some(3));
        (session, vm) = restore(&session, &mut vm);
        vm.sync_stage(&session).unwrap();
        let root = vm.stage().root().unwrap();
        assert_eq!(vm.stage().node(root).unwrap().props.reveal_fades, initial);
        advance(&mut vm, &mut session);
        activities::advance_clock(&mut vm, &session, 1.0, 64);
        models::drive(&mut vm, &mut session, false);
        vm.sync_stage(&session).unwrap();
        assert_eq!(vm.stage().node(root).unwrap().props.reveal_fades, initial);
        advance(&mut vm, &mut session);
        activities::advance_clock(&mut vm, &session, 1.5, 64);
        models::drive(&mut vm, &mut session, false);
        vm.sync_stage(&session).unwrap();
        let ranges = &vm.stage().node(root).unwrap().props.reveal_fades;
        assert_eq!((ranges[0].progress, ranges[1].progress), (0.5, 1.0));
        advance(&mut vm, &mut session);
        vm.sync_stage(&session).unwrap();
        assert!(vm.stage().node(root).unwrap().props.reveal_fades.is_empty());
    }
}

#[test]
fn interaction_feedback_waits_for_text_and_fade_ranges_to_settle() {
    use reel_ui::{
        stage::{
            ControlValue, InteractionState, NodeChange, NodeEvent, NodeInteraction, NodeKind,
            NodeText,
        },
        widgets::{SliderRange, TextInputEvent},
    };

    let code = r#"fn opening() {
        let state = model({enabled: true});
        let label = text("wide", reveal_fades: derive(|| if state.enabled {
            [{from: 0, to: 4, progress: 0.5, step: 0}]
        } else { [] }));
        let control = button("toggle", on_click: || {
            state.enabled = !state.enabled;
            label.value = "";
        });
        let range = slider(value: 0, min: 0, max: 1, on_change: || { control.y = 9; });
        let editor = text_input(value: "input", on_submit: || { control.x = 7; });
        stage.replace(column { label; control; range; editor; });
        narrator("ready");
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(code, encoded);
        models::drive(&mut vm, &mut session, false);
        let label = vm
            .stage()
            .nodes()
            .find(|node| node.kind == NodeKind::Text("wide".into()))
            .unwrap()
            .id;
        let control = vm
            .stage()
            .nodes()
            .find(|node| matches!(node.kind, NodeKind::Button { .. }))
            .unwrap()
            .id;
        let label_value = vm.stage.value(vm.vm.heap(), label).unwrap();
        let range = vm
            .stage()
            .nodes()
            .find(|node| matches!(node.kind, NodeKind::Slider { .. }))
            .unwrap()
            .id;
        let editor = vm
            .stage()
            .nodes()
            .find(|node| matches!(node.kind, NodeKind::TextInput { .. }))
            .unwrap()
            .id;
        assert!(vm.click(&mut session, control).unwrap());

        // Stop between the ordinary text write and its queued derived-range update.
        let mut reached_pending_text = false;
        for _ in 0..1000 {
            match vm
                .step(
                    &mut session,
                    SessionBudget::RetryMinimum(SliceBudget {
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
                SessionStep::Vm(RunOutcome::Fault(fault)) => {
                    panic!("callback fault: {:?}", vm.vm.delivery_fault(fault).unwrap());
                }
                _ => {}
            }
            let value = vm
                .vm
                .heap()
                .host_property(aside_vm::PropertyId {
                    host: label_value,
                    field: stage::appearance::TextField::Value.index() as u32,
                })
                .unwrap();
            if text::read_string(vm.vm.heap(), value, 32)
                .unwrap()
                .is_empty()
            {
                reached_pending_text = true;
                break;
            }
        }
        assert!(reached_pending_text);
        assert!(vm.vm.heap().derived_pending());

        assert!(
            vm.interactions(
                &mut session,
                &[NodeEvent::Interaction(NodeInteraction {
                    node: control,
                    state: InteractionState {
                        hover: true,
                        ..Default::default()
                    },
                })],
            )
            .expect("input feedback must not project text with stale ranges")
        );
        assert!(
            vm.change(
                &mut session,
                &NodeChange {
                    node: range,
                    value: ControlValue::Number(0.5),
                    range: Some(SliderRange::new(0., 1., None).unwrap()),
                },
            )
            .expect("control changes must wait for the same stage batch")
        );
        assert!(
            vm.text_input(
                &mut session,
                &NodeText {
                    node: editor,
                    event: TextInputEvent::Submitted {
                        value: "input".into(),
                        replay: None,
                    },
                },
            )
            .expect("editor input must wait for the same stage batch")
        );
        assert_eq!(
            vm.stage().node(label).unwrap().kind,
            NodeKind::Text("wide".into())
        );
        assert_eq!(vm.stage().node(label).unwrap().props.reveal_fades.len(), 1);
        models::drive(&mut vm, &mut session, false);
        assert_eq!(
            vm.stage().node(label).unwrap().kind,
            NodeKind::Text("".into())
        );
        assert!(
            vm.stage()
                .node(label)
                .unwrap()
                .props
                .reveal_fades
                .is_empty()
        );
        let control_props = &vm.stage().node(control).unwrap().props;
        assert_eq!((control_props.x, control_props.y), (7., 9.));

        // Enabling the original range over an empty final text must still fail.
        assert!(vm.click(&mut session, control).unwrap());
        let mut rejected_final_range = false;
        for _ in 0..1000 {
            match vm.step(
                &mut session,
                SessionBudget::RetryMinimum(SliceBudget {
                    instructions: 1,
                    ..Default::default()
                }),
                || 0,
            ) {
                Err(error) => {
                    assert!(error.to_string().contains(
                        "reveal_fades bounds must be UTF-8 byte boundaries within the plain text"
                    ));
                    rejected_final_range = true;
                    break;
                }
                Ok(SessionStep::Vm(RunOutcome::HostCall(ticket))) => {
                    vm.dispatch(&mut session, ticket, "en", NativeBudget::Exact(32))
                        .unwrap();
                }
                Ok(SessionStep::Vm(RunOutcome::Fault(fault))) => {
                    panic!("callback fault: {:?}", vm.vm.delivery_fault(fault).unwrap());
                }
                _ => {}
            }
        }
        assert!(rejected_final_range);
    }
}

#[test]
fn manual_advance_request_source_asb_append_playback_and_snapshot() {
    let code = r#"fn opening() {
        let d=game.dialogue();
        let speech=narrator("Initial text",wait:false);
        await when(||d.advance_requested);
        if !d.lines[0].advance_requested {throw "line request missing";}
        speech.append(" continuation",wait:false);
        if d.advance_requested || d.lines[0].advance_requested {throw "append retained request";}
        await when(||d.advance_requested);
        narrator("New group",wait:false);
        if d.advance_requested {throw "new group root retained request";}
        if d.lines[d.lines.len()-1].advance_requested {throw "new group line retained request";}
        stage.replace(stack(x:123));
        await completion();
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(code, encoded);
        models::drive(&mut vm, &mut session, false);
        let id = session.view().interaction.unwrap().id();
        assert_eq!(
            session
                .handle_local_input(session.root_owner(), InputAction::Advance(id))
                .unwrap(),
            crate::InputOutcome::Revealed
        );
        assert!(
            matches!(session.view().interaction,Some(crate::InteractionView::Dialogue(d)) if d.advance_requested())
        );
        (session, vm) = restore(&session, &mut vm);
        models::drive(&mut vm, &mut session, false);
        let id = session.view().interaction.unwrap().id();
        assert!(
            matches!(session.view().interaction,Some(crate::InteractionView::Dialogue(d)) if !d.advance_requested())
        );
        assert_eq!(
            session
                .handle_playback_input(session.root_owner(), InputAction::Advance(id))
                .unwrap(),
            crate::InputOutcome::Revealed
        );
        models::drive(&mut vm, &mut session, false);
        assert!(
            matches!(session.view().interaction,Some(crate::InteractionView::Dialogue(d)) if !d.advance_requested())
        );
        assert_eq!(
            session
                .handle_local_input(session.root_owner(), InputAction::Advance(id))
                .unwrap(),
            crate::InputOutcome::Pending
        );
        models::drive(&mut vm, &mut session, false);
        vm.sync_stage(&session).unwrap();
        assert_eq!(
            vm.stage().node(vm.stage().root().unwrap()).unwrap().props.x,
            123.
        );
    }
}

#[test]
fn manual_advance_request_protected_reveal_waits_for_ready() {
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(
            r#"fn opening(){narrator("Protected",wait:false,reveal_skippable:false);await completion();}"#,
            encoded,
        );
        models::drive(&mut vm, &mut session, false);
        let id = session.view().interaction.unwrap().id();
        assert_eq!(
            session
                .handle_local_input(session.root_owner(), InputAction::Advance(id))
                .unwrap(),
            crate::InputOutcome::Pending
        );
        assert!(
            matches!(session.view().interaction,Some(crate::InteractionView::Dialogue(d)) if !d.advance_requested())
        );
        session
            .advance_reveal(
                session.root_owner(),
                id,
                std::time::Duration::from_secs(10),
                30.,
            )
            .unwrap();
        assert!(
            matches!(session.view().interaction,Some(crate::InteractionView::Dialogue(d)) if !d.advance_requested())
        );
        assert_eq!(
            session
                .handle_local_input(session.root_owner(), InputAction::Advance(id))
                .unwrap(),
            crate::InputOutcome::Pending
        );
        assert!(
            matches!(session.view().interaction,Some(crate::InteractionView::Dialogue(d)) if d.advance_requested())
        );
    }
}
