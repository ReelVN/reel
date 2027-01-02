//! Scene control input, layout, composition and painting.
use super::*;

impl SceneProperties {
    pub(super) fn inner_size(&self, size: Size) -> Size {
        self.props.padding.size_down(size)
    }

    fn selection_inset(&self) -> Size {
        if self.props.decorated
            && self.props.semantics != reel_ui::stage::NodeSemantics::Tab
            && matches!(self.kind, NodeKind::Toggle { .. } | NodeKind::Radio { .. })
        {
            Size::new(32., 24.)
        } else {
            Size::ZERO
        }
    }

    // A two-axis viewport scrolls freely but still stacks its children vertically.
    fn sequence_axis(&self) -> Option<Axis> {
        match self.kind {
            NodeKind::Scroll {
                axis: ScrollAxis::Horizontal,
                ..
            } => Some(Axis::Horizontal),
            NodeKind::Scroll { .. } => Some(Axis::Vertical),
            _ => None,
        }
    }
    pub(super) fn constrained_size(&self, inner: Size, available: SizeDef) -> SizeDef {
        let dimension = |axis, maximum| {
            // Stretch fills the viewport even on an unbounded scroll axis.
            if self.props.stretch.axis(axis) {
                return LenDef::Fixed(Length::px(inner.get_coord(axis)));
            }
            match (available.dim(axis), maximum) {
                (LenDef::Fixed(value), Some(limit)) => {
                    LenDef::Fixed(Length::px(value.get().min(limit)))
                }
                (LenDef::FitContent(value), Some(limit)) => {
                    LenDef::FitContent(Length::px(value.get().min(limit)))
                }
                (LenDef::MaxContent, Some(limit)) => LenDef::FitContent(Length::px(limit)),
                (value, _) => value,
            }
        };
        SizeDef::new(
            dimension(Axis::Horizontal, self.props.max_width),
            dimension(Axis::Vertical, self.props.max_height),
        )
    }
}

impl SceneWidget {
    pub(super) fn layout_cursor(ctx: &mut LayoutCtx<'_>, child: &mut WidgetPod<Self>) {
        let chosen = ctx.compute_size(child, SizeDef::MAX, ctx.window_size().into());
        ctx.run_layout(child, chosen);
        ctx.place_child(child, Point::ORIGIN);
    }
}

