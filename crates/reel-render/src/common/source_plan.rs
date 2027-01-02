//! Plan group source rasters and skip producers that have no pixel reader.
use super::{GpuError, effect_plan};
use reel_ui::{
    frame::{FrameDrawing, FrameGroup, FrameOp, RecordLocation, RenderFrame},
    kurbo::Affine,
    stage::effect::EffectType,
};
use std::ops::Range;

#[derive(Clone, Copy)]
struct Entry {
    drawing: usize,
    push: usize,
    end: usize,
}
/// One preparation-owned selection, shared by demand, admission and replay.
/// Entries retain the group's own command and effect bindings; only its balanced
/// child range is dead. Drawings remain owned by the preparation's input frames.
#[derive(Default)]
pub(crate) struct Plan {
    entries: Vec<Entry>,
}
impl Plan {
    pub(crate) fn collect<'a>(
        frames: impl Iterator<Item = &'a RenderFrame>,
        capture: bool,
    ) -> Result<Self, GpuError> {
        let mut plan = Self::default();
        if capture {
            return Ok(plan);
        }
        for frame in frames {
            let drawing = frame.drawing();
            if !drawing.transitions().is_empty() || !drawing.capture_exclusions().is_empty() {
                continue;
            }
            if !drawing.fragments().is_empty()
                && drawing
                    .fragments()
                    .iter()
                    .all(|frag| !frag.has_groups_or_masks)
            {
                continue;
            }
            let commands = drawing.commands();
            let mut next = 0;
            while let Some(command) = commands.get(next) {
                let push = next;
                next += 1;
                let skip = match command.op {
                    FrameOp::PushClip(_) => false,
                    FrameOp::PushGroup(group) if !ordinary(group) => false,
                    FrameOp::PushGroup(group) => {
                        let Some(effect) = &group.effect else {
                            continue;
                        };
                        let shader = effect_plan::shader(drawing, effect, command.origin.at)?;
                        if shader.descriptor.output != EffectType::Vec4
                            || shader.descriptor.source_sampler
                        {
                            continue;
                        }
                        true
                    }
                    _ => continue,
                };
                let Some((end, feedback)) = scope_end(commands, push) else {
                    break;
                };
                next = end;
                if skip && !feedback {
                    plan.entries.push(Entry {
                        drawing: drawing as *const _ as usize,
                        push,
                        end,
                    });
                }
            }
        }
        plan.entries
            .sort_unstable_by_key(|entry| (entry.drawing, entry.push));
        plan.entries
            .dedup_by_key(|entry| (entry.drawing, entry.push));
        Ok(plan)
    }
    fn preceding(&self, drawing: &FrameDrawing, command: usize) -> Option<Entry> {
        let drawing = drawing as *const _ as usize;
        let index = self
            .entries
            .partition_point(|entry| (entry.drawing, entry.push) <= (drawing, command));
        index
            .checked_sub(1)
            .map(|index| self.entries[index])
            .filter(|entry| entry.drawing == drawing)
    }
    pub(crate) fn end(&self, drawing: &FrameDrawing, push: usize) -> Option<usize> {
        self.preceding(drawing, push)
            .filter(|entry| entry.push == push)
            .map(|entry| entry.end)
    }
    pub(crate) fn range_selected(&self, drawing: &FrameDrawing, range: Range<usize>) -> bool {
        if self.entries.is_empty() || range.is_empty() {
            return true;
        }
        let drawing_id = drawing as *const _ as usize;
        let idx = self
            .entries
            .partition_point(|entry| (entry.drawing, entry.end) <= (drawing_id, range.start + 1));
        for entry in &self.entries[idx..] {
            if entry.drawing != drawing_id || entry.push + 1 >= range.end {
                break;
            }
            if entry.end.saturating_sub(1) > entry.push + 1 {
                return false;
            }
        }
        true
    }
    pub(crate) fn selected(&self, drawing: &FrameDrawing, command: usize) -> bool {
        self.preceding(drawing, command)
            .is_none_or(|entry| command == entry.push || command >= entry.end - 1)
    }
}

fn ordinary(group: &FrameGroup) -> bool {
    if group.feedback.is_some() {
        return false;
    }
    !(group.clip.is_some()
        || group.mask.is_some()
        || group.image_mask.is_some()
        || group.mask_effect.is_some()
        || !group.filters.is_empty()
        || group.composite.blend != Default::default()
        || group.invert != 0.)
}
/// Feedback publishes history even when an ancestor never samples this subtree.
fn scope_end(commands: reel_ui::frame::Commands<'_>, push: usize) -> Option<(usize, bool)> {
    let mut feedback = false;
    let mut depth = 1;
    for (index, command) in commands.iter().enumerate().skip(push + 1) {
        match command.op {
            FrameOp::PushGroup(group) => {
                feedback |= group.feedback.is_some();
                depth += 1;
            }
            FrameOp::PushClip(_) => depth += 1,
            FrameOp::PopGroup | FrameOp::PopClip => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return Some((index + 1, feedback));
        }
    }
    None
}

/// Parent raster as seen by a group about to enter its source.
pub(crate) struct Parent<'a> {
    pub group: Option<&'a FrameGroup>,
    pub size: [u32; 2],
    pub transform: Affine,
    /// The child's authored coordinates mapped into this parent.
    pub effect_transform: Affine,
    pub accepts_forwarded_source: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SourceFreeOutput {
    Forward,
    Direct,
    Composite,
}

impl Parent<'_> {
    /// Mask effects enter a local raster only outside feedback. Reuse the
    /// parent grid for the same authored domain, including source-free groups.
    pub(crate) fn layout(
        &self,
        group: &FrameGroup,
        max_dimension: u32,
        at: RecordLocation,
    ) -> Result<Option<effect_plan::SourceLayout>, GpuError> {
        let Some(effect) = group.effect.as_ref().or(group
            .mask_effect
            .as_ref()
            .filter(|_| group.feedback.is_none()))
        else {
            return Ok(None);
        };
        if effect_plan::same_source_domain(group, self.group) {
            return Ok(Some(effect_plan::SourceLayout {
                size: self.size,
                frame_to_source: self.transform,
                effect_to_source: self.effect_transform,
            }));
        }
        effect_plan::source_layout(
            effect,
            group.effect_to_target,
            self.transform,
            max_dimension,
            at,
        )
        .map(Some)
    }

    pub(crate) fn forwards(&self, group: &FrameGroup, source: &effect_plan::SourceLayout) -> bool {
        self.accepts_forwarded_source
            && effect_plan::forwards_source(group, source, self.transform, self.size)
    }

    /// Preserve the same raster and forwarding rules even when no pixels are read.
    pub(crate) fn source_free(
        &self,
        group: &FrameGroup,
        max_dimension: u32,
        samples: u32,
        at: RecordLocation,
    ) -> Result<([u32; 2], SourceFreeOutput), GpuError> {
        let source = self
            .layout(group, max_dimension, at)?
            .expect("planned color effect");
        let output = if self.forwards(group, &source) {
            SourceFreeOutput::Forward
        } else if effect_plan::terminal_composite(group, samples, false) {
            SourceFreeOutput::Direct
        } else {
            SourceFreeOutput::Composite
        };
        Ok((source.size, output))
    }
}
