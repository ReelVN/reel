// Copyright 2018 the Xilem Authors and the Druid Authors
// SPDX-License-Identifier: Apache-2.0

//! Support for text display and rendering
//!
//! There are three kinds of text commonly needed:
//!  1) Non interactive text (e.g. a button's label)
//!  2) Selectable text (e.g. a paragraph of content)
//!  3) Editable text (e.g. a search bar)
//!
//! All of these have the same set of global styling options, and can contain rich text

/// A reference counted string slice.
///
/// This is a data-friendly way to represent strings in Masonry. Unlike `String`
/// it cannot be mutated, but unlike `String` it can be cheaply cloned.
pub type ArcStr = std::sync::Arc<str>;

/// The Parley [`Brush`] used within Masonry.
///
/// This enables updating of brush details without performing relayouts;
/// the inner values are indexes into the `brushes` argument to [`render_text()`].
///
/// [`Brush`]: reel_text::Brush
#[derive(Clone, PartialEq, Default, Debug)]
pub struct BrushIndex(pub usize);

/// A style property specialised for use within Masonry.
pub type StyleProperty = reel_text::StyleProperty<'static, BrushIndex>;

/// A set of styles specialised for use within Masonry.
pub type StyleSet = reel_text::StyleSet<BrushIndex>;

/// Scalar opacity wavefront over the text's cached logical grapheme index.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RevealFade {
    /// UTF-8 byte origin; preceding graphemes remain opaque.
    pub from: usize,
    /// Opacity at the origin, before subtracting the per-grapheme step.
    pub progress: f64,
    /// Nonnegative opacity difference between adjacent graphemes.
    pub step: f64,
}
impl RevealFade {
    /// Opacity shared by a complete shaping cluster or source range.
    pub fn alpha(self, graphemes: &[usize], range: std::ops::Range<usize>) -> f32 {
        let origin = graphemes.partition_point(|&offset| offset < self.from);
        let end = graphemes.partition_point(|&offset| offset < range.end);
        if end <= origin {
            return 1.;
        }
        (self.progress - (end - 1 - origin) as f64 * self.step).clamp(0., 1.) as f32
    }
}

/// An opacity wavefront limited to a half-open UTF-8 byte range in the main text.
/// Endpoints are scalar boundaries within the source text. A touched grapheme is
/// included as a whole, even when an endpoint falls inside a combining sequence.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RevealFadeRange {
    /// Inclusive main-text byte start.
    pub from: usize,
    /// Exclusive main-text byte end; equal endpoints leave the text unchanged.
    pub to: usize,
    /// Opacity at the first affected grapheme, before subtracting `step`.
    pub progress: f64,
    /// Nonnegative opacity difference between successive affected graphemes.
    pub step: f64,
}

/// Minimum opacity of all graphemes touched by a complete shaping cluster or
/// source range. Independent ranges and the legacy wavefront intersect by min,
/// regardless of their order; text outside every range remains opaque.
///
/// Callers validate finite progress, nonnegative step, and scalar endpoints
/// within the source text. `graphemes` contains its cached main-text starts.
/// Hard reveal clipping happens before this paint-only calculation.
pub fn reveal_fade_alpha(
    single: Option<RevealFade>,
    ranges: &[RevealFadeRange],
    graphemes: &[usize],
    range: std::ops::Range<usize>,
) -> f32 {
    if range.is_empty() || graphemes.is_empty() {
        return 1.;
    }
    let mut alpha = single.map_or(1., |fade| fade.alpha(graphemes, range.clone()));
    let first = graphemes
        .partition_point(|&offset| offset <= range.start)
        .saturating_sub(1);
    let end = graphemes.partition_point(|&offset| offset < range.end);
    for fade in ranges {
        if fade.from >= fade.to {
            continue;
        }
        let origin = graphemes
            .partition_point(|&offset| offset <= fade.from)
            .saturating_sub(1);
        let fade_end = graphemes.partition_point(|&offset| offset < fade.to);
        let shared_end = end.min(fade_end);
        if first.max(origin) < shared_end {
            let last = shared_end - 1;
            let amount = (fade.progress - (last - origin) as f64 * fade.step).clamp(0., 1.);
            alpha = alpha.min(amount as f32);
        }
    }
    alpha
}

