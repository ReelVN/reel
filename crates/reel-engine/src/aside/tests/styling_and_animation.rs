//! Runtime and static-validation tests for 4-side padding, background gradients,
//! box_shadow, pointer_events, and color/image-filter animation.
use super::*;
use reel_ui::stage::{BoxShadow, EdgeInsets, NodeKind, PointerEvents, StageBackground};

fn run_script(code: &str) -> Session {
    let mut vm = models::prepared(code);
    models::drive(&mut vm, false);
    vm.sync_stage().unwrap();
    vm
}

#[test]
fn padding_accepts_scalar_two_tuple_and_four_tuple_and_preserves_property_input_errors() {
    let vm = run_script(
        r##"
        fn opening() {
            let a = stack(padding: 10);
            let b = stack(padding: (8, 16));
            let c = stack(padding: (1, 2, 3, 4));
            stage.replace(column() { a; b; c; });
        }
        "##,
    );
    let root = vm.stage().root().unwrap();
    let children = &vm.stage().node(root).unwrap().children;
    assert_eq!(
        vm.stage().node(children[0]).unwrap().props.padding,
        EdgeInsets::all(10.)
    );
    assert_eq!(
        vm.stage().node(children[1]).unwrap().props.padding,
        EdgeInsets::vh(8., 16.)
    );
    assert_eq!(
        vm.stage().node(children[2]).unwrap().props.padding,
        EdgeInsets::new(1., 2., 3., 4.)
    );

    // Dynamic invalid assignments (array, wrong arity, negative) must preserve PropertyInput.
    let vm = run_script(
        r##"
        fn dynamic(v) { v }
        fn opening() {
            let n = stack();
            let mut bad_arr = false;
            try { n.padding = dynamic([1, 2]); } catch e { bad_arr = true; }
            let mut bad_tri = false;
            try { n.padding = dynamic((1, 2, 3)); } catch e { bad_tri = true; }
            let mut bad_neg = false;
            try { n.padding = dynamic((1, -2)); } catch e { bad_neg = true; }
            if !bad_arr || !bad_tri || !bad_neg {
                throw "expected padding validation errors";
            }
            stage.replace(n);
        }
        "##,
    );
    assert!(vm.stage().root().is_some());
}

#[test]
fn background_accepts_solid_and_linear_gradient_bounds_and_rejects_glyph_space() {
    let vm = run_script(
        r##"
        fn opening() {
            let solid = stack(background: "#112233aa");
            let grad = stack(background: linear_gradient("#1a2433", "#0b0f18", angle: 135));
            let glyph_grad = linear_gradient("#ffffff", "#000000", space: "glyph");
            let mut rejected = false;
            try {
                solid.background = glyph_grad;
            } catch e {
                rejected = true;
            }
            if !rejected {
                throw "expected glyph-space linear_gradient on background to fail";
            }
            stage.replace(column() { solid; grad; });
        }
        "##,
    );
    let root = vm.stage().root().unwrap();
    let children = &vm.stage().node(root).unwrap().children;
    assert_eq!(
        vm.stage().node(children[0]).unwrap().props.background,
        Some(StageBackground::Solid([0x11, 0x22, 0x33, 0xaa]))
    );
    assert_eq!(
        vm.stage().node(children[1]).unwrap().props.background,
        Some(StageBackground::LinearGradient {
            from: [0x1a, 0x24, 0x33, 0xff],
            to: [0x0b, 0x0f, 0x18, 0xff],
            angle: 135.,
        })
    );
}

#[test]
fn box_shadow_constructs_validates_projects_and_works_in_appearance() {
    let vm = run_script(
        r##"
        fn dynamic(v) { v }
        fn opening() {
            let card = stack(
                box_shadow: box_shadow(x: 2, y: 6, blur: 18, color: "#00000080", spread: 3),
                appearance: appearance(
                    hover: { box_shadow: box_shadow(y: 10, blur: 24, color: "#112233cc") },
                ),
            );
            let mut bad = false;
            try {
                card.box_shadow = dynamic("not a shadow");
            } catch e {
                bad = true;
            }
            if !bad {
                throw "expected invalid box_shadow assignment to fail";
            }
            stage.replace(card);
        }
        "##,
    );
    let root = vm.stage().root().unwrap();
    assert_eq!(
        vm.stage().node(root).unwrap().props.box_shadow,
        Some(BoxShadow {
            x: 2.,
            y: 6.,
            blur: 18.,
            color: [0, 0, 0, 0x80],
            spread: 3.,
        })
    );
}

