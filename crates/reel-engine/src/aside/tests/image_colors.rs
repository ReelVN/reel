use super::*;
use reel_ui::{frame::ImageColorAdjustment, stage::NodeKind};

fn adjustment(vm: &SessionVm, image: bool) -> ImageColorAdjustment {
    vm.stage()
        .nodes()
        .find_map(|node| {
            if let NodeKind::Image {
                source, adjustment, ..
            } = &node.kind
                && (source.key() == "still.png") == image
            {
                return Some(*adjustment);
            }
            None
        })
        .unwrap()
}

fn drive(vm: &mut SessionVm, session: &mut Session) {
    for _ in 0..10000 {
        let step = vm
            .step(
                session,
                SessionBudget::RetryMinimum(SliceBudget {
                    instructions: 7,
                    ..Default::default()
                }),
                || 0,
            )
            .unwrap();
        match step {
            SessionStep::Vm(RunOutcome::HostCall(ticket)) => {
                // Configuration validates its complete property table atomically.
                let result = vm.dispatch(session, ticket, "en", NativeBudget::RetryMinimum(1));
                if let Err(error) = result {
                    vm.reject_native(session, ticket, error).unwrap();
                }
                collect(vm);
            }
            SessionStep::Vm(RunOutcome::Fault(id)) => {
                panic!("color fault: {:?}", vm.vm.delivery_fault(id))
            }
            SessionStep::Idle | SessionStep::Vm(RunOutcome::Waiting(_))
                if !vm.has_runnable_tasks() && !vm.activities_pending() =>
            {
                vm.sync_stage(session).unwrap();
                return;
            }
            _ => {}
        }
    }
    panic!("color fixture did not settle");
}

#[test]
fn invalid_dynamic_image_fit_reports_choices_and_preserves_the_property() {
    let code = r#"use std::core;
    fn dynamic(value) { value }
    fn opening() {
        let card = image("still.png", fit: "cover");
        let mut rejected = false;
        try { card.fit = dynamic("fill"); } catch error {
            if error.details != "image fit requires contain, cover or stretch"
                || core.error_info().code != "Type" { throw; }
            rejected = true;
        }
        if !rejected || card.fit != "cover" { throw "invalid image fit changed the node"; }
        card.fit = "stretch";
        if card.fit != "stretch" { throw "valid image fit was rejected"; }
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(code, encoded);
        models::drive(&mut vm, &mut session, true);
    }
}

#[test]
fn layered_images_use_shared_image_defaults_and_keep_slots_across_updates() {
    use reel_ui::kurbo::Rect;
    let code = r#"fn opening() {
        let state=model({changed:false});
        let portrait=layered_image(derive(|| if state.changed {
            [{source:"still.png",x:12,width:80,height:90,saturation:0.5,
              brightness:[2,0.5,1],color_offset:0.1,source_rect:(4,5,16,32),sampling:"nearest"}]
        } else {
            [{source:"still.png",x:7,width:80,height:90}]
        }),x:23);
        stage.replace(portrait);
        narrator("defaults");
        state.changed=true;
        narrator("custom fields");
        state.changed=false;
        narrator("defaults");
    }"#;
    let image = |vm: &SessionVm| {
        vm.stage().nodes().find(|node|matches!(&node.kind,NodeKind::Image {source,..} if source.key()=="still.png")).unwrap().clone()
    };
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(code, encoded);
        drive(&mut vm, &mut session);
        let initial = image(&vm);
        let NodeKind::Image {
            adjustment,
            source_rect,
            sampling,
            ..
        } = initial.kind
        else {
            unreachable!()
        };
        assert_eq!(adjustment, ImageColorAdjustment::default());
        assert_eq!(source_rect, None);
        assert_eq!(sampling, reel_ui::peniko::ImageQuality::Medium);
        assert_eq!(initial.props.x, 7.);
        assert_eq!(initial.props.width, Some(80.));
        let initial_id = initial.id;
        for changed in [true, false] {
            let id = session.view().interaction.unwrap().id();
            for _ in 0..2 {
                session
                    .handle_local_input(session.root_owner(), InputAction::Advance(id))
                    .unwrap();
            }
            drive(&mut vm, &mut session);
            let current = image(&vm);
            assert_eq!(current.id, initial_id);
            let NodeKind::Image {
                adjustment,
                source_rect,
                sampling,
                ..
            } = current.kind
            else {
                unreachable!()
            };
            assert_eq!(
                sampling,
                if changed {
                    reel_ui::peniko::ImageQuality::Low
                } else {
                    reel_ui::peniko::ImageQuality::Medium
                }
            );
            if changed {
                assert_eq!(current.props.x, 12.);
                assert_eq!(source_rect, Some(Rect::new(4., 5., 20., 37.)));
                assert_eq!(
                    adjustment,
                    ImageColorAdjustment {
                        saturation: 0.5,
                        gain: [2., 0.5, 1.],
                        offset: [0.1; 3]
                    }
                );
            } else {
                assert_eq!(current.props.x, 7.);
                assert_eq!(source_rect, None);
                assert_eq!(adjustment, ImageColorAdjustment::default());
            }
        }
    }
}

