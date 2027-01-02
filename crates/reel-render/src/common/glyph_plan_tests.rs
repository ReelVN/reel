use super::*;
use crate::test_support::r01_fixture;
use reel_core::identity::{AssetKey, ContentVersion, FrameId, ResourceVersion};
use reel_ui::{
    app::{RenderRoot, RenderRootOptions, VisualLayerKind, WindowSizePolicy},
    core::{DefaultProperties, NewWidget, StyleProperty, Widget},
    dpi::PhysicalSize,
    imaging::{
        Composite,
        record::{Clip, Command, Draw, Group, Scene},
    },
    peniko::{Blob, Color},
    resources::{ResourceData, ResourceRegistry},
    widgets::Label,
};
use std::sync::Arc;

#[derive(Default)]
struct Probe {
    glyphs: usize,
    densities: Vec<f64>,
}
impl Prepare for Probe {
    fn finish(&mut self) -> Result<(), GpuError> {
        Ok(())
    }
    fn run(
        &mut self,
        _: &FrameDrawing,
        run: &FrameGlyphRun,
        density: f64,
        _: CommandOrigin,
        measure_ink: bool,
    ) -> Result<InkBounds, GpuError> {
        self.glyphs += run.glyphs.len();
        self.densities.push(density);
        if !measure_ink {
            return Ok(InkBounds::Empty);
        }
        Ok(run.glyphs.iter().fold(InkBounds::Empty, |ink, position| {
            union(
                ink,
                InkBounds::Rect(bitmap_bounds(
                    [position.x, position.y],
                    [-3., -17.],
                    [15, 21],
                    density,
                )),
            )
        }))
    }
}

#[test]
fn recorded_reveal_prepares_only_visible_glyphs_and_bounds_the_group() {
    let font = Blob::from(
        include_bytes!(
            "../../../../tests/fixtures/fonts/atkinson-hyperlegible/AtkinsonHyperlegible-Regular.ttf"
        )
        .to_vec(),
    );
    let mut registry = ResourceRegistry::new(1).unwrap();
    let handle = registry
        .register(
            ResourceVersion {
                key: AssetKey("glyph-plan-font".into()),
                version: ContentVersion([1; 32]),
            },
            ResourceData::Font(font.clone()),
        )
        .unwrap();
    let mut root = RenderRoot::new(
        NewWidget::new(
            Label::new("jAV hidden letters")
                .with_style(StyleProperty::FontSize(24.))
                .with_visible_bytes(0..1),
        ),
        |_| {},
        RenderRootOptions {
            default_properties: Arc::new(DefaultProperties::new()),
            use_system_fonts: false,
            size_policy: WindowSizePolicy::User,
            size: PhysicalSize::new(400, 300),
            scale_factor: 1.,
            default_font: Some(font),
        },
    );
    let (layers, _) = root.redraw();
    let mut scene = Scene::new();
    scene.push_group(Group {
        composite: Composite {
            alpha: 0.6,
            ..Default::default()
        },
        ..Default::default()
    });
    let clip = Clip::Fill {
        transform: Affine::IDENTITY,
        shape: Geometry::Rect(Rect::new(0., 0., 150., 100.)),
        fill_rule: Default::default(),
    };
    scene.push_clip(clip.clone());
    let mut clipped = Scene::new();
    clipped.push_clip(clip.clone());
    clipped.push_clip(clip);
    let mut recorded = 0;
    for layer in &layers.layers {
        let VisualLayerKind::Scene(source) = &layer.kind else {
            continue;
        };
        for command in source.commands().iter() {
            let Command::Draw(id) = command else {
                continue;
            };
            if let Draw::GlyphRun(run) = source.draw_op(*id) {
                recorded += run.glyphs.len();
                scene.draw(Draw::GlyphRun(run.clone()));
                clipped.draw(Draw::GlyphRun(run.clone()));
            }
        }
    }
    assert_eq!(
        recorded, 1,
        "Label must omit the hidden suffix before rendering preparation"
    );
    scene.draw(Draw::Fill {
        transform: Affine::translate((80., 10.)),
        fill_rule: Default::default(),
        brush: Color::from_rgb8(255, 255, 255).into(),
        brush_transform: None,
        shape: Geometry::Rect(Rect::new(0., 0., 20., 30.)),
        composite: Default::default(),
    });
    scene.pop_clip();
    scene.pop_group();
    let mut excluded = r01_fixture::RecordWidget::new(scene.clone());
    excluded.capture_included = false;
    let mut widget = r01_fixture::RecordWidget::new(scene);
    widget.clip = false;
    let mut bridge = r01_fixture::widget_bridge(widget, Affine::IDENTITY);
    let snapshot = registry.freeze(&[handle]).unwrap();
    let frame = r01_fixture::build(bridge.record(FrameId(1)).unwrap(), snapshot);
    let group = frame
        .commands()
        .iter()
        .find_map(|command| match command.op {
            FrameOp::PushGroup(group) if group.composite.alpha == 0.6 => Some(group),
            _ => None,
        })
        .unwrap();
    assert_eq!(group.ink_bounds, InkBounds::Unbounded);
    let mut probe = Probe::default();
    let plan = Plan::collect(
        std::iter::once(&frame),
        Affine::scale(1.5),
        4096,
        false,
        &Default::default(),
        &mut probe,
    )
    .unwrap();
    assert_eq!(probe.glyphs, recorded);
    assert!(probe.densities.iter().all(|density| *density == 2.));
    let InkBounds::Rect(ink) = plan.group_ink(group) else {
        panic!("prepared glyphs must give finite group ink");
    };
    assert!(
        ink.x0 <= 80. && ink.x1 >= 100. && ink.y0 <= 10. && ink.y1 >= 40.,
        "non-text drawing remains in the bound"
    );
    assert!(ink.width() < 150. && ink.height() < 100.);

    let mut bridge = r01_fixture::widget_bridge(excluded, Affine::IDENTITY);
    let frame = r01_fixture::build(
        bridge.record(FrameId(2)).unwrap(),
        registry.freeze(&[handle]).unwrap(),
    );
    let mut probe = Probe::default();
    Plan::collect(
        std::iter::once(&frame),
        Affine::IDENTITY,
        4096,
        true,
        &Default::default(),
        &mut probe,
    )
    .unwrap();
    assert_eq!(
        probe.glyphs, 0,
        "capture exclusions omit the real glyph run"
    );

    clipped.pop_clip();
    clipped.pop_clip();
    let mut widget = r01_fixture::RecordWidget::new(clipped);
    widget.clip = false;
    let mut bridge = r01_fixture::widget_bridge(widget, Affine::IDENTITY);
    let frame = r01_fixture::build(
        bridge.record(FrameId(3)).unwrap(),
        registry.freeze(&[handle]).unwrap(),
    );
    let mut probe = Probe::default();
    Plan::collect(
        std::iter::once(&frame),
        Affine::scale(1.5),
        4096,
        false,
        &Default::default(),
        &mut probe,
    )
    .unwrap();
    assert_eq!(probe.glyphs, recorded);
    assert_eq!(probe.densities, [2.]);
}

