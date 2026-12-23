// Copyright 2019 the Xilem Authors and the Druid Authors
// SPDX-License-Identifier: Apache-2.0

use std::any::TypeId;
use std::mem::Discriminant;
use std::sync::Arc;

use accesskit::{Node, Role};
use reel_core::text::Text;
use smallvec::SmallVec;
use tracing::{Span, trace_span};
use unicode_segmentation::UnicodeSegmentation;
#[cfg(test)]
mod advance_tests;
mod paragraph;
#[cfg(test)]
mod writing_mode_tests;
use paragraph::Paragraph;

use crate::core::{
    AccessCtx, ArcStr, BrushIndex, ChildrenIds, EventCtx, LayoutCtx, MeasureCtx, PaintCtx,
    PointerButton, PointerEvent, PropertiesMut, PropertiesRef, RegisterCtx, StyleProperty,
    StyleSet, TextEvent, TextFit, TextOutline, TextShadow, Update, UpdateCtx, UsesProperty, Widget,
    WidgetId, WidgetMut, set_accesskit_brush_properties,
};
use crate::imaging::Painter;
use crate::kurbo::{Affine, Axis, Point, Rect, Size};
use crate::layout::{AsUnit, LenReq, Length};
use crate::properties::{ContentColor, LineBreaking};
use crate::reel_text::{FontContext, LayoutAccessibility, LayoutContext};
use crate::theme::default_text_styles;
use crate::{TextAlign, TextAlignOptions, theme};

/// Insertion caret segments in label coordinates for the active text layout.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextCarets {
    /// End of the complete paragraph, independently of reveal progress.
    pub full: crate::kurbo::Line,
    /// End of the last revealed cluster, or `None` before the first cluster.
    pub revealed: Option<crate::kurbo::Line>,
}

/// A text paragraph with optional inline links.
///
/// This is useful for creating interactive widgets which internally
/// need support for displaying text, such as a button.
///
/// You can customize the look of this label with the
/// [`LineBreaking`] and [`ContentColor`] properties.
/// Natural inline size and single-line shrink fitting include trailing whitespace advances.
/// Alignment positions the visible line content; trailing spaces retain their
/// advance and caret positions beyond the aligned content.
///
/// ![Styled text label](data:image/png;base64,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)
pub struct Label {
    /// Cached layouts.
    layouts: Vec<TextLayout>,
    /// Time tracking for cache usage.
    cache_time: u8,
    /// The currently active layout index.
    ///
    /// `usize::MAX` works well for none, as it will be overwritten before its used
    /// for layout access, but will be read as-is during cache eviction.
    /// During which any value larger than the cache capacity will be ignored.
    active_layout: usize,

    text: Text,
    visible_bytes: Option<std::ops::Range<usize>>,
    reveal_fade: Option<crate::core::RevealFade>,
    reveal_fades: Arc<[crate::core::RevealFadeRange]>,
    fade_graphemes: Vec<usize>,
    paint_viewport: Option<Rect>,
    paint_line_range: std::ops::Range<usize>,
    styles: StyleSet,
    text_alignment: TextAlign,
    writing_mode: crate::WritingMode,
    physical_size: Size,
    text_fit: TextFit,
    outline: Option<TextOutline>,
    shadow: Option<TextShadow>,
    gradient: Option<crate::core::TextGradient>,
    pressed_link: Option<usize>,
    hovered_link: Option<usize>,
    focused_link: usize,
    link_button: super::ButtonBehavior,

    /// Whether to hint whilst drawing the text.
    ///
    /// Should be disabled whilst an animation involving this label is ongoing.
    // TODO: What classes of animations?
    hint: bool,

    accessibility_hidden: bool,
    accessibility: LayoutAccessibility,
}

/// Content constraints in writing order. An intrinsic measurement has no block limit.
#[derive(Clone, Copy)]
struct TextBounds {
    inline: Option<f32>,
    block: Option<f32>,
    wrap: bool,
}

impl TextBounds {
    fn wrapped(inline: Option<f32>, block: Option<f32>) -> Self {
        Self {
            inline,
            block,
            wrap: true,
        }
    }

    fn wrap_width(self) -> Option<f32> {
        if self.wrap { self.inline } else { None }
    }

    fn fits(self, paragraph: &Paragraph) -> bool {
        // Whitespace can hang past a soft break without overflowing visible text.
        self.inline.is_none_or(|limit| paragraph.width() <= limit)
            && self.block.is_none_or(|limit| paragraph.height() <= limit)
    }

    fn fit_paragraph(self, minimum: f32, mut build: impl FnMut(f32) -> Paragraph) -> Paragraph {
        let mut natural = build(1.);
        if minimum >= 1. || self.fits(&natural) {
            return natural;
        }

        // Scaling all runs, spacing and ruby together is equivalent to changing
        // the available width. Reuse the shaped runs and line storage for trials.
        let mut fits_at = |scale: f32| {
            let trial = Self {
                inline: self.inline.map(|width| width / scale),
                block: self.block.map(|height| height / scale),
                wrap: self.wrap,
            };
            if let Some(width) = trial.wrap_width() {
                natural.break_lines_for_measurement(Some(width));
            }
            trial.fits(&natural)
        };
        let mut lower = minimum;
        let mut upper = 1.;
        if minimum == 0. || fits_at(minimum) {
            // Twelve bisections resolve a 16 px range to less than 0.004 px.
            for _ in 0..12 {
                let scale = (lower + upper) * 0.5;
                if fits_at(scale) {
                    lower = scale;
                } else {
                    upper = scale;
                }
            }
        }
        drop(natural);

        // At an exact break, rounding advances at the final font size can push
        // one cluster onto the next line. Step back by one search interval first.
        let mut step = upper - lower;
        let mut fitted = build(lower);
        while lower > minimum && !self.fits(&fitted) {
            lower = (lower - step).max(minimum);
            step *= 2.;
            fitted = build(lower);
        }
        fitted
    }
}

