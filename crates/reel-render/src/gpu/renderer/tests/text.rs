//! Glyph rasterization, atlas reuse and text batches.
use super::*;
#[cfg(feature = "gpu-tests")]
#[test]
fn parallel_glyph_batches_preserve_pixels_errors_and_budget_ownership() {
    use crate::common::glyph::{RasterLimits, RasterRun, Rasterizer};
    let (_pool, _registry, _handle, frame, _bridge) = long_text_fixture();
    let budgets = Budgets::new(Default::default());
    let limits = RasterLimits {
        available: u64::MAX,
        max_dimension: 8192,
        budget: budgets.transient.clone(),
    };
    let mut serial = Rasterizer::default();
    let batch_context = crate::common::glyph::Rasterizers::default();
    let mut glyphs = 0;
    for command in frame.commands().iter() {
        let reel_ui::frame::FrameOp::Draw(reel_ui::frame::FrameDraw::GlyphRun(run)) = &command.op
        else {
            continue;
        };
        let mut indices = Vec::new();
        for (index, position) in run.glyphs.iter().enumerate() {
            if !indices
                .iter()
                .any(|&prior: &usize| run.glyphs[prior].id == position.id)
            {
                indices.push(index);
            }
            if indices.len() == 32 {
                break;
            }
        }
        let raster = RasterRun::new(frame.drawing(), run, 1., command.origin.at).unwrap();
        let expected: Vec<_> = indices
            .iter()
            .map(|&index| raster.glyph(&mut serial, index, limits.clone()).unwrap())
            .collect();
        let actual = raster.batch(&batch_context, &indices, limits.clone());
        glyphs += indices.len();
        for (actual, expected) in actual.into_iter().zip(expected) {
            let pixels = |bitmap: Option<crate::common::glyph::GlyphBitmap>| {
                bitmap.map(|bitmap| (bitmap.x, bitmap.y, bitmap.size, bitmap.alpha))
            };
            assert_eq!(pixels(actual.unwrap()), pixels(expected));
        }
        assert_eq!(budgets.transient.usage().bytes, 0);
        let mut invalid = run.clone();
        invalid.glyphs[indices[0]].id = u32::MAX;
        let raster = RasterRun::new(frame.drawing(), &invalid, 1., command.origin.at).unwrap();
        let results = raster.batch(&batch_context, &indices, limits.clone());
        assert!(
            matches!(&results[0], Err(GpuError::Unsupported { at, record: "glyph id" }) if *at == command.origin.at)
        );
        drop(results);
        assert_eq!(budgets.transient.usage().bytes, 0);
    }
    assert!(glyphs > 32);
}

