use super::*;

impl StageWidget {
    /// Inspect composed live geometry before starting raster IO. Fixed images
    /// and independent overlays can participate before their pixels arrive.
    /// The physical tree includes popup placement, camera transforms and scroll clips.
    pub(crate) fn image_viewport(
        root: &reel_ui::app::RenderRoot,
        root_id: WidgetId,
    ) -> ImageViewport {
        fn visit(
            widget: WidgetRef<'_, dyn Widget>,
            parent_clip: Rect,
            overlay: bool,
            mut strips_only: bool,
            found: &mut ImageViewport,
        ) {
            strips_only |= widget.is_cursor();
            if widget.ctx().is_stashed() {
                return;
            }
            let mut viewport = widget
                .ctx()
                .clip_path()
                .map(|clip| widget.ctx().window_transform().transform_rect_bbox(clip))
                .filter(|clip| clip.is_finite())
                .map_or(parent_clip, |clip| parent_clip.intersect(clip));
            let mut stack = false;
            if let Some(scene) = widget.downcast::<SceneWidget>() {
                // Virtual lists own their mounted window and partial presentation.
                // Effects may sample source content at a different position.
                if !scene.projection.image_branch {
                    return;
                }
                let transform = widget.ctx().window_transform();
                if scene.node.props.effect.is_some() {
                    strips_only = true;
                    viewport = transform.transform_rect_bbox(widget.ctx().content_box());
                }
                strips_only |= matches!(scene.node.kind, NodeKind::VirtualList(_));
                if let NodeKind::ImageStrip(art) = &scene.node.kind
                    && viewport.width() > 0.
                    && viewport.height() > 0.
                    && transform.determinant() != 0.
                    && let Some(window) = StripWindow::visible(
                        scene.node.id,
                        art,
                        scene.strip_content(),
                        transform.inverse().transform_rect_bbox(viewport),
                    )
                {
                    found.strips.push(window);
                }
                if strips_only && !scene.projection.children_summary.strip {
                    return;
                }
                stack = scene.projection.fixed_stack();
                let edge = 1. / widget.ctx().scale_factor();
                if !strips_only && scene.projection.has_fixed_image_size() {
                    let bounds = widget
                        .ctx()
                        .window_transform()
                        .transform_rect_bbox(widget.ctx().content_box());
                    let bounds = bounds.inflate(edge, edge);
                    let visible = bounds.intersect(viewport);
                    if bounds.is_finite() && (visible.width() <= 0. || visible.height() <= 0.) {
                        found.outside.push(scene.node.id);
                    }
                } else if !strips_only && overlay && scene.projection.needs_intrinsic_image_size() {
                    // The top-left corner and basis are independent of size.
                    // Exclude only when every possible extent points away from
                    // the parent clip. The image's own clip is still unknown.
                    let p = &scene.node.props;
                    if p.align_x == 0. && p.align_y == 0. && p.anchor_x == 0. && p.anchor_y == 0. {
                        let [a, b, c, d, x, y] = widget.ctx().window_transform().as_coeffs();
                        let clip = parent_clip.inflate(edge, edge);
                        if (x > clip.x1 && a >= 0. && c >= 0.)
                            || (x < clip.x0 && a <= 0. && c <= 0.)
                            || (y > clip.y1 && b >= 0. && d >= 0.)
                            || (y < clip.y0 && b <= 0. && d <= 0.)
                        {
                            found.outside.push(scene.node.id);
                        }
                    }
                }
            }
            for child in widget.children() {
                visit(child, viewport, stack, strips_only, found);
            }
        }
        let mut found = ImageViewport::default();
        let widget = root.get_widget(root_id).unwrap();
        let viewport = widget
            .ctx()
            .window_transform()
            .transform_rect_bbox(widget.ctx().content_box());
        visit(widget, viewport, false, false, &mut found);
        found.outside.sort_unstable();
        found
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
