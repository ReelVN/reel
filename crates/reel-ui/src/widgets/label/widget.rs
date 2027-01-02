// Copyright 2019 the Xilem Authors and the Druid Authors
// SPDX-License-Identifier: Apache-2.0

use std::any::TypeId;

use accesskit::{Node, Role};
use tracing::{Span, trace_span};

use super::{Label, LinkActivated, TextBounds};
use crate::core::{
    AccessCtx, ChildrenIds, EventCtx, LayoutCtx, MeasureCtx, PaintCtx, PointerButton, PointerEvent,
    PropertiesMut, PropertiesRef, RegisterCtx, TextEvent, TextFit, TextOutline, Update, UpdateCtx,
    Widget, WidgetId, set_accesskit_brush_properties,
};
use crate::imaging::Painter;
use crate::kurbo::{Affine, Axis, Point, Rect, Size};
use crate::layout::{AsUnit, LenReq, Length};
use crate::properties::{ContentColor, LineBreaking};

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

