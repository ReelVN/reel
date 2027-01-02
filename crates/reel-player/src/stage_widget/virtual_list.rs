//! Window-local identity, measurement and placement shared by layout and feedback.
use super::*;
use reel_ui::stage::VirtualListView;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct VirtualScrollOwner {
    pub(super) node: NodeId,
    pub(super) offset: Vec2,
    pub(super) viewport: Size,
    pub(super) limit: f64,
    /// Owner's positive vertical scroll axis expressed in this node's space.
    pub(super) axis: Vec2,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct VirtualViewport {
    pub(super) visible: Rect,
    paint_visible: Rect,
    pub(super) owner: Option<VirtualScrollOwner>,
}
impl VirtualViewport {
    pub(super) fn new(visible: Rect) -> Self {
        Self {
            visible,
            paint_visible: visible,
            owner: None,
        }
    }
    pub(super) fn clipped(mut self, clip: Rect) -> Self {
        self.visible = self.visible.intersect(clip);
        self.paint_visible = self.paint_visible.intersect(clip);
        if self.visible.width() <= 0. || self.visible.height() <= 0. {
            self.visible = Rect::from_origin_size(self.visible.origin(), Size::ZERO);
        }
        if self.paint_visible.width() <= 0. || self.paint_visible.height() <= 0. {
            self.paint_visible = Rect::from_origin_size(self.paint_visible.origin(), Size::ZERO);
        }
        self
    }
    pub(super) fn mapped(self, transform: reel_ui::kurbo::Affine) -> Self {
        self.mapped_scrolled(transform, Vec2::ZERO)
    }
    pub(super) fn mapped_scrolled(
        mut self,
        transform: reel_ui::kurbo::Affine,
        visual_offset: Vec2,
    ) -> Self {
        if transform.determinant() == 0. {
            self.visible = Rect::ZERO;
            self.paint_visible = Rect::ZERO;
            if let Some(owner) = &mut self.owner {
                owner.axis = Vec2::ZERO;
            }
            return self;
        }
        let inverse = transform.inverse();
        self.visible = inverse.transform_rect_bbox(self.visible);
        self.paint_visible = inverse.transform_rect_bbox(self.paint_visible - visual_offset);
        if let Some(owner) = &mut self.owner {
            let [a, b, c, d, _, _] = inverse.as_coeffs();
            owner.axis = Vec2::new(
                a * owner.axis.x + c * owner.axis.y,
                b * owner.axis.x + d * owner.axis.y,
            );
        }
        self
    }
}

impl SceneWidget {
    pub(super) fn set_virtual_viewport(&mut self, ctx: &mut RawCtx<'_>, viewport: VirtualViewport) {
        if self.virtual_viewport != Some(viewport) {
            self.virtual_viewport = Some(viewport);
            ctx.request_compose();
        }
    }
    pub(super) fn virtual_viewport(&self, ctx: &ComposeCtx<'_>) -> Option<VirtualViewport> {
        let mut viewport = self.virtual_viewport?;
        if let Some(clip) = ctx.clip_path() {
            viewport = viewport.clipped(clip);
        }
        if let NodeKind::Scroll { axis, .. } = self.node.kind {
            let padding = self.node.props.padding;
            let state = &self.scroll.as_ref().expect("mounted scroll").state;
            viewport = viewport.clipped(Rect::from_origin_size(
                Point::new(padding.left, padding.top),
                state.viewport(),
            ));
            viewport.owner = Some(VirtualScrollOwner {
                node: self.node.id,
                offset: state.offset(),
                viewport: state.viewport(),
                limit: (state.content().height - state.viewport().height).max(0.),
                axis: if axis.vertical() {
                    Vec2::new(0., 1.)
                } else {
                    Vec2::ZERO
                },
            });
        }
        Some(viewport)
    }
}

#[derive(Default)]
pub(super) struct VirtualListState {
    // A newly mounted window can receive compose before its hidden ancestor's
    // stashed state propagates. Only layout publishes row positions and sizes.
    measurements: Option<Arc<[VirtualRowMeasurement]>>,
    pub(super) feedback: Option<NodeVirtualList>,
    retained: Vec<NodeId>,
    children: Vec<VirtualChild>,
    navigation: Option<VirtualListNavigation>,
    pub(super) visible: Rect,
    placement: Vec<f64>,
    // Empty when mounted children already follow logical row order.
    row_for_child: Vec<usize>,
}
impl VirtualListState {
    pub(super) fn invalidate_rows(&mut self) {
        self.measurements = None;
        self.feedback = None;
    }

    pub(super) fn virtual_children(&self, list: &VirtualListView) -> Option<VirtualChildren<'_>> {
        self.measurements.as_ref()?;
        Some(VirtualChildren {
            revision: list.revision,
            total: list.total_rows,
            children: &self.children,
            target: list
                .navigation
                .map(|n| (n.request, n.resolved_index, n.forward)),
            target_ready: list.navigation.is_some_and(|n| n.ready),
        })
    }

    pub(super) fn request_navigation(
        &mut self,
        ctx: &mut UpdateCtx<'_>,
        target: Option<(u64, usize, bool)>,
    ) {
        let target = target.map(|(request, index, forward)| VirtualListNavigation {
            request,
            ready: false,
            index,
            resolved_index: index,
            forward,
        });
        self.navigation = target;
        if let Some(feedback) = &mut self.feedback {
            feedback.navigation = target;
            ctx.submit_action::<NodeEvent>(NodeEvent::VirtualList(feedback.clone()));
        }
    }

    pub(super) fn layout(
        &mut self,
        ctx: &mut LayoutCtx<'_>,
        view: &VirtualListView,
        children: &mut [SceneChild],
        inner: Size,
        padding: reel_ui::stage::EdgeInsets,
    ) {
        self.children.clear();
        self.placement.clear();
        self.row_for_child.clear();
        if !children
            .iter()
            .map(|(node, _)| node.id)
            .eq(view.rows.iter().map(|row| row.node))
        {
            let rows: BTreeMap<_, _> = view
                .rows
                .iter()
                .enumerate()
                .map(|(index, row)| (row.node, index))
                .collect();
            self.row_for_child
                .extend(children.iter().map(|(node, _)| rows[&node.id]));
        }
        let mut measurements: Vec<_> = view
            .rows
            .iter()
            .map(|row| VirtualRowMeasurement {
                node: row.node,
                height: 0.,
            })
            .collect();
        let available = SizeDef::new(LenDef::Fixed(Length::px(inner.width)), LenDef::MaxContent);
        for (child_index, (node, child)) in children.iter_mut().enumerate() {
            let index = self.row_index(child_index);
            ctx.set_stashed(child, !node.props.visible);
            if !node.props.visible {
                continue;
            }
            if matches!(node.kind, NodeKind::Cursor) {
                SceneWidget::layout_cursor(ctx, child);
                continue;
            }
            let definition = node.constrained_size(inner, available);
            let chosen = ctx.compute_size(child, definition, inner.into());
            measurements[index].height = chosen.height;
            self.children.push(VirtualChild {
                index: view.rows[index].index,
                widget: child.id(),
            });
            let x = (inner.width - chosen.width).max(0.) * node.props.align_x;
            ctx.run_layout(child, chosen);
            // Row prefixes stay subpixel until composition combines them with
            // the scroll offset. Rounding either first can move a reading anchor.
            ctx.place_child(child, Point::new(padding.left + x, padding.top));
        }
        if self.measurements.as_deref() != Some(measurements.as_slice()) {
            self.measurements = Some(measurements.into());
        }
        self.children.sort_unstable_by_key(|row| row.index);
    }

    pub(super) fn compose(
        &mut self,
        ctx: &mut ComposeCtx<'_>,
        node: &SceneProperties,
        size: Size,
        children: &mut [SceneChild],
        viewport: Option<VirtualViewport>,
    ) -> Option<&Self> {
        let measurements = self.measurements.as_ref()?;
        let NodeKind::VirtualList(view) = &node.kind else {
            unreachable!("only mounted virtual lists own row placement")
        };
        let start = viewport.map_or(0., |bounds| bounds.visible.y0 - node.props.padding.top);
        Self::place_measured(
            &mut self.placement,
            measurements,
            view,
            node.props.gap,
            start,
        );
        let Some(
            viewport @ VirtualViewport {
                owner: Some(owner), ..
            },
        ) = viewport
        else {
            self.feedback = None;
            self.visible = Rect::ZERO;
            return Some(self);
        };
        self.visible = viewport.paint_visible;
        self.retained.clear();
        for (row, pod) in children {
            if let Some((_, row_ctx)) = ctx.get_raw(pod)
                && (row_ctx.has_focus_target() || row_ctx.has_active())
            {
                self.retained.push(row.id);
            }
        }
        let retained = self
            .feedback
            .as_ref()
            .filter(|old| old.retained.as_ref() == self.retained.as_slice())
            .map(|old| old.retained.clone())
            .unwrap_or_else(|| Arc::from(self.retained.as_slice()));
        let overlap = viewport.visible.intersect(size.to_rect());
        let end = if overlap.width() > 0. && overlap.height() > 0. {
            viewport.visible.y1 - node.props.padding.top
        } else {
            start
        };
        let feedback = NodeVirtualList {
            node: node.id,
            scroll: owner.node,
            revision: view.revision,
            // Scroll feedback runs before the list. Its clamped position is now
            // the baseline against which row corrections are applied.
            requested: owner.offset,
            offset: owner.offset,
            viewport: owner.viewport,
            scroll_scale: owner.axis.y,
            scroll_limit: owner.limit,
            width: node.inner_size(size).width,
            visible_start: start,
            visible_end: end,
            measurements: measurements.clone(),
            retained,
            navigation: self.navigation,
        };
        if self.feedback.as_ref() != Some(&feedback) {
            self.feedback = Some(feedback.clone());
            ctx.submit_action::<NodeEvent>(NodeEvent::VirtualList(feedback));
        }
        Some(self)
    }

    fn row_index(&self, child: usize) -> usize {
        if self.row_for_child.is_empty() {
            child
        } else {
            self.row_for_child[child]
        }
    }

    pub(super) fn offset(&self, child: usize) -> f64 {
        self.placement[self.row_index(child)]
    }

    pub(super) fn covers_viewport(
        &self,
        view: &VirtualListView,
        nodes: &hashbrown::HashMap<NodeId, WidgetId>,
        geometry: &reel_ui::app::PresentedGeometryView,
        pending: Option<&BTreeSet<NodeId>>,
    ) -> bool {
        let (Some(viewport), Some(measurements)) = (&self.feedback, &self.measurements) else {
            return false;
        };
        if viewport.revision != view.revision || self.placement.len() != view.rows.len() {
            return false;
        }
        let Some(list) = nodes.get(&viewport.node).and_then(|id| geometry.get(*id)) else {
            return false;
        };
        let bounds = list.window_transform.transform_rect_bbox(self.visible);
        let mut segment: Option<(usize, f64)> = None;
        let mut covered = view.total_rows == 0 || viewport.visible_end <= viewport.visible_start;
        for (index, row) in view.rows.iter().enumerate() {
            if pending.is_some_and(|missing| missing.contains(&row.node)) {
                let Some(actual) = nodes.get(&row.node).and_then(|id| geometry.get(*id)) else {
                    return false;
                };
                // Composed bounds cover row transforms, pinned rows, overflowing
                // descendants and their clips, including an elastic scroll pull.
                if !actual.is_stashed && actual.bounding_box.intersect(bounds).area() > 0. {
                    return false;
                }
                segment = None;
                continue;
            }
            let top = self.placement[index];
            let start = match segment {
                Some((last, start)) if last + 1 == row.index => start,
                _ if row.index == 0 => f64::NEG_INFINITY,
                _ => top,
            };
            segment = Some((row.index, start));
            covered |= start <= viewport.visible_start
                && (row.index + 1 == view.total_rows
                    || top + measurements[index].height >= viewport.visible_end);
        }
        covered
    }

    // Keep one projected row fixed while packing its contiguous logical segment
    // with this layout's real measurements. This also runs for a distant jump:
    // the first painted window never exposes estimated gaps/overlapping rows.
    fn place_measured(
        placement: &mut Vec<f64>,
        measurements: &[VirtualRowMeasurement],
        view: &VirtualListView,
        gap: f64,
        viewport_start: f64,
    ) {
        if placement.len() == measurements.len() {
            return;
        }
        placement.extend(view.rows.iter().map(|row| row.offset));
        let height = |i: usize| measurements[i].height;
        let mut start = 0;
        while start < view.rows.len() {
            let mut end = start + 1;
            while end < view.rows.len() && view.rows[end].index == view.rows[end - 1].index + 1 {
                end += 1;
            }
            let anchor = (start..end)
                .rfind(|&i| view.rows[i].offset <= viewport_start)
                .unwrap_or(start);
            for i in anchor + 1..end {
                placement[i] = placement[i - 1] + height(i - 1) + gap;
            }
            for i in (start..anchor).rev() {
                placement[i] = placement[i + 1] - height(i) - gap;
            }
            start = end;
        }
    }
}
