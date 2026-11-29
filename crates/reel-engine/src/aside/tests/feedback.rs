use super::*;

#[test]
fn feedback_properties_validate_and_project_bindings_source_asb() {
    let source = r#"
        use std::math::sqrt;
        fn opening() {
            let ordinary = stack();
            if ordinary.feedback_alpha != 0 || ordinary.feedback_paused {
                throw "feedback defaults";
            }
            let state = model({alpha: 0.75, paused: false});
            let scene = stack(feedback_alpha: bind(state.alpha),
                feedback_paused: bind(state.paused));
            for invalid in [-0.01, 1.01, sqrt(-1)] {
                let mut rejected = false;
                try { scene.feedback_alpha = invalid; } catch error { rejected = true; }
                if !rejected || scene.feedback_alpha != 0.75 {
                    throw "feedback validation changed the binding";
                }
            }
            state.alpha = 1;
            state.paused = true;
            stage.replace(scene);
            narrator("ready");
        }
    "#;
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(source, encoded);
        models::drive(&mut vm, &mut session, false);
        let props = &vm.stage().node(vm.stage().root().unwrap()).unwrap().props;
        assert_eq!(props.feedback_alpha, 1.);
        assert!(props.feedback_paused);
    }
}