#[test]
fn pointer_events_validates_and_projects_auto_and_none() {
    let vm = run_script(
        r##"
        fn dynamic(v) { v }
        fn opening() {
            let a = stack();
            let b = stack(pointer_events: "none");
            let mut rejected = false;
            try {
                a.pointer_events = dynamic("passthrough");
            } catch e {
                rejected = true;
            }
            if !rejected {
                throw "expected invalid pointer_events to fail";
            }
            stage.replace(column() { a; b; });
        }
        "##,
    );
    let root = vm.stage().root().unwrap();
    let children = &vm.stage().node(root).unwrap().children;
    assert_eq!(
        vm.stage().node(children[0]).unwrap().props.pointer_events,
        PointerEvents::Auto
    );
    assert_eq!(
        vm.stage().node(children[1]).unwrap().props.pointer_events,
        PointerEvents::None
    );
}

#[test]
fn color_properties_animate_smoothly_with_tween_motion_and_keyframes() {
    let mut vm = run_script(
        r##"
        fn opening() {
            let label = text(
                "Hello",
                color: "#000000",
                background: "#00000000",
                border_color: "#000000",
                text_outline_color: "#000000",
                text_shadow_color: "#000000",
            );
            stage.replace(label);
            tween(
                label,
                duration: 1.0,
                easing: "linear",
                color: "#ff0000",
                background: "#00ff00ff",
                border_color: "#0000ff",
            ).run(owner: label);
            motion(
                label,
                { text_outline_color: "#ffffff" },
                duration: 1.0,
                easing: "linear",
            ).run(owner: label);
            keyframes(
                label,
                [
                    (0.0, { text_shadow_color: "#000000" }),
                    (0.5, { text_shadow_color: "#804020" }),
                    (1.0, { text_shadow_color: "#ffffff" }),
                ],
                easing: "linear",
            ).run(owner: label);
            narrator("hold");
        }
        "##,
    );

    // Sample at t = 0.5s (midpoint).
    vm.advance_time(0.5, 1000).unwrap();
    vm.sync_stage().unwrap();
    let root = vm.stage().root().unwrap();
    let props = &vm.stage().node(root).unwrap().props;
    assert_eq!(props.color, [128, 0, 0, 255]);
    assert_eq!(props.background, Some(StageBackground::Solid([0, 128, 0, 128])));
    assert_eq!(props.border_color, [0, 0, 128, 255]);
    assert_eq!(props.text_outline_color, [128, 128, 128, 255]);
    assert_eq!(props.text_shadow_color, [0x80, 0x40, 0x20, 255]);

    // Sample at t = 1.0s (end).
    vm.advance_time(1.0, 1000).unwrap();
    vm.sync_stage().unwrap();
    let props = &vm.stage().node(root).unwrap().props;
    assert_eq!(props.color, [255, 0, 0, 255]);
    assert_eq!(props.background, Some(StageBackground::Solid([0, 255, 0, 255])));
    assert_eq!(props.border_color, [0, 0, 255, 255]);
    assert_eq!(props.text_outline_color, [255, 255, 255, 255]);
    assert_eq!(props.text_shadow_color, [255, 255, 255, 255]);
}

#[test]
fn background_color_animation_rejects_null_and_gradient_starts_and_spring_rejects_colors() {
    let vm = run_script(
        r##"
        fn opening() {
            let empty_bg = stack();
            let grad_bg = stack(background: linear_gradient("#111111", "#222222"));
            stage.replace(column() { empty_bg; grad_bg; });

            let mut null_failed = false;
            try {
                tween(empty_bg, duration: 0.5, background: "#ffffff").run(owner: empty_bg);
            } catch e {
                null_failed = true;
            }
            let mut grad_failed = false;
            try {
                tween(grad_bg, duration: 0.5, background: "#ffffff").run(owner: grad_bg);
            } catch e {
                grad_failed = true;
            }
            let mut spring_failed = false;
            try {
                spring(empty_bg, { color: "#ffffff" });
            } catch e {
                spring_failed = true;
            }
            if !null_failed || !grad_failed || !spring_failed {
                throw "expected invalid color animations to fail";
            }
        }
        "##,
    );
    assert!(vm.stage().root().is_some());
}

