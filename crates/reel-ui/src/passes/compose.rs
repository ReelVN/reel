// Copyright 2024 the Xilem Authors
// SPDX-License-Identifier: Apache-2.0

use crate::tree_arena::ArenaMut;
use kurbo::Affine;
use tracing::info_span;

use crate::app::{RenderRoot, RenderRootState};
use crate::core::{ComposeCtx, DefaultProperties, WidgetArenaNode};
use crate::passes::{enter_span_if, recurse_on_children};

// --- MARK: RECURSE
fn compose_widget(
    global_state: &mut RenderRootState,
    default_properties: &DefaultProperties,
    node: ArenaMut<'_, WidgetArenaNode>,
    parent_transformed: bool,
    parent_window_transform: Affine,
) {
    let mut children = node.children;
    let widget = &mut *node.item.widget;
    let state = &mut node.item.state;
    let id = state.id;
    let _span = enter_span_if(global_state.trace.compose, state);

    let transformed = parent_transformed || state.transform_changed;

    if !transformed && !state.needs_compose {
        return;
    }

    let local_transform = state.compose_local_transform();
    state.window_transform = if widget.is_cursor() {
        let position = global_state
            .cursor
            .overlay
            .filter(|(cursor, _)| *cursor == id)
            .map_or(kurbo::Point::ORIGIN, |(_, position)| position);
        Affine::translate(position.to_vec2()) * state.transform
    } else {
        parent_window_transform * local_transform
    };

    let paint_box = state.paint_box();
    state.bounding_box = state.window_transform.transform_rect_bbox(paint_box);

    let mut ctx = ComposeCtx {
        geometry: crate::app::ContextGeometry::Live,
        global_state,
        widget_state: state,
        children: children.reborrow_mut(),
        default_properties,
    };
    if ctx.widget_state.request_compose {
        widget.compose(&mut ctx);
    }

    // We need to update the accessibility node's coordinates and repaint it at the new position.
    state.request_accessibility = true;
    state.needs_accessibility = true;
    state.needs_paint = true;

    state.needs_compose = false;
    state.request_compose = false;
    state.transform_changed = false;

    let parent_transform = state.window_transform;
    let parent_state = state;
    recurse_on_children(id, widget, children, |mut node| {
        compose_widget(
            global_state,
            default_properties,
            node.reborrow_mut(),
            transformed,
            parent_transform,
        );
        let parent_bounding_box = parent_state.bounding_box;

        if !node.item.widget.is_cursor()
            && let Some(child_bounding_box) = parent_state.clip_child(node.item.state.bounding_box)
        {
            parent_state.bounding_box = parent_bounding_box.union(child_bounding_box);
        }

        parent_state.merge_up(&mut node.item.state);
    });
}

// --- MARK: ROOT
/// See the [passes documentation](crate::doc::pass_system#compose-pass).
pub(crate) fn run_compose_pass(root: &mut RenderRoot) {
    let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::UiCompose);
    let _span = info_span!("compose").entered();

    // If widgets have moved, pointer-related info may be stale.
    // For instance, the "hovered" widget may have moved and no longer be under the pointer.
    if root.root_state().needs_compose {
        root.global_state.invalidate_geometry();
        root.global_state.needs_pointer_pass = true;
    }

    let root_node = root.widget_arena.get_node_mut(root.root_id());
    compose_widget(
        &mut root.global_state,
        &root.default_properties,
        root_node,
        false,
        Affine::IDENTITY,
    );
}
