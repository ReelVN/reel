use super::*;
use reel_ui::stage::MaskProgram;

#[test]
fn modal_scope_does_not_request_images_until_shown() {
    let (mut stage, root, children) = fixture(3);
    let mut props = stage.node(root).unwrap().props.clone();
    props.visible = false;
    props.modal = true;
    let mut hidden = stage.node(children[1]).unwrap().clone();
    hidden.props.visible = false;
    stage
        .update(children[1], hidden.kind, hidden.props)
        .unwrap();
    stage.update(root, NodeKind::Stack, props.clone()).unwrap();
    let view = StageView::capture(&stage);
    let requests = view.image_requests(EffectShaderFormat::Wgsl);
    assert_eq!(requests.required().count(), 0);
    assert!(requests.index.entries.is_empty());
    props.modal = false;
    stage.update(root, NodeKind::Stack, props.clone()).unwrap();
    let changed = StageView::update(&stage, Some(&view));
    assert!(Arc::ptr_eq(
        &requests.index,
        &changed.resource_index(EffectShaderFormat::Wgsl)
    ));
    props.modal = true;
    props.visible = true;
    stage.update(root, NodeKind::Stack, props).unwrap();
    let shown = StageView::update(&stage, Some(&changed));
    let requests = shown.image_requests(EffectShaderFormat::Wgsl);
    assert_eq!(
        requests
            .required()
            .map(|(source, _)| source)
            .collect::<Vec<_>>(),
        ["picture-0.png", "picture-2.png"]
    );
}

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
    assert!(layout.index.has_fixed_images);
    let outside = vec![nodes[1]];
    let visible = first.viewport_image_requests(outside, EffectShaderFormat::Wgsl);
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

#[test]
fn shared_source_uses_visible_origin_and_fixed_size_requirement() {
    let (mut stage, _, nodes) = fixture(2);
    let props = stage.node(nodes[0]).unwrap().props.clone();
    stage.update(nodes[0], image("shared.png"), props).unwrap();
    let mut props = stage.node(nodes[1]).unwrap().props.clone();
    props.width = None;
    let mut kind = image("shared.png");
    if let NodeKind::Image { origin, .. } = &mut kind {
        *origin = Some("auto-size:7".into());
    }
    stage.update(nodes[1], kind, props).unwrap();
    let view = StageView::capture(&stage);
    let layout = view.layout_image_requests(EffectShaderFormat::Wgsl);
    assert_eq!(
        layout.required().collect::<Vec<_>>(),
        [("shared.png", Some("auto-size:7"))]
    );
    assert_eq!(
        layout.intrinsic_sources().collect::<Vec<_>>(),
        ["shared.png"]
    );
    let request = view.viewport_image_requests(vec![nodes[1]], EffectShaderFormat::Wgsl);
    assert_eq!(
        request.required().collect::<Vec<_>>(),
        [("shared.png", Some("shared.png:1"))]
    );
    assert_eq!(request.index.entries.len(), 1);
    let node = stage.node(nodes[1]).unwrap();
    let mut kind = node.kind.clone();
    if let NodeKind::Image { source_rect, .. } = &mut kind {
        *source_rect = Some(reel_ui::kurbo::Rect::new(0., 0., 32., 64.));
    }
    stage.update(nodes[1], kind, node.props.clone()).unwrap();
    let clipped = StageView::update(&stage, Some(&view));
    let layout = clipped.layout_image_requests(EffectShaderFormat::Wgsl);
    assert!(layout.intrinsic_sources().next().is_none());
    assert!(layout.required().next().is_none());
}
