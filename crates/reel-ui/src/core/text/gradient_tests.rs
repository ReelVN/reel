// Copyright 2018 the Xilem Authors and the Druid Authors
// SPDX-License-Identifier: Apache-2.0

use super::*;

#[test]
fn text_gradient_batches_baselines_and_repeats_oblique_em_cells() {
    let glyphs = [
        Glyph {
            id: 1,
            x: 0.,
            y: 20.,
        },
        Glyph {
            id: 2,
            x: 24.,
            y: 20.,
        },
    ];
    let mut paint = TextGradientPaint {
        gradient: TextGradient {
            from: [255; 4],
            to: [128, 128, 128, 255],
            angle: 180.,
            space: TextGradientSpace::Glyph,
        },
        bounds: kurbo::Rect::new(0., 0., 48., 24.),
    };
    let fallback = Brush::Solid(peniko::Color::BLACK);
    let mut counts = Vec::new();
    let em_bounds = glyph_em_bounds(reel_text::WritingMode::HorizontalTb, false, 24., 20.);
    paint_glyph_fill(
        Some(paint),
        &fallback,
        &glyphs,
        em_bounds,
        |brush, group| {
            assert!(matches!(brush, Brush::Gradient(_)));
            counts.push(group.len());
        },
    );
    assert_eq!(counts, [2]);
    paint.gradient.angle = 90.;
    let mut brushes = Vec::new();
    paint_glyph_fill(
        Some(paint),
        &fallback,
        &glyphs,
        em_bounds,
        |brush, group| {
            assert_eq!(group.len(), 1);
            brushes.push(brush.clone());
        },
    );
    assert_ne!(brushes[0], brushes[1]);
    paint.gradient.space = TextGradientSpace::Bounds;
    counts.clear();
    paint_glyph_fill(Some(paint), &fallback, &glyphs, em_bounds, |_, group| {
        counts.push(group.len())
    });
    assert_eq!(counts, [2]);
}

#[test]
fn glyph_gradient_em_bounds_follow_physical_font_orientation() {
    use reel_text::WritingMode::{HorizontalTb, VerticalLr, VerticalRl};

    let font_em = kurbo::Rect::new(0., -20., 24., 4.);
    let clockwise = Affine::new([0., 1., -1., 0., 0., 0.]);
    let origin = Vec2::new(31., 47.);
    for (mode, upright, axes) in [
        (HorizontalTb, false, Affine::IDENTITY),
        (VerticalRl, true, clockwise),
        (VerticalLr, true, Affine::new([0., 1., 1., 0., 0., 0.])),
        (VerticalRl, false, clockwise),
        (VerticalLr, false, Affine::new([0., 1., 1., 0., 0., 0.])),
    ] {
        let bounds = glyph_em_bounds(mode, upright, 24., 20.);
        let physical_origin = (axes * origin.to_point()).to_vec2();
        let physical_em = if mode == HorizontalTb || upright {
            font_em
        } else {
            clockwise.transform_rect_bbox(font_em)
        };
        assert_eq!(
            axes.transform_rect_bbox(bounds + origin),
            physical_em + physical_origin,
            "{mode:?}, upright={upright}",
        );
    }
}