/// Text layout computation inputs and output.
struct TextLayout {
    /// Computed text layout.
    layout: Paragraph,
    bounds: TextBounds,
    /// Text alignment of this layout.
    alignment: TextAlign,
    /// Text alignment width of this layout.
    alignment_width: f32,
    /// Last use timestamp for cache eviction purposes.
    last_used: u8,
}

impl TextLayout {
    /// Text layout width differences less than 0.01 pixels can be considered equal.
    const EPSILON: f32 = 0.01;

    fn new(layout: Paragraph, bounds: TextBounds, timestamp: u8) -> Self {
        Self {
            layout,
            bounds,
            alignment: TextAlign::Start,
            alignment_width: -1., // Not aligned yet
            last_used: timestamp,
        }
    }

    fn matches_fit(&self, bounds: TextBounds) -> bool {
        if self.bounds.inline != bounds.inline || self.bounds.wrap != bounds.wrap {
            return false;
        }
        if self.bounds.block == bounds.block {
            return true;
        }
        // A natural-height measurement also serves a fixed box if it fits.
        // Never carry a reduction made for a short box into a taller one.
        let independent_of_height = self.bounds.block.is_none() || self.layout.scale() == 1.;
        independent_of_height
            && bounds
                .block
                .is_none_or(|limit| self.layout.height() <= limit)
    }

    /// Discards this layout, making it an obvious choice for cache eviction.
    fn discard(&mut self) {
        // Mark it as least recently used.
        self.last_used = 0;
        // Set a fake unlikely-to-be-seen max advance so it won't get any use.
        self.bounds.inline = Some(-1.);
    }

    /// Align the text layout.
    ///
    /// This method ensures that alignment only happens when the inputs have changed.
    fn align(&mut self, alignment: TextAlign, alignment_width: f32) {
        if self.alignment == alignment
            && (self.alignment_width - alignment_width).abs() < Self::EPSILON
        {
            return;
        }
        self.alignment = alignment;
        self.alignment_width = alignment_width;
        self.layout.align(
            Some(self.alignment_width),
            self.alignment,
            TextAlignOptions::default(),
        );
    }

    /// Returns `true` if this layout would be the result for `max_advance`.
    ///
    /// For example:
    ///
    /// `compute_layout(max_advance == 10) => layout.width == 8`
    /// is also valid for `max_advance == 9`.
    ///
    /// This check assumes that Parley does greedy line-breaking,
    /// which it does at the time of writing this.
    fn satisfies(&self, max_advance: Option<f32>) -> bool {
        if self.bounds.inline == max_advance {
            return true;
        }

        // Check if the specified constraint is compatible with this layout's constraint.
        self.bounds.inline.is_none_or(|layout_max_advance| {
            max_advance.is_some_and(|max_advance| {
                layout_max_advance - max_advance + Self::EPSILON >= 0.
            })
        }) &&
        // Check if the computed layout fits into the specified constraint.
        max_advance.is_none_or(|max_advance| {
            max_advance - self.layout.width() + Self::EPSILON >= 0.
        })
    }

    /// Returns `true` if this layout was more constrained than `max_advance`.
    fn more_constrained(&self, max_advance: Option<f32>) -> bool {
        self.bounds.inline.is_some_and(|layout_max_advance| {
            max_advance.is_none_or(|max_advance| layout_max_advance < max_advance)
        })
    }

    /// Returns `true` if the layouts are equal.
    ///
    /// That is if they have the same number of line breaks with the same reason at the same places.
    fn equals(&self, other: &Self) -> bool {
        if self.layout.scale() != other.layout.scale() || self.layout.len() != other.layout.len() {
            return false;
        }
        let mut a = self.layout.lines();
        let mut b = other.layout.lines();
        loop {
            match (a.next(), b.next()) {
                (None, None) => return true,
                (Some(a_line), Some(b_line)) => {
                    if a_line.break_reason() != b_line.break_reason() {
                        return false;
                    }
                    if a_line.text_range() != b_line.text_range() {
                        return false;
                    }
                    let boxes = |item| match item {
                        crate::reel_text::PositionedLayoutItem::InlineBox(b) => Some(b.id),
                        _ => None,
                    };
                    if !a_line
                        .items()
                        .filter_map(boxes)
                        .eq(b_line.items().filter_map(boxes))
                    {
                        return false;
                    }
                }
                _ => return false,
            }
        }
    }
}

// --- MARK: BUILDERS
impl Label {
    /// Creates a new label with the given text.
    ///
    // This is written out fully to appease rust-analyzer; StyleProperty is imported but not recognised.
    /// To change the font size, use `with_style`, setting [`StyleProperty::FontSize`](crate::reel_text::StyleProperty::FontSize).
    pub fn new(text: impl Into<ArcStr>) -> Self {
        let mut styles = StyleSet::new(theme::TEXT_SIZE_NORMAL);
        default_text_styles(&mut styles);
        Self {
            layouts: Vec::new(),
            cache_time: 0,
            active_layout: usize::MAX,
            text: Text::from(text.into()),
            visible_bytes: None,
            reveal_fade: None,
            reveal_fades: Arc::default(),
            fade_graphemes: Vec::new(),
            paint_viewport: None,
            paint_line_range: 0..0,
            styles,
            text_alignment: TextAlign::Start,
            writing_mode: crate::WritingMode::HorizontalTb,
            physical_size: Size::ZERO,
            text_fit: TextFit::None,
            outline: None,
            shadow: None,
            gradient: None,
            pressed_link: None,
            hovered_link: None,
            focused_link: 0,
            link_button: Default::default(),
            hint: true,
            accessibility_hidden: false,
            accessibility: LayoutAccessibility::default(),
        }
    }

    /// Paint only complete shaping clusters inside this UTF-8 range while laying
    /// out the complete text.
    ///
    /// # Panics
    /// Panics when the range is reversed, exceeds the text, or is not on UTF-8 boundaries.
    pub fn with_visible_bytes(mut self, range: std::ops::Range<usize>) -> Self {
        assert!(
            range.start <= range.end
                && range.end <= self.text.len()
                && self.text.is_char_boundary(range.start)
                && self.text.is_char_boundary(range.end)
        );
        self.visible_bytes = Some(range);
        self
    }