/// Fitting for the complete paragraph, independent of its currently revealed prefix.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum TextFit {
    /// Use the authored font sizes and normal line breaking.
    #[default]
    None,
    /// Fit the longest explicit line along the inline axis without soft wrapping.
    Shrink {
        /// Lower bound for the base font size in logical pixels.
        min_font_size: f32,
    },
    /// Wrap first, then fit the whole paragraph along both writing axes.
    WrapShrink {
        /// Lower bound for the base font size. Rich spans and ruby scale with it.
        min_font_size: f32,
    },
}

/// Outward outline in logical units, drawn beneath the glyph fill.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextOutline {
    pub width: f64,
    pub color: peniko::Color,
}

/// A single shadow of the shaped text, painted before its foreground.
///
/// Offset uses local logical pixels. Color replaces all inline run colors,
/// including ruby and text decorations. Layout and glyph data are shared.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextShadow {
    pub offset: kurbo::Vec2,
    pub color: peniko::Color,
}

/// Coordinates in which a text gradient repeats.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextGradientSpace {
    Bounds,
    Glyph,
}

/// Compact two-color foreground paint. Angles use clockwise degrees in the
/// paragraph's logical plane and follow its physical writing-mode transform.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextGradient {
    pub from: [u8; 4],
    pub to: [u8; 4],
    pub angle: f64,
    pub space: TextGradientSpace,
}
impl TextGradient {
    pub(crate) fn brush(self, bounds: kurbo::Rect) -> Brush {
        let rgba = |c: [u8; 4]| peniko::Color::from_rgba8(c[0], c[1], c[2], c[3]);
        crate::properties::types::Gradient::new_linear(self.angle.to_radians())
            .with_stops([rgba(self.from), rgba(self.to)])
            .get_peniko_gradient_for_rect(bounds)
            .into()
    }
}

/// Root paragraph bounds expressed in the current ruby paragraph's coordinates.
#[derive(Clone, Copy)]
pub(crate) struct TextGradientPaint {
    pub gradient: TextGradient,
    pub bounds: kurbo::Rect,
}
impl TextGradientPaint {
    pub fn translated(self, offset: Vec2) -> Self {
        Self {
            bounds: self.bounds - offset,
            ..self
        }
    }
}

fn paint_glyph_fill(
    paint: Option<TextGradientPaint>,
    fallback: &Brush,
    glyphs: &[Glyph],
    em_bounds: kurbo::Rect,
    mut draw: impl FnMut(&Brush, &[Glyph]),
) {
    let Some(paint) = paint else {
        draw(fallback, glyphs);
        return;
    };
    if paint.gradient.space == TextGradientSpace::Bounds {
        draw(&paint.gradient.brush(paint.bounds), glyphs);
    } else if let Some(first) = glyphs.first() {
        let bounds = |glyph: &Glyph| em_bounds + Vec2::new(glyph.x as f64, glyph.y as f64);
        // A cross-line gradient shares one brush and one draw for a whole baseline.
        if paint.gradient.angle.to_radians().sin().abs() < 1e-12
            && glyphs.iter().all(|glyph| glyph.y == first.y)
        {
            draw(&paint.gradient.brush(bounds(first)), glyphs);
        } else {
            for glyph in glyphs {
                draw(
                    &paint.gradient.brush(bounds(glyph)),
                    std::slice::from_ref(glyph),
                );
            }
        }
    }
}

