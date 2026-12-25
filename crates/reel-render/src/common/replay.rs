//! Backend-independent replay state and scheduling around native target owners.
use super::{
    GpuError,
    mesh::RectClip,
    scissor::Scissor,
    scopes::{self, ClipPlan, GroupPlan, Scopes},
    source_view::SourceView,
};
use reel_ui::{
    frame::{
        FrameDrawing, FrameEffect, FrameGroup, FrameImageMask, FrameOp, GroupComposite, InkBounds,
        MaskUse, RecordLocation, SceneTransition,
    },
    imaging::record::Clip,
    kurbo::Affine,
};

mod driver;
pub(crate) use driver::{Replay, State};
mod composition;
pub(crate) use composition::{ChildOutput, GroupPaint};
mod cursor;
pub(crate) use cursor::{Cursor, Pending, Previous, Step, StreamSource, Transition, TransitionPass};
mod effect;
pub(crate) use effect::{EffectOutput, EffectPass, GroupEffects};
mod group;
pub(crate) use group::{EffectRoute, GroupStep};
mod output;
pub(crate) use output::{EffectOptions, FeedbackPass, GroupOutput};
pub(crate) mod schedule;
pub(crate) mod source_free;

pub(crate) struct Scope<'a, T> {
    pub(crate) feedback_checkpoint: usize,
    pub(crate) source_input: Option<usize>,
    pub(crate) clip_child: Option<&'a FrameGroup>,
    pub(crate) delayed: Option<TerminalEffect<'a>>,
    pub(crate) group: Option<&'a FrameGroup>,
    pub(crate) source_effect_transform: Option<Affine>,
    pub(crate) target: Option<T>,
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
}

impl<'a, T> Scope<'a, T> {
    fn new(target: Option<T>, scissor: Scissor) -> Self {
        Self {
            feedback_checkpoint: 0,
            source_input: None,
            group: None,
            clip_child: None,
            delayed: None,
            target,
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
        }
    }

    pub(crate) fn paint(&self) -> GroupPaint<'a> {
        GroupPaint {
            composite: self.composite,
            invert: self.invert,
            image_mask: self.image_mask,
        }
    }

    pub(crate) fn scalar_clip(&self) -> bool {
        self.delayed.is_none()
            && self
                .group
                .is_none_or(|g| g.effect.is_none() && g.mask_effect.is_none())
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
    key: super::target_cache::MaskKey,
    source: T,
    scissor: Scissor,
    paint: MaskPaint<'a>,
}

/// Coordinates and writer chosen before the backend flushes the parent target.
pub(crate) struct GroupSource {
    transform: Affine,
    size: [u32; 2],
}

pub(crate) struct Stream<'a, T> {
    pub(crate) feedback_checkpoint: usize,
    pub(crate) feedback_live: bool,
    pub(crate) feedback_depth: usize,
    pub(crate) cursor: Cursor<'a>,
    pub(crate) groups: GroupPlan,
    pub(crate) size: [u32; 2],
    pub(crate) transform: Affine,
    pub(crate) scopes: Scopes<Scope<'a, T>>,
    pending: Option<Pending<'a, T, MaskComposition<'a, T>>>,
}

impl<'a, T> Stream<'a, T> {
    pub(crate) fn new(
        source: StreamSource<'a>,
        groups: GroupPlan,
        target: T,
        size: [u32; 2],
        feedback_checkpoint: usize,
        feedback_live: bool,
    ) -> Self {
        Self {
            feedback_checkpoint,
            feedback_live,
            feedback_depth: 0,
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
        }
    }

    /// Establish parent-space compositing before a backend selects a writer.
    pub(crate) fn group_scope(
        &self,
        group: &'a FrameGroup,
        parent: &super::source_plan::Parent<'_>,
        ink: InkBounds,
        max_dimension: u32,
    ) -> Scope<'a, T> {
        let isolated = !self.groups.can_inline(self.cursor.next - 1);
        let retained = self.cursor.has_retained_transitions();
        let scissor = self.scopes.last().scissor;
        let output = Scissor::group_bounds(group, self.transform, parent.size, retained)
            .map_or(scissor, |bounds| scissor.intersect(bounds));
        let source_view = if isolated {
            SourceView::group(
                group,
                ink,
                self.transform,
                parent.size,
                scissor,
                retained,
                max_dimension,
            )
        } else {
            None
        };
        let effect_transform = parent.effect_transform;
        Scope {
            group: Some(group),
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

    pub(crate) fn push_group(&mut self, mut scope: Scope<'a, T>, push: usize, at: RecordLocation) {
        scope.source_input = self.cursor.offset().map(|offset| offset + push);
        let feedback = scope.has_feedback();
        self.scopes.push(scopes::Kind::Group, at, scope);
        self.feedback_depth += usize::from(feedback);
    }

    pub(crate) fn pop_scope(
        &mut self,
        command: reel_ui::frame::CommandRef<'_>,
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

    /// Map this group into its local raster before flushing the parent.
    pub(crate) fn group_source(
        &mut self,
        scope: &mut Scope<'a, T>,
        parent: &super::source_plan::Parent<'_>,
        max_dimension: u32,
    ) -> Result<GroupSource, GpuError> {
        let mut writer = GroupSource {
            transform: parent.transform,
            size: parent.size,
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
        let at = self.cursor.commands.at(push).origin.at;
        let Some(source) = parent.layout(group, max_dimension, at)? else {
            return Ok(writer);
        };
        let output = scope.scissor;
        scope.forward_source = parent.forwards(group, &source);
        if group.feedback.is_none() && group.mask_effect.is_some() {
            let projection = if parent.transform.determinant() == 0. {
                Affine::scale(0.)
            } else {
                source.frame_to_source * parent.transform.inverse()
            };
            scope.source_view = Some(SourceView::local(source.size, projection, output));
        }
        let region = Scissor::full(source.size);
        scope.source_parent = Some((parent.transform, parent.size, output));
        scope.source_effect_transform = Some(source.effect_to_source);
        scope.scissor = scope.source_view.map_or(region, |view| view.source_rect);
        writer.transform = source.frame_to_source;
        writer.size = source.size;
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

    fn begin_mask(
        &mut self,
        mask: MaskUse,
        group: &Scope<'a, T>,
        output: GroupOutput<'a, T>,
        scissor: Scissor,
        at: RecordLocation,
    ) -> Result<(StreamSource<'a>, MaskComposition<'a, T>), GpuError> {
        let (child, mode) = self
            .cursor
            .mask(mask, self.transform, Scissor::full(self.size), at)?;
        let paint = match output.terminal {
            Some(effect) => MaskPaint::Effect(effect),
            None => MaskPaint::Group(group.paint(), mode),
        };
        let key = super::target_cache::MaskKey {
            drawing: std::ptr::from_ref(self.cursor.drawing) as usize,
            id: mask.mask,
            size: self.size,
            transform: child.transform,
        };
        Ok((
            child,
            MaskComposition {
                key,
                source: output.source,
                scissor,
                paint,
            },
        ))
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

    pub(crate) fn draw_selected(&self, plan: &super::retained::Plan, index: usize) -> bool {
        self.cursor
            .offset()
            .is_none_or(|offset| plan.selected(self.cursor.drawing, offset + index))
    }
}