    pub fn with_rich_text(mut self, text: Text) -> Self {
        self.text = text;
        self.index_fade_graphemes();
        self
    }

    /// Set a scalar opacity wavefront while preserving the shaped text layout.
    pub fn with_reveal_fade(mut self, fade: Option<crate::core::RevealFade>) -> Self {
        self.reveal_fade = fade;
        self.index_fade_graphemes();
        self
    }
    /// Set independent main-text opacity ranges without splitting or reshaping text.
    /// Ranges use validated scalar byte boundaries and include touched graphemes.
    pub fn with_reveal_fades(mut self, fades: Arc<[crate::core::RevealFadeRange]>) -> Self {
        self.reveal_fades = fades;
        self.index_fade_graphemes();
        self
    }
    fn index_fade_graphemes(&mut self) {
        if self.reveal_fade.is_none() && self.reveal_fades.is_empty() {
            self.fade_graphemes = Vec::new();
            return;
        }
        self.fade_graphemes.clear();
        self.fade_graphemes
            .extend(self.text.grapheme_indices(true).map(|(i, _)| i));
    }
    /// Update only painting and input eligibility; no shaping/layout work.
    pub fn set_reveal_fade(this: &mut WidgetMut<'_, Self>, fade: Option<crate::core::RevealFade>) {
        if this.widget.reveal_fade != fade {
            let was_enabled =
                this.widget.reveal_fade.is_some() || !this.widget.reveal_fades.is_empty();
            this.widget.reveal_fade = fade;
            let enabled = fade.is_some() || !this.widget.reveal_fades.is_empty();
            if was_enabled != enabled {
                this.widget.index_fade_graphemes();
            }
            this.ctx.request_paint_only();
            this.ctx.request_accessibility_update();
        }
    }

    /// Update range opacity and input eligibility while retaining the cached shape,
    /// line breaks and grapheme index. The author boundary admits at most 32 ranges.
    pub fn set_reveal_fades(
        this: &mut WidgetMut<'_, Self>,
        fades: Arc<[crate::core::RevealFadeRange]>,
    ) {
        if this.widget.reveal_fades != fades {
            let was_enabled =
                this.widget.reveal_fade.is_some() || !this.widget.reveal_fades.is_empty();
            this.widget.reveal_fades = fades;
            let enabled = this.widget.reveal_fade.is_some() || !this.widget.reveal_fades.is_empty();
            if was_enabled != enabled {
                this.widget.index_fade_graphemes();
            }
            this.ctx.request_paint_only();
            this.ctx.request_accessibility_update();
        }
    }

    /// Sets a style property for the new label.
    ///
    /// Setting [`StyleProperty::Brush`](crate::reel_text::StyleProperty::Brush) is not supported.
    /// Use the [`ContentColor`] property instead.
    ///
    /// To set a style property on an active label, use [`insert_style`](Self::insert_style).
    pub fn with_style(mut self, property: impl Into<StyleProperty>) -> Self {
        self.insert_style_inner(property.into());
        self
    }

    /// Sets a style property for the new label, returning the old value.
    ///
    /// Most users should prefer [`with_style`](Self::with_style) instead.
    pub fn try_with_style(
        mut self,
        property: impl Into<StyleProperty>,
    ) -> (Self, Option<StyleProperty>) {
        let old = self.insert_style_inner(property.into());
        (self, old)
    }

    /// Sets the alignment of the text.
    ///
    /// Text alignment might have unexpected results when the label has no horizontal constraints.
    /// To modify this on an active label, use [`set_text_alignment`](Self::set_text_alignment).
    pub fn with_text_alignment(mut self, text_alignment: TextAlign) -> Self {
        self.text_alignment = text_alignment;
        self
    }

    /// Select paragraph inline and block axes; vertical glyph orientation is mixed Unicode.
    pub fn with_writing_mode(mut self, writing_mode: crate::WritingMode) -> Self {
        self.writing_mode = writing_mode;
        self
    }

    /// Select how to fit the entire paragraph into its assigned content box.
    pub fn with_text_fit(mut self, fit: TextFit) -> Self {
        self.text_fit = fit;
        self
    }
    /// Paint the base foreground with a gradient; explicit inline colors take precedence.
    pub fn with_gradient(mut self, gradient: Option<crate::core::TextGradient>) -> Self {
        self.gradient = gradient;
        self
    }

    /// Set foreground paint without invalidating the shaped text layout.
    pub fn set_gradient(
        this: &mut WidgetMut<'_, Self>,
        gradient: Option<crate::core::TextGradient>,
    ) {
        if this.widget.gradient != gradient {
            this.widget.gradient = gradient;
            this.ctx.request_paint_only();
        }
    }

    /// Set the independent text shadow.
    pub fn with_shadow(mut self, shadow: Option<TextShadow>) -> Self {
        self.shadow = shadow;
        self
    }

    pub fn with_outline(mut self, outline: Option<TextOutline>) -> Self {
        self.outline = outline;
        self
    }

    /// Sets whether [hinting](https://en.wikipedia.org/wiki/Font_hinting) will be used for this label.
    ///
    /// Hinting is a process where text is drawn "snapped" to pixel boundaries to improve fidelity.
    /// The default is true, i.e. hinting is enabled by default.
    ///
    /// This should be set to false if the label will be animated at creation.
    /// The kinds of relevant animations include changing variable font parameters,
    /// translating or scaling.
    /// Failing to do so will likely lead to an unpleasant shimmering effect, as different parts of the
    /// text "snap" at different times.
    ///
    /// To modify this on an active label, use [`set_hint`](Self::set_hint).
    // TODO: Should we tell each widget if smooth scrolling is ongoing so they can disable their hinting?
    // Alternatively, we should automate disabling hinting at the Vello layer when composing.
    pub fn with_hint(mut self, hint: bool) -> Self {
        self.hint = hint;
        self
    }

