mod effect_cache;
mod feedback;
mod stream;
mod targets;
use super::{
    Gpu, GpuError, Quality,
    pipeline::{CompositeOperation, Pipelines},
    renderer::{Budgets, Reservation, reserve},
    resources,
    scopes::push_stack,
    targets::{Scissor, Target, target_bytes},
};
use crate::common::replay::{
    self, ChildOutput, DeferredPaint, GroupEffects, GroupPaint, Replay, schedule::ParentReplay,
};
use reel_ui::frame::{FrameDrawing, FrameOp, RecordLocation, SceneTransition};
use reel_ui::{
    imaging::{Composite, MaskMode},
    kurbo::Affine,
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
mod backdrop;
mod composition;
mod schedule;
pub(super) struct Context<'a> {
    pub(super) capture: bool,
    pub(super) gpu: &'a Gpu,
    pub(super) encoder: wgpu::CommandEncoder,
    pub(super) pipelines: Arc<Pipelines>,
    pub(super) quality: Quality,
    pub(super) state: replay::State,
    pub(super) budgets: &'a Budgets,
    pub(super) budget_scope: Budgets,
    pub(super) tickets: Vec<Reservation>,
    pub(super) images: HashMap<reel_ui::resources::ResourceHandle, Arc<resources::Image>>,
    pub(super) image_cache: &'a super::image_cache::ImageCache,
    pub(super) glyph_cache: &'a super::glyph_cache::GlyphCache,
    pub(super) glyphs: super::glyph_cache::FrameGlyphs,
    pub(super) glyph_plan: crate::common::glyph_plan::Plan,
    pub(super) offscreen: crate::common::offscreen::Plan,
    pub(super) effects: Vec<Arc<super::effect::Compiled>>,
    pub(super) effect_results: &'a crate::common::effect_result::Cache<Target>,
    pub(super) frame_effects: crate::common::effect_result::FrameEffects<Target>,
    pub(super) feedback: &'a crate::common::feedback::Cache<Target>,
    pub(super) surface: reel_core::identity::SurfaceEpoch,
    pub(super) feedback_pending: Vec<crate::common::feedback::Pending<Target>>,
    pub(super) effect_inputs: Vec<(crate::common::effect_result::Token, Target)>,
    pub(super) uniforms: super::uniform::Batch<'a>,
    pub(super) white: Option<Arc<resources::WhiteTexture>>,
    pub(super) white_cache: &'a Mutex<Option<Arc<resources::WhiteTexture>>>,
    pub(super) target_cache: &'a super::target_cache::TargetCache,
    pub(super) coverage_target_cache: &'a super::target_cache::TargetCache,
    pub(super) coverage_quality: Option<Quality>,
    pub(super) coverage_pipeline: Option<Arc<wgpu::RenderPipeline>>,
    pub(super) retained_cache:
        &'a crate::common::retained::Cache<super::retained::TransitionOutput, Quality>,
    pub(super) selection: Arc<crate::common::retained::Plan>,
    pub(super) transition_reads: Vec<super::retained::TransitionRead>,
    pub(super) warm: Option<usize>,
    pub(super) target_allocations: Vec<Arc<super::target_cache::Allocation>>,
    pub(super) available_targets: Vec<Target>,
    pub(super) target_writes: crate::common::target_writes::TargetWrites,
    pub(super) instance_batch: Option<super::draw::InstanceBatch>,
    pub(super) paint_batch: Option<super::draw::PaintBatch>,
    pub(super) geometry_policy: &'a super::geometry::UploadPolicy,
    pub(super) geometry_cache: &'a super::geometry::Cache,
    pub(super) geometry: Vec<super::geometry::Storage>,
}
type DeferredComposite<'a> = replay::DeferredComposite<'a, Target>;
type Stream<'a> = replay::Stream<'a, Target>;
impl Context<'_> {
    pub(super) fn stream(
        &mut self,
        frame: &FrameDrawing,
        transform: Affine,
        publish_feedback: bool,
    ) -> Result<Target, GpuError> {
        self.geometry_cache.begin_replay();
        Stream::run(
            self,
            frame,
            transform,
            publish_feedback,
            self.capture,
            self.quality.samples,
            self.gpu.device.limits().max_texture_dimension_2d,
        )
    }
    pub(super) fn combine(
        &mut self,
        target: &Target,
        source: &wgpu::TextureView,
        mask: &wgpu::TextureView,
        alpha: f32,
        invert: f32,
        operation: CompositeOperation,
    ) -> Result<(), GpuError> {
        self.flush_draws()?;
        if self.state.scissor.empty() {
            return Ok(());
        }
        self.ensure_sampled(source);
        if !matches!(operation, CompositeOperation::SourceOver) {
            self.ensure_sampled(mask);
        }
        self.pipelines.composite(
            &mut self.uniforms,
            &mut self.encoder,
            target,
            super::pipeline::CompositeInputs {
                source,
                mask,
                backdrop: source,
            },
            super::pipeline::CompositeParams {
                clear: self.target_writes.take(target.slot),
                scissor: self.state.scissor,
                opacity: alpha,
                invert,
                operation,
                blend: 0,
                source_origin: [0; 2],
                backdrop_origin: [0; 2],
            },
        )?;
        Ok(())
    }
    pub(super) fn transient(&mut self, bytes: u64) -> Result<(), GpuError> {
        self.tickets.push(reserve(
            &self.budgets.transient,
            &self.budget_scope.transient,
            bytes,
            self.gpu.limits.transient_bytes,
            "transient",
        )?);
        Ok(())
    }
}

pub(super) use crate::common::blend::code as blend_code;
