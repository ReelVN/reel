//! Backend-independent replay state and scheduling around native target owners.
use super::{
    GpuError,
    mesh::RectClip,
    scissor::Scissor,
    scopes::{self, ClipPlan, Proof, Scopes},
    source_view::SourceView,
};
use reel_ui::{
    frame::{
        FrameCommand, FrameDrawing, FrameEffect, FrameGroup, FrameImageMask, FrameOp,
        GroupComposite, InkBounds, MaskUse, RecordLocation, SceneTransition,
    },
    imaging::record::Clip,
    kurbo::Affine,
};

mod composition;
pub(crate) use composition::{ChildOutput, GroupPaint};
mod cursor;
pub(crate) use cursor::{
    Cursor, Pending, Previous, Step, StreamSource, Transition, TransitionPass,
};
mod effect;
pub(crate) use effect::{EffectOutput, EffectPass, GroupEffects};
pub(crate) mod effect_source;
mod group;
pub(crate) use group::{EffectRoute, GroupRaster, GroupStep};
mod output;
pub(crate) use output::{EffectOptions, FeedbackPass, GroupOutput};
pub(crate) mod schedule;
pub(crate) mod source_free;

pub(crate) struct Scope<'a, T> {
    pub(crate) feedback_checkpoint: usize,
    pub(crate) source_input: Option<(usize, Affine, Scissor)>,
    pub(crate) clip_child: Option<&'a FrameGroup>,
    pub(crate) delayed: Option<TerminalEffect<'a>>,
    pub(crate) group: Option<&'a FrameGroup>,
    pub(crate) source_effect_transform: Option<Affine>,
    pub(crate) scheduled: Option<bool>,
    pub(crate) shared_source: bool,
    pub(crate) target: Option<T>,
    pub(crate) effect_input: Option<usize>,
    pub(crate) clip: Option<&'a Clip>,
    pub(crate) mask: Option<MaskUse>,
    pub(crate) image_mask: Option<(&'a FrameImageMask, Affine)>,
    pub(crate) effect: Option<(&'a FrameEffect, Affine)>,
    pub(crate) mask_effect: Option<(&'a FrameEffect, Affine)>,
    pub(crate) direct_mask_projection: bool,
    pub(crate) source_parent: Option<(Affine, [u32; 2], Scissor)>,
    pub(crate) source_view: Option<SourceView>,
    pub(crate) composite: GroupComposite,
    pub(crate) invert: f32,
    pub(crate) scissor: Scissor,
    pub(crate) mesh_clip: Option<RectClip>,
    pub(crate) isolated: bool,
    pub(crate) forward_source: bool,
    pub(crate) early_reusable: bool,
}

impl<'a, T> Scope<'a, T> {
    fn new(target: Option<T>, scissor: Scissor) -> Self {
        Self {
            feedback_checkpoint: 0,
            source_input: None,
            group: None,
            clip_child: None,
            delayed: None,
            scheduled: None,
            shared_source: false,
            target,
            effect_input: None,
            mesh_clip: None,
            clip: None,
            mask: None,
            image_mask: None,
            effect: None,
            mask_effect: None,
            direct_mask_projection: false,
            source_parent: None,
            source_effect_transform: None,
            source_view: None,
            composite: GroupComposite::default(),
            invert: 0.,
            scissor,
            isolated: true,
            forward_source: false,
            early_reusable: false,
        }
    }

    pub(crate) fn paint(&self) -> GroupPaint<'a> {
        GroupPaint {
            composite: self.composite,
            invert: self.invert,
            image_mask: self.image_mask,
        }
    }

    pub(crate) fn has_feedback(&self) -> bool {
        self.group.is_some_and(|group| group.feedback.is_some())
    }

    pub(crate) fn target(&self) -> &T {
        self.target.as_ref().expect("materialized replay scope")
    }
}

/// A delayed effect keeps the child group's opacity and source location
/// even when its coverage is produced by a parent clip.
#[derive(Clone, Copy)]
pub(crate) struct TerminalEffect<'a> {
    pub effect: &'a FrameEffect,
    pub transform: Affine,
    pub at: RecordLocation,
    pub opacity: f32,
}

enum MaskPaint<'a> {
    Effect(TerminalEffect<'a>),
    Group(GroupPaint<'a>, &'a reel_ui::imaging::MaskMode),
}