    /// Sets whether this label is hidden from the accessibility tree.
    pub fn accessibility_hidden(mut self, hidden: bool) -> Self {
        self.accessibility_hidden = hidden;
        self
    }

    /// Shared logic between `with_style` and `insert_style`
    fn insert_style_inner(&mut self, property: StyleProperty) -> Option<StyleProperty> {
        if let StyleProperty::Brush(idx @ BrushIndex(1..))
        | StyleProperty::UnderlineBrush(Some(idx @ BrushIndex(1..)))
        | StyleProperty::StrikethroughBrush(Some(idx @ BrushIndex(1..))) = &property
        {
            debug_panic!(
                "Can't set a non-zero brush index ({idx:?}) on a `Label`, as it only supports global styling."
            );
        }
        self.styles.insert(property)
    }
}

// --- MARK: METHODS
impl Label {
    /// Returns a reference to the current text of this label.
    ///
    /// To update the text of an active label, use [`set_text`](Self::set_text).
    pub fn text(&self) -> &ArcStr {
        self.text.plain()
    }

    /// Returns the lower endpoint of the complete text's final insertion caret
    /// in label coordinates, using the active layout. Empty or unlaid text has no endpoint.
    pub fn text_end(&self) -> Option<Point> {
        self.text_caret().map(|caret| caret.p1)
    }

    /// Returns the final insertion caret segment in label coordinates. Its length
    /// follows the complete text's actual line metrics, including rich text and ruby.
    /// Empty or unlaid text has no caret.
    pub fn text_caret(&self) -> Option<crate::kurbo::Line> {
        self.layouts
            .get(self.active_layout)?
            .layout
            .text_caret()
            .map(|caret| self.axes() * caret)
    }

    /// Return both carets from the active layout. The visible byte range
    /// selects complete clusters independently of fade opacity. Empty or
    /// unlaid text has no carets.
    pub fn text_carets(&self) -> Option<TextCarets> {
        let full = self.text_caret()?;
        let revealed = match &self.visible_bytes {
            Some(range) if range.is_empty() => None,
            Some(range) if range.start != 0 || range.end < self.text.len() => self.layouts
                [self.active_layout]
                .layout
                .caret_after(range.clone())
                .map(|caret| self.axes() * caret),
            _ => Some(full),
        };
        Some(TextCarets { full, revealed })
    }
}

// --- MARK: WIDGETMUT
impl Label {
    // Note: These docs are lazy, but also have a decreased likelihood of going out of date.
    /// The runtime equivalent of [`with_style`](Self::with_style).
    ///
    /// Setting [`StyleProperty::Brush`](crate::reel_text::StyleProperty::Brush) is not supported.
    /// Use the [`ContentColor`] property instead.
    pub fn insert_style(
        this: &mut WidgetMut<'_, Self>,
        property: impl Into<StyleProperty>,
    ) -> Option<StyleProperty> {
        let old = this.widget.insert_style_inner(property.into());

        this.widget.clear_cache();
        this.ctx.request_layout();
        old
    }

    /// Keeps only the styles for which `f` returns true.
    ///
    /// Styles which are removed return to Parley's default values.
    /// In most cases, these are the defaults for this widget.
    ///
    /// Of note, behaviour is unspecified for unsetting the [`FontSize`](crate::reel_text::StyleProperty::FontSize).
    pub fn retain_styles(this: &mut WidgetMut<'_, Self>, f: impl FnMut(&StyleProperty) -> bool) {
        this.widget.styles.retain(f);

        this.widget.clear_cache();
        this.ctx.request_layout();
    }

    /// Removes the style with the discriminant `property`.
    ///
    /// To get the discriminant requires constructing a valid `StyleProperty` for the
    /// the desired property and passing it to [`core::mem::discriminant`].
    /// Getting this discriminant is usually possible in a `const` context.
    ///
    /// Styles which are removed return to Parley's default values.
    /// In most cases, these are the defaults for this widget.
    ///
    /// Of note, behaviour is unspecified for unsetting the [`FontSize`](crate::reel_text::StyleProperty::FontSize).
    pub fn remove_style(
        this: &mut WidgetMut<'_, Self>,
        property: Discriminant<StyleProperty>,
    ) -> Option<StyleProperty> {
        let old = this.widget.styles.remove(property);

        this.widget.clear_cache();
        this.ctx.request_layout();
        old
    }

    /// Replaces the text of this widget.
    pub fn set_text(this: &mut WidgetMut<'_, Self>, new_text: impl Into<ArcStr>) {
        Self::set_rich_text(this, Text::from(new_text.into()));
    }

    pub fn set_rich_text(this: &mut WidgetMut<'_, Self>, text: Text) {
        this.ctx.set_interactive(text.has_links(), text.has_links());
        this.widget.text = text;
        this.widget.pressed_link = None;
        this.widget.hovered_link = None;
        this.widget.focused_link = 0;
        this.widget.link_button = Default::default();
        this.widget.visible_bytes = None;
        this.widget.index_fade_graphemes();

        this.widget.clear_cache();
        this.ctx.request_layout();
    }

    /// Update reveal without clearing the full-text layout cache or requesting layout.
    ///
    /// # Panics
    /// Panics when the range is reversed, exceeds the text, or is not on UTF-8 boundaries.
    pub fn set_visible_bytes(this: &mut WidgetMut<'_, Self>, range: std::ops::Range<usize>) {
        assert!(
            range.start <= range.end
                && range.end <= this.widget.text.len()
                && this.widget.text.is_char_boundary(range.start)
                && this.widget.text.is_char_boundary(range.end)
        );
        if this.widget.visible_bytes.as_ref() != Some(&range) {
            this.widget.visible_bytes = Some(range);
            this.ctx.request_paint_only();
            this.ctx.request_accessibility_update();
        }
    }

