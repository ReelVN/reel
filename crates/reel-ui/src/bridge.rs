// Copyright 2026 Reel contributors
// SPDX-License-Identifier: Apache-2.0

//! Geometry/input bridge and bounded candidate presentation acceptance.
//! An accepted candidate publishes its geometry and accessibility update together.
use crate::app::{InputGeometrySource, PresentedGeometryView, RenderRoot, VisualLayerPlan};
use crate::core::WindowEvent;
use crate::core::{Handled, PointerEvent, TextEvent, Widget, WidgetId, WidgetMut};
use crate::imaging::record::Scene;
use reel_core::identity::{FrameId, SurfaceEpoch};
use std::sync::{
    Arc, OnceLock, Weak,
    atomic::{AtomicBool, Ordering},
};

/// Opaque identity minted for exactly one actual record operation.
#[derive(Clone, Debug)]
pub struct CandidateKey {
    frame: FrameId,
    epoch: SurfaceEpoch,
    identity: Weak<Candidate>,
}
impl PartialEq for CandidateKey {
    fn eq(&self, other: &Self) -> bool {
        self.frame == other.frame
            && self.epoch == other.epoch
            && self.identity.ptr_eq(&other.identity)
    }
}
impl Eq for CandidateKey {}
impl CandidateKey {
    pub fn frame_id(&self) -> FrameId {
        self.frame
    }
    pub fn surface_epoch(&self) -> SurfaceEpoch {
        self.epoch
    }
    pub(super) fn cancel(&self) {
        if let Some(candidate) = self.identity.upgrade() {
            candidate.cancelled.store(true, Ordering::Release);
        }
    }
    pub(super) fn is_cancelled(&self) -> bool {
        self.identity
            .upgrade()
            .is_none_or(|candidate| candidate.cancelled.load(Ordering::Acquire))
    }
}
#[derive(Debug)]
pub(crate) struct Candidate {
    cancelled: AtomicBool,
    pub(crate) geometry: Arc<PresentedGeometryView>,
}
/// One paint and geometry cycle, consumed by the live frame compiler.
#[derive(Debug)]
pub struct RecordedSource {
    pub(crate) reusable: crate::frame::Buffer,
    pub(crate) fragment_cache: Arc<std::sync::Mutex<crate::frame::CompiledFragmentCache>>,
    pub(super) candidate: Arc<Candidate>,
    pub(super) key: CandidateKey,
    pub(super) plan: VisualLayerPlan,
    reference_scene: OnceLock<Result<Scene, crate::frame::BuildError>>,
}
impl RecordedSource {
    pub fn key(&self) -> CandidateKey {
        self.key.clone()
    }
    pub fn plan(&self) -> &VisualLayerPlan {
        &self.plan
    }
    /// Explicit CPU reference; returns UnsupportedRecord for resource draws and
    /// blend modes Imaging cannot express.
    /// The frame compiler never calls this.
    pub fn scene(&self) -> Result<&Scene, crate::frame::BuildError> {
        self.reference_scene
            .get_or_init(|| {
                let mut scene = Scene::new();
                self.plan.replay_into(&mut scene)?;
                Ok(scene)
            })
            .as_ref()
            .map_err(|error| *error)
    }
    pub fn geometry(&self) -> &PresentedGeometryView {
        &self.candidate.geometry
    }
}
/// Renderer outcomes translated by a coordinator, without a render/player dependency.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresentationOutcome {
    Accepted(FrameId),
    Skipped,
    SurfaceUnavailable,
    Error,
}
#[derive(Clone, Debug)]
pub struct PresentationNotice {
    key: CandidateKey,
    surface_epoch: SurfaceEpoch,
    outcome: PresentationOutcome,
    candidate: Option<Arc<Candidate>>,
}
impl PresentationNotice {
    pub fn key(&self) -> &CandidateKey {
        &self.key
    }
    pub fn surface_epoch(&self) -> SurfaceEpoch {
        self.surface_epoch
    }
    pub fn outcome(&self) -> PresentationOutcome {
        self.outcome
    }
    /// An Accepted notice owns eligibility and matching geometry independently
    /// of the frame or GPU submission. An already cancelled key cannot revive it.
    pub fn new(
        key: CandidateKey,
        surface_epoch: SurfaceEpoch,
        outcome: PresentationOutcome,
    ) -> Self {
        let candidate = match outcome {
            PresentationOutcome::Accepted(_) => key.identity.upgrade(),
            _ => None,
        };
        Self {
            key,
            surface_epoch,
            outcome,
            candidate,
        }
    }
}
/// Whether an exact candidate was resolved, installed, or ignored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoticeResult {
    Accepted,
    NotPresented,
    StaleOrForeign,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordError {
    CandidateCapacity,
    FrameOrder,
}
#[derive(Debug)]
struct Pending {
    key: CandidateKey,
    accessibility: Option<Box<crate::accesskit::TreeUpdate>>,
}
impl Pending {
    fn eligible(&self) -> bool {
        !self.key.is_cancelled()
    }
}
/// Owns the accepted input policy and exposes live widget edits and input dispatch.
pub struct PresentationBridge {
    pub(crate) reusable: crate::frame::Buffer,
    fragment_cache: Arc<std::sync::Mutex<crate::frame::CompiledFragmentCache>>,
    last_geometry: Option<(u64, Arc<PresentedGeometryView>)>,
    root: RenderRoot,
    epoch: SurfaceEpoch,
    last_issued: Option<FrameId>,
    unpublished_tree: Option<FrameId>,
    accepted: Option<(CandidateKey, Arc<PresentedGeometryView>)>,
    pending: Vec<Pending>,
    max_candidates: usize,
    route_depth: usize,
}
impl PresentationBridge {
    /// Create a bridge with room for at most `max_candidates` pending submissions.
    pub fn new(mut root: RenderRoot, epoch: SurfaceEpoch, max_candidates: u32) -> Self {
        root.cancel_pointer_inputs();
        root.set_input_geometry_source(InputGeometrySource::Presented(None));
        root.configure_input_path_storage(0);
        Self {
            root,
            epoch,
            last_issued: None,
            unpublished_tree: None,
            accepted: None,
            reusable: Default::default(),
            fragment_cache: Default::default(),
            last_geometry: None,
            pending: Vec::new(),
            max_candidates: max_candidates as usize,
            route_depth: 0,
        }
    }
    pub fn root(&self) -> &RenderRoot {
        &self.root
    }
    pub fn set_default_fonts(&mut self, data: &[crate::peniko::Blob<u8>]) -> bool {
        self.root.set_default_fonts(data)
    }
    /// Ordinary widget mutations receive explicit Live contexts.
    pub fn edit_widget<R>(
        &mut self,
        id: WidgetId,
        edit: impl FnOnce(WidgetMut<'_, dyn Widget>) -> R,
    ) -> R {
        self.root.edit_widget(id, edit)
    }
    /// Dispatch one event through a fixed accepted view.
    pub fn handle_pointer_event(&mut self, event: PointerEvent) -> Handled {
        self.root.handle_pointer_event(event)
    }
    /// Cancel all device/contact ownership, for example when suspending a host.
    pub fn cancel_pointer_inputs(&mut self) {
        self.root.cancel_pointer_inputs();
    }
    /// Target for unclaimed focused input, such as a story's dialogue surface.
    pub fn set_focus_fallback(&mut self, target: Option<WidgetId>) -> bool {
        self.root.set_focus_fallback(target)
    }
    /// Restore focus through the root's scope and eligibility checks.
    /// Activation continues to use the accepted presentation geometry.
    pub fn focus_on(&mut self, target: Option<WidgetId>) -> bool {
        self.root.focus_on(target)
    }
    /// Apply explicit focus only to a visible, enabled, focusable control in the
    /// accepted input/modal scope. A declined request preserves the existing focus.
    /// The visibility policy is evaluated when this handoff is applied.
    pub fn request_focus(
        &mut self,
        target: WidgetId,
        visibility: crate::input::FocusVisibility,
    ) -> bool {
        self.root.request_focus(target, visibility)
    }
    /// Clear author navigation focus within the owner's accepted input scope.
    pub fn clear_focus(&mut self, owner: WidgetId) -> bool {
        self.root.clear_focus(owner)
    }
    /// Pause input without applying disabled styles or changing widget properties.
    pub fn set_input_gates(&mut self, roots: &[WidgetId]) {
        if self.root.global_state.input_gates.as_ref() != roots {
            self.root.set_input_gates(roots);
        }
    }
    /// Text input follows accepted geometry; loss of focus also cancels pointer capture.
    pub fn handle_text_event(&mut self, event: TextEvent) -> Handled {
        self.root.handle_text_event(event)
    }
    /// Accessibility actions obey the same accepted geometry and modal scope.
    pub fn handle_access_event(&mut self, event: crate::accesskit::ActionRequest) -> Handled {
        self.root.handle_access_event(event)
    }
    /// Platform lifecycle/resize commands also work before the first accepted frame.
    pub fn handle_window_event(&mut self, event: WindowEvent) -> Handled {
        if matches!(event, WindowEvent::DisableAccessTree) {
            self.unpublished_tree = None;
            for candidate in &mut self.pending {
                candidate.accessibility = None;
            }
        }
        self.root.handle_window_event(event)
    }
    /// Read composed layout without minting a candidate or changing accepted input.
    pub fn layout_geometry(&self) -> PresentedGeometryView {
        self.root.capture_presented_geometry()
    }
    pub fn pending_count(&self) -> usize {
        self.pending.iter().filter(|p| p.eligible()).count()
    }
    /// Read geometry only when this exact recorded candidate is the accepted frame.
    pub fn accepted_geometry(&self, key: &CandidateKey) -> Option<&PresentedGeometryView> {
        let (accepted, geometry) = self.accepted.as_ref()?;
        (accepted == key).then_some(geometry)
    }
    pub fn accepted_key(&self) -> Option<&CandidateKey> {
        self.accepted.as_ref().map(|(key, _)| key)
    }
    pub fn record(&mut self, frame: FrameId) -> Result<RecordedSource, RecordError> {
        self.pending.retain(Pending::eligible);
        if self.last_issued.is_some_and(|id| frame <= id) {
            return Err(RecordError::FrameOrder);
        }
        if self.pending.len() >= self.max_candidates {
            return Err(RecordError::CandidateCapacity);
        }
        // Redraw consumes dirty access nodes. A second candidate must stand
        // alone if its predecessor is dropped, refused or still in flight.
        if self.unpublished_tree.is_some() {
            self.root.request_access_all();
        }
        let (plan, accessibility) = self.root.redraw();
        self.unpublished_tree = accessibility.as_ref().map(|_| frame);
        let revision = self.root.geometry_revision();
        let geometry = match &self.last_geometry {
            Some((cached_rev, cached_view)) if *cached_rev == revision => cached_view.clone(),
            _ => {
                let view = Arc::new(self.root.capture_presented_geometry());
                self.last_geometry = Some((revision, view.clone()));
                view
            }
        };
        if geometry.max_depth() > self.route_depth {
            self.root.configure_input_path_storage(geometry.max_depth());
            self.route_depth = geometry.max_depth();
        }
        let candidate = Arc::new(Candidate {
            cancelled: AtomicBool::new(false),
            geometry,
        });
        let key = CandidateKey {
            frame,
            epoch: self.epoch,
            identity: Arc::downgrade(&candidate),
        };
        self.pending.push(Pending {
            key: key.clone(),
            accessibility: accessibility.map(Box::new),
        });
        self.last_issued = Some(frame);
        Ok(RecordedSource {
            reusable: std::mem::take(&mut self.reusable),
            fragment_cache: self.fragment_cache.clone(),
            candidate,
            key,
            plan,
            reference_scene: OnceLock::new(),
        })
    }
    pub fn resolve(&mut self, notice: PresentationNotice) -> NoticeResult {
        if notice.key.epoch != self.epoch || notice.surface_epoch != self.epoch {
            return NoticeResult::StaleOrForeign;
        }
        if let PresentationOutcome::Accepted(frame) = notice.outcome
            && frame != notice.key.frame
        {
            return NoticeResult::StaleOrForeign;
        }
        let Some(index) = self.pending.iter().position(|p| p.key == notice.key) else {
            return NoticeResult::StaleOrForeign;
        };
        let candidate = self.pending.remove(index);
        if !candidate.eligible() {
            return NoticeResult::StaleOrForeign;
        }
        if !matches!(notice.outcome, PresentationOutcome::Accepted(_)) {
            notice.key.cancel();
            return NoticeResult::NotPresented;
        }
        if self
            .accepted
            .as_ref()
            .is_some_and(|(key, _)| key.frame >= candidate.key.frame)
        {
            return NoticeResult::StaleOrForeign;
        }
        let Some(accepted) = notice.candidate else {
            return NoticeResult::StaleOrForeign;
        };
        let geometry = accepted.geometry.clone();
        self.root
            .set_input_geometry_source(InputGeometrySource::Presented(Some(geometry.clone())));
        self.accepted = Some((notice.key, geometry));
        if let Some(update) = candidate.accessibility {
            if self.unpublished_tree == Some(candidate.key.frame) {
                self.unpublished_tree = None;
            }
            self.root
                .emit_signal(crate::app::RenderRootSignal::Accessibility(update));
        }
        NoticeResult::Accepted
    }
    /// Clear the accepted input view and cancel all pending submissions.
    pub fn clear(&mut self) {
        self.cancel_pointer_inputs();
        self.root
            .set_input_geometry_source(InputGeometrySource::Presented(None));
        self.accepted = None;
        self.reusable = Default::default();
        for pending in &self.pending {
            pending.key.cancel();
        }
        self.pending.clear();
        self.unpublished_tree = None;
        self.root.request_access_all();
    }
    /// A new surface must use a strictly newer epoch. Old exits finish before releasing the view.
    pub fn replace_surface(&mut self, epoch: SurfaceEpoch) -> bool {
        if epoch <= self.epoch {
            return false;
        }
        self.clear();
        self.epoch = epoch;
        true
    }
}
