//! Host-owned, bounded non-RT destruction. PCM reaches only atomic flags.
use crate::{AudioError, AudioErrorKind, mixer::MixerControl};
use reel_audio::{backend::Renderer, sound::Sound};
use reel_core::wake::WakeSignal;
use rtrb::{Consumer, Producer, RingBuffer};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
/// Bounds for simultaneously retained mixers and pending audio releases.
#[derive(Clone, Copy, Debug)]
pub struct ReclaimLimits {
    pub max_generations: usize,
    pub queued_work: usize,
}
impl Default for ReclaimLimits {
    fn default() -> Self {
        Self {
            max_generations: 4,
            queued_work: 64,
        }
    }
}
/// Current output ownership, including objects being destroyed on the worker.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReclaimStatus {
    pub live_generations: usize,
    /// Inner realtime Sound payloads still alive, including unused/retired owners.
    /// The count decreases after payload destruction; it does not claim presentation.
    pub live_sources: usize,
    pub control_owners: usize,
    /// Jobs waiting for the worker or currently being destroyed.
    pub outstanding_work: usize,
    pub worker_errors: usize,
    pub closing: bool,
}
pub(crate) struct ServiceShared {
    limits: ReclaimLimits,
    normal: Mutex<Producer<Job>>,
    teardown: Mutex<Producer<Job>>,
    pub pending: AtomicBool,
    available: crate::worker_event::WorkerEvent,
    wake: WakeSignal,
    closing: AtomicBool,
    generations: AtomicUsize,
    sources: AtomicUsize,
    control_owners: AtomicUsize,
    outstanding: AtomicUsize,
    errors: AtomicUsize,
}
impl ServiceShared {
    pub fn accepting(&self) -> bool {
        !self.closing.load(Ordering::Acquire) && self.errors.load(Ordering::Acquire) == 0
    }
    /// PCM only publishes the predicate. Native/event callbacks stay off this path.
    pub fn notify_rt(&self) {
        self.pending.store(true, Ordering::Release);
    }
    pub fn notify_control(&self) {
        self.notify_rt();
        self.kick();
    }
    fn kick(&self) {
        if self.available.signal().is_err() {
            self.record_error();
            self.wake.wake();
        }
    }
    fn status(&self) -> ReclaimStatus {
        ReclaimStatus {
            live_generations: self.generations.load(Ordering::Acquire),
            live_sources: self.sources.load(Ordering::Acquire),
            control_owners: self.control_owners.load(Ordering::Acquire),
            outstanding_work: self.outstanding.load(Ordering::Acquire),
            worker_errors: self.errors.load(Ordering::Acquire),
            closing: self.closing.load(Ordering::Acquire),
        }
    }
    fn record_error(&self) {
        self.errors.fetch_add(1, Ordering::Release);
        self.notify_rt();
    }

    /// Pop only after reserving a destination. A full queue leaves the source intact.
    pub fn transfer(&self, take: impl FnOnce() -> Option<Job>) -> Result<bool, ()> {
        let mut producer = self.normal.try_lock().map_err(|_| ())?;
        if producer.is_full() {
            return Err(());
        }
        let Some(job) = take() else { return Ok(false) };
        self.outstanding.fetch_add(1, Ordering::AcqRel);
        producer
            .push(job)
            .unwrap_or_else(|_| unreachable!("reserved audio queue slot"));
        drop(producer);
        self.kick();
        Ok(true)
    }

    pub fn open_control(&self) {
        self.control_owners.fetch_add(1, Ordering::AcqRel);
    }

