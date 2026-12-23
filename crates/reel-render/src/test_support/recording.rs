//! Bounded semantic consumers used to test the renderer contract without a GPU.
use crate::{
    ConsumerKind, PixelFormat, PresentOutcome, RenderBackend, RenderCaps, RenderEffect,
    RenderError, RenderEvent, SkipReason, SubmissionId, SurfaceInfo,
};
use reel_core::budget::{BudgetCategory, BudgetPool, BudgetTicket, QueueLimits};
use reel_ui::frame::RenderFrame;

/// Storage reserved up front by the recording backend.
#[derive(Clone, Copy, Debug)]
pub struct ConsumerLimits {
    /// Maximum simultaneous frame submissions.
    pub max_frames: usize,
    /// Completion slots, including one reserved per in-flight frame.
    pub max_events: usize,
    /// Total allocation for submission and completion slots.
    pub max_fixed_bytes: u64,
}

struct Submission {
    id: SubmissionId,
    frame: RenderFrame,
}

/// A semantic consumer that retains accepted frames until explicit completion.
pub struct RecordingBackend {
    limits: ConsumerLimits,
    surface: Option<SurfaceInfo>,
    suspended: bool,
    inflight: Vec<Submission>,
    events: Vec<RenderEvent>,
    next_submit: u64,
    last_submission: Option<SubmissionId>,
    _fixed: BudgetTicket,
}

impl RecordingBackend {
    /// Reserve bounded submission and completion storage.
    pub fn new(limits: ConsumerLimits) -> Result<Self, RenderError> {
        let cost = |frames: usize, events: usize| {
            frames
                .checked_mul(size_of::<Submission>())
                .and_then(|n| n.checked_add(events.checked_mul(size_of::<RenderEvent>())?))
                .map(|bytes| bytes as u64)
                .ok_or(RenderError::Busy)
        };
        let mut fixed = BudgetPool::new(
            BudgetCategory::Temporary,
            QueueLimits {
                max_requests: 1,
                max_bytes: limits.max_fixed_bytes,
            },
        )
        .reserve(cost(limits.max_frames, limits.max_events)?)
        .map_err(|_| RenderError::Busy)?;
        let mut inflight = Vec::new();
        let mut events = Vec::new();
        inflight
            .try_reserve_exact(limits.max_frames)
            .map_err(|_| RenderError::Busy)?;
        events
            .try_reserve_exact(limits.max_events)
            .map_err(|_| RenderError::Busy)?;
        fixed
            .resize(cost(inflight.capacity(), events.capacity())?)
            .map_err(|_| RenderError::Busy)?;
        Ok(Self {
            limits,
            surface: None,
            suspended: false,
            inflight,
            events,
            next_submit: 1,
            last_submission: None,
            _fixed: fixed,
        })
    }

    /// Identity of the last accepted submission, if any.
    pub fn last_submission(&self) -> Option<SubmissionId> {
        self.last_submission
    }

    /// Number of accepted frames awaiting completion.
    pub fn inflight_count(&self) -> usize {
        self.inflight.len()
    }

    /// Release the owned frame and queue one completion. Returns false for an
    /// unknown or already completed submission.
    pub fn complete_render(&mut self, id: SubmissionId) -> bool {
        let Some(index) = self.inflight.iter().position(|s| s.id == id) else {
            return false;
        };
        let frame = self.inflight.swap_remove(index).frame.frame_id();
        self.events.push(RenderEvent::RenderFinished { id, frame });
        true
    }
}

