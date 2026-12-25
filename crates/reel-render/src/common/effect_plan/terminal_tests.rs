use super::*;
use reel_ui::{
    core::Widget,
    frame::{FrameGroup, GroupComposite, InkBounds},
    kurbo::Rect,
};
fn group() -> FrameGroup {
    FrameGroup {
        feedback: None,
        image_mask: None,
        mask_effect: None,
        clip: None,
        mask: None,
        filters: vec![],
        composite: GroupComposite {
            alpha: 0.5,
            blend: Default::default(),
        },
        invert: 0.,
        owner: reel_ui::widgets::Label::new("").prepare().id(),
        effect_to_target: Affine::IDENTITY,
        ink_bounds: InkBounds::Unbounded,
        effect: Some(FrameEffect {
            definition: [0; 32],
            shader: reel_ui::resources::ResourceHandle {
                registry: 1,
                slot: 0,
                generation: 1,
            },
            values: vec![],
            images: vec![],
            bounds: Rect::new(0., 0., 160., 120.),
            coverage_invert: false,
            resolution_scale: 1.,
        }),
    }
}
#[test]
fn exact_effect_grid_keeps_shared_atlas_regions_owned_by_the_batch() {
    // A clipped 52x48 region can contain a sole effect whose complete domain
    // matches the 64x224 atlas. Grid equality alone must not transfer its owner.
    let mut child = group();
    child.composite.alpha = 1.;
    child.effect.as_mut().unwrap().bounds = Rect::new(0., 0., 64., 224.);
    child.effect_to_target = Affine::translate((-1., -51.));
    let parent_transform = Affine::translate((1., 51.));
    let source = source_layout(
        child.effect.as_ref().unwrap(),
        child.effect_to_target,
        parent_transform,
        4096,
        RecordLocation {
            fragment: 0,
            command: 0,
            mask_depth: 0,
            owner: child.owner,
        },
    )
    .unwrap();
    assert_eq!(source.size, [64, 224]);
    assert_eq!(source.frame_to_source, parent_transform);
    assert!(forwards_source(
        &child,
        &source,
        parent_transform,
        [64, 224],
        false
    ));
    assert!(!forwards_source(
        &child,
        &source,
        parent_transform,
        [64, 224],
        true
    ));
}
#[test]
fn terminal_effect_proof_keeps_sampling_boundaries_and_precision_sensitive_operations() {
    let mut group = group();
    assert!(terminal_composite(&group, 1, false));
    assert!(!terminal_composite(&group, 4, false));
    assert!(!terminal_composite(&group, 1, true));
    group.invert = 0.01;
    assert!(!terminal_composite(&group, 1, false));
    group.invert = 0.;
    group.composite.blend = reel_ui::peniko::Mix::Screen.into();
    assert!(!terminal_composite(&group, 1, false));
    group.composite.blend = Default::default();
    group.mask_effect = group.effect.clone();
    assert!(!terminal_composite(&group, 1, false));
    group.mask_effect = None;
    group.mask = Some(reel_ui::frame::MaskUse {
        mask: 0,
        transform: Affine::IDENTITY,
    });
    assert!(!terminal_composite(&group, 1, false));
}
