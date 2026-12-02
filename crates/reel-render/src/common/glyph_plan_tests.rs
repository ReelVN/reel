use super::*;
use crate::test_support::r01_fixture;
use reel_core::identity::{AssetKey, ContentVersion, FrameId, ResourceVersion};
use reel_ui::{
    app::{RenderRoot, RenderRootOptions, VisualLayerKind, WindowSizePolicy},
    core::{DefaultProperties, NewWidget, StyleProperty},
    dpi::PhysicalSize,
    imaging::{
        Composite,
        record::{Clip, Command, Draw, Group, Scene},
    },
    peniko::{Blob, Brush, Color},
    resources::{ResourceData, ResourceRegistry},
    widgets::Label,
};
use std::sync::Arc;

#[derive(Default)]
struct Probe {
    glyphs: usize,
    densities: Vec<f64>,
    reserved: u64,
}
impl Prepare for Probe {
    fn finish(&mut self) -> Result<(), GpuError> {
        Ok(())
    }
    fn reserve(&mut self, bytes: u64) -> Result<(), GpuError> {
        self.reserved += bytes;
        Ok(())
    }
    fn run(
        &mut self,
        _: &FrameDrawing,
        run: &FrameGlyphRun,
        density: f64,
        _: RecordLocation,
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
    let pool = r01_fixture::pool();
    let font = Blob::from(
        include_bytes!(
            "../../../../tests/fixtures/fonts/atkinson-hyperlegible/AtkinsonHyperlegible-Regular.ttf"
        )
        .to_vec(),
    );
    let mut registry = ResourceRegistry::new(1, 65536).unwrap();
    let handle = registry
        .register(
            ResourceVersion {
                key: AssetKey("glyph-plan-font".into()),
                version: ContentVersion([1; 32]),
            },
            ResourceData::Font(font.clone()),
            pool.reserve(font.len() as u64).unwrap(),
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
        for command in source.commands() {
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
        brush: Brush::Solid(Color::from_rgb8(255, 255, 255)),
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
    let snapshot = registry.freeze(&[handle], &pool).unwrap();
    let frame = r01_fixture::build(bridge.record(FrameId(1)).unwrap(), snapshot, &pool);
    let group = frame
        .commands()
        .iter()
        .find_map(|command| match &command.op {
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
    assert!(probe.reserved > 0);

    let mut bridge = r01_fixture::widget_bridge(excluded, Affine::IDENTITY);
    let frame = r01_fixture::build(
        bridge.record(FrameId(2)).unwrap(),
        registry.freeze(&[handle], &pool).unwrap(),
        &pool,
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
        registry.freeze(&[handle], &pool).unwrap(),
        &pool,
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
    assert_eq!(probe.reserved, 0);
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
                brush: Brush::Solid(Color::WHITE),
                brush_transform: None,
                shape: Geometry::Rect(Rect::new(0., 0., 30., 40.)),
                composite: Default::default(),
            });
        }
        scene.pop_group();
    }
    let pool = r01_fixture::pool();
    let mut widget = r01_fixture::RecordWidget::new(scene);
    widget.clip = false;
    let mut bridge = r01_fixture::widget_bridge(widget, Affine::IDENTITY);
    r01_fixture::build(
        bridge.record(FrameId(1)).unwrap(),
        r01_fixture::empty_snapshot(&pool),
        &pool,
    )
}

#[test]
#[ignore = "CPU visual preparation measurement; no graphics adapter"]
fn finite_visual_preparation_cost() {
    use std::{hint::black_box, time::Instant};
    for groups in [16, 128, 512] {
        let frame = finite_visual_frame(groups);
        let began = Instant::now();
        let mut reserved = 0;
        for _ in 0..2000 {
            let mut probe = Probe::default();
            let plan = Plan::collect(
                std::iter::once(black_box(&frame)),
                Affine::IDENTITY,
                4096,
                false,
                &Default::default(),
                &mut probe,
            )
            .unwrap();
            assert_eq!(probe.glyphs, 0);
            assert!(plan.groups.is_empty());
            reserved += probe.reserved;
            black_box(plan);
        }
        println!(
            "finite_visual groups={groups} frames=2000 elapsed_us={} reserved_bytes={reserved}",
            began.elapsed().as_micros()
        );
    }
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
    assert_eq!(probe.reserved, 0);
    for command in frame.commands() {
        if let FrameOp::PushGroup(group) = &command.op {
            assert_eq!(plan.group_ink(group), group.ink_bounds);
        }
    }
}