    // Only the mixer and the extracted fill can submit teardown. Each job
    // retains its generation until destruction so two slots per generation suffice.
    pub fn close_control(&self, job: Job) {
        self.outstanding.fetch_add(1, Ordering::AcqRel);
        self.teardown
            .lock()
            .unwrap()
            .push(job)
            .unwrap_or_else(|_| unreachable!("reserved audio teardown slot"));
        self.control_owners.fetch_sub(1, Ordering::AcqRel);
        self.kick();
    }
}
/// Host owned independently of mixers. Drop detaches a draining worker; only
/// explicit final-host drain_and_join may block on background destruction.
pub struct AudioReclaimService {
    pub(crate) shared: Arc<ServiceShared>,
    worker: Option<JoinHandle<()>>,
}
impl AudioReclaimService {
    pub fn new(limits: ReclaimLimits, wake: WakeSignal) -> Result<Self, AudioError> {
        let teardown_capacity = limits.max_generations.checked_mul(2);
        if limits.max_generations == 0
            || limits.queued_work == 0
            || std::alloc::Layout::array::<Job>(limits.queued_work).is_err()
            || teardown_capacity
                .is_none_or(|capacity| std::alloc::Layout::array::<Job>(capacity).is_err())
        {
            return Err(AudioError::new(
                AudioErrorKind::InvalidRequest,
                "invalid reclamation limits",
            ));
        }
        let (normal, normal_consumer) = RingBuffer::new(limits.queued_work);
        let (teardown, teardown_consumer) = RingBuffer::new(teardown_capacity.unwrap());
        let shared = Arc::new(ServiceShared {
            limits,
            normal: Mutex::new(normal),
            teardown: Mutex::new(teardown),
            pending: AtomicBool::new(false),
            available: crate::worker_event::WorkerEvent::new()
                .map_err(|error| AudioError::new(AudioErrorKind::Unavailable, error))?,
            wake,
            closing: AtomicBool::new(false),
            generations: AtomicUsize::new(0),
            sources: AtomicUsize::new(0),
            control_owners: AtomicUsize::new(0),
            outstanding: AtomicUsize::new(0),
            errors: AtomicUsize::new(0),
        });
        let worker_shared = shared.clone();
        let builder = thread::Builder::new().name("reel-audio-reclaim".into());
        #[cfg(target_os = "vita")]
        let builder = builder.stack_size(256 << 10);
        let worker = builder
            .spawn(move || run_worker(worker_shared, normal_consumer, teardown_consumer))
            .map_err(|e| AudioError::new(AudioErrorKind::Unavailable, e.to_string()))?;
        Ok(Self {
            shared,
            worker: Some(worker),
        })
    }
    pub fn status(&self) -> ReclaimStatus {
        self.shared.status()
    }
    /// Join on final host exit. Returns Busy while a mixer or fill remains open.
    pub fn drain_and_join(&mut self) -> Result<ReclaimStatus, AudioError> {
        if self.shared.control_owners.load(Ordering::Acquire) != 0 {
            return Err(AudioError::new(
                AudioErrorKind::Busy,
                "drop all mixers and fills before draining",
            ));
        }
        self.shared.closing.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            if self.shared.available.signal().is_err() {
                self.shared.record_error();
            }
            if worker.join().is_err() {
                self.shared.record_error();
            }
        }
        let status = self.status();
        if status.worker_errors != 0 {
            Err(AudioError::new(
                AudioErrorKind::DeviceFailure,
                "background reclamation failed; queues drained",
            ))
        } else {
            Ok(status)
        }
    }
    pub(crate) fn reserve_generation(&self) -> Result<Arc<RetirementSignal>, AudioError> {
        if !self.shared.accepting() {
            return Err(AudioError::new(
                AudioErrorKind::Busy,
                "reclamation service is closing or failed",
            ));
        }
        self.shared
            .generations
            .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < self.shared.limits.max_generations).then_some(n + 1)
            })
            .map_err(|_| {
                AudioError::new(AudioErrorKind::Busy, "audio mixer generation limit reached")
            })?;
        Ok(Arc::new(RetirementSignal {
            observed: AtomicBool::new(false),
            shared: self.shared.clone(),
        }))
    }
}
impl Drop for AudioReclaimService {
    fn drop(&mut self) {
        self.shared.closing.store(true, Ordering::Release);
        if self.worker.take().is_some() {
            let _ = self.shared.available.signal();
        } // detach, no join
    }
}
pub(crate) struct RetirementSignal {
    pub observed: AtomicBool,
    pub shared: Arc<ServiceShared>,
}
impl Drop for RetirementSignal {
    fn drop(&mut self) {
        self.shared.generations.fetch_sub(1, Ordering::AcqRel);
        self.shared.notify_control();
    }
}

