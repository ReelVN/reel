// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use crate::tree_arena::ArenaMut;
use kurbo::{Affine, Line, Point, Rect, Stroke};
use peniko::{Color, Fill};
use tracing::{info_span, trace};

use crate::app::{
    CommandOwnerRange, GroupMetadata, RenderRoot, RenderRootState, SubtreePaint, VisualLayer,
    VisualLayerKind, VisualLayerMetadata, VisualLayerPlan,
};
use crate::core::recorded_paint::{
    CachedPaint, CachedSubtree, CachedViewport, RecordingSink, SubtreePaintKey, record_owner_range,
};
use crate::core::{
    DefaultProperties, PaintCtx, PaintLayerMode, PropertiesRef, WidgetArenaNode, WidgetId,
    WidgetState,
};
use crate::imaging::record::{Clip, Geometry, Group, Scene};
use crate::imaging::{Composite, PaintSink, Painter};
use crate::passes::{enter_span_if, recurse_on_children};
use crate::util::get_debug_color;
use std::{cell::Cell, sync::Arc};

struct CursorPaint {
    layers: Vec<VisualLayer>,
    subtrees: Vec<SubtreePaint>,
    capture_exclusions: Vec<std::ops::Range<usize>>,
    commands: usize,
}

struct LayerCollector {
    current_scene: Scene,
    empty_paint: Option<Box<CachedPaint>>,
    groups: Vec<GroupMetadata>,
    command_owners: Vec<CommandOwnerRange>,
    layers: Vec<VisualLayer>,
    subtrees: Vec<SubtreePaint>,
    commands_before_layer: usize,
    current_owner_id: WidgetId,
    transform: Affine,
    suppress_output: bool,
    capture_included: bool,
    capture_exclusions: Vec<std::ops::Range<usize>>,
}

impl LayerCollector {
    fn new(root_id: WidgetId, transform: Affine) -> Self {
        Self {
            current_scene: Scene::new(),
            empty_paint: None,
            groups: Vec::new(),
            command_owners: Vec::new(),
            layers: Vec::new(),
            subtrees: Vec::new(),
            commands_before_layer: 0,
            current_owner_id: root_id,
            transform,
            suppress_output: false,
            capture_included: true,
            capture_exclusions: Vec::new(),
        }
    }

    fn begin_subtree(&mut self, widget: WidgetId, suppressed_by_ancestor: bool) -> usize {
        let position = self.commands_before_layer + self.current_scene.commands().len();
        let index = self.subtrees.len();
        self.subtrees.push(SubtreePaint {
            widget,
            commands: position..position,
            suppressed_by_ancestor,
            capture_included: self.capture_included,
        });
        index
    }

    fn end_subtree(&mut self, index: usize) {
        self.subtrees[index].commands.end =
            self.commands_before_layer + self.current_scene.commands().len();
    }

    fn append(
        &mut self,
        cached: Option<&mut CachedPaint>,
        transform: Affine,
        owner: WidgetId,
        image: crate::frame::ImagePaint,
    ) {
        let Some(cached) = cached else { return };
        self.finish_current_layer(false);
        let end = cached.scene.commands().len();
        let metadata = cached.metadata(owner, image);
        self.commands_before_layer += end;
        self.layers.push(VisualLayer {
            kind: VisualLayerKind::Scene(cached.scene.clone()),
            transform: self.transform * transform,
            widget_id: owner,
            metadata: metadata.map(VisualLayerMetadata::Shared),
        });
    }