// Map the unrotated font's em square back into the paragraph's logical plane.
// The brush follows paragraph axes, while upright outlines compensate for them.
fn glyph_em_bounds(
    writing_mode: reel_text::WritingMode,
    upright: bool,
    em: f32,
    font_ascent: f32,
) -> kurbo::Rect {
    use reel_text::WritingMode::{HorizontalTb, VerticalLr, VerticalRl};
    let em = f64::from(em);
    let ascent = f64::from(font_ascent);
    match (writing_mode, upright) {
        (HorizontalTb, _) | (VerticalRl, false) => kurbo::Rect::new(0., -ascent, em, em - ascent),
        (VerticalRl, true) => kurbo::Rect::new(-ascent, -em, em - ascent, 0.),
        (VerticalLr, true) => kurbo::Rect::new(-ascent, 0., em - ascent, em),
        (VerticalLr, false) => kurbo::Rect::new(0., ascent - em, em, ascent),
    }
}

use accesskit::{TextDecoration, TextDecorationStyle};
use kurbo::{Affine, Line, Stroke, Vec2};
use peniko::{Brush, Fill};
use reel_text::{Layout, PositionedLayoutItem, Style};
use smallvec::SmallVec;

use crate::imaging::{PaintSink, Painter, record::Glyph};

// Paragraph coordinates stay inline/block. Compensate glyph outlines for the
// physical axis map, while retaining font synthesis and the shared paint path.
pub(crate) fn run_glyph_transform(run: &reel_text::Run<'_, BrushIndex>) -> Option<Affine> {
    let synthesis = run
        .synthesis()
        .skew()
        .map(|angle| Affine::skew(angle.to_radians().tan() as f64, 0.0));
    let axes = match run.writing_mode() {
        reel_text::WritingMode::HorizontalTb => return synthesis,
        reel_text::WritingMode::VerticalRl => Affine::new([0., -1., 1., 0., 0., 0.]),
        reel_text::WritingMode::VerticalLr => Affine::new([0., 1., 1., 0., 0., 0.]),
    };
    let orientation = if run.is_upright() {
        // Glyph transforms operate on font y-up outlines before rasterization
        // flips Y. Conjugate the inverse paragraph axes by that flip.
        let flip = Affine::scale_non_uniform(1., -1.);
        flip * axes * flip
    } else {
        axes * Affine::new([0., 1., -1., 0., 0., 0.])
    };
    Some(orientation * synthesis.unwrap_or(Affine::IDENTITY))
}

fn run_font_embolden(run: &reel_text::Run<'_, BrushIndex>) -> Vec2 {
    if run.synthesis().embolden() {
        // Increase strokes by one twenty-fourth of an em before raster scaling.
        Vec2::new(1., 1.) * (f64::from(run.font_size()) / 24.)
    } else {
        Vec2::ZERO
    }
}