#[test]
fn layered_color_tracks_each_field_across_equal_overrides_and_slot_reuse() {
    let code = r#"fn opening() {
        let state = model({sat: 0.5, face: {source: "face.png"}});
        let body = {source: "still.png"};
        let portrait: LayeredImageNode = layered_image([body, bind(state.face)], 0, 23, 17,
            saturation: bind(state.sat), brightness: (1, 0.5, 1), color_offset: 0.1);
        if portrait.x != 23 || portrait.y != 17 { throw "positional arguments shifted"; }
        stage.replace(portrait);
        narrator("inherited");
        state.face = {source: "face.png", saturation: 0.5};
        narrator("override equals current value");
        state.sat = 0;
        portrait.with(brightness: 0.75, color_offset: [0.25, 0, -0.25], x: 19);
        narrator("local saturation only");
        state.face = null;
        portrait.saturation = 0.25;
        state.face = {source: "face.png"};
        narrator("inherited again");
        state.sat = 1;
        let mut rejected = 0;
        try { portrait.with(saturation: 0, brightness: [1, -1, 1]); } catch err { rejected += 1; }
        try { portrait.color_offset = [0, 1]; } catch err { rejected += 1; }
        try { let empty = layered_image([], saturation: -1); } catch err { rejected += 1; }
        if rejected != 3 || state.sat != 1 || portrait.x != 19 || body.has_own("saturation") {
            throw "invalid color, position or descriptor mutation";
        }
        narrator("binding still connected");
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(code, encoded);
        let mut ids = None;
        for (step, (body_sat, face_sat)) in
            [(0.5, 0.5), (0.5, 0.5), (0., 0.5), (0.25, 0.25), (1., 1.)]
                .into_iter()
                .enumerate()
        {
            if step > 0 {
                let id = session.view().interaction.unwrap().id();
                for _ in 0..2 {
                    session
                        .handle_local_input(session.root_owner(), InputAction::Advance(id))
                        .unwrap();
                }
            }
            drive(&mut vm, &mut session);
            let current = vm
                .stage()
                .nodes()
                .filter(|n| matches!(n.kind, NodeKind::Image { .. }))
                .map(|n| n.id)
                .collect::<Vec<_>>();
            assert_eq!(current.len(), 2);
            assert_eq!(ids.get_or_insert_with(|| current.clone()), &current);
            for (body, saturation) in [(true, body_sat), (false, face_sat)] {
                let color = adjustment(&vm, body);
                assert_eq!(color.saturation, saturation, "step {step}, body={body}");
                assert_eq!(color.gain, if step < 2 { [1., 0.5, 1.] } else { [0.75; 3] });
                assert_eq!(
                    color.offset,
                    if step < 2 {
                        [0.1; 3]
                    } else {
                        [0.25, 0., -0.25]
                    }
                );
            }
        }
    }
}

#[test]
fn layered_image_observes_slot_bindings_and_in_place_descriptor_edits() {
    let code = r#"fn opening() {
        let body = model({source:"body.png", x:7});
        let face_x = bind(body.x, scale: 2, offset: 3);
        let pose = model({face: null});
        stage.replace(layered_image([body, bind(pose.face)]));
        narrator("body");
        pose.face = {source:"face.png", x:face_x};
        narrator("smile");
        body.x = 19;
        narrator("move body");
        pose.face = null;
        narrator("hide");
        pose.face = {source:"face.png", x:face_x};
        narrator("show");
    }"#;
    let (mut session, mut vm) = models::prepared(code, true);
    let mut ids = None;
    for (index, (x, visible)) in [
        (7., None),
        (7., Some(true)),
        (19., Some(true)),
        (19., Some(false)),
        (19., Some(true)),
    ]
    .into_iter()
    .enumerate()
    {
        if index != 0 {
            let current = session.view().interaction.unwrap().id();
            for _ in 0..2 {
                session
                    .handle_local_input(session.root_owner(), InputAction::Advance(current))
                    .unwrap();
            }
        }
        drive(&mut vm, &mut session);
        let find = |key| {
            vm.stage().nodes().find(
                |node| matches!(&node.kind, NodeKind::Image { source, .. } if source.key() == key),
            )
        };
        let body = find("body.png").unwrap();
        let face = find("face.png");
        assert_eq!(body.props.x, x);
        assert_eq!(face.map(|n| n.props.visible), visible);
        if let Some(face) = face {
            assert_eq!(face.props.x, x * 2. + 3.);
            assert_eq!(*ids.get_or_insert((body.id, face.id)), (body.id, face.id));
        }
    }
}

