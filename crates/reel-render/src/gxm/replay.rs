use super::*;
use super::{programs::Values, resources::Target};
use crate::common::{
    renderer::{Budgets, Reservation, reserve},
    replay::{
        self, ChildOutput, DeferredPaint, GroupEffects, GroupPaint, Replay, schedule::ParentReplay,
    },
    scissor::Scissor,
    scopes::push_stack,
};
use reel_ui::{
    frame::{FrameDrawing, FrameOp, RecordLocation, SceneTransition},
    imaging::{Composite, MaskMode},
    kurbo::Affine,
};
pub(super) const EFFECT_QUALITY: [u32; 2] = [0, 1];

#[derive(Clone, Copy)]
pub(super) enum CompositeOperation {
    SourceOver,
    AlphaMask,
    LuminanceMask,
    Transition(f32),
    MaskedTransition(f32),
}
struct Composition<'a> {
    source: &'a Target,
    mask: &'a Target,
    backdrop: &'a Target,
    backdrop_origin: [i32; 2],
    alpha: f32,
    invert: f32,
    operation: CompositeOperation,
    blend: u32,
    expression: Option<&'a Target>,
    source_origin: [i32; 2],
}
pub(super) struct Context<'a> {
    pub capture: bool,
    pub gpu: &'a super::ownership::Device,
    pub programs: &'a programs::Programs,
    pub limits: crate::common::GpuLimits,
    pub state: replay::State,
    pub budgets: &'a Budgets,
    pub budget_scope: Budgets,
    pub tickets: Vec<Reservation>,
    pub failed_native: Vec<super::ownership::NativeTicket>,
    pub images: HashMap<ResourceHandle, Rc<Image>>,
    pub image_cache: &'a mut Images,
    pub glyph_cache: &'a mut draw::GlyphCache,
    pub glyphs: Vec<Rc<draw::Glyph>>,
    pub glyph_uploads: crate::common::glyph_upload::Batch<Rc<draw::Glyph>>,
    pub glyph_plan: crate::common::glyph_plan::Plan,
    pub offscreen: crate::common::offscreen::Plan,
    pub effect_cache: &'a mut super::effect::Cache,
    pub mask_cache: &'a mut crate::common::mask::split::Cache,
    pub effects: Vec<Rc<super::effect::Compiled>>,
    pub effect_results: &'a crate::common::effect_result::Cache<Target>,
    pub frame_effects: crate::common::effect_result::FrameEffects<Target>,
    pub feedback_cache: &'a crate::common::feedback::Cache<Target>,
    pub surface: reel_core::identity::SurfaceEpoch,
    pub feedback_pending: Vec<crate::common::feedback::Pending<Target>>,
    pub feedback_inputs: Vec<Target>,
    effect_inputs: Vec<(crate::common::effect_result::Token, Target)>,
    pub effect_replacements: super::targets::Replacements,
    pub macrotile_outputs: Vec<(usize, Target)>,
    macrotile_sources: Vec<macrotile::Source>,
    pub planned_targets: Option<crate::common::target_plan::Requirements>,
    pub preparing_targets: bool,
    pub staged_targets: Vec<Target>,
    pub target_cache: &'a mut super::target_cache::Cache,
    pub coverage_target_cache: &'a mut super::target_cache::Cache,
    pub retained_cache: &'a crate::common::retained::Cache<Target, u8>,
    pub selection: std::sync::Arc<crate::common::retained::Plan>,
    pub retained_inputs: Vec<Target>,
    pub warm: Option<usize>,
    pub targets: Vec<Target>,
    pub available_targets: Vec<Target>,
    pub target_writes: crate::common::target_writes::TargetWrites,
    pub target_storage: native::TargetStorage,
    pub geometry_cache: &'a mut super::geometry::Cache,
    pub buffers: Vec<super::geometry::Storage>,
    pub paint_batch: Option<draw::PaintBatch>,
    pub instance_batch: Option<draw::InstanceBatch>,
}
pub(super) struct Work {
    pub stream_started: bool,
    _tickets: Vec<Reservation>,
    _failed_native: Vec<super::ownership::NativeTicket>,
    _images: HashMap<ResourceHandle, Rc<Image>>,
    _glyphs: Vec<Rc<draw::Glyph>>,
    _effects: Vec<Rc<super::effect::Compiled>>,
    effect_pending: std::cell::RefCell<Vec<crate::common::effect_result::Pending<Target>>>,
    feedback_pending: std::cell::RefCell<Vec<crate::common::feedback::Pending<Target>>>,
    _feedback_inputs: Vec<Target>,
    _effect_pins: Vec<Target>,
    _effect_inputs: Vec<(crate::common::effect_result::Token, Target)>,
    _targets: Vec<Target>,
    _retained_inputs: Vec<Target>,
    buffers: std::cell::RefCell<Vec<super::geometry::Storage>>,
}
pub(super) struct Prepared {
    pub output: Target,
    pub retained: Option<usize>,
    pub retained_capture_excluded: bool,
    _work: Work,
    pub(super) readback: Option<crate::common::resources::ReadbackLease>,
}
impl Prepared {
    pub fn images(&self) -> &HashMap<ResourceHandle, Rc<Image>> {
        &self._work._images
    }
    pub fn take_effect_pending(&self) -> Vec<crate::common::effect_result::Pending<Target>> {
        std::mem::take(&mut *self._work.effect_pending.borrow_mut())
    }
    pub fn validate_feedback(
        &self,
        cache: &crate::common::feedback::Cache<Target>,
    ) -> Result<(), GpuError> {
        cache.validate(&self._work.feedback_pending.borrow())
    }
    pub fn take_feedback_pending(&self) -> Vec<crate::common::feedback::Pending<Target>> {
        std::mem::take(&mut *self._work.feedback_pending.borrow_mut())
    }
    pub fn targets(&self) -> &[Target] {
        &self._work._targets
    }
    pub fn recycle_geometry(&self, cache: &mut super::geometry::Cache) {
        for storage in self._work.buffers.borrow_mut().drain(..) {
            cache.put(storage);
        }
    }
}
pub(super) struct Caches<'a> {
    pub images: &'a mut Images,
    pub glyphs: &'a mut draw::GlyphCache,
    pub effects: &'a mut super::effect::Cache,
    pub effect_results: &'a crate::common::effect_result::Cache<Target>,
    pub effect_results_enabled: bool,
    pub feedback: &'a crate::common::feedback::Cache<Target>,
    pub masks: &'a mut crate::common::mask::split::Cache,
    pub targets: &'a mut super::target_cache::Cache,
    pub coverage_targets: &'a mut super::target_cache::Cache,
    pub geometry: &'a mut super::geometry::Cache,
    pub retained: &'a crate::common::retained::Cache<Target, u8>,
}