/// A function that renders laid out glyphs through imaging's [`Painter`].
///
/// The `BrushIndex` values of the runs are indices into `brushes`.
pub fn render_text(
    painter: &mut Painter<'_, impl PaintSink + ?Sized>,
    transform: Affine,
    layout: &Layout<BrushIndex>,
    brushes: &[Brush],
    // TODO: Should this be part of `BrushIndex` (i.e. `brushes`)?
    hint: bool,
    outline: Option<TextOutline>,
) {
    render_text_lines(
        painter,
        transform,
        layout,
        brushes,
        hint,
        outline,
        0..layout.len(),
        None,
        None,
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_text_lines(
    painter: &mut Painter<'_, impl PaintSink + ?Sized>,
    transform: Affine,
    layout: &Layout<BrushIndex>,
    brushes: &[Brush],
    hint: bool,
    outline: Option<TextOutline>,
    lines: std::ops::Range<usize>,
    brush_override: Option<&Brush>,
    gradient: Option<TextGradientPaint>,
) {
    for index in lines {
        let line = layout.get(index).unwrap();
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(glyph_run) = item else {
                continue;
            };
            let style = glyph_run.style();
            // We draw underlines under the text, then the strikethrough on top, following:
            // https://drafts.csswg.org/css-text-decor/#painting-order
            if let Some(underline) = &style.underline {
                let underline_brush = brush_override.unwrap_or(&brushes[underline.brush.0]);
                let run_metrics = glyph_run.run().metrics();
                let offset = match underline.offset {
                    Some(offset) => offset,
                    None => run_metrics.underline_offset,
                };
                let width = match underline.size {
                    Some(size) => size,
                    None => run_metrics.underline_size,
                };
                // The `offset` is the distance from the baseline to the top of the underline
                // so we move the line down by half the width
                // Remember that we are using a y-down coordinate system
                // If there's a custom width, because this is an underline, we want the custom
                // width to go down from the default expectation
                let y = glyph_run.baseline() - offset + width / 2.;

                let line = Line::new(
                    (glyph_run.offset() as f64, y as f64),
                    ((glyph_run.offset() + glyph_run.advance()) as f64, y as f64),
                );
                painter
                    .stroke(line, &Stroke::new(width.into()), underline_brush)
                    .transform(transform)
                    .draw();
            }
            let mut x = glyph_run.offset();
            let y = glyph_run.baseline();
            let run = glyph_run.run();
            let font = run.font();
            let font_size = run.font_size();
            let font_embolden = run_font_embolden(run);
            let glyph_xform = run_glyph_transform(run);
            let coords = run.normalized_coords();
            let brush = brush_override.unwrap_or(&brushes[style.brush.0]);
            let gradient = gradient.filter(|_| brush_override.is_none() && style.brush.0 == 0);
            let glyphs: SmallVec<[Glyph; 16]> = glyph_run
                .glyphs()
                .map(|glyph| {
                    let gx = x + glyph.x;
                    let gy = y + glyph.y;
                    x += glyph.advance;
                    Glyph {
                        id: glyph.id,
                        x: gx,
                        y: gy,
                    }
                })
                .collect();
            if let Some(outline) = outline.filter(|outline| outline.width > 0.) {
                painter
                    .glyphs(font, &Brush::Solid(outline.color))
                    .hint(hint)
                    .transform(transform)
                    .glyph_transform(glyph_xform)
                    .font_embolden(font_embolden)
                    .font_size(font_size)
                    .normalized_coords(coords)
                    .draw(
                        &peniko::Style::Stroke(Stroke::new(outline.width * 2.)),
                        &glyphs,
                    );
            }
            paint_glyph_fill(
                gradient,
                brush,
                &glyphs,
                glyph_em_bounds(
                    run.writing_mode(),
                    run.is_upright(),
                    font_size,
                    run.metrics().font_ascent,
                ),
                |brush, glyphs| {
                    painter
                        .glyphs(font, brush)
                        .hint(hint)
                        .transform(transform)
                        .glyph_transform(glyph_xform)
                        .font_embolden(font_embolden)
                        .font_size(font_size)
                        .normalized_coords(coords)
                        .draw(&peniko::Style::Fill(Fill::NonZero), glyphs);
                },
            );

            if let Some(strikethrough) = &style.strikethrough {
                let strikethrough_brush = brush_override.unwrap_or(&brushes[strikethrough.brush.0]);
                let run_metrics = glyph_run.run().metrics();
                let offset = match strikethrough.offset {
                    Some(offset) => offset,
                    None => run_metrics.strikethrough_offset,
                };
                let width = match strikethrough.size {
                    Some(size) => size,
                    None => run_metrics.strikethrough_size,
                };
                // The `offset` is the distance from the baseline to the *top* of the strikethrough
                // so we calculate the middle y-position of the strikethrough based on the font's
                // standard strikethrough width.
                // Remember that we are using a y-down coordinate system
                let y = glyph_run.baseline() - offset + run_metrics.strikethrough_size / 2.;

                let line = Line::new(
                    (glyph_run.offset() as f64, y as f64),
                    ((glyph_run.offset() + glyph_run.advance()) as f64, y as f64),
                );
                painter
                    .stroke(line, &Stroke::new(width.into()), strikethrough_brush)
                    .transform(transform)
                    .draw();
            }
        }
    }
}

/// Paint complete shaping clusters inside a logical UTF-8 byte range.
///
/// The supplied layout always contains the full text. Hidden glyphs retain their
/// advances, so reveal changes never reshape or move the remaining text. A
/// ligature is painted only when all of its component clusters are visible.
pub fn render_text_revealed(
    painter: &mut Painter<'_, impl PaintSink + ?Sized>,
    transform: Affine,
    layout: &Layout<BrushIndex>,
    brushes: &[Brush],
    hint: bool,
    visible_bytes: std::ops::Range<usize>,
    outline: Option<TextOutline>,
) {
    render_text_revealed_lines(
        painter,
        transform,
        layout,
        brushes,
        hint,
        visible_bytes,
        outline,
        0..layout.len(),
    );
}

#[expect(
    clippy::too_many_arguments,
    reason = "painting inputs plus independent byte and line visibility"
)]
pub(crate) fn render_text_revealed_lines(
    painter: &mut Painter<'_, impl PaintSink + ?Sized>,
    transform: Affine,
    layout: &Layout<BrushIndex>,
    brushes: &[Brush],
    hint: bool,
    visible_bytes: std::ops::Range<usize>,
    outline: Option<TextOutline>,
    lines: std::ops::Range<usize>,
) {
    render_text_faded_lines(
        painter,
        transform,
        layout,
        brushes,
        hint,
        visible_bytes,
        outline,
        lines,
        None,
        None,
        None,
    );
}
#[expect(
    clippy::too_many_arguments,
    reason = "shared shaping inputs and optional cluster opacity"
)]
pub(crate) fn render_text_faded_lines(
    painter: &mut Painter<'_, impl PaintSink + ?Sized>,
    transform: Affine,
    layout: &Layout<BrushIndex>,
    brushes: &[Brush],
    hint: bool,
    visible_bytes: std::ops::Range<usize>,
    outline: Option<TextOutline>,
    lines: std::ops::Range<usize>,
    alpha: Option<&dyn Fn(std::ops::Range<usize>) -> f32>,
    brush_override: Option<&Brush>,
    gradient: Option<TextGradientPaint>,
) {
    for index in lines {
        let line = layout.get(index).unwrap();
        let mut last_run = None;
        let mut glyph_start = 0;
        let mut visibility: SmallVec<[f32; 64]> = SmallVec::new();
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(glyph_run) = item else {
                continue;
            };
            let run = glyph_run.run();
            let bytes = run.text_range();
            if bytes.end <= visible_bytes.start || bytes.start >= visible_bytes.end {
                continue;
            }
            let style = glyph_run.style();
            let mut x = glyph_run.offset();
            let y = glyph_run.baseline();
            let font = run.font();
            let font_size = run.font_size();
            let font_embolden = run_font_embolden(run);
            let glyph_xform = run_glyph_transform(run);
            let coords = run.normalized_coords();
            let brush = brush_override.unwrap_or(&brushes[style.brush.0]);
            let gradient = gradient.filter(|_| brush_override.is_none() && style.brush.0 == 0);
            let cluster_range = run.cluster_range();
            if last_run.as_ref() != Some(&cluster_range) {
                glyph_start = 0;
                last_run = Some(cluster_range);
                visibility.clear();
                let clusters = faded_clusters(run, &visible_bytes, alpha);
                visibility.extend(run.visual_clusters().flat_map(|cluster| {
                    let opacity = clusters[cluster.path().logical_index()];
                    std::iter::repeat_n(opacity, cluster.glyphs().count())
                }));
            }
            let mut spans: SmallVec<[(f32, f32, f32); 4]> = SmallVec::new();
            let mut span_start = None;
            let mut glyphs: SmallVec<[Glyph; 16]> = SmallVec::new();
            let mut glyph_count = 0;
            let mut groups: SmallVec<[(f32, std::ops::Range<usize>); 4]> = SmallVec::new();
            for (glyph, visible) in glyph_run
                .glyphs()
                .zip(visibility[glyph_start..].iter().copied())
            {
                glyph_count += 1;
                let gx = x + glyph.x;
                let gy = y + glyph.y;
                if visible > 0. {
                    if span_start.is_some_and(|(_, a)| a != visible) {
                        let (start, a) = span_start.take().unwrap();
                        spans.push((start, x, a));
                    }
                    span_start.get_or_insert((x, visible));
                    if groups.last().is_none_or(|(a, _)| *a != visible) {
                        groups.push((visible, glyphs.len()..glyphs.len()));
                    }
                    groups.last_mut().unwrap().1.end += 1;
                    glyphs.push(Glyph {
                        id: glyph.id,
                        x: gx,
                        y: gy,
                    });
                } else if let Some((start, a)) = span_start.take() {
                    spans.push((start, x, a));
                }
                x += glyph.advance;
            }
            glyph_start += glyph_count;
            if let Some((start, a)) = span_start {
                spans.push((start, x, a));
            }
            // Decorations cover only visible spans and retain the full layout's positions.
            if let Some(underline) = &style.underline {
                let metrics = run.metrics();
                let offset = underline.offset.unwrap_or(metrics.underline_offset);
                let width = underline.size.unwrap_or(metrics.underline_size);
                let y = y - offset + width / 2.;
                for &(start, end, alpha) in &spans {
                    painter
                        .stroke(
                            Line::new(
                                (f64::from(start), f64::from(y)),
                                (f64::from(end), f64::from(y)),
                            ),
                            &Stroke::new(width.into()),
                            brush_override.unwrap_or(&brushes[underline.brush.0]),
                        )
                        .transform(transform)
                        .composite(crate::imaging::Composite {
                            alpha,
                            ..Default::default()
                        })
                        .draw();
                }
            }
            for (alpha, range) in groups {
                let glyphs = &glyphs[range];
                if let Some(outline) = outline.filter(|outline| outline.width > 0.) {
                    painter
                        .glyphs(font, &Brush::Solid(outline.color))
                        .composite(crate::imaging::Composite {
                            alpha,
                            ..Default::default()
                        })
                        .hint(hint)
                        .transform(transform)
                        .glyph_transform(glyph_xform)
                        .font_embolden(font_embolden)
                        .font_size(font_size)
                        .normalized_coords(coords)
                        .draw(
                            &peniko::Style::Stroke(Stroke::new(outline.width * 2.)),
                            glyphs,
                        );
                }
                paint_glyph_fill(
                    gradient,
                    brush,
                    glyphs,
                    glyph_em_bounds(
                        run.writing_mode(),
                        run.is_upright(),
                        font_size,
                        run.metrics().font_ascent,
                    ),
                    |brush, glyphs| {
                        painter
                            .glyphs(font, brush)
                            .composite(crate::imaging::Composite {
                                alpha,
                                ..Default::default()
                            })
                            .hint(hint)
                            .transform(transform)
                            .glyph_transform(glyph_xform)
                            .font_embolden(font_embolden)
                            .font_size(font_size)
                            .normalized_coords(coords)
                            .draw(&peniko::Style::Fill(Fill::NonZero), glyphs);
                    },
                );
            }

            if let Some(strikethrough) = &style.strikethrough {
                let strikethrough_brush = brush_override.unwrap_or(&brushes[strikethrough.brush.0]);
                let run_metrics = glyph_run.run().metrics();
                let offset = match strikethrough.offset {
                    Some(offset) => offset,
                    None => run_metrics.strikethrough_offset,
                };
                let width = match strikethrough.size {
                    Some(size) => size,
                    None => run_metrics.strikethrough_size,
                };
                // The `offset` is the distance from the baseline to the *top* of the strikethrough
                // so we calculate the middle y-position of the strikethrough based on the font's
                // standard strikethrough width.
                // Remember that we are using a y-down coordinate system
                let y = glyph_run.baseline() - offset + run_metrics.strikethrough_size / 2.;

                for &(start, end, alpha) in &spans {
                    let line = Line::new(
                        (f64::from(start), f64::from(y)),
                        (f64::from(end), f64::from(y)),
                    );
                    painter
                        .stroke(line, &Stroke::new(width.into()), strikethrough_brush)
                        .transform(transform)
                        .composite(crate::imaging::Composite {
                            alpha,
                            ..Default::default()
                        })
                        .draw();
                }
            }
        }
    }
}

