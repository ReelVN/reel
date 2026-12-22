//! Shared presentation and input acceptance for every host/backend combination.
use crate::{
    demand::{Demand, Draw},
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

#[derive(Default)]
pub struct PresentationResult {
    /// Only a new, actually presented candidate can install new input geometry.
    pub accepted: bool,
    pub refused: Option<Error>,
    /// Missing pixels for the exact retained candidate.
    pub(crate) pixels: Option<(CandidateKey, reel_render::PixelDemand)>,
}

pub struct Presentation {
    pub bridge: PresentationBridge,
    pub(crate) demand: Demand,
    pub(crate) accepted_frame: Option<RenderFrame>,
    pub(crate) frame: u64,
    info: SurfaceInfo,
    suspended: bool,
    preparing: Option<PreparingFrame>,
}

struct PreparingFrame {
    frame: RenderFrame,
    draw: Draw,
    invalidated: bool,
    ready: bool,
}

impl PreparingFrame {
    fn settle(&self, demand: &mut Demand, result: Result<(), FailureKind>) {
        match result {
            Ok(()) => demand.presented(self.draw),
            Err(kind) => demand.refused(self.draw, kind),
        }
        // The old frame can finish or fail after the model has moved on.
        if self.invalidated {
            demand.invalidate();
        }
    }
}

impl Presentation {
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
    pub fn surface_info(&self) -> SurfaceInfo {
        self.info
    }
    /// Invalidate input before native reconfiguration, including failed configuration.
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
    pub fn suspend(&mut self) {
        self.suspended = true;
        self.bridge.clear();
        self.accepted_frame = None;
        self.preparing = None;
        self.demand = Demand::idle();
    }
    pub fn is_suspended(&self) -> bool {
        self.suspended
    }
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
    fn cancel_frame(
        &mut self,
        backend: &mut impl RenderBackend,
        pending: &PreparingFrame,
        outcome: PresentationOutcome,
    ) {
        backend.cancel_preparation(&pending.frame);
        // A frozen repaint has no pending input geometry to retire.
        if pending.draw == Draw::Current {
            self.bridge.resolve(PresentationNotice::new(
                pending.frame.key(),
                self.info.surface_epoch,
                outcome,
            ));
        }
    }
    pub fn exposed(&mut self) {
        self.demand.exposed();
    }
    pub fn needs_redraw(&self) -> bool {
        self.next_draw().is_some()
    }
    fn next_draw(&self) -> Option<Draw> {
        if self.suspended || self.info.physical_size.contains(&0) {
            return None;
        }
        match &self.preparing {
            Some(pending) => pending.ready.then_some(pending.draw),
            None => self.demand.draw(),
        }
    }
    fn retain_preparation(&mut self, mut pending: PreparingFrame) {
        pending.ready = false;
        let draw = pending.draw;
        self.preparing = Some(pending);
        self.demand.waiting(draw);
    }
    /// Continue only the candidate whose missing pixels have been restored.
    pub(crate) fn pixels_ready(&mut self, key: &CandidateKey) -> bool {
        if let Some(preparing) = &mut self.preparing
            && &preparing.frame.key() == key
        {
            preparing.ready = true;
            self.demand.completed(true);
            return true;
        }
        false
    }
    pub(crate) fn pixels_failed(&mut self, key: &CandidateKey, backend: &mut impl RenderBackend) {
        if let Some(pending) = self
            .preparing
            .take_if(|pending| &pending.frame.key() == key)
        {
            self.cancel_frame(backend, &pending, PresentationOutcome::Error);
            pending.settle(&mut self.demand, Err(FailureKind::Refused));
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
        if completed && let Some(preparing) = &mut self.preparing {
            preparing.ready = true;
        }
        self.demand.completed(completed);
        Ok(())
    }
    /// Build only when current model work is eligible. Frozen repaint never runs build.
    /// `None` retains the accepted frame until the caller invalidates after preparation.
    pub fn render<B: RenderBackend, H: PlatformHost>(
        &mut self,
        backend: &mut B,
        host: &mut H,
        build: impl FnOnce(
            &mut PresentationBridge,
            FrameId,
            SurfaceInfo,
        ) -> Result<Option<RenderFrame>, Error>,
    ) -> Result<PresentationResult, Error> {
        let Some(draw) = self.next_draw() else {
            return Ok(PresentationResult::default());
        };
        let continuing = self.is_preparing();
        let mut candidate = if let Some(pending) = self.preparing.take() {
            pending
        } else {
            let frame = match draw {
                Draw::Current => {
                    self.frame = self
                        .frame
                        .checked_add(1)
                        .ok_or("frame identity exhausted")?;
                    let Some(frame) = build(&mut self.bridge, FrameId(self.frame), self.info)?
                    else {
                        self.demand.preparing();
                        return Ok(PresentationResult::default());
                    };
                    frame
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
                    frame.clone()
                }
            };
            PreparingFrame {
                frame,
                draw,
                invalidated: false,
                ready: false,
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
                    self.retain_preparation(candidate);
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
            self.retain_preparation(candidate);
            return Ok(PresentationResult::default());
        }
        if continuing && !matches!(result, Ok(PresentOutcome::PresentAccepted(_))) {
            backend.cancel_preparation(&candidate.frame);
        }
        let accepted = draw == Draw::Current
            && presentation_notice(
                &candidate.frame,
                self.info.surface_epoch,
                result.as_ref().copied(),
            )
            .is_some_and(|notice| self.bridge.resolve(notice) == NoticeResult::Accepted);
        match result {
            Ok(PresentOutcome::PresentAccepted(_) | PresentOutcome::Skipped(_)) => {
                candidate.settle(&mut self.demand, Ok(()));
                if accepted {
                    self.accepted_frame = Some(candidate.frame);
                }
                Ok(PresentationResult {
                    accepted,
                    refused: None,
                    pixels: None,
                })
            }
            Ok(PresentOutcome::SurfaceUnavailable) => Ok(PresentationResult::default()),
            Ok(PresentOutcome::Preparing) => unreachable!("continuation retained above"),
            Err(error) => {
                let kind = match error.kind() {
                    // Without an outstanding completion, waiting cannot make
                    // this pressure retryable. Retire the candidate and report it.
                    FailureKind::Pressure if !backend.has_pending() => FailureKind::Refused,
                    kind => kind,
                };
                if !matches!(kind, FailureKind::Pressure | FailureKind::Refused) {
                    return Err(Box::new(error));
                }
                candidate.settle(&mut self.demand, Err(kind));
                if kind == FailureKind::Refused
                    && draw == Draw::Current
                    && self.accepted_frame.is_some()
                {
                    self.demand.exposed();
                }
                Ok(PresentationResult {
                    accepted: false,
                    refused: Some(Box::new(error)),
                    pixels: None,
                })
            }
        }
    }
}
