//! Group and clip decisions shared by the target planner and both executors.
use super::{
    Affine, Clip, ClipPlan, Cursor, DeferredComposite, FrameGroup, GpuError, RecordLocation,
    Scissor, Stream, schedule::ParentReplay, scopes,
};
use crate::common::{blend, effect_plan, offscreen, retained};

pub(crate) struct GroupRaster {
    pub transform: Affine,
    pub size: [u32; 2],
    pub scissor: Scissor,
    pub samples: u32,
}

/// A group push can consume its body, reuse a scheduled source, or open a
/// scope. A source-free effect still needs the original push index to draw.
pub(crate) enum GroupStep<'a, 'plan> {
    Skip(usize),
    SourceFree(usize),
    Inline(scopes::InlineFill<'a>),
    Reuse {
        canonical: usize,
        end: usize,
        last: bool,
    },
    Enter(Option<&'plan offscreen::Entry>),
}

#[derive(PartialEq, Eq)]
pub(crate) enum EffectRoute {
    ParentClip,
    Composite,
    Coverage,
    Separate,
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
    ) -> (ClipPlan, Option<&'a FrameGroup>) {
        let plan = ClipPlan::new(clip, transform, size, samples, parent, || {
            scopes::flat_clip(
                self.drawing,
                self.commands,
                self.next,
                self.offset(),
                self.transitions_enabled(),
                capture,
            )
        });
        let child = if plan.isolated {
            effect_plan::clipped_effect(
                self.drawing,
                self.commands,
                self.next,
                samples,
                capture || !self.drawing.transitions().is_empty(),
            )
        } else {
            None
        };
        (plan, child)
    }

    pub(crate) fn group<'plan>(
        &self,
        group: &FrameGroup,
        raster: GroupRaster,
        capture: bool,
        selection: &retained::Plan,
        schedule: Option<&'plan offscreen::Plan>,
    ) -> GroupStep<'a, 'plan> {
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
        let batch = schedule.and_then(|plan| plan.entry(push));
        if let Some(entry) = batch
            && let Some(canonical) = entry.canonical_push
        {
            return GroupStep::Reuse {
                canonical,
                end: entry.end,
                last: entry.last,
            };
        }
        GroupStep::Enter(batch)
    }

    /// Called after restoring the parent raster. A single enclosed effect
    /// may replace its clip's empty source only when the retained grid fits.
    pub(crate) fn effect_route(
        &self,
        group: Option<&FrameGroup>,
        clip_child: Option<&FrameGroup>,
        source: [u32; 2],
        parent: [u32; 2],
        samples: u32,
        capture: bool,
    ) -> EffectRoute {
        let Some(group) = group else {
            return EffectRoute::Separate;
        };
        let fits = effect_plan::coverage_retention(source, parent);
        if fits
            && group.feedback.is_none()
            && clip_child.is_some_and(|child| std::ptr::eq(child, group))
        {
            return EffectRoute::ParentClip;
        }
        let boundary = capture || !self.drawing.transitions().is_empty();
        match effect_plan::terminal_tail(self.drawing, group, samples, boundary) {
            Some(crate::effect::OutputTail::Ordinary) => EffectRoute::Composite,
            Some(crate::effect::OutputTail::AlphaCoverage) if fits => EffectRoute::Coverage,
            _ => EffectRoute::Separate,
        }
    }
}

impl<'a, T> Stream<'a, T> {
    /// Replay alone filters individual draws and validates device composition.
    /// Scratch planning only needs the resulting target lifetime.
    pub(crate) fn replay_group<'plan>(
        &self,
        group: &FrameGroup,
        samples: u32,
        capture: bool,
        at: RecordLocation,
        backend: &'plan impl ParentReplay<Target = T>,
    ) -> Result<GroupStep<'a, 'plan>, GpuError> {
        let raster = GroupRaster {
            transform: self.transform,
            size: self.size,
            scissor: self.scopes.last().scissor,
            samples,
        };
        let step = self.cursor.group(
            group,
            raster,
            capture,
            backend.selection(),
            self.scheduled.then(|| backend.plan()),
        );
        match &step {
            GroupStep::Inline(fill)
                if !self.draw_selected(backend.selection(), self.cursor.next + fill.command) =>
            {
                return Ok(GroupStep::Skip(self.cursor.next + fill.consumed));
            }
            GroupStep::Reuse { .. } | GroupStep::Enter(_) => {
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

    pub(crate) fn reuse_source(&mut self, canonical: usize, end: usize) -> DeferredComposite<'a, T>
    where
        T: Clone,
    {
        let mut item = self
            .deferred
            .iter()
            .find(|item| item.push == canonical)
            .expect("planned source remains live through its window")
            .clone();
        item.push = self.cursor.next - 1;
        self.cursor.next = end;
        item
    }
}
