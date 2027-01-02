// Copyright 2026 Reel contributors
// SPDX-License-Identifier: Apache-2.0

//! Flex and grid algorithms over borrowed children and the existing widget measurements.

use crate::core::{LayoutCtx, MeasureCtx, WidgetPod};
use crate::kurbo::{Axis, Point, Size};
use crate::layout::{LayoutSize, LenDef, LenReq, Length, SizeDef};
use crate::stage::{EdgeInsets, FlowOptions, GridOptions, Justify, NodeKind, NodeProps};
use taffy::style::*;
use taffy::style_helpers::{TaffyAuto, fr, length, minmax};
use taffy::{Layout, LayoutInput, LayoutOutput, NodeId, RunMode, SizingMode};

/// Borrow a flow container's mounted children in their stable layout order.
pub trait FlowChildren {
    /// Widget type stored in each pod.
    type Widget: crate::core::Widget + ?Sized;

    /// Number of children, including hidden items and overlays.
    fn len(&self) -> usize;

    /// Whether the container has no children.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Borrow the stage style paired with this child's pod.
    fn node(&self, index: usize) -> (&NodeKind, &NodeProps);

    /// Access the mounted pod for both cached measurement and placement.
    fn pod(&mut self, index: usize) -> &mut WidgetPod<Self::Widget>;

    /// Lay out a visible cursor or main-axis overlay outside the track sequence.
    /// The inner size excludes the container's padding on all sides.
    fn layout_overlay(
        &mut self,
        index: usize,
        ctx: &mut LayoutCtx<'_>,
        inner: Size,
        padding: EdgeInsets,
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Hidden,
    Cursor,
    Stretch,
    Track,
}

fn role(parent: &NodeKind, (kind, props): (&NodeKind, &NodeProps)) -> Role {
    if !props.visible {
        return Role::Hidden;
    }
    if matches!(kind, NodeKind::Cursor) {
        return Role::Cursor;
    }
    match parent {
        NodeKind::Row(_) if props.stretch.axis(Axis::Horizontal) => Role::Stretch,
        NodeKind::Column(_) if props.stretch.axis(Axis::Vertical) => Role::Stretch,
        _ => Role::Track,
    }
}

fn inner_size(size: Size, padding: EdgeInsets) -> Size {
    padding.size_down(size)
}

/// Whether this node owns a flex/grid layout.
pub fn is_flow(kind: &NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Row(_) | NodeKind::Column(_) | NodeKind::Grid(_)
    )
}

/// Measure one axis directly over the stage tree without auxiliary layout caches.
pub fn measure_flow(
    kind: &NodeKind,
    props: &NodeProps,
    children: &mut impl FlowChildren,
    ctx: &mut MeasureCtx<'_>,
    axis: Axis,
    request: LenReq,
    cross: Option<Length>,
) -> Length {
    if let NodeKind::Grid(grid) = kind {
        let fixed = if axis == Axis::Horizontal {
            grid.column_width.map(|width| {
                (
                    usize::from(grid.columns),
                    width,
                    grid.column_gap,
                    props.max_width,
                )
            })
        } else {
            grid.row_height.map(|height| {
                let cells = (0..children.len())
                    .filter(|&index| role(kind, children.node(index)) == Role::Track)
                    .count();
                (
                    cells.div_ceil(usize::from(grid.columns)),
                    height,
                    grid.row_gap,
                    props.max_height,
                )
            })
        };
        if let Some((tracks, extent, gap, maximum)) = fixed {
            // Fixed tracks need no child measurements or algorithm workspace.
            let value = tracks as f64 * f64::from(extent)
                + tracks.saturating_sub(1) as f64 * gap.map_or(props.gap, f64::from)
                + props.padding.axis_sum(axis);
            return Length::px(maximum.map_or(value, |max| value.min(max)));
        }
    }
    let available = match request {
        LenReq::MinContent => AvailableSpace::MinContent,
        LenReq::MaxContent => AvailableSpace::MaxContent,
        LenReq::FitContent(v) => AvailableSpace::Definite(v.get() as f32),
    };
    let cross = cross.map(|v| v.get() as f32);
    let (known, space) = if axis == Axis::Horizontal {
        (
            taffy::Size {
                width: None,
                height: cross,
            },
            taffy::Size {
                width: available,
                height: cross.map_or(AvailableSpace::MaxContent, AvailableSpace::Definite),
            },
        )
    } else {
        (
            taffy::Size {
                width: cross,
                height: None,
            },
            taffy::Size {
                width: cross.map_or(AvailableSpace::MaxContent, AvailableSpace::Definite),
                height: available,
            },
        )
    };
    let output = calculate(kind, props, children, Pass::Measure(ctx), known, space);
    Length::px(f64::from(if axis == Axis::Horizontal {
        output.width
    } else {
        output.height
    }))
}