#[test]
fn image_filter_properties_animate_with_scalar_and_rgb_tuples() {
    let mut vm = run_script(
        r##"
        fn opening() {
            let pic = image(
                "hero.png",
                saturation: 0.0,
                brightness: 1.0,
                color_offset: (0.0, 0.0, 0.0),
            );
            stage.replace(pic);
            tween(
                pic,
                duration: 1.0,
                easing: "linear",
                saturation: 2.0,
                brightness: (2.0, 0.5, 1.0),
                color_offset: (0.4, -0.2, 0.0),
            ).run(owner: pic);
            narrator("hold");
        }
        "##,
    );

    vm.advance_time(0.5, 1000).unwrap();
    vm.sync_stage().unwrap();
    let root = vm.stage().root().unwrap();
    let NodeKind::Image { adjustment, .. } = vm.stage().node(root).unwrap().kind else {
        panic!("expected image node");
    };
    assert!((adjustment.saturation - 1.0).abs() < 1e-4);
    assert!((adjustment.gain[0] - 1.5).abs() < 1e-4);
    assert!((adjustment.gain[1] - 0.75).abs() < 1e-4);
    assert!((adjustment.gain[2] - 1.0).abs() < 1e-4);
    assert!((adjustment.offset[0] - 0.2).abs() < 1e-4);
    assert!((adjustment.offset[1] - -0.1).abs() < 1e-4);
    assert!((adjustment.offset[2] - 0.0).abs() < 1e-4);

    vm.advance_time(1.0, 1000).unwrap();
    vm.sync_stage().unwrap();
    let NodeKind::Image { adjustment, .. } = vm.stage().node(root).unwrap().kind else {
        panic!("expected image node");
    };
    assert!((adjustment.saturation - 2.0).abs() < 1e-4);
    assert!((adjustment.gain[0] - 2.0).abs() < 1e-4);
    assert!((adjustment.gain[1] - 0.5).abs() < 1e-4);
    assert!((adjustment.gain[2] - 1.0).abs() < 1e-4);
    assert!((adjustment.offset[0] - 0.4).abs() < 1e-4);
    assert!((adjustment.offset[1] - -0.2).abs() < 1e-4);
    assert!((adjustment.offset[2] - 0.0).abs() < 1e-4);
}

#[test]
fn static_validation_checks_padding_box_shadow_pointer_events_and_color_animations() {
    let bad_sources = [
        r##"pub fn opening() { stage.replace(stack(padding: [1, 2])); }"##,
        r##"pub fn opening() { stage.replace(stack(padding: (1, 2, 3))); }"##,
        r##"pub fn opening() { stage.replace(stack(padding: (4, -1))); }"##,
        r##"pub fn opening() { stage.replace(stack(box_shadow: box_shadow(blur: -2))); }"##,
        r##"pub fn opening() { stage.replace(stack(box_shadow: box_shadow(color: "#fff"))); }"##,
        r##"pub fn opening() { stage.replace(stack(pointer_events: "NONE")); }"##,
        r##"pub fn opening() { let n = stack(); motion(n, { background: "#123" }, 0.5); stage.replace(n); }"##,
        r##"pub fn opening() { let n = stack(); motion(n, { background: null }, 0.5); stage.replace(n); }"##,
        r##"pub fn opening() { stage.replace(stack(background: linear_gradient("#111111", "#222222", space: "box"))); }"##,
    ];
    for (idx, src) in bad_sources.iter().enumerate() {
        let result = source::compile_story(src, "story", 1, "opening");
        assert!(
            result.is_err(),
            "case {idx} should fail static validation: {src}"
        );
    }

    let valid = r##"
        pub fn opening() {
            let n = stack(
                padding: (8, 16),
                background: linear_gradient("#1a2433", "#0b0f18", angle: 180, space: "bounds"),
                box_shadow: box_shadow(x: 0, y: 4, blur: 12, color: "#00000066", spread: 1),
                pointer_events: "none",
            );
            let p = image("a.png", brightness: (1.0, 1.0, 1.0));
            motion(n, { color: "#ff00ff", background: "#001122aa" }, 0.5);
            motion(p, { brightness: (1.5, 1.2, 1.0), color_offset: 0.1, saturation: 0.5 }, 0.5);
            stage.replace(column() { n; p; });
        }
    "##;
    source::compile_story(valid, "story", 1, "opening").expect("valid styling & animation program");
}
