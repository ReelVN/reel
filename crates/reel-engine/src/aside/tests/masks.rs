use super::*;
use std::sync::Arc;

#[test]
fn composed_mask_source_asb_and_parameter_identity() {
    let code = r#"fn opening() {
        let a = mask.alpha("first.png", x: mask.param("x"), repeat: "x");
        let b = mask.alpha("second.png", y: 1, scale_y: -1);
        let q = mask.add(mask.pow(a, 3), mask.multiply(2, mask.pow(b, 2)));
        let coverage = mask.multiply(a, mask.subtract(1, mask.smoothstep(
            mask.clamp(mask.multiply(0.5, q)), mask.clamp(mask.multiply(1.2, q)),
            mask.subtract(1, mask.multiply(1.5, mask.param("progress"))))));
        let node = stack(mask: coverage, mask_progress: 0, width: 100, height: 100);
        stage.replace(node);
        narrator("initial");
        node.mask_x = 0.25; node.mask_progress = 1;
        narrator("changed");
        node.mask = null;
        narrator("cleared");
    }"#;

    let mut vm = models::prepared(code);
    models::drive(&mut vm, false);
    let root = vm.stage().root().unwrap();
    let original = vm.stage().node(root).unwrap().props.mask.clone().unwrap();
    assert_eq!(
        original
            .sources()
            .iter()
            .map(|s| s.as_ref())
            .collect::<Vec<_>>(),
        ["first.png", "second.png"]
    );
    assert_eq!(
        original
            .operations()
            .iter()
            .filter(|op| matches!(op, reel_ui::stage::MaskOp::Sample { .. }))
            .count(),
        2
    );
    assert!(!original.is_image_threshold());
    let compiled = vm
        .stage()
        .node(root)
        .unwrap()
        .props
        .mask_effect
        .clone()
        .expect("existing constructor DAG selects the prepared effect definition");
    assert_eq!(compiled.textures(), original.sources());
    models::advance_dialogue(&mut vm);
    let props = &vm.stage().node(root).unwrap().props;
    assert_eq!((props.mask_x, props.mask_progress), (0.25, 1.));
    assert!(Arc::ptr_eq(
        compiled.program(),
        props.mask_effect.as_ref().unwrap().program()
    ));
    assert_eq!(
        props.mask_effect.as_ref().unwrap().values()[0],
        reel_ui::stage::effect::EffectValue::Float(1_f32.to_bits())
    );
    assert!(Arc::ptr_eq(&original, props.mask.as_ref().unwrap()));
    let props = &vm.stage().node(root).unwrap().props;
    assert_eq!((props.mask_x, props.mask_progress), (0.25, 1.));
    assert_eq!(props.mask.as_ref().unwrap().as_ref(), original.as_ref());
    assert!(Arc::ptr_eq(
        compiled.program(),
        props.mask_effect.as_ref().unwrap().program()
    ));
    let weak = Arc::downgrade(props.mask.as_ref().unwrap());
    drop(original);
    models::advance_dialogue(&mut vm);
    assert!(vm.stage().node(root).unwrap().props.mask.is_none());
    assert!(weak.upgrade().is_none());
    collect(&mut vm);
}