#[allow(clippy::large_enum_variant)]
pub(crate) enum Job {
    Sound(Box<dyn Sound>),
    Segment(reel_audio::sound::static_sound::QueuedStaticSound),
    Renderer(Renderer, Arc<RetirementSignal>),
    Manager(MixerControl, Arc<RetirementSignal>),
}
impl Job {
    fn release(self) {
        match self {
            Self::Sound(sound) => drop(sound),
            Self::Segment(segment) => drop(segment),
            Self::Renderer(renderer, signal) => drop((renderer, signal)),
            Self::Manager(manager, signal) => drop((manager, signal)),
        }
    }
}

pub(crate) struct SourceOwner(Arc<ServiceShared>);
impl SourceOwner {
    pub fn new(signal: &RetirementSignal) -> Self {
        signal.shared.sources.fetch_add(1, Ordering::AcqRel);
        signal.shared.kick();
        Self(signal.shared.clone())
    }
}
impl Drop for SourceOwner {
    fn drop(&mut self) {
        self.0.sources.fetch_sub(1, Ordering::AcqRel);
        self.0.notify_control();
    }
}
// Declaration order is essential: payload physically drops before either credit.
/// The fill owns its renderer between extraction and output close.
pub(crate) struct DeferredRenderer {
    renderer: Option<Renderer>,
    signal: Arc<RetirementSignal>,
}
impl DeferredRenderer {
    pub fn into_fill(renderer: Renderer, signal: Arc<RetirementSignal>) -> crate::PcmFill {
        signal.shared.open_control();
        let mut fill = Self {
            renderer: Some(renderer),
            signal,
        };
        Box::new(move |out| fill.render(out))
    }
    fn render(&mut self, out: &mut [f32]) {
        let renderer = self.renderer.as_mut().unwrap();
        renderer.on_start_processing();
        if self.signal.observed.swap(false, Ordering::AcqRel) {
            self.signal.shared.notify_rt();
        }
        renderer.process(out, 2);
    }
}
impl Drop for DeferredRenderer {
    fn drop(&mut self) {
        self.signal.shared.close_control(Job::Renderer(
            self.renderer.take().unwrap(),
            self.signal.clone(),
        ));
    }
}

fn run_worker(shared: Arc<ServiceShared>, mut normal: Consumer<Job>, mut teardown: Consumer<Job>) {
    let mut prefer_teardown = false;
    let mut wait_failed = false;
    let mut quiet = crate::idle::QuietWait::new();
    loop {
        // Bounded fairness between ordinary work and reserved teardown.
        let work = if prefer_teardown {
            teardown.pop().or_else(|_| normal.pop())
        } else {
            normal.pop().or_else(|_| teardown.pop())
        };
        prefer_teardown = !prefer_teardown;
        let productive = work.is_ok();
        if let Ok(work) = work {
            if catch_unwind(AssertUnwindSafe(|| work.release())).is_err() {
                shared.record_error();
            }
            shared.outstanding.fetch_sub(1, Ordering::AcqRel);
            shared.notify_rt();
        }
        let pending = shared.pending.swap(false, Ordering::AcqRel);
        if pending && catch_unwind(AssertUnwindSafe(|| shared.wake.wake())).is_err() {
            shared.record_error();
        }
        if shared.closing.load(Ordering::Acquire)
            && shared.generations.load(Ordering::Acquire) == 0
            && shared.outstanding.load(Ordering::Acquire) == 0
        {
            break;
        }
        if normal.is_empty() && teardown.is_empty() {
            if wait_failed {
                // A failed native event stops accepting work, while this owner
                // must still drain objects submitted by existing generations.
                thread::sleep(Duration::from_millis(2));
            } else {
                let timeout = quiet.timeout(
                    productive || pending,
                    shared.sources.load(Ordering::Acquire) == 0,
                );
                if shared.available.wait(timeout).is_err() {
                    shared.record_error();
                    wait_failed = true;
                }
            }
        }
    }
}