    /// The runtime equivalent of [`with_text_alignment`](Self::with_text_alignment).
    pub fn set_text_alignment(this: &mut WidgetMut<'_, Self>, text_alignment: TextAlign) {
        this.widget.text_alignment = text_alignment;
        this.ctx.request_layout();
    }

    /// Change paragraph axes and invalidate only the affected label's layout cache.
    pub fn set_writing_mode(this: &mut WidgetMut<'_, Self>, writing_mode: crate::WritingMode) {
        if this.widget.writing_mode != writing_mode {
            this.widget.writing_mode = writing_mode;
            this.widget.clear_cache();
            this.ctx.request_layout();
        }
    }

    /// Change the fitting policy, invalidating the previous paragraph sizes.
    pub fn set_text_fit(this: &mut WidgetMut<'_, Self>, fit: TextFit) {
        if this.widget.text_fit != fit {
            this.widget.text_fit = fit;
            this.widget.clear_cache();
            this.ctx.request_layout();
        }
    }

    pub fn set_outline(this: &mut WidgetMut<'_, Self>, outline: Option<TextOutline>) {
        if this.widget.outline != outline {
            let width = |value: Option<TextOutline>| value.map_or(0., |o| o.width);
            if width(this.widget.outline) != width(outline) {
                // Ink bounds change; the shaped paragraph remains cached.
                this.ctx.request_layout();
            } else {
                this.ctx.request_paint_only();
            }
            this.widget.outline = outline;
        }
    }
    /// Update shadow color or ink extent while preserving cached text layout.
    pub fn set_shadow(this: &mut WidgetMut<'_, Self>, shadow: Option<TextShadow>) {
        if this.widget.shadow != shadow {
            if this.widget.shadow.map(|s| s.offset) != shadow.map(|s| s.offset) {
                this.ctx.request_layout();
            } else {
                this.ctx.request_paint_only();
            }
            this.widget.shadow = shadow;
        }
    }

    /// The runtime equivalent of [`with_hint`](Self::with_hint).
    pub fn set_hint(this: &mut WidgetMut<'_, Self>, hint: bool) {
        this.widget.hint = hint;
        this.ctx.request_paint_only();
    }
}

impl Label {
    /// Clears the text layout cache.
    ///
    /// Call this whenever text, styles, or fonts have changed.
    fn clear_cache(&mut self) {
        self.layouts.clear();
        self.active_layout = usize::MAX;
    }

    /// Total number of text layouts to cache.
    ///
    /// Must be at least `2`, to allow for one active layout and one speculative one.
    /// Must be less than `u8::MAX` because it's also used as the cache time reset value.
    const CACHE_CAPACITY: usize = 5;

    /// Increments and returns the cache timestamp.
    fn cache_time(&mut self) -> u8 {
        if self.cache_time == u8::MAX {
            // Compress all last_used timestamps
            let n = self.layouts.len();
            let mut idx: SmallVec<[usize; Self::CACHE_CAPACITY]> = (0..n).collect();
            idx.sort_unstable_by_key(|&i| self.layouts[i].last_used);
            for (rank, &i) in idx.iter().enumerate() {
                self.layouts[i].last_used =
                    u8::try_from(rank).expect("layout cache has at most five entries");
            }
            self.cache_time =
                u8::try_from(Self::CACHE_CAPACITY).expect("layout cache capacity fits u8");
        } else {
            self.cache_time += 1;
        }
        self.cache_time
    }

    /// Keep the active layout intact during speculative measurement.
    fn cache_layout(&mut self, layout: TextLayout) -> usize {
        if self.layouts.len() < Self::CACHE_CAPACITY {
            self.layouts.push(layout);
            return self.layouts.len() - 1;
        }
        let (index, slot) = self
            .layouts
            .iter_mut()
            .enumerate()
            .filter(|(index, _)| *index != self.active_layout)
            .min_by_key(|(_, entry)| entry.last_used)
            .unwrap();
        *slot = layout;
        index
    }

    fn build_and_break(
        &mut self,
        font_ctx: &mut FontContext,
        layout_ctx: &mut LayoutContext<BrushIndex>,
        bounds: TextBounds,
    ) -> usize {
        let min_font_size = match self.text_fit {
            TextFit::None => {
                return self.build_scaled(font_ctx, layout_ctx, bounds.wrap_width(), 1.);
            }
            TextFit::WrapShrink { min_font_size } => {
                return self.wrap_shrink(font_ctx, layout_ctx, bounds, min_font_size);
            }
            TextFit::Shrink { min_font_size } => min_font_size,
        };
        let natural = self.build_scaled(font_ctx, layout_ctx, None, 1.);
        let Some(width) = bounds.inline else {
            return natural;
        };
        let advance = self.layouts[natural].layout.full_width();
        if advance <= width || advance == 0. {
            return natural;
        }
        let minimum = self.minimum_scale(min_font_size);
        let scale = (width / advance).max(minimum).clamp(0., 1.);
        self.build_scaled(font_ctx, layout_ctx, None, scale)
    }

    fn minimum_scale(&self, min_font_size: f32) -> f32 {
        let font_size = self
            .styles
            .inner()
            .values()
            .find_map(|p| match p {
                StyleProperty::FontSize(size) => Some(*size),
                _ => None,
            })
            .unwrap_or(theme::TEXT_SIZE_NORMAL);
        if font_size > 0. {
            (min_font_size / font_size).min(1.)
        } else {
            1.
        }
    }

    fn wrap_shrink(
        &mut self,
        font_ctx: &mut FontContext,
        layout_ctx: &mut LayoutContext<BrushIndex>,
        bounds: TextBounds,
        min_font_size: f32,
    ) -> usize {
        let timestamp = self.cache_time();
        for (index, entry) in self.layouts.iter_mut().enumerate() {
            if entry.matches_fit(bounds) {
                entry.last_used = timestamp;
                return index;
            }
        }

        let minimum = self.minimum_scale(min_font_size);
        let paragraph = bounds.fit_paragraph(minimum, |scale| {
            Paragraph::build(
                font_ctx,
                layout_ctx,
                &self.text,
                &self.styles,
                bounds.wrap_width(),
                scale,
                scale == 1.,
                self.writing_mode,
            )
        });
        self.cache_layout(TextLayout::new(paragraph, bounds, timestamp))
    }

