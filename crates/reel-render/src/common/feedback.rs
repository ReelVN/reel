//! Submitted, transient previous-frame pixels. Preparing or capturing is read-only.
use super::GpuError;
use reel_core::budget::{BudgetPool, BudgetTicket};
use reel_ui::{
    core::WidgetId,
    frame::{FeedbackSnapshot, FrameDrawing, FrameFeedback},
};
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicUsize, Ordering},
};
#[cfg(test)]
mod tests;

pub(crate) fn contains(commands: &[reel_ui::frame::FrameCommand]) -> bool {
    commands.iter().any(|command| {
        matches!(
            &command.op, reel_ui::frame::FrameOp::PushGroup(group) if group.feedback.is_some()
        )
    })
}

fn intersects_exclusions(drawing: &FrameDrawing, start: usize, end: usize) -> bool {
    let ranges = drawing.capture_exclusions();
    start < end
        && ranges
            .get(ranges.partition_point(|range| range.end <= start))
            .is_some_and(|range| range.start < end)
}

/// Tracks excluded pixels through nested replay scopes and transition streams.
/// Comparing checkpoints lets inner scopes report their result to every owner
/// that started before them without scanning the whole scope stack.
#[derive(Default)]
pub(crate) struct CaptureProvenance(usize);
impl CaptureProvenance {
    pub(crate) fn mark(&mut self, excluded: bool) {
        self.0 += usize::from(excluded);
    }

    pub(crate) fn checkpoint(&self) -> usize {
        self.0
    }

    pub(crate) fn excluded_since(&self, checkpoint: usize) -> bool {
        self.0 != checkpoint
    }

