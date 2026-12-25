mod cache;
mod cull;
use super::{GpuError, mesh::RectClip, scissor::Scissor};
pub(crate) use cache::{Cache, Cached, Proof};
pub(crate) use cull::invisible_group;
use reel_ui::frame::{CommandOrigin, FrameDraw, FrameGroup, FrameOp, LocalId, RecordLocation};
use reel_ui::{imaging::record::Clip, kurbo::Affine};
use std::ops::Range;

/// Proves source-over isolation redundant once per command stream. The compact
/// result is independent of the backend and preserves command/capture identities.
pub(crate) struct GroupPlan {
    inline: Vec<u8>,
    source_child: Vec<u8>,
}
struct PlannedGroup {
    start: usize,
    source_over: bool,
    output_source_over: bool,
    retained_boundary: bool,
    child: Option<usize>,
    other_content: bool,
}
impl GroupPlan {
    pub(crate) fn new(
        commands: reel_ui::frame::Commands<'_>,
        offset: Option<usize>,
        transitions: impl Iterator<Item = Range<usize>>,
        capture_exclusions: impl Iterator<Item = Range<usize>>,
        mut reserve: impl FnMut(u64) -> Result<(), GpuError>,
    ) -> Result<Self, GpuError> {
        if !commands
            .iter()
            .any(|c| matches!(c.op, FrameOp::PushGroup(_)))
        {
            return Ok(Self {
                inline: Vec::new(),
                source_child: Vec::new(),
            });
        }
        let bytes = commands.len().div_ceil(8);
        reserve(bytes as u64 * 2)?;
        let mut inline = vec![0; bytes];
        let mut source_child = vec![0; bytes];
        let mut stack: Vec<PlannedGroup> = Vec::new();
        let mut transitions = transitions.peekable();
        let mut capture_exclusions = capture_exclusions.peekable();
        for (index, command) in commands.iter().enumerate() {
            let boundary = offset.is_some_and(|offset| {
                // Empty retained transitions occupy a gap before this command.
                let at = offset + index;
                touches_boundary(&mut transitions, at)
                    | touches_boundary(&mut capture_exclusions, at)
            });
            if boundary && let Some(group) = stack.last_mut() {
                group.source_over = false;
                group.retained_boundary = true;
            }
            match command.op {
                FrameOp::PushGroup(group) => {
                    if let Some(parent) = stack.last_mut() {
                        parent.other_content |= parent.child.replace(index).is_some();
                    }
                    push_stack(
                        &mut stack,
                        PlannedGroup {
                            start: index,
                            output_source_over: group.composite.blend == Default::default(),
                            retained_boundary: boundary || group.feedback.is_some(),
                            child: None,
                            other_content: false,
                            source_over: !boundary
                                && source_over(
                                    group,
                                    matches!(
                                        commands.get(index + 1).map(|c| c.op),
                                        Some(FrameOp::PopGroup)
                                    ),
                                ),
                        },
                        &mut reserve,
                    )?;
                }
                FrameOp::PopGroup => {
                    let Some(group) = stack.pop() else {
                        // Replay reports malformed scope structure at its origin.
                        continue;
                    };
                    if group.source_over {
                        inline[group.start / 8] |= 1 << (group.start % 8);
                    }
                    if !group.other_content
                        && !group.retained_boundary
                        && let Some(child) = group.child
                    {
                        source_child[child / 8] |= 1 << (child % 8);
                    }
                    // An isolated child's internal draws see its own transparent
                    // target. Only its final composite can depend on the parent
                    // backdrop. Preserve retained boundaries through every ancestor.
                    if let Some(parent) = stack.last_mut()
                        && (!group.output_source_over || group.retained_boundary)
                    {
                        parent.source_over = false;
                        parent.retained_boundary |= group.retained_boundary;
                    }
                }
                FrameOp::PushContext(_) | FrameOp::PopContext => {}
                other => {
                    if let Some(parent) = stack.last_mut() {
                        parent.other_content = true;
                    }
                    let source_over = matches!(other, FrameOp::Draw(draw) if ordinary_draw(draw));
                    if !source_over && let Some(group) = stack.last_mut() {
                        group.source_over = false;
                    }
                }
            }
        }
        Ok(Self {
            inline,
            source_child,
        })
    }

    pub(crate) fn can_inline(&self, push: usize) -> bool {
        self.inline
            .get(push / 8)
            .is_some_and(|bits| bits & (1 << (push % 8)) != 0)
    }

    /// The child is the parent's complete source. Replay must also prove that
    /// both isolated groups use exactly the same raster grid and source domain.
    pub(crate) fn is_source_child(&self, push: usize) -> bool {
        self.source_child
            .get(push / 8)
            .is_some_and(|bits| bits & (1 << (push % 8)) != 0)
    }
}