/// Lay out the mounted children using their measured boxes for alignment and input.
/// Hidden pods are stashed. Visible overlays are placed by the host after the tracks.
pub fn layout_flow(
    kind: &NodeKind,
    props: &NodeProps,
    children: &mut impl FlowChildren,
    ctx: &mut LayoutCtx<'_>,
    size: Size,
) {
    let mut has_overlays = false;
    let mut needs_alignment = false;
    for index in 0..children.len() {
        let node = children.node(index);
        let item = role(kind, node);
        match item {
            Role::Hidden => {}
            Role::Cursor | Role::Stretch => has_overlays = true,
            Role::Track => {
                needs_alignment |= match kind {
                    NodeKind::Row(_) => node.1.align_y != 0.,
                    NodeKind::Column(_) => node.1.align_x != 0.,
                    _ => node.1.align_x != 0. || node.1.align_y != 0.,
                };
            }
        }
        ctx.set_stashed(children.pod(index), item == Role::Hidden);
    }

    calculate(
        kind,
        props,
        children,
        Pass::Layout(ctx),
        taffy::Size {
            width: Some(size.width as f32),
            height: Some(size.height as f32),
        },
        taffy::Size {
            width: AvailableSpace::Definite(size.width as f32),
            height: AvailableSpace::Definite(size.height as f32),
        },
    );

    let inner = inner_size(size, props.padding);
    if needs_alignment {
        align_tracks(kind, props, children, ctx, inner);
    }
    if has_overlays {
        for index in 0..children.len() {
            if matches!(
                role(kind, children.node(index)),
                Role::Cursor | Role::Stretch
            ) {
                children.layout_overlay(index, ctx, inner, props.padding);
            }
        }
    }
}

// Taffy places each track at its start. Fractional alignment uses the final widget
// boxes rather than approximating the authored value with start/center/end.
fn align_tracks(
    kind: &NodeKind,
    props: &NodeProps,
    children: &mut impl FlowChildren,
    ctx: &mut LayoutCtx<'_>,
    inner: Size,
) {
    let (axis, fixed_extent, column_width) = match kind {
        NodeKind::Row(flow) => (Axis::Vertical, (!flow.wrap).then_some(inner.height), None),
        NodeKind::Column(flow) => (Axis::Horizontal, (!flow.wrap).then_some(inner.width), None),
        NodeKind::Grid(grid) => {
            let width = grid.column_width.map_or_else(
                || {
                    let gap = grid.column_gap.map_or(props.gap, f64::from);
                    (inner.width - gap * f64::from(grid.columns - 1)).max(0.)
                        / f64::from(grid.columns)
                },
                f64::from,
            );
            (Axis::Vertical, grid.row_height.map(f64::from), Some(width))
        }
        _ => unreachable!("flow container"),
    };

    let mut start = 0;
    while start < children.len() {
        let (end, extent) = match fixed_extent {
            Some(extent) => (children.len(), extent),
            None => measured_line(kind, children, ctx, axis, start),
        };
        for index in start..end {
            let node = children.node(index);
            if role(kind, node) != Role::Track {
                continue;
            }
            let (align_x, align_y) = (node.1.align_x, node.1.align_y);
            let child = children.pod(index);
            let chosen = ctx.child_size(child);
            let origin = ctx.child_origin(child);
            let mut aligned = origin;
            if let Some(width) = column_width {
                aligned.x += (width - chosen.width).max(0.) * align_x;
            }
            if axis == Axis::Vertical {
                aligned.y += (extent - chosen.height).max(0.) * align_y;
            } else {
                aligned.x += (extent - chosen.width).max(0.) * align_x;
            }
            if aligned != origin {
                ctx.place_child(child, aligned);
            }
        }
        start = end;
    }
}