fn faded_clusters(
    run: &reel_text::Run<'_, BrushIndex>,
    visible: &std::ops::Range<usize>,
    alpha: Option<&dyn Fn(std::ops::Range<usize>) -> f32>,
) -> SmallVec<[f32; 64]> {
    cluster_visibility(run, visible, 0., |range| alpha.map_or(1., |f| f(range)))
}

pub(crate) fn revealed_clusters(
    run: &reel_text::Run<'_, BrushIndex>,
    visible: &std::ops::Range<usize>,
) -> SmallVec<[bool; 64]> {
    cluster_visibility(run, visible, false, |_| true)
}

// Ligature continuations follow the start in visual order, even when the
// logical order is reversed. Paint and caret queries reveal the same groups.
fn reveal_groups<'a>(
    run: &'a reel_text::Run<'a, BrushIndex>,
) -> impl Iterator<Item = (std::ops::Range<usize>, usize)> + 'a {
    let mut clusters = run.visual_clusters().peekable();
    std::iter::from_fn(move || {
        let cluster = clusters.next()?;
        let mut range = cluster.text_range();
        let mut count = 1;
        if cluster.is_ligature_start() {
            while clusters
                .peek()
                .is_some_and(|next| next.is_ligature_continuation())
            {
                let next = clusters.next().unwrap().text_range();
                range.start = range.start.min(next.start);
                range.end = range.end.max(next.end);
                count += 1;
            }
        }
        Some((range, count))
    })
}