struct MaskComposition<'a, T> {
    source: T,
    scissor: Scissor,
    paint: MaskPaint<'a>,
}

#[derive(Clone, Copy)]
pub(crate) enum DeferredPaint<'a> {
    View {
        view: SourceView,
        composite: GroupComposite,
        invert: f32,
    },
    Effect(TerminalEffect<'a>),
    #[cfg(all(feature = "gxm", target_os = "vita"))]
    Full {
        composite: GroupComposite,
        invert: f32,
    },
}

#[derive(Clone)]
pub(crate) struct DeferredComposite<'a, T> {
    pub(crate) push: usize,
    pub(crate) source: T,
    pub(crate) paint: DeferredPaint<'a>,
    pub(crate) size: [u32; 2],
    pub(crate) mesh_clip: Option<RectClip>,
    pub(crate) scissor: Scissor,
}

/// Coordinates and writer chosen before the backend flushes the parent target.
pub(crate) struct GroupSource {
    transform: Affine,
    size: [u32; 2],
    pub(crate) crop: Option<super::source_crop::Crop>,
    pub(crate) deferred: bool,
}

pub(crate) struct Stream<'a, T> {
    pub(crate) feedback_checkpoint: usize,
    pub(crate) feedback_live: bool,
    pub(crate) feedback_depth: usize,
    pub(crate) source_crop: Option<super::source_crop::Planned>,
    pub(crate) scheduled: bool,
    pub(crate) deferred: Vec<DeferredComposite<'a, T>>,
    pub(crate) cursor: Cursor<'a>,
    pub(crate) groups: Proof,
    pub(crate) size: [u32; 2],
    pub(crate) transform: Affine,
    pub(crate) scopes: Scopes<Scope<'a, T>>,
    pending: Option<Pending<'a, T, MaskComposition<'a, T>>>,
}

impl<'a, T> Stream<'a, T> {
    pub(crate) fn new(
        source: StreamSource<'a>,
        groups: Proof,
        target: T,
        size: [u32; 2],
        feedback_checkpoint: usize,
        feedback_live: bool,
    ) -> Self {
        Self {
            feedback_checkpoint,
            feedback_live,
            feedback_depth: 0,
            source_crop: None,
            scheduled: false,
            deferred: Vec::new(),
            cursor: source.cursor,
            groups,
            size,
            transform: source.transform,
            scopes: Scopes::new(Scope::new(Some(target), source.scissor)),
            pending: None,
        }
    }

    pub(crate) fn finish(
        self,
        provenance: &mut super::feedback::CaptureProvenance,
    ) -> Result<(T, bool), GpuError> {
        let excluded = provenance.source_excluded(
            self.feedback_checkpoint,
            self.cursor.drawing,
            self.cursor
                .offset()
                .map(|start| (start, start + self.cursor.commands.len())),
        );
        provenance.mark(excluded);
        let target = self
            .scopes
            .finish()?
            .target
            .expect("completed frame source");
        Ok((target, excluded))
    }