#[test]
fn image_colors_validate_atomically_and_bind_for_images_and_video() {
    let code = r#"fn opening() {
        let state=model({saturation:0.5});
        let p=image("still.png"); let v=video("movie.mp4");
        if p.saturation!=1 || p.brightness!=1 || p.color_offset!=0 || v.saturation!=1 {
            throw "color defaults";
        }
        p.with(saturation:bind(state.saturation),brightness:[2,0.5,1],color_offset:(0.1,-0.2,0.3));
        v.with(saturation:0,brightness:0.25,color_offset:[0,0.2,0]);
        let mut errors=0;
        try {p.saturation=-1;} catch error {errors+=1;}
        try {p.saturation=-1e-100;} catch error {errors+=1;}
        try {p.brightness=[1,-1,1];} catch error {errors+=1;}
        try {p.brightness=[1,2];} catch error {errors+=1;}
        try {p.color_offset=1e100;} catch error {errors+=1;}
        try {v.saturation=1e100;} catch error {errors+=1;}
        try {p.with(brightness:3,saturation:-1);} catch error {errors+=1;}
        if errors!=7 || p.brightness[0]!=2 || state.saturation!=0.5 || v.saturation!=0 {
            throw "failed colors changed previous values";
        }
        stage.replace(row(){p;v;});
        narrator("before update");
        state.saturation=0;
        p.with(brightness:1,color_offset:0);
        v.saturation=2;
        narrator("after update");
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(code, encoded);
        drive(&mut vm, &mut session);
        assert_eq!(
            adjustment(&vm, true),
            ImageColorAdjustment {
                saturation: 0.5,
                gain: [2., 0.5, 1.],
                offset: [0.1, -0.2, 0.3]
            }
        );
        assert_eq!(
            adjustment(&vm, false),
            ImageColorAdjustment {
                saturation: 0.,
                gain: [0.25; 3],
                offset: [0., 0.2, 0.]
            }
        );
        let id = session.view().interaction.unwrap().id();
        for _ in 0..2 {
            session
                .handle_local_input(session.root_owner(), InputAction::Advance(id))
                .unwrap();
        }
        drive(&mut vm, &mut session);
        assert_eq!(
            adjustment(&vm, true),
            ImageColorAdjustment {
                saturation: 0.,
                ..Default::default()
            }
        );
        assert_eq!(adjustment(&vm, false).saturation, 2.);
    }
}

#[test]
fn image_source_rect_binds_and_validates_from_source_and_asb() {
    use reel_ui::kurbo::Rect;
    let code = r#"fn opening() {
        let frames=[(0,0,64,64),(64,0,64,64)];
        let state=model({frame:0});
        let p=image("still.png",source_rect:derive(||frames[state.frame]),width:80,height:90);
        let v=video("movie.mp4",source_rect:(-2,1,1,2));
        let mut errors=0;
        try {p.source_rect=(0,0,0,64);} catch error {errors+=1;}
        try {p.source_rect=(0,0,-1,64);} catch error {errors+=1;}
        try {p.source_rect=(0,0,1e100,64);} catch error {errors+=1;}
        try {p.source_rect=(0,0,1e-100,64);} catch error {errors+=1;}
        try {v.source_rect=(0,0,64,-1);} catch error {errors+=1;}
        if errors!=5 || p.source_rect[2]!=64 || v.source_rect[0]!=-2 {throw "invalid source window committed";}
        stage.replace(row(){p;v;});
        narrator("before");
        state.frame=1; v.source_rect=null;
        narrator("after");
    }"#;
    fn rectangles(vm: &SessionVm) -> Vec<Option<Rect>> {
        vm.stage()
            .nodes()
            .filter_map(|n| match &n.kind {
                NodeKind::Image { source_rect, .. } => Some(*source_rect),
                _ => None,
            })
            .collect()
    }
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(code, encoded);
        drive(&mut vm, &mut session);
        let expected = vec![
            Some(Rect::new(0., 0., 64., 64.)),
            Some(Rect::new(-2., 1., -1., 3.)),
        ];
        assert_eq!(rectangles(&vm), expected);
        let identities = vm.stage().nodes().map(|n| n.id).collect::<Vec<_>>();
        let id = session.view().interaction.unwrap().id();
        for _ in 0..2 {
            session
                .handle_local_input(session.root_owner(), InputAction::Advance(id))
                .unwrap();
        }
        drive(&mut vm, &mut session);
        assert_eq!(
            rectangles(&vm),
            vec![Some(Rect::new(64., 0., 128., 64.)), None]
        );
        assert_eq!(
            vm.stage().nodes().map(|n| n.id).collect::<Vec<_>>(),
            identities
        );
    }
}
