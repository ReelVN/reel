//! Process-local ownership and native sample identity for bounded frame feedback.
use crate::core::WidgetId;
use kurbo::Rect;
use std::sync::{
    Arc, Weak,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

/// Handle-free identity of one immutable drawing's completed feedback sample.
/// Native adapters attach pixels; this value never stores a GPU resource.
#[derive(Debug)]
pub struct FeedbackSnapshot {
    owner: WidgetId,
    readers: AtomicUsize,
    submitted: AtomicBool,
}

impl FeedbackSnapshot {
    pub(super) fn new(owner: WidgetId) -> Self {
        Self {
            owner,
            readers: AtomicUsize::new(0),
            submitted: AtomicBool::new(false),
        }
    }

    /// The feedback group whose completed output belongs to this sample.
    pub fn owner(&self) -> WidgetId {
        self.owner
    }

    /// Whether an explicit retained drawing or pending readback needs its pixels.
    pub fn is_retained(&self) -> bool {
        self.readers.load(Ordering::Acquire) != 0
    }

    /// Record that a native backend published the sample after submitting it.
    pub fn mark_submitted(&self) {
        self.submitted.store(true, Ordering::Release);
    }

    /// Whether the sample was submitted, even if its native cache was retired.
    pub fn was_submitted(&self) -> bool {
        self.submitted.load(Ordering::Acquire)
    }
}

/// Pins only selected completed feedback samples, without retaining their scenes.
/// The native cache releases frozen pixels after the last such lease is dropped.
#[derive(Debug)]
pub struct FeedbackCapture {
    snapshots: Arc<[Arc<FeedbackSnapshot>]>,
}

impl FeedbackCapture {
    pub(super) fn new(snapshots: Arc<[Arc<FeedbackSnapshot>]>) -> Self {
        for snapshot in &*snapshots {
            snapshot.readers.fetch_add(1, Ordering::Relaxed);
        }
        Self { snapshots }
    }
}

impl Clone for FeedbackCapture {
    fn clone(&self) -> Self {
        Self::new(self.snapshots.clone())
    }
}

impl Drop for FeedbackCapture {
    fn drop(&mut self) {
        for snapshot in &*self.snapshots {
            snapshot.readers.fetch_sub(1, Ordering::Release);
        }
    }
}

/// One native feedback sample. The containing group's widget is its stable owner.
///
/// A live widget alone owns the strong lifetime token. Frames and renderer caches
/// hold weak tokens, so a retained recording cannot keep retired feedback alive.
/// GPU readers retain their own ordinary target leases until completion.
#[derive(Clone, Debug)]
pub struct FrameFeedback {
    /// Weak activation lifetime; disabling or retiring its widget releases it.
    pub lifetime: Weak<()>,
    /// Changes when activation or logical raster bounds start fresh history.
    pub generation: u64,
    /// Native 60 Hz sample. Repeated submissions of one tick share one baseline.
    pub tick: u64,
    /// Finite premultiplied history multiplier in (0, 1].
    pub alpha: f32,
    /// Widget-local output rectangle, including empty current subtrees.
    pub bounds: Rect,
}

impl FrameFeedback {
    pub(crate) fn is_valid(&self) -> bool {
        self.bounds.is_finite()
            && self.bounds.width() >= 0.
            && self.bounds.height() >= 0.
            && self.alpha.is_finite()
            && self.alpha > 0.
            && self.alpha <= 1.
    }

    /// Whether the widget still owns this activation; no GPU handle is exposed.
    pub fn is_live(&self) -> bool {
        self.lifetime.strong_count() != 0
    }
}
