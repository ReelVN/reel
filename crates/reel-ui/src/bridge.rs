// Copyright 2026 Reel contributors
// SPDX-License-Identifier: Apache-2.0

//! Geometry/input bridge and bounded candidate presentation acceptance.
//! An accepted candidate publishes its geometry and accessibility update together.
use crate::app::{
    GeometryError, GeometryLimits, InputGeometrySource, PresentedGeometryView, RenderRoot,
    VisualLayerPlan,
};
use crate::core::WindowEvent;
use crate::core::{Handled, PointerEvent, TextEvent, Widget, WidgetId, WidgetMut};
use crate::imaging::record::Scene;
use reel_core::budget::{BudgetCategory, BudgetPool, BudgetTicket, BudgetUsage, QueueLimits};
use reel_core::identity::{FrameId, SurfaceEpoch};
use std::sync::{
    Arc, OnceLock, Weak,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

/// Bounded candidate geometry and route storage.
#[derive(Clone, Copy, Debug)]
pub struct BridgeLimits {
    pub geometry: GeometryLimits,
    pub max_candidates: u32,
    /// Route arrays and pending identity registry, reserved before allocation.
    pub max_bridge_bytes: u64,
    /// Each distinct geometry storage keeps its maximum export reservation until
    /// the final view drops. Every candidate also retains its own identity charge.
    pub max_snapshot_bytes: u64,
}
/// Opaque identity minted for exactly one actual record operation.
#[derive(Clone, Debug)]
pub struct CandidateKey {
    frame: FrameId,
    epoch: SurfaceEpoch,
    // Exact acceptance identity and its key/view header reservation.
    identity: Arc<CandidateIdentity>,
}
impl PartialEq for CandidateKey {
    fn eq(&self, other: &Self) -> bool {
        self.frame == other.frame
            && self.epoch == other.epoch
            && Arc::ptr_eq(&self.identity, &other.identity)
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
        self.identity.cancelled.store(true, Ordering::Release);
    }
    pub(super) fn is_cancelled(&self) -> bool {
        self.identity.cancelled.load(Ordering::Acquire)
    }
}
#[derive(Debug)]
struct CandidateIdentity {
    cancelled: AtomicBool,
    // Keys and geometry retain accounting, but only guards retain eligibility.
    owners: AtomicUsize,
    geometry: OnceLock<Weak<PresentedGeometryView>>,
    _ticket: BudgetTicket,
}
#[derive(Debug)]
pub(crate) struct CandidateGuard {
    key: CandidateKey,
}
impl CandidateGuard {
    fn retain(key: &CandidateKey) -> Option<Self> {
        key.identity
            .owners
            .try_update(Ordering::AcqRel, Ordering::Acquire, |owners| {
                (!key.identity.cancelled.load(Ordering::Acquire) && owners != 0)
                    .then(|| owners.checked_add(1))
                    .flatten()
            })
            .ok()?;
        Some(Self { key: key.clone() })
    }
}
impl Clone for CandidateGuard {
    fn clone(&self) -> Self {
        // A live guard always has a nonzero count, including after explicit clear.
        self.key
            .identity
            .owners
            .try_update(Ordering::AcqRel, Ordering::Acquire, |owners| {
                owners.checked_add(1)
            })
            .expect("candidate guard count exhausted");
        Self {
            key: self.key.clone(),
        }
    }
}
impl Drop for CandidateGuard {
    fn drop(&mut self) {
        if self.key.identity.owners.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.key.identity.cancelled.store(true, Ordering::Release);
        }
    }
}
/// One real paint/geometry cycle, moved into the resumable compiler without flattening.
#[derive(Debug)]
pub struct RecordedSource {
    pub(crate) reusable: crate::frame::Buffer,
    pub(super) guard: CandidateGuard,
    pub(super) key: CandidateKey,
    pub(super) plan: VisualLayerPlan,
    pub(super) geometry: Arc<PresentedGeometryView>,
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
    /// Production FrameBuild never calls this.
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
        &self.geometry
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
    _retention: Option<AcceptedRetention>,
}
#[derive(Clone, Debug)]
struct AcceptedRetention {
    _guard: CandidateGuard,
    _geometry: Arc<PresentedGeometryView>,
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
        let retention = if matches!(outcome, PresentationOutcome::Accepted(_)) {
            // Upgrade geometry first so a concurrent final frame drop cannot
            // destroy it between acquiring eligibility and acquiring the view.
            key.identity
                .geometry
                .get()
                .and_then(Weak::upgrade)
                .and_then(|geometry| {
                    CandidateGuard::retain(&key).map(|guard| AcceptedRetention {
                        _guard: guard,
                        _geometry: geometry,
                    })
                })
        } else {
            None
        };
        Self {
            key,
            surface_epoch,
            outcome,
            _retention: retention,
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
    Geometry(GeometryError),
    SnapshotBudget,
    BridgeBudget,
    CandidateCapacity,
    FrameOrder,
}
#[derive(Debug)]
struct Pending {
    frame: FrameId,
    epoch: SurfaceEpoch,
    identity: Weak<CandidateIdentity>,
    geometry: Weak<PresentedGeometryView>,
    accessibility: Option<Box<crate::accesskit::TreeUpdate>>,
}
impl Pending {
    fn eligible(&self) -> bool {
        self.identity
            .upgrade()
            .is_some_and(|id| !id.cancelled.load(Ordering::Acquire))
    }
    fn matches(&self, key: &CandidateKey) -> bool {
        self.frame == key.frame
            && self.epoch == key.epoch
            && self.identity.ptr_eq(&Arc::downgrade(&key.identity))
    }
}
/// Owns the accepted input policy and exposes live widget edits and input dispatch.
pub struct PresentationBridge {
    pub(crate) reusable: crate::frame::Buffer,
    root: RenderRoot,
    epoch: SurfaceEpoch,
    last_issued: Option<FrameId>,
    unpublished_tree: Option<FrameId>,
    accepted: Option<(CandidateKey, Arc<PresentedGeometryView>)>,
    pending: Vec<Pending>,
    limits: BridgeLimits,
    snapshots: BudgetPool,
    route_depth: usize,
    registry_bytes: usize,
    _routes: BudgetTicket,
}
impl PresentationBridge {
    pub fn new(
        mut root: RenderRoot,
        epoch: SurfaceEpoch,
        limits: BridgeLimits,
    ) -> Result<Self, RecordError> {
        root.cancel_pointer_inputs();
        let route_bytes = root
            .planned_input_storage(0, None)
            .ok_or(RecordError::BridgeBudget)?;
        let storage_bytes = route_bytes
            .checked_add(
                (limits.max_candidates as usize)
                    .checked_mul(
                        size_of::<Pending>()
                            + size_of::<CandidateIdentity>()
                            + size_of::<PresentedGeometryView>()
                            + 4 * size_of::<usize>(),
                    )
                    .ok_or(RecordError::BridgeBudget)?,
            )
            .ok_or(RecordError::BridgeBudget)?;
        let storage = BudgetPool::new(
            BudgetCategory::Temporary,
            QueueLimits {
                max_requests: 1,
                max_bytes: limits.max_bridge_bytes,
            },
        );
        let ticket = storage
            .reserve(storage_bytes as u64)
            .map_err(|_| RecordError::BridgeBudget)?;
        root.set_input_geometry_source(InputGeometrySource::Presented(None));
        root.configure_input_path_storage(0);
        let snapshots = BudgetPool::new(
            BudgetCategory::Snapshot,
            QueueLimits {
                max_requests: limits.max_candidates.saturating_add(1).saturating_mul(2),
                max_bytes: limits.max_snapshot_bytes,
            },
        );
        Ok(Self {
            root,
            epoch,
            last_issued: None,
            unpublished_tree: None,
            accepted: None,
            reusable: Default::default(),
            pending: Vec::with_capacity(limits.max_candidates as usize),
            limits,
            snapshots,
            route_depth: 0,
            registry_bytes: storage_bytes - route_bytes,
            _routes: ticket,
        })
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
    pub fn handle_pointer_event(
        &mut self,
        event: PointerEvent,
    ) -> Result<Handled, InputBudgetExceeded> {
        let planned = self
            .root
            .planned_input_storage(self.route_depth, Some(&event))
            .and_then(|bytes| bytes.checked_add(self.registry_bytes))
            .ok_or(InputBudgetExceeded)?;
        self._routes
            .resize(planned as u64)
            .map_err(|_| InputBudgetExceeded)?;
        let handled = self.root.handle_pointer_event(event);
        self.release_pointer_storage();
        Ok(handled)
    }
    fn release_pointer_storage(&mut self) {
        let actual = self.root.input_path_storage_bytes() + self.registry_bytes;
        self._routes
            .resize(actual as u64)
            .expect("already reserved pointer storage");
    }
    /// Cancel all device/contact ownership, for example when suspending a host.
    pub fn cancel_pointer_inputs(&mut self) {
        self.root.cancel_pointer_inputs();
        self.release_pointer_storage();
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
    pub fn set_input_gates(&mut self, roots: &[WidgetId]) -> Result<(), InputBudgetExceeded> {
        if self.root.global_state.input_gates.as_ref() == roots {
            return Ok(());
        }
        // Include the overlap while replacing the previous root array.
        let planned = self
            .root
            .input_path_storage_bytes()
            .checked_add(self.registry_bytes)
            .and_then(|bytes| bytes.checked_add(std::mem::size_of_val(roots)))
            .ok_or(InputBudgetExceeded)?;
        self._routes
            .resize(planned as u64)
            .map_err(|_| InputBudgetExceeded)?;
        self.root.set_input_gates(roots);
        self.release_pointer_storage();
        Ok(())
    }
    /// Text input follows accepted geometry; loss of focus also cancels pointer capture.
    pub fn handle_text_event(&mut self, event: TextEvent) -> Handled {
        let handled = self.root.handle_text_event(event);
        self.release_pointer_storage();
        handled
    }
    /// Accessibility actions obey the same accepted geometry and modal scope.
    pub fn handle_access_event(&mut self, event: crate::accesskit::ActionRequest) -> Handled {
        let handled = self.root.handle_access_event(event);
        self.release_pointer_storage();
        handled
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
    /// Charged route/registry storage, separate from snapshot leases.
    pub fn routing_storage_bytes(&self) -> u64 {
        self._routes.bytes()
    }
    pub fn snapshot_usage(&self) -> BudgetUsage {
        self.snapshots.usage()
    }
    /// Inspect composed candidate layout without minting a presentation request,
    /// painting, or replacing accepted input geometry. The same snapshot budget applies.
    pub fn layout_geometry(&self) -> Result<PresentedGeometryView, RecordError> {
        let reservation = self
            .snapshots
            .reserve(self.limits.geometry.max_bytes as u64)
            .map_err(|_| RecordError::SnapshotBudget)?;
        self.root
            .capture_presented_geometry(self.limits.geometry)
            .map(|view| view.with_retention_guard(Arc::new(reservation)))
            .map_err(RecordError::Geometry)
    }
    pub fn pending_count(&self) -> usize {
        self.pending.iter().filter(|p| p.eligible()).count()
    }
    /// Read geometry only when this exact recorded candidate is the accepted frame.
    pub fn accepted_geometry(&self, key: &CandidateKey) -> Option<&PresentedGeometryView> {
        let (accepted, geometry) = self.accepted.as_ref()?;
        Arc::ptr_eq(&accepted.identity, &key.identity).then_some(geometry)
    }
    pub fn accepted_key(&self) -> Option<&CandidateKey> {
        self.accepted.as_ref().map(|(key, _)| key)
    }
    pub fn record(&mut self, frame: FrameId) -> Result<RecordedSource, RecordError> {
        self.pending.retain(Pending::eligible);
        if self.last_issued.is_some_and(|id| frame <= id) {
            return Err(RecordError::FrameOrder);
        }
        if self.pending.len() >= self.limits.max_candidates as usize {
            return Err(RecordError::CandidateCapacity);
        }
        // Redraw consumes dirty access nodes. A second candidate must stand
        // alone if its predecessor is dropped, refused or still in flight.
        if self.unpublished_tree.is_some() {
            self.root.request_access_all();
        }
        let (plan, accessibility) = self.root.redraw();
        self.unpublished_tree = accessibility.as_ref().map(|_| frame);
        let cached = self
            .root
            .cached_presented_geometry(self.limits.geometry)
            .map_err(RecordError::Geometry)?;
        // Immutable geometry and candidate eligibility have separate lifetimes.
        // Reused storage keeps one export reservation across all of its views.
        let overhead = (size_of::<CandidateIdentity>()
            + size_of::<CandidateKey>()
            + size_of::<PresentedGeometryView>()
            + 4 * size_of::<usize>()) as u64;
        let reservation = self
            .snapshots
            .reserve(overhead)
            .map_err(|_| RecordError::SnapshotBudget)?;
        let storage_ticket = if cached
            .as_ref()
            .is_some_and(PresentedGeometryView::storage_is_accounted)
        {
            None
        } else {
            Some(
                self.snapshots
                    .reserve(
                        (self.limits.geometry.max_bytes as u64)
                            .checked_add(
                                (size_of::<BudgetTicket>() + 2 * size_of::<usize>()) as u64,
                            )
                            .ok_or(RecordError::SnapshotBudget)?,
                    )
                    .map_err(|_| RecordError::SnapshotBudget)?,
            )
        };
        let geometry = match cached {
            Some(geometry) => geometry,
            None => self
                .root
                .capture_presented_geometry(self.limits.geometry)
                .map_err(RecordError::Geometry)?,
        };
        if let Some(ticket) = storage_ticket {
            geometry.account_storage(Arc::new(ticket));
        }
        if geometry.max_depth() > self.route_depth {
            let route_bytes = self
                .root
                .planned_input_storage(geometry.max_depth(), None)
                .and_then(|bytes| bytes.checked_add(self.registry_bytes))
                .ok_or(RecordError::BridgeBudget)?;
            self._routes
                .resize(route_bytes as u64)
                .map_err(|_| RecordError::BridgeBudget)?;
            self.root.configure_input_path_storage(geometry.max_depth());
            self.route_depth = geometry.max_depth();
        }
        let lease = Arc::new(CandidateIdentity {
            cancelled: AtomicBool::new(false),
            owners: AtomicUsize::new(1),
            geometry: OnceLock::new(),
            _ticket: reservation,
        });
        let geometry = Arc::new(geometry.with_retention_guard(lease.clone()));
        lease
            .geometry
            .set(Arc::downgrade(&geometry))
            .expect("new candidate geometry");
        let key = CandidateKey {
            frame,
            epoch: self.epoch,
            identity: lease,
        };
        self.pending.push(Pending {
            frame,
            epoch: self.epoch,
            identity: Arc::downgrade(&key.identity),
            geometry: Arc::downgrade(&geometry),
            accessibility: accessibility.map(Box::new),
        });
        self.last_issued = Some(frame);
        Ok(RecordedSource {
            reusable: std::mem::take(&mut self.reusable),
            guard: CandidateGuard { key: key.clone() },
            key,
            plan,
            geometry,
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
        let Some(index) = self.pending.iter().position(|p| p.matches(&notice.key)) else {
            return NoticeResult::StaleOrForeign;
        };
        let candidate = self.pending.remove(index);
        if !candidate.eligible() {
            return NoticeResult::StaleOrForeign;
        }
        if !matches!(notice.outcome, PresentationOutcome::Accepted(_)) {
            notice.key.identity.cancelled.store(true, Ordering::Release);
            return NoticeResult::NotPresented;
        }
        if self
            .accepted
            .as_ref()
            .is_some_and(|(key, _)| key.frame >= candidate.frame)
        {
            return NoticeResult::StaleOrForeign;
        }
        let Some(geometry) = candidate.geometry.upgrade() else {
            return NoticeResult::StaleOrForeign;
        };
        self.root
            .set_input_geometry_source(InputGeometrySource::Presented(Some(geometry.clone())));
        self.accepted = Some((notice.key, geometry));
        if let Some(update) = candidate.accessibility {
            if self.unpublished_tree == Some(candidate.frame) {
                self.unpublished_tree = None;
            }
            self.root
                .emit_signal(crate::app::RenderRootSignal::Accessibility(update));
        }
        NoticeResult::Accepted
    }
    /// Clear accepted input and pending identities; outstanding renderer leases stay charged.
    pub fn clear(&mut self) {
        self.cancel_pointer_inputs();
        self.root
            .set_input_geometry_source(InputGeometrySource::Presented(None));
        self.accepted = None;
        self.reusable = Default::default();
        for pending in &self.pending {
            if let Some(id) = pending.identity.upgrade() {
                id.cancelled.store(true, Ordering::Release);
            }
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

/// A new contact would exceed the bridge's route storage budget.
/// The event has not been dispatched and existing captures remain unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InputBudgetExceeded;
impl std::fmt::Display for InputBudgetExceeded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("pointer input exceeds the presentation bridge storage budget")
    }
}
impl std::error::Error for InputBudgetExceeded {}