    fn push_subtree_composite(
        &mut self,
        state: &WidgetState,
        transform: Affine,
        owner: WidgetId,
    ) -> bool {
        let mask = state
            .subtree_image_mask
            .as_deref()
            .filter(|mask| !mask.is_identity());
        let effect = state.subtree_effect.as_deref();
        let mask_effect = state.subtree_mask_effect.as_deref();
        let feedback = state.subtree_feedback.as_ref();
        let opacity = state.subtree_opacity;
        let invert = state.subtree_invert;
        let blend = state.subtree_blend;
        if mask.is_none()
            && effect.is_none()
            && mask_effect.is_none()
            && feedback.is_none()
            && opacity == 1.
            && invert == 0.
            && blend == Default::default()
        {
            return false;
        }
        let group = Group {
            composite: Composite {
                alpha: opacity,
                // The frame compiler reads the actual mode from group provenance.
                blend: blend.imaging().unwrap_or_default(),
            },
            ..Default::default()
        };
        let command = self.current_scene.commands().len();
        self.current_scene.push_group(group);
        self.groups.push(GroupMetadata {
            feedback: feedback.cloned(),
            command,
            owner,
            effect_transform: transform,
            image_mask: mask.cloned(),
            effect: effect.cloned(),
            mask_effect: mask_effect.cloned(),
            invert,
            blend: Some(blend),
        });
        self.record_owner(command, owner, crate::frame::ImagePaint::default());
        true
    }

    fn record_owner(&mut self, start: usize, owner: WidgetId, image: crate::frame::ImagePaint) {
        record_owner_range(
            &mut self.command_owners,
            start,
            self.current_scene.commands().len(),
            owner,
            image,
            None,
        );
    }

    fn paint(&mut self, owner: WidgetId, draw: impl FnOnce(&mut Scene)) {
        let start = self.current_scene.commands().len();
        draw(&mut self.current_scene);
        self.record_owner(start, owner, crate::frame::ImagePaint::default());
    }

    fn paint_window(&mut self, owner: WidgetId, draw: impl FnOnce(&mut Scene)) {
        // Bounding boxes already use window space. Preserve painter scopes across
        // fragments instead of inverting a possibly singular layer transform.
        self.finish_current_layer(false);
        let transform = std::mem::replace(&mut self.transform, Affine::IDENTITY);
        let previous_owner = std::mem::replace(&mut self.current_owner_id, owner);
        self.paint(owner, draw);
        self.finish_current_layer(false);
        self.transform = transform;
        self.current_owner_id = previous_owner;
    }

    fn finish_current_layer(&mut self, allow_empty: bool) {
        if !allow_empty && self.current_scene.is_empty() {
            return;
        }

        let scene = std::mem::take(&mut self.current_scene);
        self.commands_before_layer += scene.commands().len();
        self.layers.push(VisualLayer {
            kind: VisualLayerKind::Scene(scene.into()),
            transform: self.transform,
            widget_id: self.current_owner_id,
            metadata: (!self.groups.is_empty() || !self.command_owners.is_empty()).then(|| {
                VisualLayerMetadata::Inline {
                    groups: std::mem::take(&mut self.groups),
                    command_owners: std::mem::take(&mut self.command_owners),
                }
            }),
        });
    }

    fn push_external_layer(
        &mut self,
        widget_id: WidgetId,
        token: u64,
        bounds: kurbo::Rect,
        content_transform: Affine,
    ) {
        self.commands_before_layer += 1;
        self.layers.push(VisualLayer {
            kind: VisualLayerKind::External {
                token,
                bounds,
                content_transform,
            },
            transform: self.transform,
            widget_id,
            metadata: None,
        });
    }

    fn into_layers(mut self) -> Vec<VisualLayer> {
        self.finish_current_layer(self.layers.is_empty());
        self.layers
    }
}