// Wrapped flex lines use Taffy's unadjusted cross-axis starts. Grid cells fill
// each row in order, even when two rows share a start after a zero-height row.
fn measured_line(
    kind: &NodeKind,
    children: &mut impl FlowChildren,
    ctx: &LayoutCtx<'_>,
    axis: Axis,
    start: usize,
) -> (usize, f64) {
    let mut line_origin = None;
    let mut cells = 0;
    let mut extent: f64 = 0.;
    for index in start..children.len() {
        if role(kind, children.node(index)) != Role::Track {
            continue;
        }
        let child = children.pod(index);
        if !matches!(kind, NodeKind::Grid(_)) {
            let origin = ctx.child_origin(child).get_coord(axis);
            if line_origin.is_some_and(|previous| previous != origin) {
                return (index, extent);
            }
            line_origin = Some(origin);
        }
        extent = extent.max(ctx.child_size(child).get_coord(axis));
        if let NodeKind::Grid(grid) = kind {
            cells += 1;
            if cells == usize::from(grid.columns) {
                return (index + 1, extent);
            }
        }
    }
    (children.len(), extent)
}

enum Pass<'a, 'ctx> {
    Measure(&'a mut MeasureCtx<'ctx>),
    Layout(&'a mut LayoutCtx<'ctx>),
}

fn calculate(
    kind: &NodeKind,
    props: &NodeProps,
    children: &mut impl FlowChildren,
    pass: Pass<'_, '_>,
    known: taffy::Size<Option<f32>>,
    space: taffy::Size<AvailableSpace>,
) -> taffy::Size<f32> {
    let input = LayoutInput {
        known_dimensions: known,
        parent_size: known,
        available_space: space,
        run_mode: match pass {
            Pass::Measure(_) => RunMode::ComputeSize,
            Pass::Layout(_) => RunMode::PerformLayout,
        },
        sizing_mode: SizingMode::InherentSize,
        axis: taffy::RequestedAxis::Both,
        ..LayoutInput::HIDDEN
    };
    let mut tree = Tree {
        kind,
        props,
        children,
        pass,
    };
    let mut size = match kind {
        NodeKind::Row(_) | NodeKind::Column(_) => {
            taffy::compute_flexbox_layout(&mut tree, NodeId::from(0usize), input).size
        }
        NodeKind::Grid(_) => {
            taffy::compute_grid_layout(&mut tree, NodeId::from(0usize), input).size
        }
        _ => unreachable!("flow container"),
    };
    // A flow-axis overlay still contributes its unstretched cross-axis content.
    let row = matches!(kind, NodeKind::Row(_));
    let cross_known = if row {
        input.known_dimensions.height
    } else {
        input.known_dimensions.width
    };
    if !matches!(kind, NodeKind::Grid(_)) && cross_known.is_none() {
        let flow_axis = if row {
            Axis::Horizontal
        } else {
            Axis::Vertical
        };
        let inner = inner_size(
            Size::new(size.width.into(), size.height.into()),
            props.padding,
        );
        for index in 0..tree.children.len() {
            let child = tree.children.node(index);
            if role(kind, child) != Role::Stretch || child.1.stretch.axis(flow_axis.cross()) {
                continue;
            }
            let fixed = LenDef::Fixed(Length::px(inner.get_coord(flow_axis)));
            let definition = if row {
                SizeDef::new(fixed, LenDef::MaxContent)
            } else {
                SizeDef::new(LenDef::MaxContent, fixed)
            };
            let measured = tree.measure(index, definition, inner.into());
            let cross = (measured.get_coord(flow_axis.cross())
                + props.padding.axis_sum(flow_axis.cross())) as f32;
            if row {
                size.height = size.height.max(cross);
            } else {
                size.width = size.width.max(cross);
            }
        }
    }
    size
}

