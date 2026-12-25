use super::*;

impl StageWidget {
    /// Inspect composed live geometry before starting raster IO. Fixed-size
    /// images can participate in this layout without an image child or pixels.
    /// The physical tree includes popup placement, camera transforms and scroll clips.
    pub(crate) fn offscreen_images(
        root: &reel_ui::app::RenderRoot,
        root_id: WidgetId,
    ) -> Vec<NodeId> {
        fn visit(widget: WidgetRef<'_, dyn Widget>, viewport: Rect, outside: &mut Vec<NodeId>) {
            if widget.ctx().is_stashed() || widget.is_cursor() {
                return;
            }
            let viewport = widget
                .ctx()
                .clip_path()
                .map(|clip| widget.ctx().window_transform().transform_rect_bbox(clip))
                .filter(|clip| clip.is_finite())
                .map_or(viewport, |clip| viewport.intersect(clip));
            if let Some(scene) = widget.downcast::<SceneWidget>() {
                // Virtual lists own their mounted window and partial presentation.
                // Effects may sample source content at a different position.
                if !scene.projection.image_branch
                    || scene.node.props.effect.is_some()
                    || matches!(scene.node.kind, NodeKind::VirtualList(_))
                {
                    return;
                }
                if scene.projection.has_fixed_image_size() {
                    let bounds = widget
                        .ctx()
                        .window_transform()
                        .transform_rect_bbox(widget.ctx().content_box());
                    // Keep one physical pixel for raster edge coverage.
                    let edge = 1. / widget.ctx().scale_factor();
                    let bounds = bounds.inflate(edge, edge);
                    let visible = bounds.intersect(viewport);
                    if bounds.is_finite() && (visible.width() <= 0. || visible.height() <= 0.) {
                        outside.push(scene.node.id);
                    }
                }
            }
            for child in widget.children() {
                visit(child, viewport, outside);
            }
        }
        let mut outside = Vec::new();
        let widget = root.get_widget(root_id).unwrap();
        let viewport = widget
            .ctx()
            .window_transform()
            .transform_rect_bbox(widget.ctx().content_box());
        visit(widget, viewport, &mut outside);
        outside.sort_unstable();
        outside
    }
}

impl StageView {
    /// Main content and popup geometry share this projection's resolved images.
    /// Check both continuous coverage and painted overflow for every visible list.
    pub(crate) fn virtual_images_visible_ready(
        &self,
        root: &reel_ui::app::RenderRoot,
        mut stages: impl Iterator<Item = WidgetId>,
        geometry: &reel_ui::app::PresentedGeometryView,
    ) -> bool {
        fn visit(
            stage: &StageWidget,
            root: &reel_ui::app::RenderRoot,
            node: &SceneNode,
            geometry: &reel_ui::app::PresentedGeometryView,
            pending: Option<&BTreeSet<NodeId>>,
        ) -> bool {
            if !node.virtual_list_branch || !node.node.props.visible {
                return true;
            }
            if let NodeKind::VirtualList(view) = &node.node.kind {
                let Some(widget) = stage
                    .nodes
                    .get(&node.node.id)
                    .and_then(|id| root.get_widget(*id))
                    .and_then(|widget| widget.downcast::<SceneWidget>())
                else {
                    return false;
                };
                let Some(list) = &widget.virtual_list else {
                    return false;
                };
                if !list.covers_viewport(view, &stage.nodes, geometry, pending) {
                    return false;
                }
            }
            node.physical_children()
                .all(|child| visit(stage, root, child, geometry, pending))
        }
        let pending = match &self.layout_images {
            LayoutImages::Partial(rows) => Some(rows.as_ref()),
            _ => None,
        };
        let Some(main) = &self.root else { return false };
        let branches = std::iter::once(main).chain(self.popups().iter().map(|popup| &popup.root));
        for node in branches {
            let Some(stage) = stages
                .next()
                .and_then(|id| root.get_widget(id))
                .and_then(|widget| widget.downcast::<StageWidget>())
            else {
                return false;
            };
            if !visit(&stage, root, node, geometry, pending) {
                return false;
            }
        }
        stages.next().is_none()
    }
}