fn semantic_capabilities(consumer: ConsumerKind) -> RenderCaps {
    RenderCaps {
        consumer,
        rasterizes: false,
        formats: &[
            PixelFormat::Rgba8,
            PixelFormat::SrgbRgb8,
            PixelFormat::Yuv422,
            PixelFormat::SrgbRgba8,
            PixelFormat::Bgra8,
            PixelFormat::LinearRgba16Float,
            PixelFormat::Bc1Rgb,
            PixelFormat::Bc3Rgba,
            PixelFormat::SrgbBc1Rgb,
            PixelFormat::SrgbBc3Rgba,
        ],
        effects: &[
            RenderEffect::Groups,
            RenderEffect::Clips,
            RenderEffect::AlphaMask,
            RenderEffect::LuminanceMask,
            RenderEffect::ImageMask,
            RenderEffect::ShaderEffect,
            RenderEffect::Filters,
            RenderEffect::External,
        ],
        max_texture_size: u32::MAX,
        max_offscreen_size: 0,
    }
}

fn validate_scale(info: SurfaceInfo) -> Result<(), RenderError> {
    if info.scale_factor.is_finite() && info.scale_factor > 0. {
        Ok(())
    } else {
        Err(RenderError::InvalidSurface)
    }
}

impl RenderBackend for RecordingBackend {
    type Error = RenderError;
    fn capabilities(&self) -> RenderCaps {
        semantic_capabilities(ConsumerKind::Recording)
    }

    fn configure(&mut self, info: SurfaceInfo) -> Result<(), RenderError> {
        validate_scale(info)?;
        if self
            .surface
            .is_some_and(|s| info.surface_epoch < s.surface_epoch)
        {
            return Err(RenderError::InvalidSurface);
        }
        self.surface = Some(info);
        self.suspended = false;
        Ok(())
    }

    fn render_present(
        &mut self,
        frame: &RenderFrame,
        before_present: impl FnOnce(),
    ) -> Result<PresentOutcome, RenderError> {
        let Some(surface) = self.surface else {
            return Ok(PresentOutcome::SurfaceUnavailable);
        };
        if frame.surface_epoch() != surface.surface_epoch
            || frame.info().physical_size != surface.physical_size
        {
            return Err(RenderError::WrongSurface);
        }
        if self.suspended {
            return Ok(PresentOutcome::Skipped(SkipReason::Suspended));
        }
        if surface.physical_size.contains(&0) {
            return Ok(PresentOutcome::SurfaceUnavailable);
        }
        if self.inflight.len() >= self.limits.max_frames
            || self.inflight.len() + self.events.len() >= self.limits.max_events
        {
            return Err(RenderError::Busy);
        }
        let next = self
            .next_submit
            .checked_add(1)
            .ok_or(RenderError::IdentityExhausted)?;
        let id = SubmissionId(self.next_submit);
        self.next_submit = next;
        self.inflight.push(Submission {
            id,
            frame: frame.clone(),
        });
        self.last_submission = Some(id);
        before_present();
        Ok(PresentOutcome::PresentAccepted(frame.frame_id()))
    }

    fn poll(&mut self, out: &mut Vec<RenderEvent>, limit: usize) -> Result<(), RenderError> {
        out.extend(self.events.drain(..limit.min(self.events.len())));
        Ok(())
    }
    fn has_pending(&self) -> bool {
        !self.inflight.is_empty() || !self.events.is_empty()
    }
    fn suspend(&mut self) {
        self.suspended = true;
    }
}

/// Logical consumer that always skips presentation and installs no geometry.
pub struct NullBackend;

impl RenderBackend for NullBackend {
    type Error = RenderError;
    fn capabilities(&self) -> RenderCaps {
        semantic_capabilities(ConsumerKind::Null)
    }
    fn configure(&mut self, info: SurfaceInfo) -> Result<(), RenderError> {
        validate_scale(info)
    }
    fn render_present(
        &mut self,
        _: &RenderFrame,
        _: impl FnOnce(),
    ) -> Result<PresentOutcome, RenderError> {
        Ok(PresentOutcome::Skipped(SkipReason::NullConsumer))
    }
    fn poll(&mut self, _: &mut Vec<RenderEvent>, _: usize) -> Result<(), RenderError> {
        Ok(())
    }
    fn has_pending(&self) -> bool {
        false
    }
    fn suspend(&mut self) {}
}