#[derive(Clone, Copy)]
struct StyleRef<'a> {
    kind: &'a NodeKind,
    props: &'a NodeProps,
    parent: Option<&'a NodeKind>,
}
impl StyleRef<'_> {
    fn row(&self) -> bool {
        matches!(self.parent.unwrap_or(self.kind), NodeKind::Row(_))
    }
    fn options(&self) -> FlowOptions {
        match self.kind {
            NodeKind::Row(v) | NodeKind::Column(v) => *v,
            _ => FlowOptions::default(),
        }
    }
    fn grid(&self) -> GridOptions {
        match self.kind {
            NodeKind::Grid(v) => *v,
            _ => GridOptions::default(),
        }
    }
}
impl CoreStyle for StyleRef<'_> {
    type CustomIdent = String;
    fn box_generation_mode(&self) -> BoxGenerationMode {
        let visible = match self.parent {
            Some(parent) => role(parent, (self.kind, self.props)) == Role::Track,
            None => self.props.visible,
        };
        if visible {
            BoxGenerationMode::Normal
        } else {
            BoxGenerationMode::None
        }
    }
    fn size(&self) -> taffy::Size<Dimension> {
        let flexible = self
            .parent
            .is_some_and(|p| matches!(p, NodeKind::Row(_) | NodeKind::Column(_)))
            && self.props.flex > 0.;
        let dimension = |axis, value: Option<f64>| {
            if self.parent.is_some()
                && (self.props.stretch.axis(axis)
                    || flexible && (axis == Axis::Horizontal) == self.row())
            {
                Dimension::AUTO
            } else {
                value.map_or(Dimension::AUTO, |v| length(v as f32))
            }
        };
        taffy::Size {
            width: dimension(Axis::Horizontal, self.props.width),
            height: dimension(Axis::Vertical, self.props.height),
        }
    }
    fn min_size(&self) -> taffy::Size<LengthPercentageAuto> {
        taffy::Size {
            width: length(0.),
            height: length(0.),
        }
    }
    fn max_size(&self) -> taffy::Size<LengthPercentageAuto> {
        let maximum = |axis, value: Option<f64>| {
            if self.parent.is_some() && self.props.stretch.axis(axis) {
                LengthPercentageAuto::AUTO
            } else {
                value.map_or(LengthPercentageAuto::AUTO, |v| length(v as f32))
            }
        };
        taffy::Size {
            width: maximum(Axis::Horizontal, self.props.max_width),
            height: maximum(Axis::Vertical, self.props.max_height),
        }
    }
    fn padding(&self) -> taffy::Rect<LengthPercentage> {
        // Child measurements already include their own padding.
        if self.parent.is_none() {
            let p = self.props.padding;
            taffy::Rect {
                left: length(p.left as f32),
                right: length(p.right as f32),
                top: length(p.top as f32),
                bottom: length(p.bottom as f32),
            }
        } else {
            taffy::Rect {
                left: length(0.),
                right: length(0.),
                top: length(0.),
                bottom: length(0.),
            }
        }
    }
}
impl FlexboxContainerStyle for StyleRef<'_> {
    fn flex_direction(&self) -> FlexDirection {
        if self.row() {
            FlexDirection::Row
        } else {
            FlexDirection::Column
        }
    }
    fn flex_wrap(&self) -> FlexWrap {
        if self.options().wrap {
            FlexWrap::Wrap
        } else {
            FlexWrap::NoWrap
        }
    }
    fn gap(&self) -> taffy::Size<LengthPercentage> {
        let main = length(self.props.gap as f32);
        let cross = length(self.options().line_gap.unwrap_or(self.props.gap as f32));
        if self.row() {
            taffy::Size {
                width: main,
                height: cross,
            }
        } else {
            taffy::Size {
                width: cross,
                height: main,
            }
        }
    }
    fn align_content(&self) -> AlignContent {
        AlignContent::START
    }
    fn align_items(&self) -> AlignItems {
        AlignItems::START
    }
    fn justify_content(&self) -> JustifyContent {
        match self.options().justify {
            Justify::Start => JustifyContent::START,
            Justify::Center => JustifyContent::CENTER,
            Justify::End => JustifyContent::END,
            Justify::SpaceBetween => JustifyContent::SPACE_BETWEEN,
            Justify::SpaceAround => JustifyContent::SPACE_AROUND,
            Justify::SpaceEvenly => JustifyContent::SPACE_EVENLY,
        }
    }
}
impl FlexboxItemStyle for StyleRef<'_> {
    fn flex_grow(&self) -> f32 {
        self.props.flex as f32
    }
    fn flex_shrink(&self) -> f32 {
        if self.props.flex > 0. { 1. } else { 0. }
    }
    fn flex_basis(&self) -> Dimension {
        if self.props.flex > 0. {
            length(0.)
        } else {
            Dimension::AUTO
        }
    }
    fn align_self(&self) -> Option<AlignSelf> {
        Some(
            if self.props.stretch.axis(if self.row() {
                Axis::Vertical
            } else {
                Axis::Horizontal
            }) {
                AlignSelf::STRETCH
            } else {
                AlignSelf::START
            },
        )
    }
}
impl GridContainerStyle for StyleRef<'_> {
    type Repetition<'a>
        = <taffy::Style as GridContainerStyle>::Repetition<'a>
    where
        Self: 'a;
    type TemplateTrackList<'a>
        = std::iter::RepeatN<GenericGridTemplateComponent<String, Self::Repetition<'a>>>
    where
        Self: 'a;
    type AutoTrackList<'a>
        = std::iter::Once<TrackSizingFunction>
    where
        Self: 'a;
    type TemplateLineNames<'a>
        = <taffy::Style as GridContainerStyle>::TemplateLineNames<'a>
    where
        Self: 'a;
    type GridTemplateAreas<'a>
        = std::iter::Empty<GridTemplateArea<String>>
    where
        Self: 'a;
    fn grid_template_rows(&self) -> Option<Self::TemplateTrackList<'_>> {
        None
    }
    fn grid_template_columns(&self) -> Option<Self::TemplateTrackList<'_>> {
        let grid = self.grid();
        let track = grid
            .column_width
            .map_or_else(|| minmax(length(0.), fr(1.)), length);
        Some(std::iter::repeat_n(
            GenericGridTemplateComponent::Single(track),
            usize::from(grid.columns),
        ))
    }
    fn grid_auto_rows(&self) -> Self::AutoTrackList<'_> {
        std::iter::once(
            self.grid()
                .row_height
                .map_or(TrackSizingFunction::AUTO, length),
        )
    }
    fn grid_auto_columns(&self) -> Self::AutoTrackList<'_> {
        std::iter::once(TrackSizingFunction::AUTO)
    }
    fn grid_template_areas(&self) -> Option<Self::GridTemplateAreas<'_>> {
        None
    }
    fn grid_template_column_names(&self) -> Option<Self::TemplateLineNames<'_>> {
        None
    }
    fn grid_template_row_names(&self) -> Option<Self::TemplateLineNames<'_>> {
        None
    }
    fn gap(&self) -> taffy::Size<LengthPercentage> {
        let grid = self.grid();
        taffy::Size {
            width: length(grid.column_gap.unwrap_or(self.props.gap as f32)),
            height: length(grid.row_gap.unwrap_or(self.props.gap as f32)),
        }
    }
    fn align_content(&self) -> AlignContent {
        AlignContent::START
    }
    fn justify_content(&self) -> JustifyContent {
        JustifyContent::START
    }
}
impl GridItemStyle for StyleRef<'_> {
    fn align_self(&self) -> Option<AlignSelf> {
        Some(if self.props.stretch.axis(Axis::Vertical) {
            AlignSelf::STRETCH
        } else {
            AlignSelf::START
        })
    }
    fn justify_self(&self) -> Option<JustifySelf> {
        Some(
            if self.props.width.is_none() || self.props.stretch.axis(Axis::Horizontal) {
                JustifySelf::STRETCH
            } else {
                JustifySelf::START
            },
        )
    }
}

