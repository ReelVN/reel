use super::*;
use reel_ui::stage::MaskProgram;

fn image(source: &str) -> NodeKind {
    NodeKind::Image {
        source: source.into(),
        origin: Some(format!("{source}:1").into()),
        sampling: Default::default(),
        source_rect: None,
        fit: Default::default(),
        slice: None,
        slice_scale: 1.,
        slice_center: true,
        repeat: [false; 2],
        tile_scale: 1.,
        corner_colors: None,
        corners: None,
        warp: None,
        alpha_layout: Default::default(),
        adjustment: Default::default(),
    }
}

fn fixture(count: usize) -> (Stage, NodeId, Vec<NodeId>) {
    let mut stage = Stage::default();
    let children = (0..count)
        .map(|i| {
            stage
                .create(
                    image(&format!("picture-{i}.png")),
                    NodeProps {
                        width: Some(64.),
                        height: Some(64.),
                        ..Default::default()
                    },
                    vec![],
                )
                .unwrap()
        })
        .collect::<Vec<_>>();
    let root = stage
        .create(NodeKind::Stack, NodeProps::default(), children.clone())
        .unwrap();
    stage.replace(root).unwrap();
    (stage, root, children)
}

#[test]
fn viewport_and_animation_share_identities_but_visibility_rebuilds() {
    let (mut stage, root, nodes) = fixture(3);
    let mut props = stage.node(nodes[0]).unwrap().props.clone();
    props.mask = Some(MaskProgram::image("mask.png".into()));
    stage
        .update(nodes[0], image("picture-0.png"), props)
        .unwrap();
    let first = StageView::capture(&stage);
    let layout = first.layout_image_requests(EffectShaderFormat::Wgsl);
    assert_eq!(layout.required().collect::<Vec<_>>(), [("mask.png", None)]);
    assert!(layout.intrinsic_sources().next().is_none());
    assert!(layout.index.needs_viewport);
    let outside = vec![nodes[1]];
    let visible = first.viewport_image_requests(
        ImageViewport {
            outside,
            ..Default::default()
        },
        EffectShaderFormat::Wgsl,
    );
    assert!(Arc::ptr_eq(&layout.index, &visible.index));
    assert_eq!(
        visible.required().map(|(s, _)| s).collect::<Vec<_>>(),
        ["mask.png", "picture-0.png", "picture-2.png"]
    );
    assert!(visible.index.entry("picture-1.png").is_some());
    let mut props = stage.node(root).unwrap().props.clone();
    props.x = 60.;
    props.opacity = 0.4;
    stage.update(root, NodeKind::Stack, props.clone()).unwrap();
    let moved = StageView::update(&stage, Some(&first));
    assert!(Arc::ptr_eq(
        &layout.index,
        &moved.resource_index(EffectShaderFormat::Wgsl)
    ));
    props.visible = false;
    stage.update(root, NodeKind::Stack, props).unwrap();
    let hidden = StageView::update(&stage, Some(&moved));
    let hidden_requests = hidden.image_requests(EffectShaderFormat::Wgsl);
    assert!(!Arc::ptr_eq(&layout.index, &hidden_requests.index));
    assert!(hidden_requests.required().next().is_none());
    assert!(hidden_requests.index.entries.is_empty());
    assert_eq!(
        visible.required().count(),
        3,
        "accepted view remains independent"
    );
}