    pub(crate) fn source_excluded(
        &self,
        checkpoint: usize,
        drawing: &FrameDrawing,
        commands: Option<(usize, usize)>,
    ) -> bool {
        self.excluded_since(checkpoint)
            || commands.is_some_and(|(start, end)| intersects_exclusions(drawing, start, end))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Live,
    Retained,
    Capture,
}

/// The parent raster is stable across the feedback node's own motion. Local
/// layout resizing and the actual parent pixel grid start a fresh history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Grid {
    pub size: [u32; 2],
    pub storage: [u32; 2],
    pub quality: [u32; 2],
    pub bounds: [u64; 4],
    pub parent: [u64; 6],
}
impl Grid {
    /// Rebase completed pixels into a retained subtree or another readback size.
    pub(crate) fn parent_to_source(self, source: Self) -> reel_ui::kurbo::Affine {
        let target = reel_ui::kurbo::Affine::new(self.parent.map(f64::from_bits));
        if target.determinant() == 0. {
            reel_ui::kurbo::Affine::scale(0.)
        } else {
            reel_ui::kurbo::Affine::new(source.parent.map(f64::from_bits)) * target.inverse()
        }
    }
    pub(crate) fn new(
        feedback: &FrameFeedback,
        size: [u32; 2],
        storage: [u32; 2],
        quality: [u32; 2],
        parent: reel_ui::kurbo::Affine,
    ) -> Self {
        let b = feedback.bounds;
        Self {
            size,
            storage,
            quality,
            bounds: [b.x0, b.y0, b.x1, b.y1].map(f64::to_bits),
            parent: parent.as_coeffs().map(f64::to_bits),
        }
    }
}
#[derive(Clone)]
struct Key {
    owner: WidgetId,
    generation: u64,
    lifetime: Weak<()>,
}
impl Key {
    fn matches(&self, other: &Self) -> bool {
        self.owner == other.owner
            && self.generation == other.generation
            && Weak::ptr_eq(&self.lifetime, &other.lifetime)
    }
    fn live(&self) -> bool {
        self.lifetime.strong_count() != 0
    }
}
struct Entry<T> {
    key: Key,
    grid: Grid,
    tick: u64,
    revision: u64,
    baseline: Option<T>,
    baseline_excluded: bool,
    current: T,
    capture_excluded: bool,
    snapshot: Option<Weak<FeedbackSnapshot>>,
    frozen: bool,
    _metadata: BudgetTicket,
}
impl<T> Entry<T> {
    fn retained(&self) -> bool {
        self.snapshot
            .as_ref()
            .and_then(Weak::upgrade)
            .is_some_and(|sample| sample.is_retained())
    }
}
pub(crate) struct Cache<T> {
    entries: Mutex<Entries<T>>,
}
struct Entries<T> {
    values: Vec<Entry<T>>,
    storage: Option<BudgetTicket>,
    slots: Option<Arc<Slots>>,
    epoch: u64,
}
struct Slots {
    count: AtomicUsize,
    _metadata: BudgetTicket,
}
struct Slot(Arc<Slots>);
impl Drop for Slot {
    fn drop(&mut self) {
        self.0.count.fetch_sub(1, Ordering::Relaxed);
    }
}
impl<T> Entries<T> {
    fn prune(&mut self) {
        self.values.retain_mut(|e| {
            if !e.frozen && !e.key.live() && e.retained() {
                e.frozen = true;
                e.baseline = None;
            }
            if e.frozen { e.retained() } else { e.key.live() }
        });
        if self.values.is_empty()
            && self
                .slots
                .as_ref()
                .is_none_or(|s| s.count.load(Ordering::Relaxed) == 0)
        {
            self.values = Vec::new();
            self.storage = None;
            self.slots = None;
        }
    }
    fn reserve_slot(&mut self, pool: &BudgetPool) -> Result<Slot, GpuError> {
        let pressure = |bytes| GpuError::Pressure {
            domain: "feedback metadata",
            requested: bytes,
            available: pool.available_bytes(),
        };
        if self.slots.is_none() {
            let bytes = (size_of::<Slots>() + 2 * size_of::<usize>()) as u64;
            let metadata = pool.reserve(bytes).map_err(|_| pressure(bytes))?;
            self.slots = Some(Arc::new(Slots {
                count: AtomicUsize::new(0),
                _metadata: metadata,
            }));
        }
        let slots = self.slots.as_ref().unwrap().clone();
        let pending = slots.count.fetch_add(1, Ordering::Relaxed) + 1;
        let slot = Slot(slots);
        let count = self
            .values
            .len()
            .checked_add(pending)
            .ok_or(GpuError::InvalidSize)?;
        if count > self.values.capacity() {
            let capacity = count.max(self.values.capacity().saturating_mul(2));
            let bytes = (capacity as u64)
                .checked_mul(size_of::<Entry<T>>() as u64)
                .ok_or(GpuError::InvalidSize)?;
            let old = (self.values.capacity() * size_of::<Entry<T>>()) as u64;
            if self.storage.is_none() {
                self.storage = Some(pool.reserve(0).map_err(|_| pressure(bytes))?);
            }
            let storage = self.storage.as_mut().unwrap();
            // Account for relocation's old/new overlap before allocator growth.
            storage
                .resize(old.checked_add(bytes).ok_or(GpuError::InvalidSize)?)
                .map_err(|_| pressure(bytes))?;
            if self
                .values
                .try_reserve_exact(capacity - self.values.len())
                .is_err()
            {
                storage.resize(old).expect("shrinking budget reservation");
                return Err(pressure(bytes));
            }
            storage
                .resize((self.values.capacity() * size_of::<Entry<T>>()) as u64)
                .map_err(|_| pressure(bytes))?;
        }
        Ok(slot)
    }
}
impl<T> Default for Cache<T> {
    fn default() -> Self {
        Self {
            entries: Mutex::new(Entries {
                values: Vec::new(),
                storage: None,
                slots: None,
                epoch: 0,
            }),
        }
    }
}
/// A preparation pins precisely the baseline it sampled. Its reservation also
/// covers insertion/growth before any new texture is allocated.
pub(crate) struct Request<T> {
    key: Key,
    grid: Grid,
    tick: u64,
    observed: Option<u64>,
    epoch: u64,
    _slot: Option<Slot>,
    pub baseline: Option<T>,
    /// Exact completed pixels for read-only replay; never another sample's output.
    pub completed: Option<(T, Grid)>,
    /// Capture exclusion inherited from the exact sample or sampled baseline.
    pub capture_excluded: bool,
    snapshot: Option<Weak<FeedbackSnapshot>>,
    metadata: BudgetTicket,
}
pub(crate) struct Pending<T> {
    request: Request<T>,
    output: T,
    capture_excluded: bool,
}
impl<T> Request<T> {
    pub(crate) fn finish(self, output: T, source_excluded: bool) -> Pending<T> {
        let capture_excluded = self.capture_excluded || source_excluded;
        Pending {
            request: self,
            output,
            capture_excluded,
        }
    }
}
impl<T: Clone> Cache<T> {
    /// Surface changes reset accumulation without invalidating outstanding frames.
    pub(crate) fn reset_live(&self) {
        let mut entries = self.entries.lock().unwrap();
        entries.values.retain_mut(|entry| {
            if !entry.retained() {
                return false;
            }
            entry.frozen = true;
            entry.baseline = None;
            true
        });
        entries.epoch = entries.epoch.wrapping_add(1);
        entries.prune();
    }