struct Tree<'a, 'ctx, C> {
    kind: &'a NodeKind,
    props: &'a NodeProps,
    children: &'a mut C,
    pass: Pass<'a, 'ctx>,
}
impl<C: FlowChildren> Tree<'_, '_, C> {
    fn measure(&mut self, index: usize, size: SizeDef, context: LayoutSize) -> Size {
        let child = self.children.pod(index);
        match &mut self.pass {
            Pass::Measure(ctx) => ctx.compute_size(child, size, context),
            Pass::Layout(ctx) => ctx.compute_size(child, size, context),
        }
    }

    fn style(&self, id: NodeId) -> StyleRef<'_> {
        let index = usize::from(id);
        if index == 0 {
            StyleRef {
                kind: self.kind,
                props: self.props,
                parent: None,
            }
        } else {
            let (kind, props) = self.children.node(index - 1);
            StyleRef {
                kind,
                props,
                parent: Some(self.kind),
            }
        }
    }
}
impl<C: FlowChildren> taffy::TraversePartialTree for Tree<'_, '_, C> {
    type ChildIter<'a>
        = std::iter::Map<std::ops::Range<usize>, fn(usize) -> NodeId>
    where
        Self: 'a;
    fn child_ids(&self, id: NodeId) -> Self::ChildIter<'_> {
        (1..self.child_count(id) + 1).map(NodeId::from)
    }
    fn child_count(&self, id: NodeId) -> usize {
        if usize::from(id) == 0 {
            self.children.len()
        } else {
            0
        }
    }
    fn get_child_id(&self, _: NodeId, index: usize) -> NodeId {
        NodeId::from(index + 1)
    }
}
impl<C: FlowChildren> taffy::LayoutPartialTree for Tree<'_, '_, C> {
    type CustomIdent = String;
    type CoreContainerStyle<'a>
        = StyleRef<'a>
    where
        Self: 'a;
    fn get_core_container_style(&self, id: NodeId) -> StyleRef<'_> {
        self.style(id)
    }
    fn set_unrounded_layout(&mut self, id: NodeId, layout: &Layout) {
        if self.style(id).box_generation_mode() == BoxGenerationMode::None {
            return;
        }
        if let Pass::Layout(ctx) = &mut self.pass {
            let child = self.children.pod(usize::from(id) - 1);
            let size = Size::new(layout.size.width.into(), layout.size.height.into());
            let origin = Point::new(layout.location.x.into(), layout.location.y.into());
            ctx.run_layout(child, size);
            ctx.place_child(child, origin);
        }
    }
    fn compute_child_layout(&mut self, id: NodeId, input: LayoutInput) -> LayoutOutput {
        if self.style(id).box_generation_mode() == BoxGenerationMode::None {
            return LayoutOutput::HIDDEN;
        }
        let props = self.children.node(usize::from(id) - 1).1;
        let dimension = |axis, known: Option<f32>, space: AvailableSpace| match (known, space) {
            (Some(v), _) => LenDef::Fixed(Length::px(v.into())),
            (None, _) if props.stretch.axis(axis) => LenDef::Fixed(Length::ZERO),
            (_, AvailableSpace::Definite(v)) => LenDef::FitContent(Length::px(v.max(0.).into())),
            (_, AvailableSpace::MinContent) => LenDef::MinContent,
            (_, AvailableSpace::MaxContent) => LenDef::MaxContent,
        };
        let size = self.measure(
            usize::from(id) - 1,
            SizeDef::new(
                dimension(
                    Axis::Horizontal,
                    input.known_dimensions.width,
                    input.available_space.width,
                ),
                dimension(
                    Axis::Vertical,
                    input.known_dimensions.height,
                    input.available_space.height,
                ),
            ),
            match (input.parent_size.width, input.parent_size.height) {
                (Some(w), Some(h)) => LayoutSize::new(Length::px(w.into()), Length::px(h.into())),
                (w, h) => LayoutSize::maybe(
                    if w.is_some() {
                        Axis::Horizontal
                    } else {
                        Axis::Vertical
                    },
                    w.or(h).map(|v| Length::px(v.into())),
                ),
            },
        );
        LayoutOutput::from_outer_size(taffy::Size {
            width: size.width as f32,
            height: size.height as f32,
        })
    }
}
impl<C: FlowChildren> taffy::LayoutFlexboxContainer for Tree<'_, '_, C> {
    type FlexboxContainerStyle<'a>
        = StyleRef<'a>
    where
        Self: 'a;
    type FlexboxItemStyle<'a>
        = StyleRef<'a>
    where
        Self: 'a;
    fn get_flexbox_container_style(&self, id: NodeId) -> StyleRef<'_> {
        self.style(id)
    }
    fn get_flexbox_child_style(&self, id: NodeId) -> StyleRef<'_> {
        self.style(id)
    }
}
impl<C: FlowChildren> taffy::LayoutGridContainer for Tree<'_, '_, C> {
    type GridContainerStyle<'a>
        = StyleRef<'a>
    where
        Self: 'a;
    type GridItemStyle<'a>
        = StyleRef<'a>
    where
        Self: 'a;
    fn get_grid_container_style(&self, id: NodeId) -> StyleRef<'_> {
        self.style(id)
    }
    fn get_grid_child_style(&self, id: NodeId) -> StyleRef<'_> {
        self.style(id)
    }
}
