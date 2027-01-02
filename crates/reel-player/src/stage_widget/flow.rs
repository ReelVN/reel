//! Connect the shared layout algorithms to persistent stage widgets.
use super::*;
use reel_ui::layout::flow::{self, FlowChildren};

struct Children<'a>(&'a mut [SceneChild]);

impl FlowChildren for Children<'_> {
    type Widget = SceneWidget;

    fn len(&self) -> usize {
        self.0.len()
    }

    fn node(&self, index: usize) -> (&NodeKind, &NodeProps) {
        let node = &self.0[index].0;
        (&node.kind, &node.props)
    }

    fn pod(&mut self, index: usize) -> &mut WidgetPod<SceneWidget> {
        &mut self.0[index].1
    }

    fn layout_overlay(
        &mut self,
        index: usize,
        ctx: &mut LayoutCtx<'_>,
        inner: Size,
        padding: reel_ui::stage::EdgeInsets,
    ) {
        let (node, child) = &mut self.0[index];
        if matches!(node.kind, NodeKind::Cursor) {
            SceneWidget::layout_cursor(ctx, child);
            return;
        }
        let definition = node.constrained_size(inner, SizeDef::fit(inner));
        let chosen = ctx.compute_size(child, definition, inner.into());
        let origin = Point::new(
            padding.left + (inner.width - chosen.width).max(0.) * node.props.align_x,
            padding.top + (inner.height - chosen.height).max(0.) * node.props.align_y,
        );
        ctx.run_layout(child, chosen);
        ctx.place_child(child, origin);
    }
}

impl SceneWidget {
    pub(super) fn measure_flow(
        &mut self,
        ctx: &mut MeasureCtx<'_>,
        axis: Axis,
        request: LenReq,
        cross: Option<Length>,
    ) -> Length {
        flow::measure_flow(
            &self.node.kind,
            &self.node.props,
            &mut Children(&mut self.children),
            ctx,
            axis,
            request,
            cross,
        )
    }

    pub(super) fn layout_flow(&mut self, ctx: &mut LayoutCtx<'_>, size: Size) {
        flow::layout_flow(
            &self.node.kind,
            &self.node.props,
            &mut Children(&mut self.children),
            ctx,
            size,
        );
    }
}
