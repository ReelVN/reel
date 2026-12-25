//! Shared presentation and input acceptance for every host/backend combination.
use crate::{
    demand::{Demand, Draw, Model},
    hal::PlatformHost,
};
use reel_core::identity::FrameId;
use reel_render::{
    BackendError, FailureKind, PresentOutcome, RenderBackend, RenderEvent, SurfaceInfo,
    presentation_notice,
};
use reel_ui::{
    bridge::{
        CandidateKey, NoticeResult, PresentationBridge, PresentationNotice, PresentationOutcome,
    },
    core::WindowEvent,
    dpi::PhysicalSize,
    frame::RenderFrame,
};

type Error = Box<dyn std::error::Error>;

/// The outcome of one presentation attempt. Pending work and repaints
/// leave `accepted` empty. A newly accepted frame transfers its receipt once.
pub struct PresentationResult<R> {
    /// The receipt returned by the builder of the newly accepted frame.
    pub accepted: Option<R>,
    /// A recoverable rendering failure. The previous accepted frame stays live.
    pub refused: Option<Error>,
    /// Missing pixels for the exact retained candidate.
    pub(crate) pixels: Option<(CandidateKey, reel_render::PixelDemand)>,
}

impl<R> Default for PresentationResult<R> {
    fn default() -> Self {
        Self {
            accepted: None,
            refused: None,
            pixels: None,
        }
    }
}

/// Coordinates frame preparation, submission and input acceptance.
/// `R` is the host's receipt for a newly recorded frame. Use `()` for confirmation alone.
pub struct Presentation<R> {
    /// Geometry recorded and accepted on this surface.
    pub bridge: PresentationBridge,
    pub(crate) demand: Demand,
    pub(crate) accepted_frame: Option<RenderFrame>,
    pub(crate) frame: u64,
    info: SurfaceInfo,
    suspended: bool,
    preparing: Option<PreparingFrame<R>>,
}

struct PreparingFrame<R> {
    frame: RenderFrame,
    // Only a current candidate has a receipt. A repaint retains the old drawing alone.
    receipt: Option<R>,
    invalidated: bool,
    progress: Preparation,
}

#[derive(PartialEq, Eq)]
enum Preparation {
    Pixels,
    Device,
    Ready,
}

impl<R> PreparingFrame<R> {
    fn draw(&self) -> Draw {
        if self.receipt.is_some() {
            Draw::Current
        } else {
            Draw::Accepted
        }
    }
}

impl<R> Presentation<R> {
    /// Begin with one pending model update on the supplied surface.
    pub fn new(bridge: PresentationBridge, info: SurfaceInfo) -> Self {
        Self {
            bridge,
            info,
            demand: Demand::default(),
            accepted_frame: None,
            frame: 0,
            suspended: false,
            preparing: None,
        }
    }
    /// Describe the currently configured surface.
    pub fn surface_info(&self) -> SurfaceInfo {
        self.info
    }
    /// Invalidate input before native reconfiguration, including failed configuration.
    /// Cancel any outstanding backend preparation before replacing the surface.
    pub fn replace_surface(&mut self, info: SurfaceInfo) -> bool {
        if !self.bridge.replace_surface(info.surface_epoch) {
            return false;
        }
        self.info = info;
        self.bridge
            .handle_window_event(WindowEvent::Rescale(info.scale_factor));
        self.bridge
            .handle_window_event(WindowEvent::Resize(PhysicalSize::new(
                info.physical_size[0],
                info.physical_size[1],
            )));
        self.accepted_frame = None;
        self.preparing = None;
        self.suspended = false;
        self.demand = if info.physical_size.contains(&0) {
            Demand::idle()
        } else {
            Demand::default()
        };
        true
    }
    /// Release accepted and pending content after cancelling backend preparation.
    pub fn suspend(&mut self) {
        self.suspended = true;
        self.bridge.clear();
        self.accepted_frame = None;
        self.preparing = None;
        self.demand = Demand::idle();
    }
    /// Whether this surface is awaiting reconfiguration.
    pub fn is_suspended(&self) -> bool {
        self.suspended
    }
    /// Schedule a new model drawing once any retained candidate settles.
    pub fn invalidate(&mut self) {
        reel_core::profile::count(reel_core::profile::Phase::PresentationInvalidated);
        if let Some(preparing) = &mut self.preparing {
            preparing.invalidated = true;
        }
        self.demand.invalidate();
    }
    /// Whether the backend is continuing preparation of one recorded candidate.
    pub fn is_preparing(&self) -> bool {
        self.preparing.is_some()
    }
    /// Cancel a candidate's preparation while submitted GPU work retires normally.
    pub fn cancel_preparation(&mut self, backend: &mut impl RenderBackend) {
        if let Some(pending) = self.preparing.take() {
            self.cancel_frame(backend, &pending, PresentationOutcome::Skipped);
            self.demand = Demand::default();
        }
    }
    pub(crate) fn defer_budget(&mut self, error: &Error) -> bool {
        if self.accepted_frame.is_none()
            || !matches!(
                error.downcast_ref::<reel_render::RenderError>(),
                Some(reel_render::RenderError::ResourcesUnavailable)
            )
        {
            return false;
        }
        if self.demand.model != Model::Blocked {
            self.demand.refused(Draw::Current, true);
        }
        true
    }