#[path = "replay/prepare.rs"]
mod prepare;
#[path = "replay/stream.rs"]
mod stream;
pub(super) use prepare::prepare;

type DeferredComposite<'a> = replay::DeferredComposite<'a, Target>;
type Stream<'a> = replay::Stream<'a, Target>;
impl Context<'_> {
    pub(super) fn stream(
        &mut self,
        frame: &FrameDrawing,
        transform: Affine,
    ) -> Result<Target, GpuError> {
        Stream::run(
            self,
            frame,
            transform,
            true,
            self.capture,
            1,
            self.gpu.capabilities().max_texture_size,
        )
    }
    pub fn transient(&mut self, bytes: u64) -> Result<(), GpuError> {
        self.tickets.push(reserve(
            &self.budgets.transient,
            &self.budget_scope.transient,
            bytes,
            self.limits.transient_bytes,
            "transient",
        )?);
        Ok(())
    }
    pub fn composite_supported(
        &self,
        composite: Composite,
        at: RecordLocation,
    ) -> Result<(), GpuError> {
        if composite.blend != Composite::default().blend {
            Err(GpuError::Unsupported {
                at,
                record: "blend mode",
            })
        } else {
            Ok(())
        }
    }
    pub fn native_scissor(&self) -> Option<[u32; 4]> {
        Some([
            self.state.scissor.x,
            self.state.scissor.y,
            self.state.scissor.width,
            self.state.scissor.height,
        ])
    }
}
pub(super) use crate::common::blend::code as blend_code;

#[path = "replay/composition.rs"]
mod composition;
#[path = "replay/schedule.rs"]
mod schedule;

#[path = "replay/effect_cache.rs"]
mod effect_cache;
#[path = "replay/feedback.rs"]
mod feedback;
#[path = "replay/macrotile.rs"]
mod macrotile;
#[path = "replay/source_initialization.rs"]
mod source_initialization;