    pub(crate) fn clear(&self) {
        let mut entries = self.entries.lock().unwrap();
        entries.values.clear();
        entries.epoch = entries.epoch.wrapping_add(1);
        entries.prune();
    }
    pub(crate) fn prune(&self) {
        self.entries.lock().unwrap().prune();
    }
    /// These mandatory targets are already resident, not additional scratch to
    /// preallocate. Subtract them from quality admission before planning scratch.
    #[cfg(test)]
    pub(crate) fn resident_bytes(
        &self,
        mut cost: impl FnMut(&T, Grid) -> Result<u64, GpuError>,
    ) -> Result<u64, GpuError> {
        let mut entries = self.entries.lock().unwrap();
        entries.prune();
        entries.values.iter().try_fold(0u64, |sum, e| {
            let current = cost(&e.current, e.grid)?;
            let baseline = e.baseline.as_ref().map_or(Ok(0), |t| cost(t, e.grid))?;
            sum.checked_add(current)
                .and_then(|n| n.checked_add(baseline))
                .ok_or(GpuError::InvalidSize)
        })
    }

    /// Shared frozen/current leases may point at the same physical allocation.
    /// Account it once, admitting the temporary identity index before allocation.
    pub(crate) fn resident_bytes_unique(
        &self,
        pool: &BudgetPool,
        mut identity: impl FnMut(&T) -> usize,
        mut cost: impl FnMut(&T, Grid) -> Result<u64, GpuError>,
    ) -> Result<u64, GpuError> {
        let mut entries = self.entries.lock().unwrap();
        entries.prune();
        if entries.values.is_empty() {
            return Ok(0);
        }
        let bytes = (entries.values.len() as u64)
            .checked_mul(2 * 512)
            .ok_or(GpuError::InvalidSize)?;
        let _index = pool.reserve(bytes).map_err(|_| GpuError::Pressure {
            domain: "feedback metadata",
            requested: bytes,
            available: pool.available_bytes(),
        })?;
        let mut seen = std::collections::BTreeSet::new();
        let mut total = 0u64;
        for entry in &entries.values {
            for target in std::iter::once(&entry.current).chain(entry.baseline.iter()) {
                if seen.insert(identity(target)) {
                    total = total
                        .checked_add(cost(target, entry.grid)?)
                        .ok_or(GpuError::InvalidSize)?;
                }
            }
        }
        Ok(total)
    }
    #[cfg(test)]
    pub(crate) fn begin(
        &self,
        owner: WidgetId,
        feedback: &FrameFeedback,
        grid: Grid,
        pool: &BudgetPool,
    ) -> Result<Request<T>, GpuError> {
        self.begin_sample(owner, feedback, grid, None, Mode::Live, pool)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "one feedback sample and its explicit read-only drawing identity"
    )]
    pub(crate) fn begin_frame(
        &self,
        owner: WidgetId,
        feedback: &FrameFeedback,
        grid: Grid,
        drawing: &FrameDrawing,
        mode: Mode,
        pool: &BudgetPool,
    ) -> Result<Request<T>, GpuError> {
        self.begin_sample(
            owner,
            feedback,
            grid,
            drawing.feedback_snapshot(owner),
            mode,
            pool,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "shared live and retained feedback admission"
    )]
    fn begin_sample(
        &self,
        owner: WidgetId,
        feedback: &FrameFeedback,
        grid: Grid,
        snapshot: Option<&Arc<FeedbackSnapshot>>,
        mode: Mode,
        pool: &BudgetPool,
    ) -> Result<Request<T>, GpuError> {
        let bytes = (2 * size_of::<Entry<T>>() + size_of::<Pending<T>>()) as u64;
        let metadata = pool.reserve(bytes).map_err(|_| GpuError::Pressure {
            domain: "feedback metadata",
            requested: bytes,
            available: pool.available_bytes(),
        })?;
        let key = Key {
            owner,
            generation: feedback.generation,
            lifetime: feedback.lifetime.clone(),
        };
        let mut entries = self.entries.lock().unwrap();
        entries.prune();
        let read_only = mode != Mode::Live;
        let completed = snapshot.and_then(|sample| {
            let sample = Arc::downgrade(sample);
            entries.values.iter().rev().find(|e| {
                e.key.matches(&key)
                    && (read_only || e.grid == grid)
                    && e.snapshot
                        .as_ref()
                        .is_some_and(|prior| Weak::ptr_eq(prior, &sample))
            })
        });
        if read_only && snapshot.is_some() && completed.is_none() {
            if !snapshot.is_some_and(|sample| sample.was_submitted()) {
                return Err(GpuError::Preparing);
            }
            if mode == Mode::Capture {
                return Err(GpuError::Readback(
                    "feedback sample is no longer available".into(),
                ));
            }
            // A retired device cannot supply the exact old sample. Rebuild
            // the on-screen transition from its recorded current subtree.
        }
        let previous = entries
            .values
            .iter()
            .find(|e| !e.frozen && e.key.matches(&key));
        if !read_only
            && snapshot.is_some()
            && previous.is_some_and(|e| feedback.tick < e.tick)
            && completed.is_none()
        {
            return Err(GpuError::Preparing);
        }
        if !read_only && completed.is_none() && previous.is_some_and(|e| e.revision == u64::MAX) {
            return Err(GpuError::IdentityExhausted);
        }
        let observed = previous.map(|e| e.revision);
        let (baseline, baseline_excluded) = previous
            .filter(|e| !read_only && completed.is_none() && e.grid == grid)
            .map_or((None, false), |e| {
                if feedback.tick == e.tick {
                    (e.baseline.clone(), e.baseline_excluded)
                } else if feedback.tick > e.tick {
                    (Some(e.current.clone()), e.capture_excluded)
                } else {
                    (None, false)
                }
            });
        // Include all outstanding preparations, not just already published rows.
        // Every eventual insertion fits before any GPU allocation/submit occurs.
        let capture_excluded = completed.map_or(baseline_excluded, |e| e.capture_excluded);
        if mode == Mode::Capture && capture_excluded {
            return Err(GpuError::Readback(
                "capture exclusion in feedback history".into(),
            ));
        }
        let completed = completed.map(|e| (e.current.clone(), e.grid));
        let slot = if !read_only && completed.is_none() {
            Some(entries.reserve_slot(pool)?)
        } else {
            None
        };
        Ok(Request {
            key,
            grid,
            tick: feedback.tick,
            observed,
            epoch: entries.epoch,
            _slot: slot,
            baseline,
            completed,
            capture_excluded,
            snapshot: snapshot.map(Arc::downgrade),
            metadata,
        })
    }
    /// A second prepared frame cannot silently use a baseline invalidated by an
    /// intervening submit. Retry preparation before encoding is submitted.
    pub(crate) fn validate(&self, pending: &[Pending<T>]) -> Result<(), GpuError> {
        let entries = self.entries.lock().unwrap();
        for p in pending {
            let actual = entries
                .values
                .iter()
                .find(|e| !e.frozen && e.key.matches(&p.request.key))
                .map(|e| e.revision);
            if entries.epoch != p.request.epoch || actual != p.request.observed {
                return Err(GpuError::Preparing);
            }
        }
        Ok(())
    }
    /// Call only after the backend accepted the complete presentation commands.
    pub(crate) fn publish(&self, pending: Pending<T>) {
        let Pending {
            request: r,
            output,
            capture_excluded,
        } = pending;
        let snapshot = r.snapshot.as_ref().and_then(Weak::upgrade);
        let live = r.key.live();
        if !live && !snapshot.as_ref().is_some_and(|sample| sample.is_retained()) {
            return;
        }
        let mut entries = self.entries.lock().unwrap();
        if r.epoch != entries.epoch {
            return;
        }
        let existing = entries
            .values
            .iter()
            .position(|e| !e.frozen && e.key.matches(&r.key));
        if existing.is_some_and(|index| r.tick < entries.values[index].tick) {
            return;
        }
        let next = Entry {
            key: r.key,
            grid: r.grid,
            tick: r.tick,
            revision: existing.map_or(1, |index| entries.values[index].revision + 1),
            baseline: r.baseline.filter(|_| live),
            baseline_excluded: r.capture_excluded && live,
            current: output,
            capture_excluded,
            snapshot: r.snapshot,
            frozen: !live,
            _metadata: r.metadata,
        };
        if let Some(index) = existing {
            let entry = &mut entries.values[index];
            let same_snapshot = match (&entry.snapshot, &next.snapshot) {
                (Some(a), Some(b)) => Weak::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            };
            if entry.retained() && (!same_snapshot || entry.grid != next.grid) {
                entry.frozen = true;
                entry.baseline = None;
                entries.values.push(next);
            } else {
                *entry = next;
            }
        } else {
            entries.values.push(next);
        }
        if let Some(snapshot) = snapshot {
            snapshot.mark_submitted();
        }
    }
}