    fn build_scaled(
        &mut self,
        font_ctx: &mut FontContext,
        layout_ctx: &mut LayoutContext<BrushIndex>,
        max_advance: Option<f32>,
        scale: f32,
    ) -> usize {
        let timestamp = self.cache_time();

        // Check if the cache already has a suitable entry.
        // A suitable entry is one that was calculated with the same or larger constraint,
        // and resulted in a layout that still fits within this newly requested constraint.
        for (idx, layout) in self.layouts.iter_mut().enumerate() {
            if layout.layout.scale() == scale && layout.satisfies(max_advance) {
                layout.last_used = timestamp;
                return idx;
            }
        }

        // Text, styles, fonts and writing mode invalidate this whole cache.
        // Equal-scale entries already own the shaping needed for a new width.
        let paragraph = if let Some(layout) = self
            .layouts
            .iter()
            .find(|layout| layout.layout.scale() == scale)
        {
            layout.layout.reflow(max_advance)
        } else {
            Paragraph::build(
                font_ctx,
                layout_ctx,
                &self.text,
                &self.styles,
                max_advance,
                scale,
                self.text_fit == TextFit::None,
                self.writing_mode,
            )
        };

        let bounds = TextBounds::wrapped(max_advance, None);
        let mut idx = self.cache_layout(TextLayout::new(paragraph, bounds, timestamp));

        // Check if the layout result matches an existing cache entry.
        // This happens when slightly increasing max_advance, as we can't then safely pre-identify
        // an existing cache entry because more text might fit inside this new larger constraint.
        // However, if it actually resulted in the same layout as with a slightly lower constraint,
        // then we don't want to have two cache entries with the same identical layout result.
        if let Some((equal_idx, _)) = self
            .layouts
            .iter()
            .enumerate()
            // Only those that are more constrained than the new constraint are viable.
            .filter(|(_, layout)| layout.more_constrained(max_advance))
            // We want the one that is closest to the new constraint.
            .max_by(|a, b| {
                // Because we only look at more constrained entries,
                // these are all guaranteed to be Option::Some.
                a.1.bounds
                    .inline
                    .unwrap()
                    .total_cmp(&b.1.bounds.inline.unwrap())
            })
            // Make sure that it actually matches the new layout.
            .filter(|(_, layout)| layout.equals(&self.layouts[idx]))
        {
            // Though these two layouts are equal, we want to keep the older one.
            // Because the old one might be the currently active layout.
            let equal_layout = &mut self.layouts[equal_idx];
            // Mark the old layout as applicable up to this new constraint.
            equal_layout.bounds.inline = max_advance;
            equal_layout.last_used = timestamp;

            // Discard the new layout that we just created as it is a duplicate.
            let layout = &mut self.layouts[idx];
            layout.discard();

            // Return the updated old entry.
            idx = equal_idx;
        }

        idx
    }
}

impl UsesProperty<ContentColor> for Label {}
impl UsesProperty<LineBreaking> for Label {}

#[derive(Clone, Debug, PartialEq)]
pub struct LinkActivated {
    pub id: ArcStr,
    pub text: Text,
}
impl Label {
    fn axes(&self) -> Affine {
        match self.writing_mode {
            crate::WritingMode::HorizontalTb => Affine::IDENTITY,
            crate::WritingMode::VerticalRl => {
                Affine::new([0., 1., -1., 0., self.physical_size.width, 0.])
            }
            crate::WritingMode::VerticalLr => Affine::new([0., 1., 1., 0., 0., 0.]),
        }
    }
    fn inline_axis(&self) -> Axis {
        if self.writing_mode.is_vertical() {
            Axis::Vertical
        } else {
            Axis::Horizontal
        }
    }
    fn link_at(&self, point: Point) -> Option<usize> {
        let point = self.axes().inverse() * point;
        let offset = self
            .layouts
            .get(self.active_layout)?
            .layout
            .hit(point.x as f32, point.y as f32)?;
        self.text
            .links()
            .iter()
            .enumerate()
            .find_map(|(index, link)| {
                (link.range.contains(&offset)
                    && self.link_visible(index)
                    && self
                        .visible_bytes
                        .as_ref()
                        .is_none_or(|r| r.start <= link.range.start && link.range.end <= r.end))
                .then_some(index)
            })
    }
    fn link_action(&self, index: usize) -> Option<LinkActivated> {
        let link = self.text.links().get(index)?;
        self.link_visible(index).then(|| LinkActivated {
            id: link.id.clone(),
            text: self.text.clone(),
        })
    }
    fn link_visible(&self, index: usize) -> bool {
        self.text.links().get(index).is_some_and(|link| {
            if crate::core::reveal_fade_alpha(
                self.reveal_fade,
                &self.reveal_fades,
                &self.fade_graphemes,
                link.range.clone(),
            ) <= 0.
            {
                return false;
            }
            self.visible_bytes
                .as_ref()
                .is_none_or(|r| r.start <= link.range.start && link.range.end <= r.end)
        })
    }
}

// --- MARK: IMPL WIDGET
impl Widget for Label {
    type Action = LinkActivated;

    fn accepts_pointer_interaction(&self) -> bool {
        self.text.has_links()
    }
    fn accepts_focus(&self) -> bool {
        self.text.has_links()
    }