    fn cancel_frame(
        &mut self,
        backend: &mut impl RenderBackend,
        pending: &PreparingFrame<R>,
        outcome: PresentationOutcome,
    ) {
        backend.cancel_preparation(&pending.frame);
        // A frozen repaint has no pending input geometry to retire.
        if pending.receipt.is_some() {
            self.bridge.resolve(PresentationNotice::new(
                pending.frame.key(),
                self.info.surface_epoch,
                outcome,
            ));
        }
    }
    /// Register a request from the host to repaint exposed content.
    pub fn exposed(&mut self) {
        self.demand.exposed();
    }
    /// Whether a model update or repaint can run now.
    pub fn needs_redraw(&self) -> bool {
        self.next_draw().is_some()
    }
    fn next_draw(&self) -> Option<Draw> {
        if self.suspended || self.info.physical_size.contains(&0) {
            return None;
        }
        match &self.preparing {
            Some(pending) => (pending.progress == Preparation::Ready).then_some(pending.draw()),
            None => self.demand.draw(),
        }
    }
    fn retain_preparation(&mut self, mut pending: PreparingFrame<R>, wait: Preparation) {
        pending.progress = wait;
        self.preparing = Some(pending);
    }
    /// Continue only the candidate whose missing pixels have been restored.
    pub(crate) fn pixels_ready(&mut self, key: &CandidateKey) -> bool {
        if let Some(preparing) = &mut self.preparing
            && preparing.progress == Preparation::Pixels
            && &preparing.frame.key() == key
        {
            preparing.progress = Preparation::Ready;
            return true;
        }
        false
    }
    pub(crate) fn pixels_failed(&mut self, key: &CandidateKey, backend: &mut impl RenderBackend) {
        if let Some(pending) = self.preparing.take_if(|pending| {
            pending.progress == Preparation::Pixels && &pending.frame.key() == key
        }) {
            self.cancel_frame(backend, &pending, PresentationOutcome::Error);
            self.demand.refused(pending.draw(), false);
            if pending.invalidated {
                self.demand.invalidate();
            }
        }
    }
    pub(crate) fn preparing_key(&self) -> Option<CandidateKey> {
        self.preparing.as_ref().map(|pending| pending.frame.key())
    }
    /// The caller owns a reusable result buffer and routes resource completion events.
    pub fn poll<B: RenderBackend>(
        &mut self,
        backend: &mut B,
        out: &mut Vec<RenderEvent<B::Error>>,
        limit: usize,
    ) -> Result<(), B::Error> {
        if !backend.has_pending() {
            return Ok(());
        }
        let start = out.len();
        backend.poll(out, limit)?;
        let completed = out[start..].iter().any(|event| {
            matches!(
                event,
                RenderEvent::RenderFinished { .. } | RenderEvent::ResourcesAvailable
            )
        });
        if completed
            && let Some(preparing) = &mut self.preparing
            && preparing.progress == Preparation::Device
        {
            preparing.progress = Preparation::Ready;
        }
        Ok(())
    }
    /// Build a frame and its receipt only for eligible model work. A frozen repaint
    /// reuses the accepted drawing without calling the builder. Returning `None`
    /// defers model work until the host invalidates the presentation.
    /// Preparation retains the receipt through retries. Rejection or cancellation
    /// drops it, and acceptance moves it into `PresentationResult::accepted`.
    pub fn render<B: RenderBackend, H: PlatformHost>(
        &mut self,
        backend: &mut B,
        host: &mut H,
        build: impl FnOnce(
            &mut PresentationBridge,
            FrameId,
            SurfaceInfo,
        ) -> Result<Option<(RenderFrame, R)>, Error>,
    ) -> Result<PresentationResult<R>, Error> {
        let Some(draw) = self.next_draw() else {
            return Ok(PresentationResult::default());
        };
        let mut candidate = if let Some(pending) = self.preparing.take() {
            pending
        } else {
            let (frame, receipt) = match draw {
                Draw::Current => {
                    self.frame = self
                        .frame
                        .checked_add(1)
                        .ok_or("frame identity exhausted")?;
                    let (frame, receipt) =
                        match build(&mut self.bridge, FrameId(self.frame), self.info) {
                            Ok(Some(pair)) => pair,
                            Ok(None) => {
                                self.demand.model = Model::Preparing;
                                return Ok(PresentationResult::default());
                            }
                            Err(error) if self.defer_budget(&error) => {
                                return Ok(PresentationResult {
                                    refused: Some(error),
                                    ..Default::default()
                                });
                            }
                            Err(error) => return Err(error),
                        };
                    (frame, Some(receipt))
                }
                Draw::Accepted => {
                    let Some(frame) = self.accepted_frame.as_ref().filter(|frame| {
                        self.bridge.accepted_key().is_some_and(|key| {
                            key.frame_id() == frame.frame_id()
                                && key.surface_epoch() == frame.surface_epoch()
                        })
                    }) else {
                        self.accepted_frame = None;
                        self.demand.presented(draw);
                        return Ok(PresentationResult::default());
                    };
                    (frame.clone(), None)
                }
            };
            PreparingFrame {
                frame,
                receipt,
                invalidated: false,
                progress: Preparation::Ready,
            }
        };
        candidate.frame.retain_feedback();
        let submitted = {
            let _timing =
                reel_core::profile::Scope::new(reel_core::profile::Phase::RenderSubmission);
            backend.render_present(&candidate.frame, || host.before_present())
        };
        let result = match submitted {
            Err(error) => match error.into_pixel_demand() {
                Ok(demand) => {
                    let key = candidate.frame.key();
                    self.retain_preparation(candidate, Preparation::Pixels);
                    return Ok(PresentationResult {
                        pixels: Some((key, demand)),
                        ..Default::default()
                    });
                }
                Err(error) => Err(error),
            },
            ok => ok,
        };
        if matches!(result, Ok(PresentOutcome::Preparing))
            || result
                .as_ref()
                .is_err_and(|error| error.kind() == FailureKind::Pressure)
                && backend.has_pending()
        {
            self.retain_preparation(candidate, Preparation::Device);
            return Ok(PresentationResult::default());
        }
        // A first attempt may already have recorded partial uploads even
        // when a later validation or budget check refuses this candidate.
        if !matches!(result, Ok(PresentOutcome::PresentAccepted(_))) {
            backend.cancel_preparation(&candidate.frame);
        }
        let accepted = draw == Draw::Current
            && presentation_notice(
                &candidate.frame,
                self.info.surface_epoch,
                result.as_ref().copied(),
            )
            .is_some_and(|notice| self.bridge.resolve(notice) == NoticeResult::Accepted);
        let mut outcome = PresentationResult::default();
        match result {
            Ok(PresentOutcome::PresentAccepted(id))
                if accepted || (draw == Draw::Accepted && id == candidate.frame.frame_id()) =>
            {
                self.demand.presented(draw);
                if accepted {
                    if let Some(previous) = self.accepted_frame.replace(candidate.frame) {
                        self.bridge.recycle(previous);
                    }
                    outcome.accepted = candidate.receipt;
                }
            }
            Ok(PresentOutcome::Preparing) => unreachable!("continuation retained above"),
            // Timeouts, occlusion and suspended surfaces do not consume
            // model work. The next available surface must draw the latest stage.
            Ok(PresentOutcome::SurfaceUnavailable | PresentOutcome::Skipped(_)) => {}
            Ok(PresentOutcome::PresentAccepted(_)) => {
                self.demand.refused(draw, self.accepted_frame.is_some());
                outcome.refused = Some("presentation receipt did not match its frame".into());
            }
            Err(error) => {
                if !matches!(error.kind(), FailureKind::Pressure | FailureKind::Refused) {
                    return Err(Box::new(error));
                }
                self.demand.refused(draw, self.accepted_frame.is_some());
                outcome.refused = Some(Box::new(error));
            }
        }
        if candidate.invalidated {
            self.demand.invalidate();
        }
        Ok(outcome)
    }
}
