//! Backend-independent replay state and scheduling around native target owners.
use super::{
    mesh::RectClip,
    scissor::Scissor,
    scopes::{Proof, Scopes},
    source_view::SourceView,
};
use reel_ui::{
    frame::{
        BlendMode, FrameCommand, FrameDrawing, FrameEffect, FrameGroup, FrameImageMask, MaskUse,
        RecordLocation, SceneTransition,
    },
    imaging::record::Clip,
    kurbo::Affine,
};

pub(crate) mod effect_source;
pub(crate) mod effect_tail;
pub(crate) mod schedule;
pub(crate) mod source_free;

pub(crate) struct Scope<'a, T> {
    pub(crate) feedback_checkpoint: usize,
    pub(crate) source_input: Option<(usize, Affine, Scissor)>,
    pub(crate) clip_child: Option<&'a FrameGroup>,
    pub(crate) delayed: Option<(&'a FrameEffect, Affine, RecordLocation, f32)>,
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
    pub(crate) opacity: f32,
    pub(crate) invert: f32,
    pub(crate) blend: BlendMode,
    pub(crate) scissor: Scissor,
    pub(crate) mesh_clip: Option<RectClip>,
    pub(crate) isolated: bool,
    pub(crate) forward_source: bool,
    pub(crate) early_reusable: bool,
}

impl<T> Scope<'_, T> {
    pub(crate) fn target(&self) -> &T {
        self.target.as_ref().expect("materialized replay scope")
    }
}

pub(crate) struct MaskComposition<'a, T, O> {
    pub(crate) terminal_effect: Option<(&'a FrameEffect, Affine, RecordLocation)>,
    pub(crate) image_mask: Option<(&'a FrameImageMask, Affine)>,
    pub(crate) source: T,
    pub(crate) opacity: f32,
    pub(crate) invert: f32,
    pub(crate) blend: BlendMode,
    pub(crate) operation: O,
    pub(crate) scissor: Scissor,
}

pub(crate) enum Pending<'a, T, O> {
    Mask(MaskComposition<'a, T, O>),
    Transition {
        definition: &'a SceneTransition,
        previous: Option<T>,
        entry: Option<usize>,
        cached: bool,
    },
}

#[derive(Clone)]
pub(crate) struct DeferredComposite<'a, T, B> {
    pub(crate) push: usize,
    pub(crate) source: T,
    pub(crate) view: Option<SourceView>,
    pub(crate) effect: Option<(&'a FrameEffect, Affine, RecordLocation)>,
    pub(crate) size: [u32; 2],
    pub(crate) mesh_clip: Option<RectClip>,
    pub(crate) opacity: f32,
    pub(crate) invert: f32,
    pub(crate) scissor: Scissor,
    #[cfg_attr(not(all(feature = "gxm", target_os = "vita")), allow(dead_code))]
    pub(crate) blend: B,
}

pub(crate) struct Stream<'a, T, O, B> {
    pub(crate) feedback_checkpoint: usize,
    pub(crate) feedback_live: bool,
    pub(crate) feedback_depth: usize,
    pub(crate) source_crop: Option<super::source_crop::Planned>,
    pub(crate) retained_context: usize,
    pub(crate) scheduled: bool,
    pub(crate) deferred: Vec<DeferredComposite<'a, T, B>>,
    pub(crate) drawing: &'a FrameDrawing,
    // Masks have their own command space; frame exclusions apply to drawing ranges.
    pub(crate) offset: Option<usize>,
    pub(crate) transition_next: usize,
    pub(crate) transitions_enabled: bool,
    pub(crate) commands: &'a [FrameCommand],
    pub(crate) groups: Proof,
    pub(crate) next: usize,
    pub(crate) size: [u32; 2],
    pub(crate) transform: Affine,
    pub(crate) scopes: Scopes<Scope<'a, T>>,
    pub(crate) pending: Option<Pending<'a, T, O>>,
}

pub(crate) struct StreamSource<'a> {
    pub(crate) drawing: &'a FrameDrawing,
    pub(crate) commands: &'a [FrameCommand],
    pub(crate) offset: Option<usize>,
    pub(crate) transitions_enabled: bool,
    pub(crate) transform: Affine,
    pub(crate) scissor: Scissor,
}

impl<'a, T, O, B> Stream<'a, T, O, B> {
    pub(crate) fn new(
        source: StreamSource<'a>,
        groups: Proof,
        target: T,
        size: [u32; 2],
        feedback_checkpoint: usize,
        feedback_live: bool,
    ) -> Self {
        let StreamSource {
            drawing,
            commands,
            offset,
            transitions_enabled,
            transform,
            scissor,
        } = source;
        Self {
            feedback_checkpoint,
            feedback_live,
            feedback_depth: 0,
            source_crop: None,
            retained_context: 0,
            scheduled: false,
            deferred: Vec::new(),
            drawing,
            offset,
            transitions_enabled,
            transition_next: drawing
                .transitions()
                .partition_point(|transition| transition.commands.start < offset.unwrap_or(0)),
            commands,
            groups,
            next: 0,
            size,
            transform,
            scopes: Scopes::new(Scope {
                feedback_checkpoint: 0,
                source_input: None,
                group: None,
                clip_child: None,
                delayed: None,
                scheduled: None,
                shared_source: false,
                target: Some(target),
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
                opacity: 1.,
                invert: 0.,
                blend: BlendMode::default(),
                scissor,
                isolated: true,
                forward_source: false,
                early_reusable: false,
            }),
            pending: None,
        }
    }

    pub(crate) fn source_commands(
        &self,
        scope: &Scope<'_, T>,
        reuse_allowed: bool,
    ) -> Option<super::effect_result::SourceCommands> {
        let (push, transform, region) = scope.source_input?;
        let offset = self.offset?;
        if !reuse_allowed
            || !scope.isolated
            || scope.shared_source
            || scope.mask_effect.is_some()
            || scope.delayed.is_some()
        {
            return None;
        }
        Some(super::effect_result::SourceCommands {
            commands: push..offset + self.next,
            transform,
            region,
            early_reusable: scope.early_reusable,
        })
    }

    pub(crate) fn draw_selected(&self, plan: &super::retained::Plan, index: usize) -> bool {
        self.offset
            .is_none_or(|offset| plan.selected(self.drawing, offset + index))
    }

    pub(crate) fn draw_batch_end(
        &self,
        plan: &super::retained::Plan,
        start: usize,
        end: usize,
    ) -> usize {
        plan.draw_batch_end(self.drawing, self.offset, start, end)
    }
}