    fn on_pointer_event(
        &mut self,
        ctx: &mut EventCtx<'_>,
        _: &mut PropertiesMut<'_>,
        event: &PointerEvent,
    ) {
        if ctx.is_disabled() || !ctx.input_configuration_is_current() {
            self.pressed_link = None;
            return;
        }
        match event {
            PointerEvent::Move(e) => {
                let hovered = self.link_at(ctx.local_position(e.current.position));
                if self.hovered_link != hovered {
                    self.hovered_link = hovered;
                    ctx.request_render();
                }
            }
            PointerEvent::Down(e) if e.button.is_none_or(|b| b == PointerButton::Primary) => {
                self.pressed_link = self.link_at(ctx.local_position(e.state.position));
                if let Some(index) = self.pressed_link {
                    self.focused_link = index;
                    ctx.request_focus();
                    ctx.capture_pointer_for_click();
                    ctx.set_handled();
                }
            }
            PointerEvent::Up(e) if ctx.is_active() => {
                let pressed = self.pressed_link.take();
                let hit = self.link_at(ctx.local_position(e.state.position));
                if pressed.is_some()
                    && pressed == hit
                    && let Some(action) = self.link_action(hit.unwrap())
                {
                    ctx.submit_action::<LinkActivated>(action);
                }
                ctx.set_handled();
            }
            PointerEvent::Cancel(_) => self.pressed_link = None,
            _ => {}
        }
    }
    fn on_text_event(
        &mut self,
        ctx: &mut EventCtx<'_>,
        _: &mut PropertiesMut<'_>,
        event: &TextEvent,
    ) {
        use crate::core::keyboard::{Key, NamedKey};
        if ctx.is_disabled() || !ctx.is_focus_target() || !ctx.input_configuration_is_current() {
            return;
        }
        if !self.link_visible(self.focused_link) {
            let Some(index) = (0..self.text.links().len()).find(|&i| self.link_visible(i)) else {
                return; // Unrevealed links leave confirmation to the dialogue's reveal/advance path.
            };
            self.focused_link = index;
        }
        let direction = match event {
            TextEvent::Keyboard(e) if e.state.is_down() => match &e.key {
                Key::Named(NamedKey::ArrowRight) => 1,
                Key::Named(NamedKey::ArrowLeft) => -1,
                _ => 0,
            },
            TextEvent::Navigation(e) if e.phase == crate::input::ActionPhase::Pressed => {
                match e.action {
                    crate::input::NavigationAction::Right => 1,
                    crate::input::NavigationAction::Left => -1,
                    _ => 0,
                }
            }
            _ => 0,
        };
        if direction != 0 && !self.text.links().is_empty() {
            let len = self.text.links().len() as isize;
            self.focused_link = (1..=len)
                .map(|step| {
                    (self.focused_link as isize + direction * step).rem_euclid(len) as usize
                })
                .find(|&i| self.link_visible(i))
                .unwrap();
            ctx.set_handled();
            ctx.request_render();
        } else if self.link_button.text(ctx, event).is_some()
            && let Some(action) = self.link_action(self.focused_link)
        {
            ctx.submit_action::<LinkActivated>(action);
        }
    }

    fn register_children(&mut self, _ctx: &mut RegisterCtx<'_>) {}

    fn property_changed(&mut self, ctx: &mut UpdateCtx<'_>, property_type: TypeId) {
        LineBreaking::prop_changed(ctx, property_type);
        ContentColor::prop_changed(ctx, property_type);
    }

    fn update(&mut self, ctx: &mut UpdateCtx<'_>, _props: &mut PropertiesMut<'_>, event: &Update) {
        self.link_button.update(event);
        if (!ctx.is_hovered() || ctx.is_disabled()) && self.hovered_link.take().is_some() {
            ctx.request_render();
        }
        if matches!(
            event,
            Update::DisabledChanged(true)
                | Update::StashedChanged(true)
                | Update::WindowFocusChanged(false)
        ) {
            self.pressed_link = None;
        }
        match event {
            Update::FontsChanged => {
                self.clear_cache();
                ctx.request_layout();
            }
            Update::DisabledChanged(_) | Update::FocusChanged(_) => {
                ctx.request_render();
            }
            _ => {}
        }
    }

    fn measure(
        &mut self,
        ctx: &mut MeasureCtx<'_>,
        props: &PropertiesRef<'_>,
        axis: Axis,
        len_req: LenReq,
        cross_length: Option<Length>,
    ) -> Length {
        let inline = self.inline_axis();

        let cache = ctx.property_cache();
        let line_break_mode = props.get::<LineBreaking>(cache);

        // Intrinsic measurement determines the block size. Its available space
        // is a suggestion, not a fixed height for shrinking a growing paragraph.
        let inline_space = if axis == inline {
            match len_req {
                LenReq::MinContent => Some(Length::ZERO),
                LenReq::MaxContent => None,
                LenReq::FitContent(space) => Some(space),
            }
        } else if self.text_fit == TextFit::None && len_req == LenReq::MinContent {
            cross_length.or(Some(Length::ZERO))
        } else {
            cross_length
        };
        let bounds = TextBounds {
            inline: inline_space.map(|length| length.get() as f32),
            block: None,
            wrap: *line_break_mode == LineBreaking::WordWrap,
        };

        let (font_ctx, layout_ctx) = ctx.text_contexts();
        let layout_idx = self.build_and_break(font_ctx, layout_ctx, bounds);
        let layout = &self.layouts[layout_idx];

        let length = if axis == inline {
            layout.layout.full_width() // Inline advance, including trailing whitespace
        } else {
            layout.layout.height() // Block length
        };

        length.px()
    }

    fn layout(&mut self, ctx: &mut LayoutCtx<'_>, props: &PropertiesRef<'_>, size: Size) {
        self.physical_size = size;
        let inline = self.inline_axis();

        let cache = ctx.property_cache();
        let line_break_mode = props.get::<LineBreaking>(cache);

        #[expect(
            clippy::cast_possible_truncation,
            reason = "Parley layout bounds use f32 while Masonry geometry uses f64"
        )]
        let inline_space = size.get_coord(inline) as f32;

        let bounds = TextBounds {
            inline: Some(inline_space),
            block: Some(size.get_coord(inline.cross()) as f32),
            wrap: *line_break_mode == LineBreaking::WordWrap,
        };

        let (font_ctx, layout_ctx) = ctx.text_contexts();
        self.active_layout = self.build_and_break(font_ctx, layout_ctx, bounds);
        let layout = &mut self.layouts[self.active_layout];

