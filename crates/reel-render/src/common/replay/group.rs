//! Group and clip decisions shared by the device encoders.
use super::{
    Affine, Clip, ClipPlan, Cursor, FrameGroup, GpuError, RecordLocation, Scissor, Stream,
    schedule::ParentReplay, scopes,
};
use crate::common::{blend, retained};

pub(crate) struct GroupRaster {
    pub transform: Affine,
    pub size: [u32; 2],
    pub scissor: Scissor,
    pub samples: u32,
}

pub(crate) enum GroupStep<'a> {
    Skip(usize),
    SourceFree(usize),
    Inline(scopes::InlineFill<'a>),
    Enter,
}

impl<'a> Cursor<'a> {
    pub(crate) fn has_retained_transitions(&self) -> bool {
        self.transitions_enabled() && !self.drawing.transitions().is_empty()
    }

    pub(crate) fn clip(
        &self,
        clip: &Clip,
        transform: Affine,
        size: [u32; 2],
        samples: u32,
        parent: Scissor,
        capture: bool,
    ) -> ClipPlan {
        ClipPlan::new(clip, transform, size, samples, parent, || {
            scopes::flat_clip(
                self.drawing,
                self.commands,
                self.next,
                self.offset(),
                self.transitions_enabled(),
                capture,
            )
        })
    }

    pub(crate) fn group(
        &self,
        group: &FrameGroup,
        raster: GroupRaster,
        capture: bool,
        selection: &retained::Plan,
    ) -> GroupStep<'a> {
        let body = self.commands.slice(self.next..);
        let push = self.next - 1;
        if let Some(consumed) = scopes::invisible_group(
            group,
            body,
            raster.transform,
            raster.size,
            raster.scissor,
            self.has_retained_transitions()
                || capture && !self.drawing.capture_exclusions().is_empty(),
        ) {
            return GroupStep::Skip(self.next + consumed);
        }
        if let Some(offset) = self.offset()
            && let Some(end) = selection.sources.end(self.drawing, offset + push)
        {
            return GroupStep::SourceFree(end - offset);
        }
        if let Some(fill) =
            scopes::inline_group_fill(group, body, raster.transform, raster.size, raster.samples)
            && !fill.crosses_boundary(
                self.drawing,
                self.offset(),
                self.next,
                self.transitions_enabled(),
                capture,
            )
        {
            return GroupStep::Inline(fill);
        }
        GroupStep::Enter
    }
}

impl<'a, T> Stream<'a, T> {
    pub(crate) fn replay_group(
        &self,
        group: &FrameGroup,
        samples: u32,
        capture: bool,
        at: RecordLocation,
        backend: &impl ParentReplay<Target = T>,
    ) -> Result<GroupStep<'a>, GpuError> {
        let raster = GroupRaster {
            transform: self.transform,
            size: self.size,
            scissor: self.scopes.last().scissor,
            samples,
        };
        let step = self
            .cursor
            .group(group, raster, capture, backend.selection());
        match &step {
            GroupStep::Inline(fill)
                if !self.draw_selected(backend.selection(), self.cursor.next + fill.command) =>
            {
                return Ok(GroupStep::Skip(self.cursor.next + fill.consumed));
            }
            GroupStep::Enter => {
                blend::code(group.composite.blend).ok_or(GpuError::Unsupported {
                    at,
                    record: "group blend mode",
                })?;
                if !group.filters.is_empty() {
                    return Err(GpuError::Unsupported {
                        at,
                        record: "group filters",
                    });
                }
            }
            _ => {}
        }
        Ok(step)
    }
}
