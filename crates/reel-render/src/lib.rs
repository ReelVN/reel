//! Rendering backend contracts and native GPU adapters.
#![allow(
    clippy::result_large_err,
    reason = "upload refusal returns the intact owned batch and its budget tickets"
)]
/// Desktop retains shared source packing. Vita keeps independent source
/// textures until shared placement preserves the hardware pixel oracle.
#[cfg(any(feature = "wgpu", feature = "gxm", feature = "profiling"))]
const SHARED_SOURCE_ATLAS_DEFAULT: bool = !cfg!(target_os = "vita");

mod capture_color;
#[cfg(any(feature = "wgpu", feature = "gxm"))]
mod common;
#[cfg(feature = "profiling")]
pub mod profiling;
#[cfg(any(feature = "wgpu", feature = "gxm"))]
pub use common::usage::Usage;
/// CPU-only generation of complete prepared stage-effect fragments.
#[path = "common/effect.rs"]
pub mod effect;
#[cfg(feature = "wgpu")]
pub mod gpu;
#[cfg(all(feature = "gxm", target_os = "vita"))]
pub mod gxm;
#[cfg(any(test, feature = "test-support"))]
mod test_support;
use reel_core::{
    budget::{BudgetTicket, OwnedBytes, QueueLimits},
    identity::{FrameId, ResourceVersion, Scope, SurfaceEpoch},
    result::{Rejected, Terminal},
};
use reel_ui::bridge::{PresentationNotice, PresentationOutcome};
use reel_ui::frame::RenderFrame;
use reel_ui::resources::{ColorEncoding, ResourceHandle, ResourceLease};
use std::sync::Arc;
#[cfg(any(test, feature = "test-support"))]
pub use test_support::{ConsumerLimits, NullBackend, RecordingBackend};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UploadId(pub u64);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubmissionId(pub u64);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlphaMode {
    Opaque,
    Straight,
    Premultiplied,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SurfaceInfo {
    pub physical_size: [u32; 2],
    pub scale_factor: f64,
    pub surface_epoch: SurfaceEpoch,
    pub color_encoding: ColorEncoding,
    pub alpha_mode: AlphaMode,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsumerKind {
    Recording,
    Null,
    Device,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RenderCaps {
    pub consumer: ConsumerKind,
    pub rasterizes: bool,
    pub formats: &'static [PixelFormat],
    /// Accepted semantic records; rasterizes=false makes no device effect claim.
    pub effects: &'static [RenderEffect],
    pub max_texture_size: u32,
    pub max_offscreen_size: u32,
    pub upload_limits: QueueLimits,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderEffect {
    Groups,
    Clips,
    AlphaMask,
    LuminanceMask,
    ImageMask,
    /// Prepared typed subtree fragments with immutable code and live uniforms.
    ShaderEffect,
    Filters,
    External,
}
pub use reel_core::texture::TextureFormat as PixelFormat;
#[derive(Debug)]
pub enum UploadPayload {
    /// Whole prepared storage; compressed formats use block rows rather than pixel stride.
    Texture {
        descriptor: reel_core::texture::TextureDescriptor,
        bytes: OwnedBytes,
    },
    Pixels {
        size: [u32; 2],
        stride: u64,
        format: PixelFormat,
        encoding: ColorEncoding,
        alpha: AlphaMode,
        bytes: OwnedBytes,
    },
    Font {
        bytes: OwnedBytes,
    },
}
#[cfg(any(test, feature = "test-support"))]
impl UploadPayload {
    fn bytes(&self) -> &OwnedBytes {
        match self {
            Self::Pixels { bytes, .. } | Self::Font { bytes } | Self::Texture { bytes, .. } => {
                bytes
            }
        }
    }
}
#[derive(Debug)]
pub struct UploadItem {
    pub resource: ResourceLease,
    pub payload: UploadPayload,
}
#[derive(Debug)]
pub struct UploadBatch {
    pub items: Vec<UploadItem>,
    pub scope: Scope,
    pub storage: BudgetTicket,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenderError {
    InvalidSurface,
    WrongSurface,
    ResourcesUnavailable,
    Busy,
    IdentityExhausted,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailureKind {
    /// Retry after submission completion frees shared capacity.
    Pressure,
    /// The current frame cannot be rendered; an accepted frame may be repainted.
    Refused,
    /// Recreate/reconfigure the native surface under a new input epoch.
    SurfaceLost,
    DeviceLost,
    Fatal,
}
/// Budgeted missing CPU pixels required by an exact render or capture attempt.
#[derive(Debug)]
pub struct PixelDemand {
    resources: Vec<ResourceLease>,
    _storage: BudgetTicket,
}
impl PixelDemand {
    /// Admit a nonempty, capacity-accounted list, deduplicated by resource handle.
    /// Rejection returns the original vector and ticket to the producer.
    pub fn new(
        mut resources: Vec<ResourceLease>,
        storage: BudgetTicket,
    ) -> Result<Self, (Vec<ResourceLease>, BudgetTicket)> {
        let capacity = resources.capacity().checked_mul(size_of::<ResourceLease>());
        if resources.is_empty() || capacity.is_none_or(|bytes| bytes as u64 > storage.bytes()) {
            return Err((resources, storage));
        }
        resources.sort_unstable_by_key(ResourceLease::handle);
        resources.dedup_by_key(|resource| resource.handle());
        Ok(Self {
            resources,
            _storage: storage,
        })
    }
    /// Test whether the demand includes this immutable resource identity.
    pub fn contains(&self, handle: ResourceHandle) -> bool {
        self.resources
            .binary_search_by_key(&handle, ResourceLease::handle)
            .is_ok()
    }
    /// The immutable source identities that must be restored before retrying.
    pub fn resources(&self) -> &[ResourceLease] {
        &self.resources
    }
}

pub trait BackendError: std::error::Error {
    fn kind(&self) -> FailureKind;
    /// Extract an asynchronous pixel demand while preserving every other error.
    fn into_pixel_demand(self) -> Result<PixelDemand, Self>
    where
        Self: Sized,
    {
        Err(self)
    }
}
impl std::fmt::Display for RenderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for RenderError {}
impl BackendError for RenderError {
    fn kind(&self) -> FailureKind {
        match self {
            Self::Busy => FailureKind::Pressure,
            Self::IdentityExhausted => FailureKind::Fatal,
            _ => FailureKind::Refused,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipReason {
    NullConsumer,
    Suspended,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresentOutcome {
    PresentAccepted(FrameId),
    /// Internal GPU work continues preparation of this exact candidate.
    /// Keep its acceptance and geometry pending, then retry it after
    /// `ResourcesAvailable`. Scripts and input may continue meanwhile.
    Preparing,
    Skipped(SkipReason),
    SurfaceUnavailable,
}
#[derive(Debug)]
pub enum RenderEvent<E = RenderError> {
    /// Internal uploads completed and released temporary capacity. This wakes
    /// deferred presentation without accepting a frame or changing input geometry.
    ResourcesAvailable,
    UploadFinished {
        id: UploadId,
        scope: Scope,
        result: Terminal<(), E>,
    },
    /// Submission completion, distinct from presentation acceptance.
    RenderFinished {
        id: SubmissionId,
        frame: FrameId,
    },
    ResourcesRetired {
        versions: Vec<ResourceVersion>,
        storage: Arc<BudgetTicket>,
    },
    DeviceLost(E),
}
pub mod capture;
pub trait RenderBackend {
    /// Identity of the current device; a replacement device uses a new value.
    fn device_generation(&self) -> u64 {
        0
    }
    /// Some reports the current setting when this backend can change synchronization.
    fn vsync(&self) -> Option<bool> {
        None
    }
    /// None means this target does not support changing presentation synchronization.
    fn set_vsync(&mut self, _enabled: bool) -> Result<Option<bool>, Self::Error> {
        Ok(None)
    }
    type Error: BackendError + 'static;
    fn capabilities(&self) -> RenderCaps;
    fn configure(&mut self, info: SurfaceInfo) -> Result<(), Self::Error>;
    fn upload(&mut self, batch: UploadBatch) -> Result<UploadId, Rejected<UploadBatch>>;
    /// Call before_present only after successful submission, immediately before present.
    fn render_present(
        &mut self,
        frame: &RenderFrame,
        before_present: impl FnOnce(),
    ) -> Result<PresentOutcome, Self::Error>;
    /// Cancel continuation of this exact candidate. Submitted GPU owners remain
    /// retained until completion; this never accepts a frame or changes input.
    fn cancel_preparation(&mut self, _frame: &RenderFrame) {}
    fn retire(&mut self, resources: &[ResourceVersion]);
    fn poll(
        &mut self,
        out: &mut Vec<RenderEvent<Self::Error>>,
        limit: usize,
    ) -> Result<(), Self::Error>;
    fn has_pending(&self) -> bool;
    fn suspend(&mut self);
}
/// A player may borrow a process-owned device without taking its lifetime.
impl<B: RenderBackend + ?Sized> RenderBackend for &mut B {
    type Error = B::Error;
    fn device_generation(&self) -> u64 {
        (**self).device_generation()
    }
    fn vsync(&self) -> Option<bool> {
        (**self).vsync()
    }
    fn set_vsync(&mut self, enabled: bool) -> Result<Option<bool>, Self::Error> {
        (**self).set_vsync(enabled)
    }
    fn capabilities(&self) -> RenderCaps {
        (**self).capabilities()
    }
    fn configure(&mut self, info: SurfaceInfo) -> Result<(), Self::Error> {
        (**self).configure(info)
    }
    fn upload(&mut self, batch: UploadBatch) -> Result<UploadId, Rejected<UploadBatch>> {
        (**self).upload(batch)
    }
    fn render_present(
        &mut self,
        frame: &RenderFrame,
        before_present: impl FnOnce(),
    ) -> Result<PresentOutcome, Self::Error> {
        (**self).render_present(frame, before_present)
    }
    fn retire(&mut self, resources: &[ResourceVersion]) {
        (**self).retire(resources);
    }
    fn cancel_preparation(&mut self, frame: &RenderFrame) {
        (**self).cancel_preparation(frame);
    }
    fn poll(
        &mut self,
        out: &mut Vec<RenderEvent<Self::Error>>,
        limit: usize,
    ) -> Result<(), Self::Error> {
        (**self).poll(out, limit)
    }
    fn has_pending(&self) -> bool {
        (**self).has_pending()
    }
    fn suspend(&mut self) {
        (**self).suspend();
    }
}
/// The coordinator supplies the current surface epoch and the exact borrowed frame key.
/// Upload/build completion never calls this acceptance gate. `Preparing` has no
/// terminal notice: its candidate and geometry remain pending for continuation.
pub fn presentation_notice<E>(
    frame: &RenderFrame,
    epoch: SurfaceEpoch,
    result: Result<PresentOutcome, E>,
) -> Option<PresentationNotice> {
    if matches!(result, Ok(PresentOutcome::Preparing)) {
        return None;
    }
    Some(PresentationNotice::new(
        frame.key(),
        epoch,
        match result {
            Ok(PresentOutcome::PresentAccepted(id)) => PresentationOutcome::Accepted(id),
            Ok(PresentOutcome::Preparing) => unreachable!("continuation has no terminal notice"),
            Ok(PresentOutcome::Skipped(_)) => PresentationOutcome::Skipped,
            Ok(PresentOutcome::SurfaceUnavailable) => PresentationOutcome::SurfaceUnavailable,
            Err(_) => PresentationOutcome::Error,
        },
    ))
}