        layout.align(self.text_alignment, inline_space);
        ctx.set_paint_insets(
            self.outline.map_or(0., |outline| outline.width)
                + self
                    .shadow
                    .map_or(0., |s| s.offset.x.abs().max(s.offset.y.abs())),
        );

        let line_count = layout.layout.len();
        if line_count > 0 && !self.writing_mode.is_vertical() {
            let line_first = layout.layout.get(0).unwrap();
            let line_last = layout.layout.get(line_count - 1).unwrap();
            let first_baseline = line_first.metrics().baseline as f64;
            let last_baseline = line_last.metrics().baseline as f64;
            ctx.set_baselines(first_baseline, last_baseline);
        } else {
            ctx.clear_baselines();
        }

        if *line_break_mode == LineBreaking::Clip {
            let border_box = size.to_rect() + ctx.border_box_insets();
            ctx.set_clip_path(border_box);
        } else {
            ctx.clear_clip_path();
        }
    }

    fn set_paint_viewport(&mut self, viewport: Rect, content_to_window: Affine) -> bool {
        let inverse = content_to_window.inverse();
        let viewport = inverse
            .is_finite()
            .then(|| inverse.transform_rect_bbox(viewport));
        self.paint_viewport = viewport;
        let axes = self.axes();
        let mut range =
            self.layouts[self.active_layout]
                .layout
                .visible_lines(viewport, axes, self.outline);
        if let Some(shadow) = self.shadow.filter(|s| s.offset != crate::kurbo::Vec2::ZERO) {
            let shadow_range = self.layouts[self.active_layout].layout.visible_lines(
                viewport,
                Affine::translate(shadow.offset) * axes,
                self.outline,
            );
            range = range.start.min(shadow_range.start)..range.end.max(shadow_range.end);
        }
        let changed = self.paint_line_range != range;
        self.paint_line_range = range;
        changed
    }

    fn paint(
        &mut self,
        ctx: &mut PaintCtx<'_>,
        props: &PropertiesRef<'_>,
        painter: &mut Painter<'_>,
    ) {
        let cache = ctx.property_cache();
        let text_color = props.get::<ContentColor>(cache);

        let axes = self.axes();
        let layout = &mut self.layouts[self.active_layout];
        if let Some(shadow) = self.shadow.filter(|s| s.offset != crate::kurbo::Vec2::ZERO) {
            let brush = crate::peniko::Brush::Solid(shadow.color);
            layout.layout.paint_faded(
                painter,
                Affine::translate(shadow.offset) * axes,
                brush.clone(),
                self.hint,
                self.visible_bytes.clone().unwrap_or(0..self.text.len()),
                self.outline.map(|o| TextOutline {
                    width: o.width,
                    color: shadow.color,
                }),
                self.paint_viewport,
                self.reveal_fade,
                &self.reveal_fades,
                &self.fade_graphemes,
                1.,
                Some(&brush),
                None,
            );
        }
        let gradient = self
            .gradient
            .map(|gradient| crate::core::TextGradientPaint {
                gradient,
                bounds: Rect::new(
                    0.,
                    0.,
                    layout.layout.width() as f64,
                    layout.layout.height() as f64,
                ),
            });
        layout.layout.paint_faded(
            painter,
            axes,
            text_color.color.into(),
            self.hint,
            self.visible_bytes.clone().unwrap_or(0..self.text.len()),
            self.outline,
            self.paint_viewport,
            self.reveal_fade,
            &self.reveal_fades,
            &self.fade_graphemes,
            1.,
            None,
            gradient,
        );
        if let Some(index) = self
            .hovered_link
            .or_else(|| ctx.is_focus_target().then_some(self.focused_link))
            && let Some(link) = self.text.links().get(index)
            && crate::core::reveal_fade_alpha(
                self.reveal_fade,
                &self.reveal_fades,
                &self.fade_graphemes,
                link.range.clone(),
            ) > 0.
            && self
                .visible_bytes
                .as_ref()
                .is_none_or(|r| r.start <= link.range.start && link.range.end <= r.end)
        {
            layout.layout.paint_focus(
                painter,
                axes,
                link.range.clone(),
                text_color.color.into(),
                self.paint_viewport.map(|rect| {
                    let margin = self.outline.map_or(0., |outline| outline.width);
                    rect.inflate(margin, margin)
                }),
            );
        }
    }

    fn accessibility_role(&self) -> Role {
        Role::Label
    }

    fn accessibility(
        &mut self,
        ctx: &mut AccessCtx<'_>,
        props: &PropertiesRef<'_>,
        node: &mut Node,
    ) {
        if self.accessibility_hidden {
            node.set_hidden();
            return;
        }

        if self.visible_bytes.is_some()
            || self.text.markup().is_some()
            || self.writing_mode.is_vertical()
        {
            let range = self.visible_bytes.clone().unwrap_or(0..self.text.len());
            node.set_label(&self.text[range]);
            return;
        }

        let text_origin_in_border_box_space = Point::ORIGIN + ctx.border_box_translation();

        let cache = ctx.property_cache();
        let text_color = props.get::<ContentColor>(cache);

        let layout = &self.layouts[self.active_layout];

        self.accessibility.build_nodes(
            self.text.as_ref(),
            &layout.layout,
            ctx.tree_update(),
            node,
            AccessCtx::next_node_id,
            text_origin_in_border_box_space.x,
            text_origin_in_border_box_space.y,
            |node, style| set_accesskit_brush_properties(node, style, &[text_color.color.into()]),
        );
    }

    fn children_ids(&self) -> ChildrenIds {
        ChildrenIds::new()
    }

    fn make_trace_span(&self, id: WidgetId) -> Span {
        trace_span!("Label", id = id.trace())
    }

    fn get_debug_text(&self) -> Option<String> {
        Some(self.text.to_string())
    }
}

// --- MARK: TESTS

#[cfg(test)]
mod reveal_tests;

#[cfg(test)]
mod reflow_tests;