    pub(crate) fn source_parent(
        &self,
        group: &FrameGroup,
        size: [u32; 2],
    ) -> super::source_plan::Parent<'a> {
        let parent = self.scopes.last();
        super::source_plan::Parent {
            group: parent.group,
            size,
            transform: self.transform,
            effect_transform: super::effect_plan::output_transform(
                group,
                parent.group.zip(parent.source_effect_transform),
                self.transform,
            ),
            accepts_forwarded_source: parent.isolated
                && self.groups.is_source_child(self.cursor.next - 1),
            shared_source: parent.shared_source,
        }
    }

    /// Establish parent-space compositing before a backend selects a writer.
    pub(crate) fn group_scope(
        &self,
        group: &'a FrameGroup,
        parent: &super::source_plan::Parent<'_>,
        batch: Option<&super::offscreen::Entry>,
        ink: InkBounds,
        max_dimension: u32,
    ) -> Scope<'a, T> {
        let isolated = !self.groups.can_inline(self.cursor.next - 1);
        let retained = self.cursor.has_retained_transitions();
        let scissor = self.scopes.last().scissor;
        let output = Scissor::group_bounds(group, self.transform, parent.size, retained)
            .map_or(scissor, |bounds| scissor.intersect(bounds));
        let source_view = batch.and_then(|entry| entry.view).or_else(|| {
            if !isolated {
                return None;
            }
            SourceView::group(
                group,
                ink,
                self.transform,
                parent.size,
                scissor,
                retained,
                max_dimension,
            )
        });
        let effect_transform = parent.effect_transform;
        Scope {
            group: Some(group),
            scheduled: batch.map(|entry| entry.last),
            shared_source: batch.is_some_and(|entry| entry.shared),
            source_view,
            clip: group.clip.as_ref(),
            mask: group.mask,
            effect: group
                .effect
                .as_ref()
                .map(|effect| (effect, effect_transform)),
            mask_effect: group
                .mask_effect
                .as_ref()
                .map(|effect| (effect, effect_transform)),
            direct_mask_projection: super::effect_plan::direct_mask_projection(group, retained),
            image_mask: group
                .image_mask
                .as_ref()
                .map(|mask| (mask, effect_transform)),
            composite: group.composite,
            invert: group.invert,
            isolated,
            ..Scope::new(None, output)
        }
    }

    /// A cache hit may have advanced the command cursor past the original push.
    pub(crate) fn push_group(
        &mut self,
        mut scope: Scope<'a, T>,
        push: usize,
        at: RecordLocation,
        reserve: impl FnOnce(u64) -> Result<(), GpuError>,
    ) -> Result<(), GpuError> {
        scope.source_input = self
            .cursor
            .offset()
            .map(|offset| (offset + push, self.transform, scope.scissor));
        let feedback = scope.has_feedback();
        self.scopes.push(scopes::Kind::Group, at, scope, reserve)?;
        self.feedback_depth += usize::from(feedback);
        Ok(())
    }

    pub(crate) fn pop_scope(
        &mut self,
        command: &FrameCommand,
    ) -> Result<scopes::Entry<Scope<'a, T>>, GpuError> {
        let kind = match command.op {
            FrameOp::PopClip => scopes::Kind::Clip,
            FrameOp::PopGroup => scopes::Kind::Group,
            _ => unreachable!("scope terminator"),
        };
        let entry = self.scopes.pop(kind, command.origin.at)?;
        self.feedback_depth -= usize::from(entry.value.has_feedback());
        Ok(entry)
    }

    /// Plan a group's source without changing the active raster. Each backend
    /// supplies its drawing demand and can retain its own initialization region.
    pub(crate) fn group_source(
        &mut self,
        scope: &mut Scope<'a, T>,
        parent: &super::source_plan::Parent<'_>,
        schedule: &super::offscreen::Plan,
        max_dimension: u32,
        boundary: bool,
        demand: impl FnOnce(&FrameDrawing, Scissor, [u32; 2]) -> Scissor,
    ) -> Result<GroupSource, GpuError> {
        let mut writer = GroupSource {
            transform: parent.transform,
            size: parent.size,
            crop: None,
            deferred: false,
        };
        if let Some(view) = scope.source_view {
            scope.source_parent = Some((parent.transform, parent.size, view.parent_rect));
            scope.scissor = view.source_rect;
            writer.transform = view.frame_to_source(parent.transform);
            writer.size = view.storage_size;
            return Ok(writer);
        }

        let push = self.cursor.next - 1;
        let group = scope.group.expect("group scope");
        let at = self.cursor.commands[push].origin.at;
        let Some(source) = parent.layout(group, max_dimension, at)? else {
            return Ok(writer);
        };
        let output = scope.scissor;
        let draw = demand(self.cursor.drawing, output, source.size);
        scope.forward_source = parent.forwards(group, &source);
        (writer.deferred, writer.crop) = super::source_crop::Request {
            drawing: self.cursor.drawing,
            commands: self.cursor.commands,
            root: push,
            groups: &self.groups,
            schedule,
            boundary,
        }
        .select(
            &mut self.source_crop,
            &source,
            draw,
            scope.isolated && !scope.forward_source,
        );

        if group.feedback.is_none() && group.mask_effect.is_some() {
            let projection = if parent.transform.determinant() == 0. {
                Affine::scale(0.)
            } else {
                source.frame_to_source * parent.transform.inverse()
            };
            scope.source_view = Some(SourceView::local(source.size, projection, output));
        }
        let (raster, region) = source.raster(writer.crop, draw);
        scope.source_parent = Some((parent.transform, parent.size, output));
        scope.source_effect_transform = Some(raster.effect_to_source);
        scope.scissor = scope.source_view.map_or(region, |view| view.source_rect);
        writer.transform = raster.frame_to_source;
        writer.size = raster.size;
        Ok(writer)
    }

    /// Enter the selected raster after the backend has flushed its parent.
    pub(crate) fn enter_source(
        &mut self,
        source: &GroupSource,
        target_size: &mut [u32; 2],
        mesh_clip: &mut Option<RectClip>,
    ) {
        self.transform = source.transform;
        self.size = source.size;
        *target_size = source.size;
        *mesh_clip = None;
    }

    pub(crate) fn clip_scope(
        &self,
        clip: &'a Clip,
        size: [u32; 2],
        samples: u32,
        capture: bool,
        target: impl FnOnce(bool) -> Result<Option<T>, GpuError>,
    ) -> Result<Scope<'a, T>, GpuError> {
        let parent = self.scopes.last();
        let (plan, clip_child) =
            self.cursor
                .clip(clip, self.transform, size, samples, parent.scissor, capture);
        Ok(Scope {
            clip_child,
            clip: plan.isolated.then_some(clip),
            mesh_clip: plan.mesh_clip.or(parent.mesh_clip),
            isolated: plan.isolated,
            ..Scope::new(target(plan.isolated)?, plan.scissor)
        })
    }

    pub(crate) fn delay_to_clip(&mut self, source: T, effect: TerminalEffect<'a>) -> T {
        let parent = self.scopes.last_mut();
        parent.delayed = Some(effect);
        parent.target.replace(source).expect("clip source")
    }

    pub(crate) fn begin_mask(
        &mut self,
        mask: MaskUse,
        group: &Scope<'a, T>,
        output: GroupOutput<'a, T>,
        scissor: Scissor,
        at: RecordLocation,
    ) -> Result<StreamSource<'a>, GpuError> {
        let (child, mode) = self.cursor.mask(mask, self.transform, scissor, at)?;
        let paint = match output.terminal {
            Some(effect) => MaskPaint::Effect(effect),
            None => MaskPaint::Group(group.paint(), mode),
        };
        self.pending = Some(Pending::Mask(MaskComposition {
            source: output.source,
            scissor,
            paint,
        }));
        Ok(child)
    }

    /// Restore the parent raster after local mask processing. Only an isolated
    /// source still needs to be composited inside its output bounds.
    pub(crate) fn restore_parent(
        &mut self,
        child: &Scope<'_, T>,
        target_size: &mut [u32; 2],
        scissor: &mut Scissor,
        mesh_clip: &mut Option<RectClip>,
    ) {
        let bounds = if let Some((transform, size, bounds)) = child.source_parent {
            self.transform = transform;
            self.size = size;
            *target_size = size;
            bounds
        } else {
            child.scissor
        };
        let parent = self.scopes.last();
        *mesh_clip = parent.mesh_clip;
        *scissor = if child.isolated {
            parent.scissor.intersect(bounds)
        } else {
            parent.scissor
        };
    }

    pub(crate) fn source_commands(
        &self,
        scope: &Scope<'_, T>,
        reuse_allowed: bool,
    ) -> Option<super::effect_result::SourceCommands> {
        let (push, transform, region) = scope.source_input?;
        let offset = self.cursor.offset()?;
        if !reuse_allowed
            || !scope.isolated
            || scope.shared_source
            || scope.mask_effect.is_some()
            || scope.delayed.is_some()
        {
            return None;
        }
        Some(super::effect_result::SourceCommands {
            commands: push..offset + self.cursor.next,
            transform,
            region,
            early_reusable: scope.early_reusable,
        })
    }

    pub(crate) fn draw_selected(&self, plan: &super::retained::Plan, index: usize) -> bool {
        self.cursor
            .offset()
            .is_none_or(|offset| plan.selected(self.cursor.drawing, offset + index))
    }

    pub(crate) fn draw_batch_end(
        &self,
        plan: &super::retained::Plan,
        start: usize,
        end: usize,
    ) -> usize {
        plan.draw_batch_end(self.cursor.drawing, self.cursor.offset(), start, end)
    }
}