fn finite_visual_frame(groups: usize) -> RenderFrame {
    let mut scene = Scene::new();
    for index in 0..groups {
        scene.push_group(Group {
            composite: Composite {
                alpha: 0.5,
                ..Default::default()
            },
            ..Default::default()
        });
        for offset in [0., 4.] {
            scene.draw(Draw::Fill {
                transform: Affine::translate((index as f64 + offset, 3.)),
                fill_rule: Default::default(),
                brush: Color::WHITE.into(),
                brush_transform: None,
                shape: Geometry::Rect(Rect::new(0., 0., 30., 40.)),
                composite: Default::default(),
            });
        }
        scene.pop_group();
    }
    let mut widget = r01_fixture::RecordWidget::new(scene);
    widget.clip = false;
    let mut bridge = r01_fixture::widget_bridge(widget, Affine::IDENTITY);
    r01_fixture::build(
        bridge.record(FrameId(1)).unwrap(),
        r01_fixture::empty_snapshot(),
    )
}

#[test]
fn finite_visuals_reuse_compiled_ink_without_preparation_storage() {
    let frame = finite_visual_frame(128);
    let mut probe = Probe::default();
    let plan = Plan::collect(
        std::iter::once(&frame),
        Affine::scale_non_uniform(0.7, 1.3),
        4096,
        false,
        &Default::default(),
        &mut probe,
    )
    .unwrap();
    assert_eq!(probe.glyphs, 0);
    for command in frame.commands().iter() {
        if let FrameOp::PushGroup(group) = command.op {
            assert_eq!(plan.group_ink(group), group.ink_bounds);
        }
    }
}