#[test]
#[cfg(feature = "gpu-tests")]
fn retained_text_preparation_publishes_glyphs_for_the_following_draw() {
    use reel_ui::frame::{FrameTransition, RetainBuild};
    let (pool, registry, handle, frame, mut bridge) = long_text_fixture();
    let mut retain = RetainBuild::new(&frame, None, limits(), &pool).unwrap();
    let mut budget = step_budget();
    loop {
        let progress = retain.step(budget).unwrap();
        if progress.complete {
            break;
        }
        budget.max_units = budget.max_units.max(progress.minimum_units);
        budget.max_bytes = budget.max_bytes.max(progress.minimum_bytes);
    }
    let mut build = FrameBuild::new(
        bridge.record(FrameId(2)).unwrap(),
        registry.freeze(&[handle], &pool).unwrap(),
        frame.info(),
        limits(),
        &pool,
    )
    .unwrap();
    build
        .set_transitions(vec![FrameTransition {
            root: None,
            previous: retain.finish().unwrap(),
            progress: 0.5,
            mask: None,
        }])
        .unwrap();
    while !build.step(step_budget()).unwrap().complete {}
    let transitioning = build.finish().unwrap();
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
        .entries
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
            .entries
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
    let pool = pool();
    let bytes = crate::test_support::LATIN_FONT;
    let mut registry = ResourceRegistry::new(2, 65264).unwrap();
    let mut handles = Vec::new();
    let mut fonts = Vec::new();
    for index in 0..2 {
        let storage = pool.reserve(bytes.len() as u64).unwrap();
        let font = Blob::from(bytes.to_vec());
        handles.push(
            registry
                .register(
                    reel_core::identity::ResourceVersion {
                        key: reel_core::identity::AssetKey(format!("font-{index}")),
                        version: reel_core::identity::ContentVersion([index; 32]),
                    },
                    ResourceData::Font(font.clone()),
                    storage,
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
        registry.freeze(&handles, &pool).unwrap(),
        &pool,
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
        let bitmap = crate::common::glyph::rasterize(
            &mut raster,
            frame.drawing(),
            &run,
            1.,
            0,
            at,
            crate::common::glyph::RasterLimits {
                available: u64::MAX,
                max_dimension: 8192,
                budget: pool.clone(),
            },
        )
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

#[test]
fn transformed_text_raster_keeps_logical_metrics_and_scales_fill_and_outline() {
    use reel_ui::{
        app::{RenderRoot, RenderRootOptions, WindowSizePolicy},
        core::*,
        dpi::PhysicalSize,
        peniko::Blob,
        resources::{ResourceData, ResourceRegistry},
    };
    let pool = pool();
    let bytes = crate::test_support::LATIN_FONT.to_vec();
    let reservation = pool.reserve(bytes.len() as u64).unwrap();
    let font = Blob::from(bytes);
    let mut registry = ResourceRegistry::new(1, 65264).unwrap();
    let handle = registry
        .register(
            reel_core::identity::ResourceVersion {
                key: reel_core::identity::AssetKey("scaled-font".into()),
                version: reel_core::identity::ContentVersion([1; 32]),
            },
            ResourceData::Font(font.clone()),
            reservation,
        )
        .unwrap();
    let root = RenderRoot::new(
        NewWidget::new(
            reel_ui::widgets::Label::new("M")
                .with_style(StyleProperty::FontSize(24.))
                .with_outline(Some(TextOutline {
                    width: 2.,
                    color: Color::WHITE,
                })),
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
    let mut bridge = r01_fixture::bridge(root);
    let frame = build(
        bridge.record(FrameId(1)).unwrap(),
        registry.freeze(&[handle], &pool).unwrap(),
        &pool,
    );
    let mut raster = crate::gpu::glyph::Rasterizer::default();
    let density = crate::gpu::glyph::raster_density;
    assert_eq!(density(Affine::translate((123., 42.))), 1.);
    assert_eq!(density(Affine::scale(1.25)), std::f64::consts::SQRT_2);
    assert_eq!(density(Affine::scale(1.75)), 2.);
    assert_eq!(density(Affine::scale_non_uniform(3., 1.)), 4.);
    let mut fills = 0;
    let mut strokes = 0;
    for command in frame.commands().iter() {
        let reel_ui::frame::FrameOp::Draw(reel_ui::frame::FrameDraw::GlyphRun(run)) = &command.op
        else {
            continue;
        };
        let normal = crate::gpu::glyph::rasterize(
            &mut raster,
            frame.drawing(),
            run,
            1.,
            0,
            command.origin.at,
            crate::gpu::glyph::RasterLimits {
                available: u64::MAX,
                max_dimension: 8192,
                budget: pool.clone(),
            },
        )
        .unwrap()
        .unwrap();
        for density in [0.25, 0.5, std::f64::consts::SQRT_2, 2.] {
            let scaled = crate::gpu::glyph::rasterize(
                &mut raster,
                frame.drawing(),
                run,
                density,
                0,
                command.origin.at,
                crate::gpu::glyph::RasterLimits {
                    available: u64::MAX,
                    max_dimension: 8192,
                    budget: pool.clone(),
                },
            )
            .unwrap()
            .unwrap();
            for axis in 0..2 {
                assert!(
                    (f64::from(scaled.size[axis]) / density - f64::from(normal.size[axis])).abs()
                        <= (2. / density).max(2.)
                );
            }
            assert!((scaled.x / density - normal.x).abs() <= (1. / density).max(1.));
            assert!((scaled.y / density - normal.y).abs() <= (1. / density).max(1.));
            assert!(
                crate::gpu::glyph_cache::RunKey::new(run, 1.)
                    != crate::gpu::glyph_cache::RunKey::new(run, density)
            );
        }
        match run.style {
            reel_ui::peniko::Style::Fill(_) => fills += 1,
            _ => strokes += 1,
        }
    }
    assert!(fills > 0 && strokes > 0);
}
