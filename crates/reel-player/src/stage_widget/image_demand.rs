//! Resource and viewport dependencies of a retained stage projection.
use super::*;

impl StageView {
    pub(crate) fn same_image_demand(&self, previous: &Self) -> bool {
        fn visit(node: &Arc<SceneNode>, old: &Arc<SceneNode>) -> bool {
            if Arc::ptr_eq(node, old) {
                return true;
            }
            if !Arc::ptr_eq(&node.node, &old.node)
                && (node.node.id != old.node.id
                    || !props_match(&node.node.props, &old.node.props)
                    || !kind_matches(&node.node.kind, &old.node.kind))
            {
                return false;
            }
            Arc::ptr_eq(&node.children, &old.children)
                || (node.children.len() == old.children.len()
                    && node
                        .children
                        .iter()
                        .zip(old.children.iter())
                        .all(|(a, b)| visit(a, b)))
        }
        self.same_stage(previous)
            && match (&self.root, &previous.root) {
                (None, None) => true,
                (Some(node), Some(old)) => {
                    // Image-free siblings can still move images through flow layout.
                    (!node.image_branch && !old.image_branch) || visit(node, old)
                }
                _ => false,
            }
    }
}

fn props_match(a: &NodeProps, b: &NodeProps) -> bool {
    macro_rules! fields {
        ($($name:ident),+; $($paint:ident),+ $(,)?) => {
            {
                // New properties must be classified alongside request and layout behavior.
                let NodeProps { $($name: _,)+ $($paint: _,)+ } = a;
                true $(&& a.$name == b.$name)+
            }
        };
    }
    fields!(
        flex,
        x,
        y,
        width,
        height,
        max_width,
        max_height,
        align_x,
        align_y,
        stretch,
        visible,
        enabled,
        clip,
        decorated,
        gap,
        padding,
        font_size,
        font_weight,
        letter_spacing,
        word_spacing,
        font,
        text_align,
        writing_mode,
        text_wrap,
        line_height,
        text_fit,
        text_outline,
        text_shadow_x,
        text_shadow_y,
        rotation,
        scale_x,
        scale_y,
        anchor_x,
        anchor_y,
        appearance_origin;
        semantics, opacity, invert, feedback_alpha, feedback_paused, blend, capture_included, modal,
        reveal, reveal_fade, reveal_fade_from, reveal_fade_step, reveal_fades,
        text_outline_color, text_shadow_color, color, text_gradient, background,
        border_width, border_color, corner_radius, box_shadow, pointer_events,
        mask, effect, effect_resolution_scale, mask_effect, mask_progress, mask_softness, mask_invert, mask_x, mask_y,
    ) && a.mask.as_ref().map(|mask| mask.sources()) == b.mask.as_ref().map(|mask| mask.sources())
        && effect_matches(&a.effect, &b.effect)
        && effect_matches(&a.mask_effect, &b.mask_effect)
}

pub(super) fn effect_matches(
    a: &Option<Arc<reel_ui::stage::effect::EffectInstance>>,
    b: &Option<Arc<reel_ui::stage::effect::EffectInstance>>,
) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            Arc::ptr_eq(a, b) || (a.definition() == b.definition() && a.textures() == b.textures())
        }
        _ => false,
    }
}

fn kind_matches(current: &NodeKind, previous: &NodeKind) -> bool {
    match (current, previous) {
        (
            NodeKind::Image {
                source,
                alpha_layout,
                source_rect,
                fit,
                slice,
                slice_scale,
                repeat,
                tile_scale,
                slice_center,
                origin,
                sampling: _,
                corner_colors: _,
                corners,
                warp,
                adjustment: _,
            },
            NodeKind::Image {
                source: old_source,
                alpha_layout: old_alpha_layout,
                source_rect: old_source_rect,
                fit: old_fit,
                slice: old_slice,
                slice_scale: old_slice_scale,
                repeat: old_repeat,
                tile_scale: old_tile_scale,
                slice_center: old_slice_center,
                origin: old_origin,
                sampling: _,
                corner_colors: _,
                corners: old_corners,
                warp: old_warp,
                adjustment: _,
            },
        ) => {
            source == old_source
                && alpha_layout == old_alpha_layout
                && source_rect == old_source_rect
                && fit == old_fit
                && slice == old_slice
                && slice_scale == old_slice_scale
                && repeat == old_repeat
                && tile_scale == old_tile_scale
                && slice_center == old_slice_center
                && origin == old_origin
                && corners.is_some() == old_corners.is_some()
                && warp.is_some() == old_warp.is_some()
        }
        (NodeKind::Particles(a), NodeKind::Particles(b)) => {
            a.source == b.source
                && a.origin == b.origin
                && a.batches == b.batches
                && a.size_scale == b.size_scale
        }
        (NodeKind::Button { label: a, .. }, NodeKind::Button { label: b, .. }) => a == b,
        _ => current == previous,
    }
}