// --- MARK: PAINT WIDGET
fn paint_viewport(
    state: &WidgetState,
    parent: Rect,
    border_to_window: Affine,
    content_to_window: Affine,
) -> Rect {
    if let Some(effect) = state
        .subtree_effect
        .as_ref()
        .or(state.subtree_mask_effect.as_ref())
    {
        content_to_window.transform_rect_bbox(effect.bounds)
    } else {
        state.clip_path.map_or(parent, |clip| {
            parent.intersect(border_to_window.transform_rect_bbox(clip))
        })
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "recursive paint pass borrows disjoint widget and layer state"
)]
fn paint_widget(
    global_state: &mut RenderRootState,
    default_properties: &DefaultProperties,
    layer_collector: &mut LayerCollector,
    cursor_layers: &mut Vec<CursorPaint>,
    in_cursor: bool,
    is_layer_root: bool,
    border_box_to_layer_transform: Affine,
    parent_viewport: Rect,
    node: ArenaMut<'_, WidgetArenaNode>,
) {
    if node.item.widget.is_cursor() && !in_cursor {
        let id = node.item.state.id;
        let active = global_state
            .cursor
            .overlay
            .filter(|(cursor, _)| *cursor == id);
        let position = active.map_or(Point::ORIGIN, |(_, point)| point);
        let mut collector = LayerCollector::new(id, Affine::translate(position.to_vec2()));
        collector.suppress_output = active.is_none();
        let size = global_state
            .size
            .to_logical::<f64>(global_state.scale_factor);
        let transform = node.item.state.transform;
        paint_widget(
            global_state,
            default_properties,
            &mut collector,
            cursor_layers,
            true,
            false,
            transform,
            Rect::new(0., 0., size.width, size.height),
            node,
        );
        if active.is_some() {
            let commands =
                collector.commands_before_layer + collector.current_scene.commands().len();
            if !layer_collector.capture_included {
                collector.capture_exclusions.clear();
                if commands != 0 {
                    collector.capture_exclusions.push(0..commands);
                }
                for subtree in &mut collector.subtrees {
                    subtree.capture_included = false;
                }
            }
            let subtrees = std::mem::take(&mut collector.subtrees);
            let capture_exclusions = std::mem::take(&mut collector.capture_exclusions);
            cursor_layers.push(CursorPaint {
                layers: collector.into_layers(),
                subtrees,
                capture_exclusions,
                commands,
            });
        }
        return;
    }

    let subtree_key = (!in_cursor).then(|| SubtreePaintKey {
        layer_transform: layer_collector.transform.as_coeffs().map(f64::to_bits),
        border_box_to_layer: border_box_to_layer_transform.as_coeffs().map(f64::to_bits),
        parent_viewport: [
            parent_viewport.x0.to_bits(),
            parent_viewport.y0.to_bits(),
            parent_viewport.x1.to_bits(),
            parent_viewport.y1.to_bits(),
        ],
        suppress_output: layer_collector.suppress_output,
        capture_included: layer_collector.capture_included,
        current_owner_id: layer_collector.current_owner_id,
        debug_paint: global_state.debug_paint,
        hovered_widget: global_state.inspector_state.hovered_widget,
    });

    if let Some(key) = subtree_key
        && !node.item.state.needs_paint
        && let Some(cached) = node.item.paint.subtree.as_deref()
        && cached.key == key
    {
        debug_assert!(!node.item.state.request_pre_paint);
        debug_assert!(!node.item.state.request_paint);
        debug_assert!(!node.item.state.request_post_paint);
        layer_collector.finish_current_layer(false);
        let base = layer_collector.commands_before_layer;
        layer_collector.layers.extend(cached.layers.iter().cloned());
        layer_collector
            .subtrees
            .extend(cached.subtrees.iter().map(|subtree| SubtreePaint {
                widget: subtree.widget,
                commands: (subtree.commands.start + base)..(subtree.commands.end + base),
                suppressed_by_ancestor: subtree.suppressed_by_ancestor,
                capture_included: subtree.capture_included,
            }));
        for range in &cached.capture_exclusions {
            let range = (range.start + base)..(range.end + base);
            if let Some(last) = layer_collector.capture_exclusions.last_mut()
                && last.end == range.start
            {
                last.end = range.end;
            } else {
                layer_collector.capture_exclusions.push(range);
            }
        }
        layer_collector.commands_before_layer += cached.commands;
        return;
    }

    let mut children = node.children;
    let widget = &mut *node.item.widget;
    let state = &mut node.item.state;
    let properties = &mut node.item.properties;
    let class_set = &node.item.class_set;
    let id = state.id;

    let cache_subtree = subtree_key.filter(|_| is_layer_root || !widget.children_ids().is_empty());
    let subtree_capture = cache_subtree.map(|key| {
        layer_collector.finish_current_layer(false);
        (
            key,
            layer_collector.commands_before_layer,
            layer_collector.layers.len(),
            layer_collector.subtrees.len(),
            layer_collector.capture_exclusions.len(),
            layer_collector.capture_exclusions.last().map(|r| r.end),
            cursor_layers.len(),
        )
    });

    let trace = global_state.trace.paint;
    let _span = enter_span_if(trace, state);

    // Note: At this point we could short-circuit if is_stashed is true,
    // but we deliberately avoid doing that to avoid creating zombie flags.
    // (See WidgetState doc.)
    let is_stashed = state.is_stashed;

    let border_box_to_window = layer_collector.transform * border_box_to_layer_transform;
    let content_to_window = border_box_to_window.pre_translate(state.border_box_translation());
    let mut viewport = paint_viewport(
        state,
        parent_viewport,
        border_box_to_window,
        content_to_window,
    );
    let paint = &mut node.item.paint;
    paint.subtree = None;
    if !is_stashed {
        let viewport_key = CachedViewport::new(viewport, content_to_window);
        if state.request_paint || paint.viewport != Some(viewport_key) {
            state.request_paint |= widget.set_paint_viewport(viewport, content_to_window);
            paint.viewport = Some(viewport_key);
        }
    }

    // TODO - Handle damage regions
    // https://github.com/linebender/xilem/issues/789

    let invalidated = state.request_pre_paint || state.request_paint || state.request_post_paint;
    if is_stashed && invalidated {
        // Invalidated hidden content must release cached brushes and resources.
        // Already recorded frames retain their own immutable drawing leases.
        *paint = Default::default();
    } else if invalidated {
        if trace {
            trace!("Painting widget '{}' {}", widget.short_type_name(), id);
        }

        let stack = default_properties.stack_for_widget(widget.type_id());
        let props = PropertiesRef {
            local: properties,
            default_map: default_properties.for_widget(widget.type_id()),
            stack,
            class_set,
        };

        // Restoring an evicted drawing also rebuilds decorations on either side.
        let repaint_all = !paint.recorded;
        let phases = [&mut paint.pre, &mut paint.content, &mut paint.post];
        for (phase, slot) in phases.into_iter().enumerate() {
            let requested = repaint_all
                || match phase {
                    0 => state.request_pre_paint,
                    1 => state.request_paint,
                    _ => state.request_post_paint,
                };
            if !requested {
                continue;
            }
            // Reuse a single recorder across empty phases, including container widgets.
            let mut cached = slot
                .take()
                .or_else(|| layer_collector.empty_paint.take())
                .unwrap_or_default();
            cached.clear();

            let cursor = Cell::new(0);
            let mut ctx = PaintCtx {
                geometry: crate::app::ContextGeometry::Live,
                global_state,
                widget_state: state,
                children: children.reborrow_mut(),
                image_draws: &mut cached.images,
                command_cursor: &cursor,
            };
            let mut sink = RecordingSink {
                scene: Arc::get_mut(&mut cached.scene).expect("fresh paint has unique ownership"),
                cursor: &cursor,
            };
            let mut painter = Painter::new(&mut sink as &mut dyn PaintSink);
            match phase {
                0 => widget.pre_paint(&mut ctx, &props, &mut painter),
                1 => widget.paint(&mut ctx, &props, &mut painter),
                _ => widget.post_paint(&mut ctx, &props, &mut painter),
            }
            if cached.scene.is_empty() {
                layer_collector.empty_paint = Some(cached);
            } else {
                *slot = Some(cached);
            }
            if phase == 0 {
                // Pre-paint can install or remove an effect in this frame. Its
                // complete source domain must reach text painting and children.
                let next = paint_viewport(
                    state,
                    parent_viewport,
                    border_box_to_window,
                    content_to_window,
                );
                if next != viewport {
                    viewport = next;
                    state.request_paint |= widget.set_paint_viewport(viewport, content_to_window);
                    paint.viewport = Some(CachedViewport::new(viewport, content_to_window));
                }
            }
        }
        paint.recorded = true;
    }

    state.request_pre_paint = false;
    state.request_paint = false;
    state.request_post_paint = false;
    state.needs_paint = false;

    let previous_suppression = layer_collector.suppress_output;
    let suppress_output = previous_suppression
        || is_stashed
        || (state.subtree_opacity == 0.
            && state
                .subtree_blend
                .transparent_source_preserves_destination())
        || state
            .subtree_image_mask
            .as_ref()
            .is_some_and(|mask| mask.hides_all());
    layer_collector.suppress_output = suppress_output;

    let paint_layer_mode = if suppress_output {
        PaintLayerMode::Inline
    } else {
        state.paint_layer_mode
    };

    if matches!(
        paint_layer_mode,
        PaintLayerMode::IsolatedScene | PaintLayerMode::External
    ) {
        layer_collector.finish_current_layer(false);
    }

    let previous_owner_id = layer_collector.current_owner_id;
    layer_collector.current_owner_id = match paint_layer_mode {
        PaintLayerMode::Inline => previous_owner_id,
        PaintLayerMode::IsolatedScene | PaintLayerMode::External => id,
    };

    let content_box_to_layer_transform =
        border_box_to_layer_transform.pre_translate(state.border_box_translation());
    let has_clip = state.clip_path.is_some();
    let paint_as_external = paint_layer_mode == PaintLayerMode::External;
    let previous_capture = layer_collector.capture_included;
    layer_collector.capture_included &= widget.capture_included();
    let subtree = layer_collector.begin_subtree(id, previous_suppression);
    let effect_clip = has_clip
        && (state.subtree_effect.is_some()
            || state.subtree_mask_effect.is_some()
            || state.subtree_feedback.is_some());
    if effect_clip && !suppress_output {
        layer_collector.paint(id, |scene| {
            scene.push_clip(Clip::Fill {
                transform: border_box_to_layer_transform,
                shape: Geometry::Rect(state.clip_path.unwrap()),
                fill_rule: Fill::NonZero,
            });
        });
    }
    let has_composite_group = !suppress_output
        && layer_collector.push_subtree_composite(state, content_box_to_layer_transform, id);

    let image = crate::frame::ImagePaint {
        color: state.image_color,
        appearance: state.image_appearance,
        resource: None,
        sampling_transform: state.image_sampling_transform,
        source_rect: state.image_source_rect,
    };
    if !suppress_output {
        layer_collector.append(
            paint.pre.as_deref_mut(),
            content_box_to_layer_transform,
            id,
            image,
        );

        if let Some(clip) = state.clip_path.filter(|_| !effect_clip) {
            // The clip path is stored in border-box space, so need to use that transform.
            layer_collector.paint(id, |scene| {
                scene.push_clip(Clip::Fill {
                    transform: border_box_to_layer_transform,
                    shape: Geometry::Rect(clip),
                    fill_rule: Fill::NonZero,
                });
            });
        }

        if paint_as_external {
            layer_collector.finish_current_layer(false);
            layer_collector.push_external_layer(
                id,
                state.external_paint_token,
                state.content_box().size().to_rect(),
                content_box_to_layer_transform,
            );
        } else {
            layer_collector.append(
                paint.content.as_deref_mut(),
                content_box_to_layer_transform,
                id,
                image,
            );
        }
    }

    let parent_state = &mut *state;
    recurse_on_children(id, widget, children, |mut node| {
        // TODO: We could skip painting children outside the parent clip path.
        // There's a few things to consider if we do:
        // - Some widgets can paint outside of their border-box.
        // - Once we implement compositor layers, we may want to paint outside of the clip path anyway in anticipation of user scrolling.
        // - We still want to reset needs_paint and request_paint flags.
        paint_widget(
            global_state,
            default_properties,
            layer_collector,
            cursor_layers,
            in_cursor,
            false,
            border_box_to_layer_transform * node.item.state.compose_local_transform(),
            viewport,
            node.reborrow_mut(),
        );
        parent_state.merge_up(&mut node.item.state);
    });

    if !suppress_output {
        if global_state.debug_paint {
            let border_box_to_window = layer_collector.transform * border_box_to_layer_transform;
            layer_collector.paint_window(id, |scene| {
                // Draw the global axis aligned bounding rect of the widget
                const BORDER_WIDTH: f64 = 1.0;
                let color = get_debug_color(id.to_raw());
                let rect = state.bounding_box.inset(BORDER_WIDTH / -2.0);
                let border_style = Stroke::new(BORDER_WIDTH);
                let mut painter = Painter::new(scene);
                painter.stroke(rect, &border_style, color).draw();

                // Draw the widget's explicit baselines
                let mut draw_baseline = |baseline| {
                    let border_box = state.border_box();
                    let line = Line::new((border_box.x0, baseline), (border_box.x1, baseline));
                    let baseline_style = Stroke::new(1.0).with_dashes(0., [4.0, 4.0]);
                    painter
                        .stroke(line, &baseline_style, color)
                        .transform(border_box_to_window)
                        .draw();
                };
                if !state.first_baseline.is_nan() {
                    draw_baseline(state.first_baseline);
                }
                if !state.last_baseline.is_nan() && state.last_baseline != state.first_baseline {
                    draw_baseline(state.last_baseline);
                }
            });
        }

        if has_clip && !effect_clip {
            layer_collector.paint(id, |scene| scene.pop_clip());
        }

        layer_collector.append(
            paint.post.as_deref_mut(),
            content_box_to_layer_transform,
            id,
            image,
        );

        if global_state.inspector_state.hovered_widget == Some(id) {
            const HOVER_FILL_COLOR: Color = Color::from_rgba8(60, 60, 250, 100);
            let rect = state.border_box();
            layer_collector.paint(id, |scene| {
                Painter::new(scene)
                    .fill(rect, HOVER_FILL_COLOR)
                    .transform(border_box_to_layer_transform)
                    .draw();
            });
        }
    }

    if has_composite_group {
        layer_collector.paint(id, |scene| scene.pop_group());
    }
    if effect_clip && !suppress_output {
        layer_collector.paint(id, |scene| scene.pop_clip());
    }

    layer_collector.end_subtree(subtree);
    if previous_capture && !layer_collector.capture_included {
        let range = layer_collector.subtrees[subtree].commands.clone();
        if !range.is_empty() {
            if let Some(last) = layer_collector.capture_exclusions.last_mut()
                && last.end == range.start
            {
                last.end = range.end;
            } else {
                layer_collector.capture_exclusions.push(range);
            }
        }
    }
    layer_collector.capture_included = previous_capture;

    if matches!(
        paint_layer_mode,
        PaintLayerMode::IsolatedScene | PaintLayerMode::External
    ) {
        layer_collector.finish_current_layer(false);
    }

    layer_collector.current_owner_id = previous_owner_id;
    layer_collector.suppress_output = previous_suppression;

    if let Some((
        key,
        start_cmd,
        start_layer,
        start_subtree,
        start_excl,
        prev_last_excl_end,
        start_cursors,
    )) = subtree_capture
        // A cached subtree copies all descendant records. Bound the number
        // of copies per node even for deeply nested containers.
        && layer_collector.subtrees.len() - start_subtree <= 64
        && cursor_layers.len() == start_cursors
        && !state.needs_paint
    {
        layer_collector.finish_current_layer(false);
        let end_cmd = layer_collector.commands_before_layer;
        let mut capture_exclusions = Vec::new();
        if start_excl > 0
            && let Some(prev_end) = prev_last_excl_end
        {
            let cur_end = layer_collector.capture_exclusions[start_excl - 1].end;
            if cur_end > prev_end {
                capture_exclusions.push((prev_end - start_cmd)..(cur_end - start_cmd));
            }
        }
        for range in &layer_collector.capture_exclusions[start_excl..] {
            capture_exclusions.push((range.start - start_cmd)..(range.end - start_cmd));
        }
        let subtrees = layer_collector.subtrees[start_subtree..]
            .iter()
            .map(|subtree| SubtreePaint {
                widget: subtree.widget,
                commands: (subtree.commands.start - start_cmd)..(subtree.commands.end - start_cmd),
                suppressed_by_ancestor: subtree.suppressed_by_ancestor,
                capture_included: subtree.capture_included,
            })
            .collect();
        let layers = layer_collector.layers[start_layer..].to_vec();
        paint.subtree = Some(Box::new(CachedSubtree {
            key,
            layers,
            subtrees,
            capture_exclusions,
            commands: end_cmd - start_cmd,
        }));
    }
}

