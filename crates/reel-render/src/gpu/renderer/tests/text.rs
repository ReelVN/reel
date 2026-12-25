//! Glyph rasterization, atlas reuse and text batches.
use super::*;

#[test]
#[cfg(feature = "gpu-tests")]
fn retained_text_preparation_publishes_glyphs_for_the_following_draw() {
    use reel_ui::frame::{FrameTransition, RetainBuild};
    let (registry, handle, frame, mut bridge) = long_text_fixture();
    let mut retain = RetainBuild::new(&frame, None).unwrap();
    let mut budget = step_budget();
    loop {
        let progress = retain.step(budget).unwrap();
        if progress.complete {
            break;
        }
        budget.max_units = budget.max_units.max(progress.minimum_units);
    }
    let transitioning = bridge
        .record(FrameId(2))
        .unwrap()
        .compile(
            registry.freeze(&[handle]).unwrap(),
            frame.info(),
            &[FrameTransition {
                root: None,
                previous: retain.finish().unwrap(),
                progress: 0.5,
                mask: None,
            }],
        )
        .unwrap();
    let mut subject = renderer(Default::default());
    assert!(matches!(
        subject.prepare(&transitioning),
        Err(GpuError::Preparing)
    ));
    let glyphs: Vec<_> = subject
        .retained
        .pending
        .lock()
        .unwrap()
        .iter()
        .flat_map(|pending| {
            pending
                .flight
                ._glyphs
                .entries
                .iter()
                .flat_map(|(key, run)| {
                    run.glyphs
                        .iter()
                        .map(move |(&id, glyph)| (key.clone(), id, glyph.clone()))
                })
        })
        .collect();
    assert!(!glyphs.is_empty());
    assert!(
        subject
            .retained
            .pending
            .lock()
            .unwrap()
            .iter()
            .all(|pending| {
                pending
                    .flight
                    .pending_fence
                    .as_ref()
                    .is_some_and(|signal| !signal.load(std::sync::atomic::Ordering::Acquire))
            })
    );
    let prepared = subject.prepare(&transitioning).unwrap();
    for (key, id, glyph) in &glyphs {
        assert!(
            Arc::ptr_eq(&prepared.glyphs.entries[key].glyphs[id], glyph),
            "the final drawing must reuse glyphs uploaded with the retained input"
        );
    }
    let actual = subject.readback(prepared).unwrap();
    let mut control = renderer(Default::default());
    let expected = control.readback(control.prepare(&frame).unwrap()).unwrap();
    assert_eq!(actual.len(), expected.len());
    let error = actual
        .iter()
        .zip(expected)
        .flat_map(|(a, b)| a.iter().copied().zip(b))
        .map(|(a, b)| (a - b).abs())
        .fold(0.0f32, f32::max);
    assert!(
        error < 0.002,
        "unchanged text crossfade changed pixels: {error}"
    );
}

#[test]
fn alternating_font_handles_preserve_rasterized_pixels() {
    use reel_ui::{
        app::{RenderRoot, RenderRootOptions, WindowSizePolicy},
        core::*,
        dpi::PhysicalSize,
        peniko::Blob,
        resources::{ResourceData, ResourceRegistry},
    };
    let bytes = crate::test_support::LATIN_FONT;
    let mut registry = ResourceRegistry::new(2).unwrap();
    let mut handles = Vec::new();
    let mut fonts = Vec::new();
    for index in 0..2 {
        let font = Blob::from(bytes.to_vec());
        handles.push(
            registry
                .register(
                    reel_core::identity::ResourceVersion {
                        key: reel_core::identity::AssetKey(format!("font-{index}")),
                        version: reel_core::identity::ContentVersion([index; 32]),
                    },
                    ResourceData::Font(font.clone()),
                )
                .unwrap(),
        );
        fonts.push(font);
    }
    let root = RenderRoot::new(
        NewWidget::new(reel_ui::widgets::Label::new("M").with_style(StyleProperty::FontSize(24.))),
        |_| {},
        RenderRootOptions {
            default_properties: Arc::new(DefaultProperties::new()),
            use_system_fonts: false,
            size_policy: WindowSizePolicy::User,
            size: PhysicalSize::new(100, 100),
            scale_factor: 1.,
            default_font: Some(fonts[0].clone()),
        },
    );
    let mut bridge = r01_fixture::bridge(root);
    let frame = build(
        bridge.record(FrameId(1)).unwrap(),
        registry.freeze(&handles).unwrap(),
    );
    let (run, at) = frame
        .commands()
        .iter()
        .find_map(|command| match &command.op {
            reel_ui::frame::FrameOp::Draw(reel_ui::frame::FrameDraw::GlyphRun(run)) => {
                Some((run, command.origin.at))
            }
            _ => None,
        })
        .unwrap();
    let mut run = run.clone();
    run.hint = true;
    let mut raster = crate::common::glyph::Rasterizer::default();
    let mut reference = None;
    for handle in handles.iter().copied().cycle().take(8) {
        run.font = handle;
        let bitmap =
            crate::common::glyph::rasterize(&mut raster, frame.drawing(), &run, 1., 0, at, 8192)
                .unwrap()
                .unwrap();
        let value = (bitmap.x, bitmap.y, bitmap.size, bitmap.alpha);
        if let Some(reference) = &reference {
            assert_eq!(&value, reference);
        } else {
            reference = Some(value);
        }
    }
}
