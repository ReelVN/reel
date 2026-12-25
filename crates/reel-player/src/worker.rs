//! Bounded work shared by the player services. Native threads and the browser
//! pump dispatch the same steps and settle the same completion slots.
use reel_core::{
    budget::QueueLimits,
    identity::Priority,
    io::ReadDeadline,
    queue::{Entry, Queue},
    result::{RejectCode, RejectReason, Rejected},
    wake::WakeSignal,
};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
#[cfg(not(target_arch = "wasm32"))]
use std::{
    num::NonZeroU64,
    sync::Condvar,
    time::{Duration, Instant},
};

/// A continuation retains its queue slot, cancellation flag and request ID.
/// Handlers must settle cancelled work at their next bounded step.
pub(crate) enum Step<R, E> {
    Continue(R),
    Complete(E),
}

type Handler<R, E> = dyn Fn(R, &AtomicBool, bool) -> Step<R, E> + Send + Sync;

struct Task<R> {
    payload: R,
    control: Arc<Control>,
}
struct Control {
    client: ClientId,
    cancelled: AtomicBool,
}
struct Event<E> {
    client: ClientId,
    event: E,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ClientId {
    Owner,
    #[cfg(not(target_arch = "wasm32"))]
    Reader(NonZeroU64),
}

struct Client {
    wake: WakeSignal,
    waiting: AtomicBool,
}
impl Client {
    fn new(wake: WakeSignal) -> Self {
        Self {
            wake,
            waiting: AtomicBool::new(false),
        }
    }
}

// A snapshot lets the lane notify outside its lock. Only opening or closing
// a reader can copy the table, never publishing a result or freeing capacity.
type Clients = BTreeMap<ClientId, Arc<Client>>;

struct State<R, E> {
    queue: Queue<Task<R>, Event<E>>,
    active: BTreeMap<u64, Arc<Control>>,
    clients: Arc<Clients>,
    #[cfg(not(target_arch = "wasm32"))]
    next_reader: NonZeroU64,
    #[cfg(not(target_arch = "wasm32"))]
    max_readers: u32,
    handler: Option<Arc<Handler<R, E>>>,
    #[cfg(not(target_arch = "wasm32"))]
    workers: usize,
    #[cfg(not(target_arch = "wasm32"))]
    max_workers: usize,
}
impl<R, E> State<R, E> {
    fn closed(&self) -> bool {
        !self.clients.contains_key(&ClientId::Owner)
    }
    fn reject(&self, client: ClientId, request: R, reason: RejectReason) -> Rejected<R> {
        if reason.code == RejectCode::Busy {
            self.clients[&client].waiting.store(true, Ordering::Release);
        }
        Rejected { request, reason }
    }
}

struct Lane<R, E> {
    state: Mutex<State<R, E>>,
    #[cfg(not(target_arch = "wasm32"))]
    ready: Condvar,
    cancel_event: fn(&mut E),
}

impl<R, E> Lane<R, E> {
    /// Dispatch without the lane lock. A cancellation can race the handler
    /// and must still take effect before publishing the terminal.
    fn execute(&self, mut entry: Entry<Task<R>>, run: impl FnOnce(R, &AtomicBool) -> Step<R, E>) {
        let mut event = match run(entry.request.payload, &entry.request.control.cancelled) {
            Step::Continue(payload) => {
                entry.request.payload = payload;
                self.state.lock().unwrap().queue.requeue(entry);
                return;
            }
            Step::Complete(event) => event,
        };

        // Removing the live ID settles cancellation. Converting a terminal can
        // drop its payload, so do that before locking to publish the event.
        let control = self
            .state
            .lock()
            .unwrap()
            .active
            .remove(&entry.slot.id())
            .expect("dispatched request owns a live ID");
        if control.cancelled.load(Ordering::Acquire) {
            (self.cancel_event)(&mut event);
        }

        let mut state = self.state.lock().unwrap();
        let client = control.client;
        if let Some(recipient) = state.clients.get(&client).cloned() {
            state.queue.finish(Event { client, event }, entry.slot);
            drop(state);
            // A browser poll drains its own completions in the same turn.
            if cfg!(not(target_arch = "wasm32")) {
                recipient.wake.wake();
            }
        } else {
            state.queue.discard(entry.slot);
            let clients = state.clients.clone();
            drop(state);
            drop(event);
            // Discard can release a reader's input buffers. Peers waiting on
            // that budget before queue admission need the release signal too.
            notify_all(&clients);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl<R: Send + 'static, E: Send + 'static> Lane<R, E> {
    fn ensure_worker(
        self: &Arc<Self>,
        state: &mut State<R, E>,
        bytes: u64,
        priority: Priority,
    ) -> Result<(), RejectReason> {
        if state.workers > state.active.len() {
            return Ok(());
        }
        let Some(handler) = state.handler.clone() else {
            return Ok(());
        };
        // Do not start a thread for a request the queue cannot admit. The
        // lane remains locked until the request receives its slot or fails.
        state.queue.check_capacity(bytes, priority)?;
        let lane = self.clone();
        let worker = std::thread::Builder::new()
            .name("reel-resource".into())
            .spawn(move || lane.run_thread(handler.as_ref()));
        match worker {
            Ok(_) => {
                state.workers += 1;
                if state.workers == state.max_workers {
                    state.handler = None;
                }
            }
            Err(error) if state.workers == 0 => {
                return Err(RejectReason::new(
                    RejectCode::Unavailable,
                    error.to_string(),
                ));
            }
            // Existing workers can still service the lane at lower parallelism.
            Err(_) => state.handler = None,
        }
        Ok(())
    }

    fn run_thread(&self, handler: &Handler<R, E>) {
        let mut observed_quantum = Duration::ZERO;
        loop {
            let (entry, deadline) = {
                let mut state = self.state.lock().unwrap();
                loop {
                    if let Some(entry) = state.queue.pop() {
                        let deadline = entry
                            .deadline()
                            .into_iter()
                            .chain(state.queue.earliest_deadline())
                            .min();
                        break (entry, deadline);
                    }
                    if state.closed() {
                        let clients = state.clients.clone();
                        drop(state);
                        notify_all(&clients);
                        return;
                    }
                    state = self.ready.wait(state).unwrap();
                }
            };
            // Read ahead only with more slack than the slowest observed step.
            let started = Instant::now();
            let read_ahead = deadline.is_none_or(|deadline| {
                observed_quantum != Duration::ZERO
                    && deadline.saturating_duration_since(started) > observed_quantum
            });
            self.execute(entry, |request, cancelled| {
                let step = handler(request, cancelled, read_ahead);
                observed_quantum = observed_quantum.max(started.elapsed());
                step
            });
        }
    }
}

/// One endpoint on a bounded lane. Dropping the owner closes admission and
/// cancels all active requests. A reader can only cancel and drain its own work.
pub(crate) struct Worker<R, E> {
    lane: Arc<Lane<R, E>>,
    client: ClientId,
}
impl<R: Send + 'static, E: Send + 'static> Worker<R, E> {
    /// Create an owning endpoint for single-step jobs.
    pub fn new(
        limits: QueueLimits,
        wake: WakeSignal,
        handler: impl Fn(R, &AtomicBool) -> E + Send + Sync + 'static,
        cancel_event: fn(&mut E),
    ) -> Self {
        Self::stepped(
            limits,
            wake,
            0,
            move |request, cancelled, _| Step::Complete(handler(request, cancelled)),
            cancel_event,
        )
    }

    /// Create an owning endpoint whose handler can yield and retain its slot.
    pub fn stepped(
        limits: QueueLimits,
        wake: WakeSignal,
        realtime_slots: u32,
        handler: impl Fn(R, &AtomicBool, bool) -> Step<R, E> + Send + Sync + 'static,
        cancel_event: fn(&mut E),
    ) -> Self {
        let owner = Arc::new(Client::new(wake));
        let state = State {
            queue: Queue::with_realtime_reserve(limits, realtime_slots),
            active: BTreeMap::new(),
            clients: Arc::new(BTreeMap::from([(ClientId::Owner, owner)])),
            #[cfg(not(target_arch = "wasm32"))]
            next_reader: NonZeroU64::MIN,
            #[cfg(not(target_arch = "wasm32"))]
            max_readers: limits.max_requests,
            handler: Some(Arc::new(handler)),
            #[cfg(not(target_arch = "wasm32"))]
            workers: 0,
            #[cfg(not(target_arch = "wasm32"))]
            max_workers: 1,
        };
        Self {
            lane: Arc::new(Lane {
                state: Mutex::new(state),
                #[cfg(not(target_arch = "wasm32"))]
                ready: Condvar::new(),
                cancel_event,
            }),
            client: ClientId::Owner,
        }
    }

    /// Set the thread ceiling before submitting the first job.
    pub fn with_parallelism(self, workers: usize) -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.lane.state.lock().unwrap().max_workers = workers.max(1);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = workers;
        self
    }

    /// Register a separately polled reader without starting another thread.
    /// Readers share the owner's queue and are bounded by its request ceiling.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn reader(&self, wake: WakeSignal) -> Result<Self, RejectReason> {
        let mut state = self.lane.state.lock().unwrap();
        if state.closed() {
            return Err(closed());
        }
        if state.max_readers == 0 {
            return Err(RejectReason::new(
                RejectCode::Unsupported,
                "IO reader queue is disabled",
            ));
        }
        // The live owner occupies one registration in addition to the readers.
        if state.clients.len() > state.max_readers as usize {
            return Err(RejectReason::new(
                RejectCode::Busy,
                "IO reader limit reached",
            ));
        }
        let client = ClientId::Reader(state.next_reader);
        state.next_reader = state.next_reader.checked_add(1).ok_or_else(|| {
            RejectReason::new(
                RejectCode::ServiceFault,
                "IO client identity space exhausted",
            )
        })?;
        Arc::make_mut(&mut state.clients).insert(client, Arc::new(Client::new(wake)));
        Ok(Self {
            lane: self.lane.clone(),
            client,
        })
    }

    /// Admit one request, reserving its terminal until this endpoint drains it.
    pub fn accept(
        &mut self,
        id: u64,
        request: R,
        bytes: u64,
        priority: Priority,
    ) -> Result<(), Rejected<R>> {
        self.accept_before(id, request, bytes, priority, None)
    }

    /// As above, with a soft service deadline from a native media consumer.
    pub fn accept_before(
        &mut self,
        id: u64,
        request: R,
        bytes: u64,
        priority: Priority,
        deadline: Option<ReadDeadline>,
    ) -> Result<(), Rejected<R>> {
        let mut state = self.lane.state.lock().unwrap();
        if state.closed() {
            return Err(Rejected {
                request,
                reason: closed(),
            });
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Err(reason) = self.lane.ensure_worker(&mut state, bytes, priority) {
            return Err(state.reject(self.client, request, reason));
        }
        let control = Arc::new(Control {
            client: self.client,
            cancelled: AtomicBool::new(false),
        });
        let task = Task {
            payload: request,
            control: control.clone(),
        };
        let deadline = if cfg!(target_arch = "wasm32") {
            None
        } else {
            deadline
        };
        if let Err(error) = state
            .queue
            .accept_before(id, task, bytes, priority, deadline)
        {
            return Err(state.reject(self.client, error.request.payload, error.reason));
        }
        state.active.insert(id, control);
        #[cfg(target_arch = "wasm32")]
        let wake = state.clients[&self.client].wake.clone();
        drop(state);
        #[cfg(not(target_arch = "wasm32"))]
        self.lane.ready.notify_one();
        #[cfg(target_arch = "wasm32")]
        wake.wake();
        Ok(())
    }

    /// Advance a cooperative executor explicitly. Threaded lanes run independently.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn advance(&mut self, _limit: u32) -> (u32, bool) {
        (0, false)
    }

    #[cfg(target_arch = "wasm32")]
    pub fn advance(&mut self, limit: u32) -> (u32, bool) {
        let mut state = self.lane.state.lock().unwrap();
        let handler = state.handler.as_ref().expect("live browser owner").clone();
        let mut units = 0;
        while units < limit {
            let Some(entry) = state.queue.pop() else {
                break;
            };
            drop(state);
            self.lane.execute(entry, |request, cancelled| {
                handler(request, cancelled, false)
            });
            units += 1;
            state = self.lane.state.lock().unwrap();
        }
        let pending = state.queue.usage().pending != 0;
        let wake = pending.then(|| state.clients[&self.client].wake.clone());
        drop(state);
        if let Some(wake) = wake {
            wake.wake();
        }
        (units, pending)
    }

    /// Whether every request and terminal on this lane has been released.
    pub fn is_idle(&self) -> bool {
        self.lane.state.lock().unwrap().queue.usage().requests == 0
    }

    /// Cancel one live request belonging to this endpoint.
    pub fn cancel(&mut self, id: u64) {
        if let Some(control) = self.lane.state.lock().unwrap().active.get(&id)
            && control.client == self.client
        {
            control.cancelled.store(true, Ordering::Release);
        }
    }

    /// Run at most one cooperative job and collect ready terminals.
    pub fn poll(&mut self, events: &mut Vec<E>, limit: usize) {
        self.poll_steps(events, limit, 1);
    }

    /// Bound cooperative progress independently from the terminal batch size.
    pub fn poll_steps(&mut self, events: &mut Vec<E>, limit: usize, max_steps: u32) {
        self.advance(limit.min(max_steps as usize) as u32);
        self.drain_ready(events, limit);
    }

    /// Collect results without spending the executor's explicit work budget.
    pub fn drain_ready(&mut self, events: &mut Vec<E>, limit: usize) {
        let mut state = self.lane.state.lock().unwrap();
        let start = events.len();
        for _ in 0..limit {
            let Some(event) = state
                .queue
                .take_finished(|event| event.client == self.client)
            else {
                break;
            };
            events.push(event.event);
        }
        if events.len() == start {
            return;
        }
        let clients = state.clients.clone();
        drop(state);
        for client in clients.values() {
            if client.waiting.swap(false, Ordering::AcqRel) {
                client.wake.wake();
            }
        }
    }
}

impl<R, E> Drop for Worker<R, E> {
    fn drop(&mut self) {
        let mut state = self.lane.state.lock().unwrap();
        let retired = Arc::make_mut(&mut state.clients).remove(&self.client);
        let handler = match self.client {
            ClientId::Owner => state.handler.take(),
            #[cfg(not(target_arch = "wasm32"))]
            ClientId::Reader(_) => None,
        };
        for control in state.active.values() {
            if self.client == ClientId::Owner || control.client == self.client {
                control.cancelled.store(true, Ordering::Release);
            }
        }
        // Drop terminal payloads outside the lane lock. Pending owners keep
        // their slots until the worker reaches their next bounded step.
        while let Some(event) = state
            .queue
            .take_finished(|event| event.client == self.client)
        {
            drop(state);
            drop(event);
            state = self.lane.state.lock().unwrap();
        }
        let clients = state.clients.clone();
        drop(state);
        drop(retired);
        drop(handler);
        #[cfg(not(target_arch = "wasm32"))]
        self.lane.ready.notify_all();
        notify_all(&clients);
    }
}

fn closed() -> RejectReason {
    RejectReason::new(RejectCode::Unavailable, "IO lane closed")
}

fn notify_all(clients: &Clients) {
    for client in clients.values() {
        client.wake.wake();
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use reel_core::budget::{BudgetCategory, BudgetPool, OwnedBytes};
    fn payload(pool: &BudgetPool) -> OwnedBytes {
        OwnedBytes::new(vec![0; 128], pool.reserve(128).unwrap()).unwrap()
    }
    use std::{
        sync::{atomic::AtomicUsize, mpsc},
        time::{Duration, Instant},
    };

    struct Job {
        id: u64,
        left: usize,
        payload: OwnedBytes,
    }
    struct Event {
        id: u64,
        cancelled: bool,
        _payload: OwnedBytes,
    }
    fn cancel(event: &mut Event) {
        event.cancelled = true;
    }

    #[test]
    fn requests_that_cannot_fit_do_not_start_a_worker() {
        let limits = QueueLimits {
            max_requests: 1,
            max_bytes: 64,
        };
        let mut worker = Worker::new(limits, WakeSignal::new(|| {}), |(), _| (), |_| {});
        let rejection = worker.accept(1, (), 65, Priority::Visible).unwrap_err();
        assert_eq!(rejection.reason.code, RejectCode::InvalidRequest);
        assert_eq!(worker.lane.state.lock().unwrap().workers, 0);
    }

    #[test]
    fn continuations_settle_once_on_cancellation_and_shutdown() {
        for shutdown in [false, true] {
            let pool = reel_core::budget::BudgetPool::new(
                BudgetCategory::CpuInput,
                QueueLimits {
                    max_requests: 8,
                    max_bytes: 1024,
                },
            );
            let (started_tx, started_rx) = mpsc::channel();
            let (resume_tx, resume_rx) = mpsc::channel();
            let gate = Mutex::new(resume_rx);
            let terminals = Arc::new(AtomicUsize::new(0));
            let count = terminals.clone();
            let mut worker = Worker::stepped(
                QueueLimits {
                    max_requests: 4,
                    max_bytes: 1024,
                },
                WakeSignal::new(|| {}),
                2,
                move |mut job: Job, cancelled, _| {
                    if job.id == 1 && job.left == 2 {
                        job.left -= 1;
                        started_tx.send(()).unwrap();
                        gate.lock()
                            .unwrap()
                            .recv_timeout(Duration::from_secs(3))
                            .unwrap();
                        return Step::Continue(job);
                    }
                    if cancelled.load(Ordering::Acquire) || job.left == 0 {
                        count.fetch_add(1, Ordering::Relaxed);
                        Step::Complete(Event {
                            id: job.id,
                            cancelled: false,
                            _payload: job.payload,
                        })
                    } else {
                        job.left -= 1;
                        Step::Continue(job)
                    }
                },
                cancel,
            );
            worker
                .accept(
                    1,
                    Job {
                        id: 1,
                        left: 2,
                        payload: payload(&pool),
                    },
                    128,
                    Priority::Visible,
                )
                .unwrap_or_else(|_| panic!("initial admission"));
            started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
            worker
                .accept(
                    2,
                    Job {
                        id: 2,
                        left: 3,
                        payload: payload(&pool),
                    },
                    128,
                    Priority::Visible,
                )
                .unwrap_or_else(|_| panic!("second admission"));
            if shutdown {
                drop(worker);
                resume_tx.send(()).unwrap();
                let deadline = Instant::now() + Duration::from_secs(3);
                while pool.usage().bytes != 0 && Instant::now() < deadline {
                    std::thread::yield_now();
                }
                assert_eq!(pool.usage().bytes, 0);
                assert_eq!(terminals.load(Ordering::Relaxed), 2);
            } else {
                worker.cancel(2);
                worker
                    .accept(
                        3,
                        Job {
                            id: 3,
                            left: 0,
                            payload: payload(&pool),
                        },
                        128,
                        Priority::Realtime,
                    )
                    .unwrap_or_else(|_| panic!("reserved media admission"));
                resume_tx.send(()).unwrap();
                let mut events = Vec::new();
                let deadline = Instant::now() + Duration::from_secs(3);
                while events.len() != 3 && Instant::now() < deadline {
                    worker.poll(&mut events, 3);
                    std::thread::yield_now();
                }
                assert_eq!(events.iter().map(|e| e.id).collect::<Vec<_>>(), [3, 2, 1]);
                assert!(events[1].cancelled);
                assert_eq!(terminals.load(Ordering::Relaxed), 3);
                assert_eq!(pool.usage().bytes, 384);
                drop(events);
                assert_eq!(pool.usage().bytes, 0);
                assert!(worker.is_idle());
            }
        }
    }

    #[test]
    fn clients_share_global_capacity_and_drain_only_their_own_terminals() {
        let limits = QueueLimits {
            max_requests: 2,
            max_bytes: 1024,
        };
        let pool = reel_core::budget::BudgetPool::new(
            BudgetCategory::CpuInput,
            QueueLimits {
                max_requests: 8,
                ..limits
            },
        );
        let mut owner = Worker::new(
            limits,
            WakeSignal::new(|| {}),
            |job: Job, _| Event {
                id: job.id,
                cancelled: false,
                _payload: job.payload,
            },
            cancel,
        );
        let mut first = owner.reader(WakeSignal::new(|| {})).unwrap();
        let mut second = owner.reader(WakeSignal::new(|| {})).unwrap();
        assert!(
            matches!(owner.reader(WakeSignal::new(|| {})), Err(reason) if reason.code == RejectCode::Busy)
        );
        for (worker, id) in [(&mut first, 1), (&mut second, 2)] {
            worker
                .accept(
                    id,
                    Job {
                        id,
                        left: 0,
                        payload: payload(&pool),
                    },
                    128,
                    Priority::Realtime,
                )
                .unwrap_or_else(|_| panic!("client admission"));
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while owner.lane.state.lock().unwrap().queue.usage().completed != 2 {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        let mut events = Vec::new();
        owner.poll(&mut events, 2);
        assert!(events.is_empty());
        assert_eq!(owner.lane.state.lock().unwrap().queue.usage().requests, 2);
        let denied = owner
            .accept(
                3,
                Job {
                    id: 3,
                    left: 0,
                    payload: payload(&pool),
                },
                128,
                Priority::Realtime,
            )
            .unwrap_err();
        assert_eq!(denied.reason.code, RejectCode::Busy);
        drop(denied);
        first.poll(&mut events, 2);
        assert_eq!(events.iter().map(|event| event.id).collect::<Vec<_>>(), [1]);
        assert_eq!(owner.lane.state.lock().unwrap().queue.usage().requests, 1);
        drop(first);
        drop(second); // Undrained results release their slots and payloads with the client.
        assert!(owner.is_idle());
        assert_eq!(pool.usage().bytes, 128);
        drop(events);
        assert_eq!(pool.usage().bytes, 0);
        assert!(owner.reader(WakeSignal::new(|| {})).is_ok());
    }

    #[test]
    fn owner_close_cancels_live_clients_and_releases_handler_before_client_drop() {
        let limits = QueueLimits {
            max_requests: 2,
            max_bytes: 1024,
        };
        let pool = reel_core::budget::BudgetPool::new(
            BudgetCategory::CpuInput,
            QueueLimits {
                max_requests: 8,
                ..limits
            },
        );
        let residency = payload(&pool);
        let (entered, ready) = mpsc::channel();
        let (resume, gate) = mpsc::channel();
        let gate = Mutex::new(gate);
        let owner = Worker::new(
            limits,
            WakeSignal::new(|| {}),
            move |job: Job, _| {
                std::hint::black_box(&residency);
                entered.send(()).unwrap();
                gate.lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap();
                Event {
                    id: job.id,
                    cancelled: false,
                    _payload: job.payload,
                }
            },
            cancel,
        );
        let mut client = owner.reader(WakeSignal::new(|| {})).unwrap();
        client
            .accept(
                1,
                Job {
                    id: 1,
                    left: 0,
                    payload: payload(&pool),
                },
                128,
                Priority::Realtime,
            )
            .unwrap_or_else(|_| panic!("client admission"));
        ready.recv_timeout(Duration::from_secs(3)).unwrap();
        drop(owner);
        let denied = client
            .accept(
                2,
                Job {
                    id: 2,
                    left: 0,
                    payload: payload(&pool),
                },
                128,
                Priority::Realtime,
            )
            .unwrap_err();
        assert_eq!(denied.reason.code, RejectCode::Unavailable);
        drop(denied);
        resume.send(()).unwrap();
        let mut events = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(3);
        while events.is_empty() {
            assert!(Instant::now() < deadline);
            client.poll(&mut events, 1);
            std::thread::yield_now();
        }
        assert!(events[0].cancelled);
        drop(events);
        while pool.usage().bytes != 0 {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert!(client.is_idle());
    }

    #[test]
    fn cancelled_client_release_wakes_peers_waiting_before_queue_admission() {
        let limits = QueueLimits {
            max_requests: 2,
            max_bytes: 1024,
        };
        let input = reel_core::budget::BudgetPool::new(
            BudgetCategory::CpuInput,
            QueueLimits {
                max_requests: 2,
                max_bytes: 128,
            },
        );
        let (entered, ready) = mpsc::channel();
        let (resume, gate) = mpsc::channel();
        let gate = Mutex::new(gate);
        let owner = Worker::new(
            limits,
            WakeSignal::new(|| {}),
            move |job: Job, _| {
                entered.send(()).unwrap();
                gate.lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap();
                Event {
                    id: job.id,
                    cancelled: false,
                    _payload: job.payload,
                }
            },
            cancel,
        );
        let mut active = owner.reader(WakeSignal::new(|| {})).unwrap();
        let wake = WakeSignal::new(|| {});
        let _waiting = owner.reader(wake.clone()).unwrap();
        active
            .accept(
                1,
                Job {
                    id: 1,
                    left: 0,
                    payload: payload(&input),
                },
                128,
                Priority::Realtime,
            )
            .unwrap_or_else(|_| panic!("client admission"));
        ready.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(input.reserve(128).is_err());
        drop(active);
        wake.acknowledge();
        assert_eq!(
            input.usage().bytes,
            128,
            "control cancellation precedes bounded worker settlement"
        );
        resume.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !wake.is_pending() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert_eq!(input.usage().bytes, 0);
        assert!(owner.is_idle());
    }
}
