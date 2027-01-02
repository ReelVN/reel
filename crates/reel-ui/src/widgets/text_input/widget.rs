// Copyright 2026 Reel contributors
// SPDX-License-Identifier: Apache-2.0

use std::sync::Arc;

use super::{TextInput, TextInputEvent, TextInputIntent, rect};
use crate::{
    accesskit::{Action, ActionData, Node, Role},
    core::*,
    imaging::Painter,
    kurbo::{Affine, Axis, Point, Size, Vec2},
    layout::{LenReq, Length},
    properties::ContentColor,
};

impl Widget for TextInput {
    type Action = TextInputEvent;
    fn accepts_focus(&self) -> bool {
        true
    }
    fn accepts_text_input(&self) -> bool {
        true
    }
    fn register_children(&mut self, _: &mut RegisterCtx<'_>) {}
    fn children_ids(&self) -> ChildrenIds {
        ChildrenIds::new()
    }

    fn on_pointer_event(
        &mut self,
        ctx: &mut EventCtx<'_>,
        _: &mut PropertiesMut<'_>,
        event: &PointerEvent,
    ) {
        if ctx.is_disabled() || !ctx.input_configuration_is_current() {
            return;
        }
        if matches!(event, PointerEvent::Scroll(_)) {
            if self.scroll.pointer(ctx, event) {
                ctx.set_ime_area(self.ime_area());
                ctx.request_render();
            }
            return;
        }
        let reopen_ime = ctx.is_focus_target()
            && matches!(event, PointerEvent::Down(e) if e.button.is_none_or(|b| b == PointerButton::Primary));
        let (position, extend) = match event {
            PointerEvent::Down(e) if e.button.is_none_or(|b| b == PointerButton::Primary) => {
                ctx.request_focus();
                ctx.capture_pointer();
                (e.state.position, false)
            }
            PointerEvent::Move(e) if ctx.is_active() => (e.current.position, true),
            PointerEvent::Up(_) if ctx.is_active() => {
                ctx.set_handled();
                return;
            }
            _ => return,
        };
        let point = ctx.local_position(position) - self.translation();
        let before = self.selection();
        let composing = self.composition.is_some();
        let (fonts, layout) = ctx.text_contexts();
        self.cancel_compose(fonts, layout);
        let mut driver = self.editor.driver(fonts, layout);
        if extend {
            driver.extend_selection_to_point(point.x as f32, point.y as f32);
        } else {
            driver.move_to_point(point.x as f32, point.y as f32);
        }
        self.keep_caret_visible();
        self.publish_selection(ctx, before);
        if composing || reopen_ime {
            ctx.reset_ime();
        }
        ctx.set_ime_area(self.ime_area());
        ctx.set_handled();
        ctx.request_render();
    }

    fn on_text_event(
        &mut self,
        ctx: &mut EventCtx<'_>,
        _: &mut PropertiesMut<'_>,
        event: &TextEvent,
    ) {
        self.handle_text_event(ctx, event);
    }

    fn update(&mut self, ctx: &mut UpdateCtx<'_>, _: &mut PropertiesMut<'_>, event: &Update) {
        match event {
            Update::WidgetAdded => ctx.set_ime_enabled(!self.read_only),
            Update::FocusChanged(false)
            | Update::WindowFocusChanged(false)
            | Update::DisabledChanged(true)
            | Update::StashedChanged(true) => {
                if self.pending_edit {
                    ctx.submit_action::<TextInputEvent>(TextInputEvent::CompositionCancelled);
                }
                let (fonts, layout) = ctx.text_contexts();
                self.cancel_compose(fonts, layout);
                ctx.request_layout();
            }
            Update::FocusChanged(_) | Update::WindowFocusChanged(_) => ctx.request_render(),
            Update::FontsChanged => {
                self.editor.set_scale(1.);
                self.invalidate_placeholder();
                self.geometry_dirty = true;
                self.reveal_caret = true;
                ctx.request_layout();
            }
            _ => {}
        }
    }

    fn property_changed(&mut self, ctx: &mut UpdateCtx<'_>, property: std::any::TypeId) {
        ContentColor::prop_changed(ctx, property);
    }

    fn measure(
        &mut self,
        ctx: &mut MeasureCtx<'_>,
        _: &PropertiesRef<'_>,
        axis: Axis,
        request: LenReq,
        cross_length: Option<Length>,
    ) -> Length {
        if axis == Axis::Horizontal {
            return match request {
                LenReq::FitContent(space) => space,
                _ => Length::px(160.),
            };
        }
        self.layout_at(cross_length.map(|width| width.get() as f32));
        let (fonts, layout) = ctx.text_contexts();
        Length::px(f64::from(self.editor.layout(fonts, layout).height()))
    }

    fn layout(&mut self, ctx: &mut LayoutCtx<'_>, _: &PropertiesRef<'_>, size: Size) {
        self.layout_at(Some(size.width as f32));
        if self.scroll.viewport() != size {
            self.reveal_caret = true;
        }
        let (fonts, layout) = ctx.text_contexts();
        self.editor.refresh_layout(fonts, layout);
        if let Some(selection) = self.initial_selection.take() {
            self.editor
                .driver(fonts, layout)
                .select_byte_range(selection.anchor, selection.focus);
        }
        self.refresh_placeholder(fonts, layout);
        self.update_geometry(size);
        if self.reveal_caret {
            self.keep_caret_visible();
            self.reveal_caret = false;
        }
        ctx.set_clip_path(size.to_rect());
        ctx.set_ime_area(self.ime_area());
        if let Some(replay) = self.initial_replay.take() {
            let LayoutCtx {
                geometry,
                global_state,
                widget_state,
                children,
                default_properties,
                ..
            } = ctx;
            let target = widget_state.id;
            let mut events = EventCtx {
                geometry: *geometry,
                global_state,
                widget_state,
                children: children.reborrow_mut(),
                default_properties,
                target,
                allow_pointer_capture: false,
                is_handled: false,
                propagation_stopped: false,
            };
            self.replay(&mut events, &replay);
        }
    }

    fn paint(
        &mut self,
        ctx: &mut PaintCtx<'_>,
        props: &PropertiesRef<'_>,
        painter: &mut Painter<'_>,
    ) {
        let color = props.get::<ContentColor>(ctx.property_cache()).color;
        let transform = Affine::translate(self.translation());
        if ctx.is_focus_target() {
            self.editor.selection_geometry_with(|bounds, _| {
                painter
                    .fill(rect(bounds), self.selection_color)
                    .transform(transform)
                    .draw();
            });
        }
        let layout = if self.value.is_empty() && self.composition.is_none() {
            self.placeholder_layout
                .as_ref()
                .map(|hint| &hint.layout)
                .or_else(|| self.editor.try_layout())
        } else {
            self.editor.try_layout()
        };
        if let Some(layout) = layout {
            if let Some(shadow) = self.shadow.filter(|s| s.offset != Vec2::ZERO) {
                render_text(
                    painter,
                    Affine::translate(shadow.offset) * transform,
                    layout,
                    &[shadow.color.into()],
                    true,
                    self.outline.map(|outline| TextOutline {
                        color: shadow.color,
                        ..outline
                    }),
                );
            }
            render_text(
                painter,
                transform,
                layout,
                &[color.into()],
                true,
                self.outline,
            );
        }
        if ctx.is_focus_target()
            && ctx.is_window_focused()
            && let Some(caret) = self.editor.cursor_geometry(1.)
        {
            painter
                .fill(rect(caret), self.caret_color.unwrap_or(color))
                .transform(transform)
                .draw();
        }
    }

    fn accessibility_role(&self) -> Role {
        if self.editor.is_password() {
            Role::PasswordInput
        } else if self.multiline {
            Role::MultilineTextInput
        } else {
            Role::TextInput
        }
    }
    fn accessibility(&mut self, _: &mut AccessCtx<'_>, _: &PropertiesRef<'_>, node: &mut Node) {
        if self.editor.is_password() {
            node.clear_value();
        } else {
            node.set_value(self.value.as_ref());
        }
        if let Some(placeholder) = &self.placeholder {
            node.set_placeholder(placeholder.as_ref());
        }
        if self.read_only {
            node.set_read_only();
        } else {
            node.add_action(Action::SetValue);
        }
    }
    fn on_access_event(
        &mut self,
        ctx: &mut EventCtx<'_>,
        _: &mut PropertiesMut<'_>,
        event: &AccessEvent,
    ) {
        if self.read_only || ctx.is_disabled() || !ctx.input_configuration_is_current() {
            return;
        }
        if event.action == Action::SetValue
            && let Some(ActionData::Value(text)) = &event.data
        {
            if self.pending_edit {
                ctx.submit_action::<TextInputEvent>(TextInputEvent::Deferred {
                    intent: Arc::new(TextInputIntent::ReplaceAll(Arc::from(text.as_ref()))),
                    revision: self.selection_revision,
                });
                ctx.set_handled();
            } else {
                self.replace_value(ctx, text);
            }
        }
    }

    fn get_cursor(&self, _: &QueryCtx<'_>, _: Point) -> CursorIcon {
        CursorIcon::Text
    }
}