/// Keep scope caching, offscreen planning and occlusion on the same blend rule.
pub(super) fn ordinary_draw(draw: &FrameDraw) -> bool {
    let composite = match draw {
        FrameDraw::Fill { composite, .. } | FrameDraw::Stroke { composite, .. } => composite,
        FrameDraw::GlyphRun(run) => &run.composite,
        FrameDraw::Sprites(sprites) => &sprites.composite,
        FrameDraw::Mesh(mesh) => &mesh.composite,
        FrameDraw::BlurredRoundedRect(_) | FrameDraw::External(_) => return false,
    };
    composite.blend == Default::default()
}

pub(super) fn source_over(group: &FrameGroup, empty: bool) -> bool {
    group.feedback.is_none()
        && (group.composite.alpha == 1. || empty)
        && group.composite.blend == Default::default()
        && group.clip.is_none()
        && group.mask.is_none()
        && group.image_mask.is_none()
        && group.effect.is_none()
        && group.mask_effect.is_none()
        && group.filters.is_empty()
        && group.invert == 0.
}

fn touches_boundary(
    ranges: &mut std::iter::Peekable<impl Iterator<Item = Range<usize>>>,
    at: usize,
) -> bool {
    while ranges
        .peek()
        .is_some_and(|range| range.end < at || range.end == at && !range.is_empty())
    {
        ranges.next();
    }
    ranges.peek().is_some_and(|range| range.start <= at)
}

/// Transitions replace a span or insert pixels at a gap in the command stream.
pub(crate) fn intersects_transition(
    drawing: &reel_ui::frame::FrameDrawing,
    commands: Range<usize>,
) -> bool {
    let transitions = drawing.transitions();
    let next = transitions.partition_point(|t| {
        t.commands.end < commands.start
            || t.commands.end == commands.start && !t.commands.is_empty()
    });
    transitions
        .get(next)
        .is_some_and(|t| t.commands.start < commands.end)
}

/// Admission and replay must agree on whether a clip needs its own target.
pub(crate) struct ClipPlan {
    pub(crate) scissor: Scissor,
    pub(crate) mesh_clip: Option<RectClip>,
    pub(crate) isolated: bool,
}

impl ClipPlan {
    pub(crate) fn new(
        clip: &Clip,
        transform: Affine,
        size: [u32; 2],
        samples: u32,
        parent: Scissor,
        is_flat: impl FnOnce() -> bool,
    ) -> Self {
        let exact = Scissor::from_clip(clip, transform, size, samples);
        let mesh_clip = if exact.is_none() && samples == 1 && is_flat() {
            RectClip::from_clip(clip, transform, size)
        } else {
            None
        };
        Self {
            scissor: exact
                .or_else(|| Scissor::clip_bounds(clip, transform, size))
                .map_or(parent, |bounds| parent.intersect(bounds)),
            mesh_clip,
            isolated: exact.is_none() && mesh_clip.is_none(),
        }
    }
}

/// A flat clip can move to ordinary draw geometry when it crosses no retained
/// transition/capture boundary. Child scopes keep their existing isolation.
pub(crate) fn flat_clip(
    drawing: &reel_ui::frame::FrameDrawing,
    commands: reel_ui::frame::Commands<'_>,
    next: usize,
    offset: Option<usize>,
    transitions: bool,
    capture: bool,
) -> bool {
    let mut end = next;
    loop {
        match commands.get(end).map(|command| command.op) {
            Some(FrameOp::PopClip) => break,
            Some(FrameOp::Draw(FrameDraw::External(_))) => return false,
            Some(FrameOp::Draw(_) | FrameOp::PushContext(_) | FrameOp::PopContext) => end += 1,
            _ => return false,
        }
    }
    let Some(offset) = offset else {
        return true;
    };
    let start = offset + next;
    let end = offset + end + 1;
    !(transitions
        && drawing
            .transitions()
            .iter()
            .any(|t| t.commands.start < end && t.commands.end > start)
        || capture
            && drawing
                .capture_exclusions()
                .iter()
                .any(|range| range.start < end && range.end > start))
}

/// One rectangle and its pixel-aligned clips share the parent's target.
/// The compiled draw already carries its context transform. Preserve the original
/// command range for transition/capture admission and the draw location for errors.
pub(crate) struct InlineFill<'a> {
    draw: &'a FrameDraw,
    at: RecordLocation,
    opacity: f32,
    pub consumed: usize,
    pub command: usize,
    pub scissor: super::scissor::Scissor,
}
impl InlineFill<'_> {
    /// Only an actual draw needs a copy with the group's opacity applied.
    /// The synthetic fill has no local recording ID of its own.
    pub(crate) fn materialize(&self) -> (FrameDraw, CommandOrigin) {
        let mut draw = self.draw.clone();
        let FrameDraw::Fill { composite, .. } = &mut draw else {
            unreachable!("inline group contains a single fill")
        };
        composite.alpha *= self.opacity;
        let origin = CommandOrigin {
            source: 0,
            local: LocalId::None,
            at: self.at,
        };
        (draw, origin)
    }

    pub fn crosses_boundary(
        &self,
        drawing: &reel_ui::frame::FrameDrawing,
        offset: Option<usize>,
        next: usize,
        transitions: bool,
        capture: bool,
    ) -> bool {
        let Some(offset) = offset else { return false };
        let start = offset + next;
        let end = start + self.consumed;
        let exclusions = drawing.capture_exclusions();
        let exclusion = exclusions.partition_point(|range| range.end <= start);
        transitions && intersects_transition(drawing, start..end)
            || capture && exclusions.get(exclusion).is_some_and(|r| r.start < end)
    }
}