pub(crate) fn reveal_cluster_range(
    cluster: &reel_text::Cluster<'_, BrushIndex>,
) -> std::ops::Range<usize> {
    let range = cluster.text_range();
    if !cluster.is_ligature_start() && !cluster.is_ligature_continuation() {
        return range;
    }
    let run = cluster.run();
    reveal_groups(&run)
        .find(|(group, _)| group.contains(&range.start))
        .map_or(range, |(group, _)| group)
}

/// Linear visibility map indexed by logical cluster.
fn cluster_visibility<T: Copy>(
    run: &reel_text::Run<'_, BrushIndex>,
    visible: &std::ops::Range<usize>,
    hidden: T,
    shown: impl Fn(std::ops::Range<usize>) -> T,
) -> SmallVec<[T; 64]> {
    let mut masks = SmallVec::new();
    for (range, count) in reveal_groups(run) {
        let value = if visible.start <= range.start && range.end <= visible.end {
            shown(range)
        } else {
            hidden
        };
        masks.extend(std::iter::repeat_n(value, count));
    }
    if run.is_rtl() {
        masks.reverse();
    }
    masks
}

fn to_accesskit_color(brush: &Brush) -> Option<accesskit::Color> {
    if let Brush::Solid(color) = brush {
        let rgba = color.to_rgba8();
        Some(accesskit::Color {
            red: rgba.r,
            green: rgba.g,
            blue: rgba.b,
            alpha: rgba.a,
        })
    } else {
        None
    }
}

/// Sets AccessKit text properties from the brush(es) for the given style.
///
/// The `BrushIndex` values of the runs are indices into `brushes`.
pub fn set_accesskit_brush_properties(
    node: &mut accesskit::Node,
    style: &Style<BrushIndex>,
    brushes: &[Brush],
) {
    if let Some(color) = to_accesskit_color(&brushes[style.brush.0]) {
        node.set_foreground_color(color);
    }
    if let Some(deco) = &style.underline
        && let Some(color) = to_accesskit_color(&brushes[deco.brush.0])
    {
        node.set_underline(TextDecoration {
            style: TextDecorationStyle::Solid,
            color,
        });
    }
    if let Some(deco) = &style.strikethrough
        && let Some(color) = to_accesskit_color(&brushes[deco.brush.0])
    {
        node.set_strikethrough(TextDecoration {
            style: TextDecorationStyle::Solid,
            color,
        });
    }
}

#[cfg(test)]
mod reveal_tests;

#[cfg(test)]
mod gradient_tests;
