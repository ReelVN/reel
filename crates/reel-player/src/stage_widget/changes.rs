//! Decide what a stage property change invalidates before replacing mounted state.
use super::{NodeKind, NodeProps, SceneProperties, text_line_breaking};

pub(super) fn content_changed(old: &SceneProperties, new: &SceneProperties) -> bool {
    kind_content_changed(&old.kind, &new.kind)
        || old.props.visible != new.props.visible
        || old.props.enabled != new.props.enabled
}

pub(super) fn kind_content_changed(old: &NodeKind, new: &NodeKind) -> bool {
    match (old, new) {
        (NodeKind::ScrollBar(a), NodeKind::ScrollBar(b)) => !a.same_geometry(*b),
        (NodeKind::Image { .. }, _) | (_, NodeKind::Image { .. }) => {
            image_content(old) != image_content(new)
        }
        _ => old != new,
    }
}

// Moving the sampling window is paint feedback. Only its size participates in
// the surrounding control's content identity.
fn image_content(kind: &NodeKind) -> Option<impl PartialEq + '_> {
    let NodeKind::Image {
        source,
        source_rect,
        fit,
        slice,
        slice_scale,
        repeat,
        tile_scale,
        corner_colors,
        adjustment,
        alpha_layout,
        slice_center,
        ..
    } = kind
    else {
        return None;
    };
    Some((
        source,
        source_rect.map(|rect| [rect.width() as f32, rect.height() as f32]),
        fit,
        slice,
        slice_scale,
        repeat,
        tile_scale,
        corner_colors,
        adjustment,
        alpha_layout,
        slice_center,
    ))
}

pub(super) fn layout_changed(
    previous: &SceneProperties,
    next: &SceneProperties,
    kind_changed: bool,
) -> bool {
    let old = &previous.props;
    let new = &next.props;
    std::mem::discriminant(&previous.kind) != std::mem::discriminant(&next.kind)
        || old.width != new.width
        || old.flex != new.flex
        || old.height != new.height
        || old.max_width != new.max_width
        || old.max_height != new.max_height
        || old.stretch != new.stretch
        || old.gap != new.gap
        || old.padding != new.padding
        || old.font_size != new.font_size
        || old.font_weight != new.font_weight
        || old.letter_spacing != new.letter_spacing
        || old.word_spacing != new.word_spacing
        || old.font != new.font
        || old.writing_mode != new.writing_mode
        || old.text_fit != new.text_fit
        || text_line_breaking(previous) != text_line_breaking(next)
        || old.clip != new.clip
        || old.decorated != new.decorated
        || old.box_shadow.map(|s| (s.x, s.y, s.blur, s.spread))
            != new.box_shadow.map(|s| (s.x, s.y, s.blur, s.spread))
        || match (&previous.kind, &next.kind) {
            (NodeKind::Row(_), NodeKind::Row(_))
            | (NodeKind::Column(_), NodeKind::Column(_))
            | (NodeKind::Grid(_), NodeKind::Grid(_))
            | (NodeKind::VirtualList(_), NodeKind::VirtualList(_)) => kind_changed,
            (NodeKind::Particles(a), NodeKind::Particles(b)) => {
                a.batches != b.batches || a.size_scale != b.size_scale
            }
            (
                NodeKind::Scroll {
                    axis: old_axis,
                    follow_end: old_follow,
                    align: old_align,
                    snap_y: old_snap,
                    ..
                },
                NodeKind::Scroll {
                    axis,
                    follow_end,
                    align,
                    snap_y,
                    ..
                },
            ) => {
                old_axis != axis
                    || old_follow != follow_end
                    || old_align != align
                    || old_snap != snap_y
            }
            _ => false,
        }
}

pub(super) fn transform_changed(old: &NodeProps, new: &NodeProps) -> bool {
    [
        old.x,
        old.y,
        old.rotation,
        old.scale_x,
        old.scale_y,
        old.anchor_x,
        old.anchor_y,
    ] != [
        new.x,
        new.y,
        new.rotation,
        new.scale_x,
        new.scale_y,
        new.anchor_x,
        new.anchor_y,
    ]
}

pub(super) fn composite_changed(old: &NodeProps, new: &NodeProps) -> bool {
    old.opacity != new.opacity
        || old.feedback_alpha != new.feedback_alpha
        || old.feedback_paused != new.feedback_paused
        || old.invert != new.invert
        || old.blend != new.blend
        || old.mask != new.mask
        || old.effect != new.effect
        || old.effect_resolution_scale != new.effect_resolution_scale
        || old.mask_effect != new.mask_effect
        || old.mask_progress != new.mask_progress
        || old.mask_softness != new.mask_softness
        || old.mask_invert != new.mask_invert
        || old.mask_x != new.mask_x
        || old.mask_y != new.mask_y
}

pub(super) fn decoration_changed(old: &SceneProperties, new: &SceneProperties) -> bool {
    // Child widgets own text, image, editor and slider recording invalidation.
    // These are the fields consumed directly by SceneWidget::paint.
    let props = &old.props;
    let next = &new.props;
    if props.background != next.background
        || props.box_shadow != next.box_shadow
        || props.border_width != next.border_width
        || props.border_color != next.border_color
        || props.corner_radius != next.corner_radius
        || props.decorated != next.decorated
        || (props.color != next.color
            && matches!(
                new.kind,
                NodeKind::Button { .. }
                    | NodeKind::Toggle { .. }
                    | NodeKind::Radio { .. }
                    | NodeKind::ImageStrip(_)
                    | NodeKind::ProgressBar { .. }
            ))
    {
        return true;
    }
    match &new.kind {
        NodeKind::ImageStrip(strip) => {
            !matches!(&old.kind,NodeKind::ImageStrip(previous) if std::sync::Arc::ptr_eq(strip,previous))
        }
        NodeKind::Particles(particles) => {
            !matches!(&old.kind, NodeKind::Particles(previous) if previous == particles)
        }
        NodeKind::Toggle {
            value, appearance, ..
        } => {
            !matches!(&old.kind, NodeKind::Toggle { value: previous, appearance: previous_appearance, .. } if previous == value && previous_appearance == appearance)
        }
        NodeKind::Radio { selected, .. } => {
            !matches!(&old.kind, NodeKind::Radio { selected: previous, .. } if previous == selected)
        }
        NodeKind::ProgressBar { value, max } => {
            !matches!(&old.kind, NodeKind::ProgressBar { value: previous, max: previous_max } if previous / previous_max == value / max)
        }
        NodeKind::Text(_)
        | NodeKind::TextInput { .. }
        | NodeKind::Button { .. }
        | NodeKind::Slider { .. }
        | NodeKind::ScrollBar(_)
        | NodeKind::Image { .. }
        | NodeKind::Input { .. }
        | NodeKind::Scroll { .. }
        | NodeKind::Camera(_)
        | NodeKind::CameraPlane { .. }
        | NodeKind::Popup(_)
        | NodeKind::Row(_)
        | NodeKind::Column(_)
        | NodeKind::Grid(_)
        | NodeKind::VirtualList(_)
        | NodeKind::Stack
        | NodeKind::Cursor => false,
    }
}