#[test]
fn multi_fragment_glyph_plan_skips_clean_non_text_fragments_and_prepares_text() {
    let font = Blob::from(
        include_bytes!(
            "../../../../tests/fixtures/fonts/atkinson-hyperlegible/AtkinsonHyperlegible-Regular.ttf"
        )
        .to_vec(),
    );
    let mut registry = ResourceRegistry::new(1).unwrap();
    let handle = registry
        .register(
            ResourceVersion {
                key: AssetKey("glyph-plan-multi-frag-font".into()),
                version: ContentVersion([2; 32]),
            },
            ResourceData::Font(font.clone()),
        )
        .unwrap();
    let mut label_root = RenderRoot::new(
        NewWidget::new(Label::new("Hello").with_style(StyleProperty::FontSize(20.))),
        |_| {},
        RenderRootOptions {
            default_properties: Arc::new(DefaultProperties::new()),
            use_system_fonts: false,
            size_policy: WindowSizePolicy::User,
            size: PhysicalSize::new(200, 100),
            scale_factor: 1.,
            default_font: Some(font),
        },
    );
    let (layers, _) = label_root.redraw();
    let mut text_scene = Scene::new();
    let mut expected_glyphs = 0usize;
    for layer in &layers.layers {
        let VisualLayerKind::Scene(source) = &layer.kind else {
            continue;
        };
        for command in source.commands().iter() {
            if let Command::Draw(id) = command
                && let Draw::GlyphRun(run) = source.draw_op(*id)
            {
                expected_glyphs += run.glyphs.len();
                text_scene.draw(Draw::GlyphRun(run.clone()));
            }
        }
    }
    assert!(expected_glyphs > 0);

    let mut fill_scene = Scene::new();
    for i in 0..16 {
        fill_scene.draw(Draw::Fill {
            transform: Affine::translate((i as f64 * 10., 0.)),
            fill_rule: Default::default(),
            brush: Color::WHITE.into(),
            brush_transform: None,
            shape: Geometry::Rect(Rect::new(0., 0., 8., 8.)),
            composite: Default::default(),
        });
    }

    let mut root = r01_fixture::RecordWidget::new(Scene::new());
    root.clip = false;
    let mut clean_fill = r01_fixture::RecordWidget::new(fill_scene);
    clean_fill.clip = false;
    let mut clean_text = r01_fixture::RecordWidget::new(text_scene);
    clean_text.clip = false;
    let mut empty = r01_fixture::RecordWidget::new(Scene::new());
    empty.clip = false;
    let empty = empty.prepare();
    let empty_id = empty.id();
    root.inner.add(
        empty,
        reel_ui::kurbo::Point::ZERO,
        reel_ui::kurbo::Size::new(40., 40.),
    );
    let fill = clean_fill.prepare();
    let fill_id = fill.id();
    root.inner.add(
        fill,
        reel_ui::kurbo::Point::ZERO,
        reel_ui::kurbo::Size::new(200., 50.),
    );
    root.inner.add(
        clean_text.prepare(),
        reel_ui::kurbo::Point::new(0., 50.),
        reel_ui::kurbo::Size::new(200., 50.),
    );

    let mut bridge = r01_fixture::widget_bridge(root, Affine::IDENTITY);
    let lease = registry.acquire(handle).unwrap();
    let snapshot =
        reel_ui::resources::ResourceSnapshot::capture(std::iter::once(Ok(lease))).unwrap();
    let frame = r01_fixture::build(bridge.record(FrameId(1)).unwrap(), snapshot);
    assert!(
        frame
            .drawing()
            .fragments()
            .iter()
            .any(|f| !f.has_groups_or_masks && f.glyph_runs.is_empty()),
        "expected a clean non-text fragment"
    );
    assert!(
        frame
            .drawing()
            .fragments()
            .iter()
            .any(|f| !f.has_groups_or_masks && !f.glyph_runs.is_empty()),
        "expected a clean text fragment"
    );

    let mut probe = Probe::default();
    let _plan = Plan::collect(
        std::iter::once(&frame),
        Affine::IDENTITY,
        4096,
        false,
        &Default::default(),
        &mut probe,
    )
    .unwrap();
    assert_eq!(probe.glyphs, expected_glyphs);

    // A transition starting at zero may be empty, or cover only the first
    // fragment. In either case the later text must be prepared exactly once,
    // and the previous scene must still contribute its own glyphs.
    use reel_ui::frame::{FrameInfo, FrameTransition, RetainBuild};
    let mut retain = RetainBuild::new(&frame, None).unwrap();
    let mut budget = r01_fixture::step_budget();
    loop {
        let progress = retain.step(budget).unwrap();
        if progress.complete {
            break;
        }
        budget.max_units = budget.max_units.max(progress.minimum_units);
    }
    let previous = retain.finish().unwrap();
    for (id, target) in [(2, empty_id), (3, fill_id)] {
        let next = bridge
            .record(FrameId(id))
            .unwrap()
            .compile(
                registry.freeze(&[handle]).unwrap(),
                FrameInfo {
                    logical_size: [400., 300.],
                    physical_size: [400, 300],
                },
                &[FrameTransition {
                    root: Some(target),
                    previous: previous.clone(),
                    progress: 0.5,
                    mask: None,
                }],
            )
            .unwrap();
        let range = &next.drawing().transitions()[0].commands;
        assert_eq!(range.start, 0);
        assert_eq!(range.is_empty(), id == 2);
        let mut probe = Probe::default();
        Plan::collect(
            std::iter::once(&next),
            Affine::IDENTITY,
            4096,
            false,
            &Default::default(),
            &mut probe,
        )
        .unwrap();
        assert_eq!(probe.glyphs, expected_glyphs * 2);
    }
}
