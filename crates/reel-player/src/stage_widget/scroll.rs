//! Reconcile authored scroll requests with measured content and native gestures.
use super::*;
use reel_ui::widgets::ScrollAlign;

pub(super) struct MountedScroll {
    pub(super) state: ScrollState,
    layout: Layout,
    baseline: Vec2,
    apply_baseline: bool,
    input: bool,
}

#[derive(PartialEq)]
enum Layout {
    Waiting,
    Measured,
    Published(Size, Size, ScrollAxis),
}

impl MountedScroll {
    pub(super) fn mount(kind: &NodeKind) -> Option<Box<Self>> {
        let NodeKind::Scroll {
            offset, overscroll, ..
        } = *kind
        else {
            return None;
        };
        let mut state = ScrollState::default();
        state.set_overscroll(overscroll);
        Some(Box::new(Self {
            state,
            layout: Layout::Waiting,
            baseline: offset,
            // With no explicit movement, the first layout may follow the end.
            apply_baseline: offset != Vec2::ZERO,
            input: false,
        }))
    }

    pub(super) fn sync(&mut self, ctx: &mut MutateCtx<'_>, previous: &NodeKind, next: &NodeKind) {
        let (
            NodeKind::Scroll {
                offset: old_offset,
                overscroll: old_overscroll,
                ..
            },
            NodeKind::Scroll {
                offset, overscroll, ..
            },
        ) = (previous, next)
        else {
            unreachable!("only a mounted scroll can update its configuration")
        };
        if old_offset != offset {
            self.baseline = *offset;
            self.apply_baseline = *offset != self.state.offset();
            ctx.request_compose();
        }
        if old_overscroll != overscroll {
            self.state.set_overscroll(*overscroll);
            ctx.invalidate_input_configuration();
            ctx.request_compose();
        }
    }

    pub(super) fn layout(
        &mut self,
        viewport: Size,
        extent: Size,
        axis: ScrollAxis,
        follow_end: bool,
        snap_y: Option<f64>,
    ) {
        self.state.set_snap_y(snap_y);
        self.state.layout(viewport, extent, axis, follow_end);
        if self.layout == Layout::Waiting {
            self.layout = Layout::Measured;
        }
    }

    pub(super) fn preview(&mut self, ctx: &mut EventCtx<'_>, event: &PointerEvent) {
        let before = self.state.translation(ScrollAlign::Start);
        self.state.preview(ctx, event);
        if before != self.state.translation(ScrollAlign::Start) {
            ctx.request_compose();
        }
    }

    pub(super) fn pointer(&mut self, ctx: &mut EventCtx<'_>, event: &PointerEvent) {
        if self.state.pointer(ctx, event) {
            self.input = true;
            ctx.request_compose();
        }
    }

    pub(super) fn reveal(&mut self, ctx: &mut UpdateCtx<'_>, rect: Rect) -> Vec2 {
        let delta = self.state.reveal(rect);
        if delta != Vec2::ZERO {
            self.input = true;
            ctx.request_compose();
        }
        delta
    }

    pub(super) fn cancel(&mut self, ctx: &mut UpdateCtx<'_>) {
        let before = self.state.translation(ScrollAlign::Start);
        self.state.cancel();
        if before != self.state.translation(ScrollAlign::Start) {
            ctx.request_compose();
        }
    }

    pub(super) fn advance(&mut self, ctx: &mut UpdateCtx<'_>, elapsed_ns: u64) {
        if self.state.advance(elapsed_ns) {
            ctx.request_compose();
        }
        if self.state.animating() {
            ctx.request_anim_frame();
        }
    }

    pub(super) fn compose(
        &mut self,
        ctx: &mut ComposeCtx<'_>,
        node: NodeId,
        axis: ScrollAxis,
        align: ScrollAlign,
    ) -> Option<(Vec2, Vec2)> {
        // A restored hidden scroll must keep its position until it has a real
        // viewport. The clamped offset becomes the baseline for the next turn.
        if ctx.is_stashed() || self.layout == Layout::Waiting {
            return None;
        }
        if std::mem::take(&mut self.apply_baseline) {
            self.state.set_offset(self.baseline);
        }
        let offset = self.state.offset();
        let viewport = self.state.viewport();
        let content = self.state.content();
        let metrics = Layout::Published(viewport, content, axis);
        if self.input || self.layout != metrics || self.baseline != offset {
            ctx.submit_action::<NodeEvent>(NodeEvent::Scroll(reel_ui::stage::NodeScroll {
                input: std::mem::take(&mut self.input),
                node,
                requested: self.baseline,
                offset,
                viewport,
                content,
            }));
            self.layout = metrics;
            self.baseline = offset;
        }
        Some((
            self.state.translation(align),
            self.state.logical_translation(align),
        ))
    }
}