impl Widget for SceneWidget {
    type Action = NodeEvent;
    fn capture_included(&self) -> bool {
        self.node.props.capture_included
    }
    fn virtual_children(&self) -> Option<VirtualChildren<'_>> {
        let NodeKind::VirtualList(list) = &self.node.kind else {
            return None;
        };
        self.virtual_list.as_ref()?.virtual_children(list)
    }

    fn request_virtual_child(
        &mut self,
        ctx: &mut UpdateCtx<'_>,
        _: &mut PropertiesMut<'_>,
        target: Option<(u64, usize, bool)>,
    ) {
        self.virtual_list
            .as_mut()
            .expect("virtual navigation owner")
            .request_navigation(ctx, target);
    }
    fn on_pointer_preview(
        &mut self,
        ctx: &mut EventCtx<'_>,
        _: &mut PropertiesMut<'_>,
        event: &PointerEvent,
    ) {
        if let Some(scroll) = &mut self.scroll {
            scroll.preview(ctx, event);
        }
    }
    fn scroll_to_child(
        &mut self,
        ctx: &mut UpdateCtx<'_>,
        _: &mut PropertiesMut<'_>,
        rect: Rect,
    ) -> Rect {
        if let Some(scroll) = &mut self.scroll {
            return rect + scroll.reveal(ctx, rect - self.node.props.padding.origin());
        }
        rect
    }

    fn on_pointer_event(
        &mut self,
        ctx: &mut EventCtx<'_>,
        _: &mut PropertiesMut<'_>,
        event: &PointerEvent,
    ) {
        if let Some(state) = &mut self.scrollbar {
            let Some(parts) = self
                .children
                .first()
                .zip(self.children.get(1))
                .map(|(a, b)| [a.1.id(), b.1.id()])
            else {
                return;
            };
            let value = state.pointer(ctx, event, parts);
            self.scrollbar_proposal(ctx, value);
            return;
        }
        if let Some(scroll) = &mut self.scroll {
            scroll.pointer(ctx, event);
            return;
        }
        if let Some(input) = &mut self.input {
            if input.wheel(self.node.id, event, ctx) {
                return;
            }
            input.drag(self.node.id, event, ctx);
            if input.pointer(self.node.id, event, |e| ctx.submit_action::<NodeEvent>(e)) {
                if matches!(event, PointerEvent::Down(_)) {
                    input.pointer_focus(ctx);
                    ctx.capture_pointer();
                }
                ctx.set_handled();
            }
            return;
        }
        if self
            .slider
            .as_ref()
            .is_some_and(|slider| slider.id() == ctx.target())
            && matches!(
                event,
                PointerEvent::Down(_) | PointerEvent::Move(_) | PointerEvent::Up(_)
            )
        {
            ctx.set_handled();
        }
        if self.is_button() {
            let consumes = matches!(event, PointerEvent::Down(e) if e.button.is_none_or(|b| b == PointerButton::Primary))
                || matches!(event, PointerEvent::Up(_)) && ctx.is_active();
            let focus_on_pointer = self.accepts_focus()
                && !matches!(
                    self.node.kind,
                    NodeKind::Button {
                        focus_on_pointer: false,
                        ..
                    }
                );
            if ButtonBehavior::pointer(ctx, event, focus_on_pointer).is_some() {
                ctx.submit_action::<Self::Action>(self.activate());
                ctx.request_render();
            }
            if consumes {
                ctx.set_handled();
            }
        }
    }
    fn on_text_event(
        &mut self,
        ctx: &mut EventCtx<'_>,
        _: &mut PropertiesMut<'_>,
        event: &TextEvent,
    ) {
        if let Some(state) = &mut self.scrollbar {
            let value = state.text(ctx, event);
            self.scrollbar_proposal(ctx, value);
            return;
        }
        if let Some(input) = &mut self.input {
            use reel_ui::input::{Control, InputDeviceId, InputEvent};
            // Event propagation has already given child controls first refusal.
            // Editors retain even unhandled keys; ordinary controls may bubble
            // unrelated keys and mapped controls to their ancestor input nodes.
            if !ctx.is_text_input_focused()
                && let TextEvent::Keyboard(key) = event
                && input.key(self.node.id, key, |e| ctx.submit_action::<NodeEvent>(e))
            {
                ctx.set_handled();
            }
            // Cleanup still reaches the previous owner after focus changed.
            let cleanup = matches!(
                event,
                TextEvent::WindowFocusChange(false)
                    | TextEvent::Input(InputEvent::Cancel | InputEvent::Disconnected(_))
            );
            let editing_key = ctx.is_text_input_focused()
                && matches!(
                    event,
                    TextEvent::Keyboard(_)
                        | TextEvent::Input(InputEvent::Value {
                            device: InputDeviceId::Keyboard,
                            ..
                        })
                );
            if editing_key && !cleanup {
                return;
            }
            let raw = match event {
                TextEvent::Input(e) => Some(e.clone()),
                TextEvent::Keyboard(e) if e.repeat => {
                    if input.binds(Control::Key(e.code)) {
                        ctx.set_handled();
                    }
                    None
                }
                TextEvent::Keyboard(e) => Some(InputEvent::Value {
                    device: InputDeviceId::Keyboard,
                    control: Control::Key(e.code),
                    value: if e.state == keyboard::KeyState::Down {
                        1.
                    } else {
                        0.
                    },
                }),
                TextEvent::WindowFocusChange(false) => Some(InputEvent::Cancel),
                _ => None,
            };
            if let Some(raw) = raw
                && input.update(self.node.id, &raw, |e| ctx.submit_action::<NodeEvent>(e))
            {
                ctx.set_handled();
            }
        }
        if self.is_button() && self.button.text(ctx, event).is_some() {
            ctx.set_handled();
            ctx.submit_action::<Self::Action>(self.activate());
            ctx.request_render();
        }
        publish_interaction!(self, ctx);
    }
    fn on_access_event(
        &mut self,
        ctx: &mut EventCtx<'_>,
        _: &mut PropertiesMut<'_>,
        event: &AccessEvent,
    ) {
        if let Some(state) = &mut self.scrollbar {
            let value = state.access(ctx, event);
            self.scrollbar_proposal(ctx, value);
            return;
        }
        if self.is_button() && ButtonBehavior::access(event).is_some() {
            ctx.set_handled();
            ctx.submit_action::<Self::Action>(self.activate());
            ctx.request_render();
        }
    }
    fn on_action(
        &mut self,
        ctx: &mut ActionCtx<'_>,
        _: &mut PropertiesMut<'_>,
        action: &ErasedAction,
        source: WidgetId,
    ) {
        if matches!(
            self.node.kind,
            NodeKind::Scroll { .. } | NodeKind::VirtualList(_)
        ) && matches!(
            action.downcast_ref::<NodeEvent>(),
            Some(NodeEvent::Interaction(_))
        ) {
            ctx.request_compose();
        }
        // Control proposals bubble through the same widget ancestors as their actions.
        // Reconcile optimistic values even when the authoritative projection is unchanged.
        if action.downcast_ref::<NavigationSelection>().is_some()
            || matches!(
                action.downcast_ref::<NodeEvent>(),
                Some(NodeEvent::Change(_) | NodeEvent::Text(_))
            )
        {
            self.sync_dirty = true;
        }
        if self.label.as_ref().is_some_and(|pod| pod.id() == source)
            && let Some(link) = action.downcast_ref::<reel_ui::widgets::LinkActivated>()
        {
            ctx.submit_action::<NodeEvent>(NodeEvent::Link(reel_ui::stage::NodeLink {
                node: self.node.id,
                id: link.id.clone(),
                text: link.text.clone(),
            }));
            ctx.set_handled();
        }
        if self.slider.as_ref().is_some_and(|pod| pod.id() == source)
            && let Some(change) = action.downcast_ref::<SliderMoved>()
            && let NodeKind::Slider {
                range, value, art, ..
            } = &mut Arc::make_mut(&mut self.node).kind
        {
            *value = change.value;
            let range = *range;
            if art.thumb.is_some() {
                ctx.request_compose();
            }
            self.sync_dirty = true;
            ctx.submit_action::<NodeEvent>(NodeEvent::Change(NodeChange {
                node: self.node.id,
                value: ControlValue::Number(change.value),
                range: Some(range),
            }));
            ctx.set_handled();
        }
        if self.editor.as_ref().is_some_and(|pod| pod.id() == source)
            && let Some(event) = action.downcast_ref::<TextInputEvent>()
        {
            if let TextInputEvent::Changed { value, .. } = event {
                self.sync_dirty = true;
                if let NodeKind::TextInput { value: current, .. } =
                    &mut Arc::make_mut(&mut self.node).kind
                {
                    *current = value.clone();
                }
            }
            ctx.submit_action::<NodeEvent>(NodeEvent::Text(NodeText {
                node: self.node.id,
                event: event.clone(),
            }));
            ctx.set_handled();
        }
    }
    fn update(&mut self, ctx: &mut UpdateCtx<'_>, _: &mut PropertiesMut<'_>, event: &Update) {
        self.button.update(event);
        if matches!(
            event,
            Update::FocusChanged(false)
                | Update::WindowFocusChanged(false)
                | Update::DisabledChanged(true)
                | Update::StashedChanged(true)
                | Update::ActiveChanged(false)
        ) && let Some(state) = &mut self.scrollbar
        {
            state.cancel();
        }
        if matches!(
            event,
            Update::DisabledChanged(true)
                | Update::StashedChanged(true)
                | Update::WindowFocusChanged(false)
        ) && let Some(scroll) = &mut self.scroll
        {
            scroll.cancel(ctx);
        }
        if self.is_button()
            && matches!(
                event,
                Update::FocusChanged(_)
                    | Update::FocusVisibilityChanged(_)
                    | Update::WindowFocusChanged(_)
                    | Update::DisabledChanged(_)
            )
        {
            ctx.request_render();
        }
        if matches!(
            event,
            Update::FocusChanged(false)
                | Update::ChildFocusChanged(false)
                | Update::DisabledChanged(true)
                | Update::StashedChanged(true)
        ) && let Some(input) = &mut self.input
        {
            input.cancel(self.node.id, |e| ctx.submit_action::<NodeEvent>(e));
        }
        if matches!(event, Update::WidgetAdded) {
            ctx.set_disabled(!self.node.props.enabled);
            ctx.set_modal(self.node.props.modal && !matches!(self.node.kind, NodeKind::Popup(_)));
        }
        if matches!(event, Update::DescendantFocusChanged(_))
            && let Some(input) = &mut self.input
        {
            // Includes sibling-to-sibling moves with unchanged ancestor focus state.
            input.cancel(self.node.id, |e| ctx.submit_action::<NodeEvent>(e));
        }
        // These notifications run before the widget state's flag is committed.
        let disabled = match event {
            Update::DisabledChanged(value) => *value,
            _ => ctx.is_disabled(),
        };
        let stashed = match event {
            Update::StashedChanged(value) => *value,
            _ => ctx.is_stashed(),
        };
        if matches!(
            event,
            Update::WidgetAdded | Update::StashedChanged(_) | Update::WindowFocusChanged(_)
        ) && self.node.props.feedback_alpha as f32 > 0.
        {
            let window_focused = match event {
                Update::WindowFocusChanged(value) => *value,
                _ => ctx.is_window_focused(),
            };
            self.feedback.configure(
                self.node.props.feedback_alpha as f32,
                self.node.props.feedback_paused || stashed || !window_focused,
            );
            ctx.request_pre_paint();
            if self.feedback.running() {
                ctx.request_anim_frame();
            }
        }
        let focused = match event {
            Update::ChildFocusChanged(value) => *value,
            _ => ctx.has_focus_target(),
        };
        if self.interaction.is_some()
            && let Some(event) = self.interaction(
                InteractionState {
                    hover: ctx.has_hovered(),
                    pressed: ctx.has_active(),
                    focused,
                    focus_visible: ctx.focus_visible(),
                    disabled,
                },
                !disabled && !stashed && ctx.is_window_focused(),
            )
        {
            ctx.submit_action::<NodeEvent>(event);
        }
    }
    fn on_anim_frame(
        &mut self,
        ctx: &mut UpdateCtx<'_>,
        _: &mut PropertiesMut<'_>,
        elapsed_ns: u64,
    ) {
        if let Some(scroll) = &mut self.scroll {
            scroll.advance(ctx, elapsed_ns);
        }
        if self.feedback.advance(elapsed_ns) {
            ctx.request_pre_paint();
        }
        if self.feedback.running() {
            ctx.request_anim_frame();
        }
    }
    fn register_children(&mut self, ctx: &mut RegisterCtx<'_>) {
        if let Some(editor) = &mut self.editor {
            ctx.register_child(editor);
        }
        if let Some(slider) = &mut self.slider {
            ctx.register_child(slider);
        }
        if let Some(label) = &mut self.label {
            ctx.register_child(label);
        }
        if let Some(image) = &mut self.image {
            ctx.register_child(image);
        }
        for (_, child) in &mut self.children {
            ctx.register_child(child);
        }
    }
    fn measure(
        &mut self,
        ctx: &mut MeasureCtx<'_>,
        _: &PropertiesRef<'_>,
        axis: Axis,
        request: LenReq,
        cross: Option<Length>,
    ) -> Length {
        let props = &self.node.props;
        let maximum = if axis == Axis::Horizontal {
            props.max_width
        } else {
            props.max_height
        };
        let bounded = |value: f64| maximum.map_or(value, |limit| value.min(limit));
        let request = match (request, maximum) {
            (LenReq::FitContent(space), Some(limit)) => {
                LenReq::FitContent(Length::px(space.get().min(limit)))
            }
            (LenReq::MaxContent, Some(limit)) => LenReq::FitContent(Length::px(limit)),
            _ => request,
        };
        if let Some(fixed) = if axis == Axis::Horizontal {
            props.width
        } else {
            props.height
        } {
            return Length::px(bounded(fixed));
        }
        if matches!(self.node.kind, NodeKind::Scroll { .. })
            && let LenReq::FitContent(space) = request
        {
            return space;
        }
        if let NodeKind::VirtualList(list) = &self.node.kind {
            if axis == Axis::Vertical {
                return Length::px(list.total_height + props.padding.vertical());
            }
            if let LenReq::FitContent(space) = request {
                return space;
            }
        }
        let padding = Length::px(props.padding.axis_sum(axis));
        let cross_padding = Length::px(props.padding.axis_sum(axis.cross()));
        if reel_ui::layout::flow::is_flow(&self.node.kind) {
            return self.measure_flow(ctx, axis, request, cross);
        }
        if self.image.is_some() || self.projection.images.layout_size.is_some() {
            let other = if props.stretch.axis(axis.cross()) {
                cross.map(Length::get)
            } else if axis == Axis::Horizontal {
                props
                    .height
                    .map(|height| props.max_height.map_or(height, |max| height.min(max)))
            } else {
                props
                    .width
                    .map(|width| props.max_width.map_or(width, |max| width.min(max)))
            };
            let native = self.image_size.get_coord(axis);
            let length = other.map_or(native, |other| {
                (other - cross_padding.get()).max(0.)
                    * (native / self.image_size.get_coord(axis.cross()))
            });
            return Length::px(bounded(length + padding.get()));
        }
        let available = LenDef::from(request).reduce(padding);
        let block = if self.label.is_some() && props.writing_mode.is_vertical() {
            Axis::Horizontal
        } else {
            Axis::Vertical
        };
        let cross = if axis == block && !props.stretch.axis(axis.cross()) {
            let (fixed, maximum) = if axis == Axis::Vertical {
                (props.width, props.max_width)
            } else {
                (props.height, props.max_height)
            };
            fixed
                .map(|value| Length::px(maximum.map_or(value, |max| value.min(max))))
                .or(cross)
        } else {
            cross
        }
        .map(|value| value.saturating_sub(cross_padding));
        let context = ctx.context_size();
        let sequential = self.node.sequence_axis() == Some(axis);
        let mut total: f64 = 0.;
        if let Some(editor) = &mut self.editor {
            total = ctx
                .compute_length(editor, available, context, axis, cross)
                .get();
        }
        if let Some(slider) = &mut self.slider {
            total = ctx
                .compute_length(slider, available, context, axis, cross)
                .get();
        }
        if Self::visual_caption(&self.node).is_some()
            && let Some(label) = &mut self.label
        {
            total = ctx
                .compute_length(label, available, context, axis, cross)
                .get();
        }
        let inset = self.node.selection_inset();
        total = match axis {
            Axis::Horizontal => total + inset.width,
            Axis::Vertical => total.max(inset.height),
        };
        let mut visible = 0;
        for (node, child) in &mut self.children {
            if !node.props.visible
                || node.props.stretch.axis(axis)
                || matches!(node.kind, NodeKind::Cursor)
            {
                continue;
            }
            let length = ctx
                .compute_length(child, available, context, axis, cross)
                .get();
            if sequential {
                total += length;
            } else {
                total = total.max(length);
            }
            visible += 1;
        }
        if sequential && visible > 1 {
            total += self.node.props.gap * f64::from(visible - 1);
        }
        Length::px(bounded(total + padding.get()))
    }
    fn layout(&mut self, ctx: &mut LayoutCtx<'_>, _: &PropertiesRef<'_>, size: Size) {
        self.size = size;
        if self.node.props.clip || matches!(self.node.kind, NodeKind::Scroll { .. }) {
            ctx.set_clip_path(size.to_rect());
        } else {
            ctx.clear_clip_path();
        }
        let padding = self.node.props.padding;
        let pad_origin = Point::new(padding.left, padding.top);
        let inner = self.node.inner_size(size);
        if let Some(editor) = &mut self.editor {
            ctx.run_layout(editor, inner);
            ctx.place_child(editor, pad_origin);
        }
        if let Some(slider) = &mut self.slider {
            ctx.run_layout(slider, inner);
            ctx.place_child(slider, pad_origin);
        }
        if let Some(label) = &mut self.label {
            let present = Self::visual_caption(&self.node).is_some();
            ctx.set_stashed(label, !present);
            if present {
                let inset = self.node.selection_inset().width;
                let label_area = Size::new((inner.width - inset).max(0.), inner.height);
                let chosen = if matches!(
                    self.node.kind,
                    NodeKind::Button { .. } | NodeKind::Toggle { .. } | NodeKind::Radio { .. }
                ) {
                    ctx.compute_size(label, SizeDef::fit(label_area), label_area.into())
                } else {
                    inner
                };
                ctx.run_layout(label, chosen);
                ctx.place_child(
                    label,
                    Point::new(
                        padding.left + inset + (label_area.width - chosen.width) * 0.5,
                        padding.top + (inner.height - chosen.height) * 0.5,
                    ),
                );
            }
        }
        let mut paint_insets = if let Some(shadow) = self.node.props.box_shadow {
            let reach = shadow.spread + shadow.blur * 1.5;
            Insets::new(
                (reach - shadow.x).max(0.),
                (reach - shadow.y).max(0.),
                (reach + shadow.x).max(0.),
                (reach + shadow.y).max(0.),
            )
        } else {
            Insets::ZERO
        };
        if let (NodeKind::Particles(batch), Some(image)) =
            (&self.node.kind, &self.projection.images.image_resource)
        {
            let [width, height] = image.image_size().expect("particle image resource");
            paint_insets = batch.batches.iter().fold(paint_insets, |insets, emission| {
                let frame = emission.frame;
                let config = &emission.config;
                let max_size = (config.size + config.size_spread)
                    .max(config.size_end.unwrap_or(0.))
                    * batch.size_scale;
                let lifetime = config.max_lifetime();
                let radius = max_size * (1. + f64::from(height) / f64::from(width)) * 0.5;
                let reach: [f64; 2] = std::array::from_fn(|axis| {
                    radius
                        + (config.velocity[axis].abs() + config.spread[axis]) * lifetime
                        + 0.5 * config.acceleration[axis].abs() * lifetime * lifetime
                });
                // Birth dimensions belong to emit's snapshot, not the current
                // layout. Resizing must keep older sprites inside paint bounds.
                Insets::new(
                    insets.x0.max(reach[0] - frame.origin[0]),
                    insets.y0.max(reach[1] - frame.origin[1]),
                    insets
                        .x1
                        .max((frame.origin[0] + frame.extent[0] + reach[0] - size.width).max(0.)),
                    insets
                        .y1
                        .max((frame.origin[1] + frame.extent[1] + reach[1] - size.height).max(0.)),
                )
            });
        }
        ctx.set_paint_insets(paint_insets);
        if let Some(image) = &mut self.image {
            ctx.run_layout(image, inner);
            ctx.place_child(image, pad_origin);
        }
        if self.scrollbar.is_some() {
            self.layout_scrollbar(ctx, Rect::from_origin_size(pad_origin, inner));
            return;
        }
        if reel_ui::layout::flow::is_flow(&self.node.kind) {
            self.layout_flow(ctx, size);
            return;
        }
        if let NodeKind::VirtualList(view) = &self.node.kind {
            self.virtual_list
                .as_mut()
                .expect("mounted virtual list")
                .layout(ctx, view, &mut self.children, inner, padding);
            return;
        }

        let (flow_x, flow_y) = match self.node.kind {
            NodeKind::Scroll { axis, .. } => (axis.horizontal(), axis.vertical()),
            _ => (false, false),
        };
        let sequence = self.node.sequence_axis();
        let mut available = SizeDef::fit(inner);
        if flow_x {
            available = available.with_width(LenDef::MaxContent);
        }
        if flow_y {
            available = available.with_height(LenDef::MaxContent);
        }
        let mut cursor = 0.;
        let mut extent = Size::ZERO;
        let slider_art = match self.node.kind {
            NodeKind::Slider { art, .. } => art,
            _ => reel_ui::stage::SliderArt::default(),
        };
        for (node, child) in &mut self.children {
            ctx.set_stashed(child, !node.props.visible);
            if !node.props.visible {
                continue;
            }
            if slider_art.track == Some(node.id) {
                ctx.run_layout(child, inner);
                ctx.place_child(child, pad_origin);
                continue;
            }
            if matches!(node.kind, NodeKind::Cursor) {
                Self::layout_cursor(ctx, child);
                continue;
            }
            let mut definition = node.constrained_size(inner, available);
            let is_slider_thumb = slider_art.thumb == Some(node.id);
            if is_slider_thumb {
                let width = slider_art.thumb_width.min(inner.width);
                definition = definition.with_width(LenDef::Fixed(Length::px(width)));
            }
            let chosen = ctx.compute_size(child, definition, inner.into());
            let mut offset = Point::ORIGIN;
            if let Some(axis) = sequence
                && !node.props.stretch.axis(axis)
            {
                offset.set_coord(axis, cursor);
                cursor += chosen.get_coord(axis) + self.node.props.gap;
            }
            if !flow_x && !is_slider_thumb {
                offset.x += (inner.width - chosen.width).max(0.) * node.props.align_x;
            }
            if !flow_y {
                offset.y += (inner.height - chosen.height).max(0.) * node.props.align_y;
            }
            if !node.props.stretch.axis(Axis::Horizontal) {
                extent.width = extent.width.max(offset.x + chosen.width);
            }
            if !node.props.stretch.axis(Axis::Vertical) {
                extent.height = extent.height.max(offset.y + chosen.height);
            }
            ctx.run_layout(child, chosen);
            ctx.place_child(
                child,
                Point::new(padding.left + offset.x, padding.top + offset.y),
            );
        }
        if let NodeKind::Scroll {
            axis,
            follow_end,
            snap_y,
            ..
        } = self.node.kind
        {
            self.scroll
                .as_mut()
                .expect("mounted scroll")
                .layout(inner, extent, axis, follow_end, snap_y);
        }
    }
    fn compose(&mut self, ctx: &mut ComposeCtx<'_>) {
        if self.interaction.is_none() {
            publish_interaction!(self, ctx);
        }
        let (translation, logical_translation) =
            if let NodeKind::Scroll { align, axis, .. } = self.node.kind {
                let scroll = self.scroll.as_mut().expect("mounted scroll");
                let Some(offsets) = scroll.compose(ctx, self.node.id, axis, align) else {
                    return;
                };
                offsets
            } else {
                (Vec2::ZERO, Vec2::ZERO)
            };
        let viewport = self.virtual_viewport(ctx);
        let rows = if let Some(list) = &mut self.virtual_list {
            if ctx.is_stashed() {
                return;
            }
            let Some(rows) = list.compose(ctx, &self.node, self.size, &mut self.children, viewport)
            else {
                return;
            };
            Some(rows)
        } else {
            None
        };
        let camera = if let NodeKind::Camera(camera) = self.node.kind {
            Some(camera)
        } else {
            None
        };
        let inner = self.node.inner_size(self.size);
        let flat_view = camera.map_or(reel_ui::kurbo::Affine::IDENTITY, |view| {
            view.transform(inner)
        });
        let slider_thumb = match self.node.kind {
            NodeKind::Slider {
                art, range, value, ..
            } => art.thumb.map(|id| {
                let travel = (inner.width - art.thumb_width).max(0.);
                (id, travel * range.progress(value))
            }),
            _ => None,
        };
        for (part_index, (node, child)) in self.children.iter_mut().enumerate() {
            let view = match (camera, &node.kind) {
                (Some(camera), NodeKind::CameraPlane { distance }) => {
                    let view = camera.plane_transform(inner, *distance);
                    ctx.set_stashed(child, !node.props.visible || view.is_none());
                    let Some(view) = view else { continue };
                    view
                }
                _ => flat_view,
            };
            let transform = view * node.props.transform(ctx.child_size(child));
            let transform = if let Some((id, offset)) = slider_thumb
                && id == node.id
            {
                transform.then_translate(Vec2::new(offset - node.props.x, 0.))
            } else {
                transform
            };
            ctx.set_child_transform(child, transform);
            let row_offset = rows.map_or(0., |list| list.offset(part_index));
            // Keep scroll and row prefixes continuous until their transforms
            // combine. Rounding each layer can move a stationary reading anchor.
            ctx.set_animated_child_scroll_translation(
                child,
                translation
                    + Vec2::new(0., row_offset)
                    + if part_index == 1 {
                        self.scrollbar
                            .as_ref()
                            .map_or(Vec2::ZERO, |s| s.thumb_rect().origin().to_vec2())
                    } else {
                        Vec2::ZERO
                    },
            );
            if self.projection.children_summary.virtual_list
                && let Some(viewport) = viewport
            {
                let transform = ctx
                    .child_layout_transform(child)
                    .then_translate(logical_translation + Vec2::new(0., row_offset));
                if let Some((child, mut child_ctx)) = ctx.get_raw_mut(child)
                    && child.projection.virtual_list_branch
                {
                    child.set_virtual_viewport(
                        &mut child_ctx,
                        viewport.mapped_scrolled(transform, translation - logical_translation),
                    );
                }
            }
        }
    }
    fn pre_paint(&mut self, ctx: &mut PaintCtx<'_>, _: &PropertiesRef<'_>, _: &mut Painter<'_>) {
        ctx.set_subtree_feedback(
            self.feedback
                .sample(self.node.props.feedback_alpha as f32, self.size.to_rect()),
        );
        ctx.set_subtree_effect(
            self.node
                .props
                .effect
                .as_ref()
                .zip(self.projection.images.effect.as_ref())
                .map(|(instance, resolved)| {
                    resolved.paint(
                        instance,
                        self.size.to_rect(),
                        false,
                        self.node.props.effect_resolution_scale,
                    )
                }),
        );
        ctx.set_subtree_mask_effect(
            self.node
                .props
                .mask_effect
                .as_ref()
                .zip(self.projection.images.mask_effect.as_ref())
                .map(|(instance, resolved)| {
                    resolved.paint(
                        instance,
                        self.size.to_rect(),
                        self.node.props.mask_invert,
                        1.,
                    )
                }),
        );
        let mask = self
            .node
            .props
            .mask
            .as_ref()
            .filter(|_| self.node.props.mask_effect.is_none())
            .filter(|mask| !mask.is_image_threshold() || self.node.props.mask_progress < 1.);
        ctx.set_subtree_composite(
            self.node.props.opacity as f32,
            self.node.props.invert as f32,
            self.node.props.blend,
            mask.map(|program| PaintImageMask {
                program: program.clone(),
                images: self.projection.images.mask_images.clone(),
                bounds: self.size.to_rect(),
                parameters: [
                    self.node.props.mask_progress as f32,
                    self.node.props.mask_softness.min(f32::MAX as f64) as f32,
                    self.node.props.mask_x as f32,
                    self.node.props.mask_y as f32,
                    f32::from(self.node.props.mask_invert),
                ],
            }),
        );
    }
    fn paint(&mut self, ctx: &mut PaintCtx<'_>, _: &PropertiesRef<'_>, painter: &mut Painter<'_>) {
        let bounds = self.size.to_rect();
        let border = BorderWidth::all(Length::px(
            self.node
                .props
                .border_width
                .min(self.size.width.min(self.size.height) * 0.5),
        ));
        let radius = CornerRadius::all(Length::px(self.node.props.corner_radius));
        if let Some(shadow) = self.node.props.box_shadow
            && shadow.color[3] != 0
        {
            let shadow_rect =
                bounds.inflate(shadow.spread, shadow.spread) + Vec2::new(shadow.x, shadow.y);
            if shadow_rect.width() > 0. && shadow_rect.height() > 0. {
                let shadow_radius = (self.node.props.corner_radius + shadow.spread)
                    .max(0.)
                    .min(shadow_rect.width().min(shadow_rect.height()) * 0.5);
                let std_dev = shadow.blur * 0.5;
                if std_dev <= 0. {
                    let shape = shadow_rect.to_rounded_rect(shadow_radius);
                    if shadow_radius == 0. {
                        painter.fill(shadow_rect, color(shadow.color)).draw();
                    } else {
                        painter.fill(shape, color(shadow.color)).draw();
                    }
                } else {
                    painter.blurred_rounded_rect(reel_ui::imaging::BlurredRoundedRect {
                        rect: shadow_rect,
                        color: color(shadow.color),
                        radius: shadow_radius,
                        std_dev,
                        transform: reel_ui::kurbo::Affine::IDENTITY,
                        composite: reel_ui::imaging::Composite::default(),
                    });
                }
            }
        }
        if let Some(background) = self.node.props.background {
            let brush = match background {
                reel_ui::stage::StageBackground::Solid(c) => Background::Color(color(c)),
                reel_ui::stage::StageBackground::LinearGradient { from, to, angle } => {
                    Background::Gradient(
                        reel_ui::properties::types::Gradient::new_linear(angle.to_radians())
                            .with_stops([color(from), color(to)]),
                    )
                }
            };
            paint_background(painter, bounds, &brush, &radius);
        }
        if let NodeKind::ProgressBar { value, max } = self.node.kind
            && value > 0.
        {
            let fill = Rect::new(0., 0., bounds.width() * (value / max), bounds.height());
            paint_background(
                painter,
                fill,
                &Background::Color(color(self.node.props.color)),
                &radius,
            );
        }
        paint_border(
            painter,
            bounds,
            &BorderColor {
                color: color(self.node.props.border_color),
            },
            &border,
            &radius,
        );
        if (self.node.props.decorated
            || self.node.props.semantics == reel_ui::stage::NodeSemantics::Tab)
            && (self.is_button() || self.scrollbar.is_some())
            && ctx.is_focus_target()
            && ctx.focus_visible()
            && ctx.is_window_focused()
        {
            painter
                .stroke(
                    self.size.to_rect().inset(-2.).to_rounded_rect(3.),
                    &reel_ui::kurbo::Stroke::new(2.),
                    color(self.node.props.color),
                )
                .draw();
        }
        if let (NodeKind::Particles(batch), Some(image)) =
            (&self.node.kind, &self.projection.images.image_resource)
        {
            use reel_ui::{kurbo::Affine, peniko::ImageSampler};
            let [width, height] = image.image_size().expect("particle image resource");
            let instances = self.particle_sampler.record(batch);
            ctx.draw_resource_sprites(
                painter,
                image,
                Rect::new(0., 0., f64::from(width), f64::from(height)),
                Affine::IDENTITY,
                ImageSampler::default(),
                instances,
            );
        } else {
            self.particle_sampler = Default::default();
        }
        if let NodeKind::ImageStrip(art) = &self.node.kind {
            self.paint_strip(art, ctx, painter);
        }
        self.paint_selection(ctx, painter);
    }
    fn accessibility_role(&self) -> Role {
        match self.node.props.semantics {
            reel_ui::stage::NodeSemantics::TabList => return Role::TabList,
            reel_ui::stage::NodeSemantics::Tab => return Role::Tab,
            reel_ui::stage::NodeSemantics::Generic => {}
        }
        match self.node.kind {
            NodeKind::ScrollBar(_) => Role::ScrollBar,
            NodeKind::ProgressBar { .. } => Role::ProgressIndicator,
            NodeKind::Toggle {
                appearance: reel_ui::stage::ToggleAppearance::Checkbox,
                ..
            } => Role::CheckBox,
            NodeKind::Toggle { .. } => Role::Switch,
            NodeKind::Radio { .. } => Role::RadioButton,
            NodeKind::Button { .. } => Role::Button,
            _ => Role::GenericContainer,
        }
    }
    fn accessibility(&mut self, _: &mut AccessCtx<'_>, _: &PropertiesRef<'_>, node: &mut Node) {
        self.scrollbar_accessibility(node);
        if let NodeKind::ProgressBar { value, max } = self.node.kind {
            node.set_min_numeric_value(0.);
            node.set_max_numeric_value(max);
            node.set_numeric_value(value);
        }
        if self.node.props.semantics == reel_ui::stage::NodeSemantics::TabList {
            node.set_orientation(if matches!(self.node.kind, NodeKind::Column(_)) {
                reel_ui::accesskit::Orientation::Vertical
            } else {
                reel_ui::accesskit::Orientation::Horizontal
            });
        }
        if self.is_button() {
            node.add_action(reel_ui::accesskit::Action::Click);
            if let Some(label) = Self::caption(&self.node.kind) {
                node.set_label(label);
            }
            if let Some(value) = self.selection_state() {
                if self.node.props.semantics == reel_ui::stage::NodeSemantics::Tab {
                    node.set_selected(value);
                } else {
                    node.set_toggled(if value {
                        reel_ui::accesskit::Toggled::True
                    } else {
                        reel_ui::accesskit::Toggled::False
                    });
                }
            }
        }
    }
    fn children_ids(&self) -> ChildrenIds {
        self.label
            .iter()
            .map(WidgetPod::id)
            .chain(self.image.iter().map(WidgetPod::id))
            .chain(self.slider.iter().map(WidgetPod::id))
            .chain(self.editor.iter().map(WidgetPod::id))
            .chain(self.children.iter().map(|(_, child)| child.id()))
            .collect()
    }
    fn accepts_pointer_interaction(&self) -> bool {
        if self.node.props.pointer_events == reel_ui::stage::PointerEvents::None {
            return false;
        }
        self.is_button()
            || self.input.is_some()
            || self.scrollbar.is_some()
            || matches!(self.node.kind, NodeKind::Scroll { .. })
            || self
                .children
                .iter()
                .any(|(node, _)| matches!(node.kind, NodeKind::Cursor))
    }
    fn is_cursor(&self) -> bool {
        matches!(self.node.kind, NodeKind::Cursor)
    }
    fn accepts_focus(&self) -> bool {
        match self.node.kind {
            NodeKind::ScrollBar(view) => view.range().is_some(),
            NodeKind::Button { focusable, .. } => focusable,
            _ => self.is_button() || self.input.as_ref().is_some_and(NodeInput::accepts_focus),
        }
    }
    fn selection_group(&self) -> Option<reel_ui::core::SelectionGroup> {
        match self.node.kind {
            NodeKind::Radio {
                group: Some(id),
                selected,
                tabs,
                ..
            } => Some(reel_ui::core::SelectionGroup { id, selected, tabs }),
            _ => None,
        }
    }
    fn select_group_member(&mut self, ctx: &mut UpdateCtx<'_>, _: &mut PropertiesMut<'_>) {
        let NodeEvent::Change(change) = self.activate() else {
            unreachable!("selection group member is a radio");
        };
        ctx.submit_untyped_action(Box::new(NavigationSelection(change)));
    }
    fn accepts_multiple_pointers(&self) -> bool {
        self.input.is_some()
    }
    fn propagates_pointer_interaction(&self) -> bool {
        if self.node.props.pointer_events == reel_ui::stage::PointerEvents::None
            && self.children.is_empty()
        {
            return false;
        }
        !self.is_button()
    }
}