/// Multiple draws and glyph runs retain isolation because their pixels can overlap.
/// Only clips with the same raster coverage as a scissor are folded into the draw.
pub(crate) fn inline_group_fill<'a>(
    group: &FrameGroup,
    commands: reel_ui::frame::Commands<'a>,
    outer: reel_ui::kurbo::Affine,
    size: [u32; 2],
    samples: u32,
) -> Option<InlineFill<'a>> {
    use super::scissor::Scissor;
    use reel_ui::{imaging::record::Geometry, peniko::Brush};
    if group.feedback.is_some()
        || group.clip.is_some()
        || group.mask.is_some()
        || group.image_mask.is_some()
        || group.effect.is_some()
        || group.mask_effect.is_some()
        || !group.filters.is_empty()
        || group.invert != 0.
        || group.composite.blend != Default::default()
    {
        return None;
    }
    let mut scissor = Scissor::full(size);
    let mut clips = 0_usize;
    let mut draw = None;
    for (index, command) in commands.iter().enumerate() {
        match command.op {
            FrameOp::PushContext(_) | FrameOp::PopContext => {}
            FrameOp::PushClip(clip) if draw.is_none() => {
                scissor = scissor.intersect(Scissor::from_clip(clip, outer, size, samples)?);
                clips += 1;
            }
            FrameOp::PopClip if draw.is_some() && clips > 0 => {
                clips -= 1;
            }
            FrameOp::Draw(
                fill @ FrameDraw::Fill {
                    shape: Geometry::Rect(_),
                    brush,
                    composite,
                    ..
                },
            ) if draw.is_none()
                && composite.blend == Default::default()
                && matches!(brush, Brush::Solid(_) | Brush::Image(_)) =>
            {
                draw = Some((fill, command.origin.at, index));
            }
            FrameOp::PopGroup if clips == 0 => {
                let (draw, at, command) = draw?;
                return Some(InlineFill {
                    draw,
                    opacity: group.composite.alpha,
                    at,
                    consumed: index + 1,
                    command,
                    scissor,
                });
            }
            _ => return None,
        }
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Clip,
    Group,
}
pub(crate) struct Entry<T> {
    pub(crate) at: RecordLocation,
    pub(crate) value: T,
    kind: Kind,
}
/// The replay stack owns its payloads. Validation precedes allocation/removal.
pub(crate) struct Scopes<T> {
    root: T,
    nested: Vec<Entry<T>>,
}

pub(crate) fn push_stack<T>(
    stack: &mut Vec<T>,
    entry: T,
    reserve: impl FnOnce(u64) -> Result<(), GpuError>,
) -> Result<(), GpuError> {
    if stack.len() == stack.capacity() {
        let additional = stack.capacity().max(1);
        let bytes = additional
            .checked_mul(size_of::<T>())
            .ok_or(GpuError::InvalidSize)?;
        reserve(bytes as u64)?;
        stack.reserve_exact(additional);
    }
    stack.push(entry);
    Ok(())
}

impl<T> Scopes<T> {
    pub(crate) fn new(root: T) -> Self {
        Self {
            root,
            nested: Vec::new(),
        }
    }
    pub(crate) fn push(
        &mut self,
        kind: Kind,
        at: RecordLocation,
        value: T,
        reserve: impl FnOnce(u64) -> Result<(), GpuError>,
    ) -> Result<(), GpuError> {
        push_stack(&mut self.nested, Entry { at, value, kind }, reserve)
    }
    pub(crate) fn pop(&mut self, kind: Kind, at: RecordLocation) -> Result<Entry<T>, GpuError> {
        match self.nested.last() {
            None => {
                return Err(GpuError::InvalidRecord {
                    at,
                    record: "scope underflow",
                });
            }
            Some(entry) if entry.kind != kind => {
                return Err(GpuError::InvalidRecord {
                    at,
                    record: "mismatched scope terminator",
                });
            }
            _ => (),
        }
        Ok(self.nested.pop().expect("validated scope"))
    }
    pub(crate) fn last(&self) -> &T {
        self.nested.last().map_or(&self.root, |entry| &entry.value)
    }
    pub(crate) fn last_mut(&mut self) -> &mut T {
        self.nested
            .last_mut()
            .map_or(&mut self.root, |entry| &mut entry.value)
    }
    pub(crate) fn finish(self) -> Result<T, GpuError> {
        if let Some(entry) = self.nested.last() {
            return Err(GpuError::InvalidRecord {
                at: entry.at,
                record: "unclosed scope",
            });
        }
        Ok(self.root)
    }
}