// --- MARK: ROOT
/// See the [passes documentation](crate::doc::pass_system#render-passes).
pub(crate) fn run_paint_pass(root: &mut RenderRoot) -> VisualLayerPlan {
    let _span = info_span!("paint").entered();

    let root_id = root.root_id();
    let layer_root_ids = root.layer_root_ids();
    let mut stack = root.widget_arena.get_node_mut(root_id);
    // LayerStack itself never draws.
    let state = &mut stack.item.state;
    state.request_pre_paint = false;
    state.request_paint = false;
    state.request_post_paint = false;
    state.needs_paint = false;

    let size = root
        .global_state
        .size
        .to_logical::<f64>(root.global_state.scale_factor);
    let viewport = Rect::new(0., 0., size.width, size.height);
    let mut collector = LayerCollector::new(root_id, Affine::IDENTITY);
    collector
        .subtrees
        .reserve_exact(root.global_state.registered_widgets);
    let mut cursor_layers = Vec::new();

    // Keep absolute command offsets across layer roots. Only cursor drawings
    // must be appended later, after every ordinary layer.
    for id in layer_root_ids {
        let Some(layer) = stack.children.item_mut(id) else {
            debug_panic!("Error in paint pass: cannot find layer child {id:?} in LayerStack");
            continue;
        };
        let start = collector.layers.len();
        collector.current_owner_id = id;
        collector.transform = layer.item.state.window_transform;
        paint_widget(
            &mut root.global_state,
            &root.default_properties,
            &mut collector,
            &mut cursor_layers,
            false,
            true,
            Affine::IDENTITY,
            viewport,
            layer,
        );
        collector.finish_current_layer(collector.layers.len() == start);
    }
    let body_commands = collector.commands_before_layer;
    let mut layers = collector.layers;
    let mut subtrees = collector.subtrees;
    let mut capture_exclusions = collector.capture_exclusions;
    let mut cursor_offset = body_commands;
    for cursor in cursor_layers {
        layers.extend(cursor.layers);
        subtrees.extend(cursor.subtrees.into_iter().map(|mut subtree| {
            subtree.commands.start += cursor_offset;
            subtree.commands.end += cursor_offset;
            subtree
        }));
        for range in cursor.capture_exclusions {
            let range = range.start + cursor_offset..range.end + cursor_offset;
            if let Some(last) = capture_exclusions.last_mut()
                && last.end == range.start
            {
                last.end = range.end;
            } else {
                capture_exclusions.push(range);
            }
        }
        cursor_offset += cursor.commands;
    }

    VisualLayerPlan {
        layers,
        subtrees,
        body_commands,
        capture_exclusions,
    }
}
