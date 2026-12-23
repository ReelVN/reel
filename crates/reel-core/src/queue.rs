use crate::{
    budget::QueueLimits,
    identity::Priority,
    io::ReadDeadline,
    result::{RejectCode, RejectReason, Rejected},
};
use std::{collections::VecDeque, time::Instant};

const REALTIME_LANE: usize = Priority::Realtime as usize;
const LANE_COUNT: usize = REALTIME_LANE + 1;
const REALTIME_BURST: u8 = 4;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QueueUsage {
    /// Includes undrained terminal records, not just pending operations.
    pub requests: u32,
    pub bytes: u64,
    pub peak_bytes: u64,
    pub pending: usize,
    pub completed: usize,
    /// Deadline-bearing requests first dispatched after their soft service time.
    pub deadline_misses: u64,
}

/// Linear permission to enqueue exactly one terminal record.
pub struct CompletionSlot {
    id: u64,
    bytes: u64,
    priority: Priority,
}
impl CompletionSlot {
    /// The request ID assigned at admission, unchanged through completion.
    pub fn id(&self) -> u64 {
        self.id
    }
}
pub struct Entry<R> {
    pub slot: CompletionSlot,
    pub request: R,
    deadline: Option<ReadDeadline>,
    started: bool,
}
impl<R> Entry<R> {
    /// Absolute soft deadline retained across bounded continuations.
    pub fn deadline(&self) -> Option<Instant> {
        self.deadline.as_ref().and_then(ReadDeadline::get)
    }
}
struct Finished<E> {
    event: E,
    slot: CompletionSlot,
}

/// Settlement follows removal of the owning Entry; no growing tombstone set.
pub struct Queue<R, E> {
    limits: QueueLimits,
    pending: [VecDeque<Entry<R>>; LANE_COUNT],
    // Count handles rather than published times: paused publishers can resume.
    deadline_handles: [u32; LANE_COUNT],
    events: VecDeque<Finished<E>>,
    usage: QueueUsage,
    realtime_slots: u32,
    realtime_burst: u8,
    // Includes running continuations and terminals waiting for their consumer.
    owners: [u32; LANE_COUNT],
}

impl<R, E> Queue<R, E> {
    /// Create a bounded queue. Zero request slots disable admission entirely.
    pub fn new(limits: QueueLimits) -> Self {
        Self {
            limits,
            pending: std::array::from_fn(|_| VecDeque::new()),
            deadline_handles: [0; LANE_COUNT],
            events: VecDeque::new(),
            usage: QueueUsage::default(),
            realtime_slots: 0,
            realtime_burst: 0,
            owners: [0; LANE_COUNT],
        }
    }
    /// Reserve part of the existing request ceiling for streaming IO, including
    /// active requests and undrained completions. Ordinary queues stay unchanged.
    /// With both classes ready, four realtime quanta alternate with one ordinary
    /// quantum. A one-slot queue reserves no slot, preserving ordinary progress.
    pub fn with_realtime_reserve(limits: QueueLimits, slots: u32) -> Self {
        let mut queue = Self::new(limits);
        queue.realtime_slots = slots.min(limits.max_requests.saturating_sub(1));
        queue
    }
    /// Reserve one request and its terminal until that terminal is drained.
    /// Rejection returns the original request and consumes no slot.
    pub fn accept(
        &mut self,
        id: u64,
        request: R,
        bytes: u64,
        priority: Priority,
    ) -> Result<(), Rejected<R>> {
        self.accept_before(id, request, bytes, priority, None)
    }
    /// Admit the same owning request with a soft monotonic deadline. Equal
    /// deadlines retain FIFO order; priority and realtime fairness are preserved.
    pub fn accept_before(
        &mut self,
        id: u64,
        request: R,
        bytes: u64,
        priority: Priority,
        deadline: Option<ReadDeadline>,
    ) -> Result<(), Rejected<R>> {
        if let Err(reason) = self.check_capacity(bytes, priority) {
            return Err(Rejected { request, reason });
        }
        let lane = priority as usize;
        // An executing request still owns its place when it yields. Reserve
        // room for all owners before publishing another request to this lane.
        let pending = &mut self.pending[lane];
        let needed = self.owners[lane] as usize + 1 - pending.len();
        if pending.try_reserve(needed).is_err()
            || self
                .events
                .try_reserve(self.usage.requests as usize + 1 - self.events.len())
                .is_err()
        {
            return Err(Rejected {
                request,
                reason: RejectReason::new(
                    RejectCode::OutOfMemory,
                    "cannot reserve request and terminal slots",
                ),
            });
        }
        self.deadline_handles[lane] += u32::from(deadline.is_some());
        pending.push_back(Entry {
            slot: CompletionSlot {
                id,
                bytes,
                priority,
            },
            request,
            deadline,
            started: false,
        });
        self.usage.requests += 1;
        self.owners[lane] += 1;
        self.usage.bytes += bytes;
        self.usage.peak_bytes = self.usage.peak_bytes.max(self.usage.bytes);
        Ok(())
    }
    pub fn pending(&self) -> impl Iterator<Item = &Entry<R>> {
        self.pending.iter().flat_map(|q| q.iter())
    }
    /// Check admission, including realtime reservations, without consuming a slot.
    /// Only `Busy` can be resolved by releasing other entries or their terminals.
    pub fn check_capacity(&self, bytes: u64, priority: Priority) -> Result<(), RejectReason> {
        if self.limits.max_requests == 0 {
            return Err(RejectReason::new(
                RejectCode::Unsupported,
                "queue is disabled",
            ));
        }
        if bytes > self.limits.max_bytes {
            return Err(RejectReason::invalid("request exceeds queue byte limit"));
        }
        let ordinary = self.usage.requests - self.owners[REALTIME_LANE];
        let reserved = priority != Priority::Realtime
            && ordinary >= self.limits.max_requests - self.realtime_slots;
        if self.usage.requests >= self.limits.max_requests
            || reserved
            || bytes > self.limits.max_bytes - self.usage.bytes
        {
            return Err(RejectReason::new(
                RejectCode::Busy,
                "request/completion queue full",
            ));
        }
        Ok(())
    }
    /// Earliest admitted service time, including partially progressed requests.
    pub fn earliest_deadline(&self) -> Option<Instant> {
        self.pending
            .iter()
            .zip(self.deadline_handles)
            .filter(|(_, count)| *count != 0)
            .flat_map(|(queue, _)| queue.iter())
            .filter_map(Entry::deadline)
            .min()
    }
    pub fn pop(&mut self) -> Option<Entry<R>> {
        self.pop_with_clock(Instant::now)
    }
    /// Dispatch using an explicit monotonic observation, also useful to measure
    /// scheduling traces without wall-clock sleeps.
    pub fn pop_at(&mut self, now: Instant) -> Option<Entry<R>> {
        self.pop_with_clock(|| now)
    }
    fn pop_with_clock(&mut self, clock: impl FnOnce() -> Instant) -> Option<Entry<R>> {
        let priority = if self.realtime_slots != 0 && !self.pending[REALTIME_LANE].is_empty() {
            if self.realtime_burst >= REALTIME_BURST
                && let Some(index) = self.pending[..REALTIME_LANE]
                    .iter()
                    .rposition(|q| !q.is_empty())
            {
                self.realtime_burst = 0;
                index
            } else {
                self.realtime_burst = (self.realtime_burst + 1).min(REALTIME_BURST);
                REALTIME_LANE
            }
        } else {
            self.realtime_burst = 0;
            self.pending.iter().rposition(|q| !q.is_empty())?
        };
        if self.deadline_handles[priority] == 0 {
            return self.pending[priority].pop_front();
        }
        // Use the same observation for ordering and miss accounting. A media
        // worker can update the shared deadline immediately after we read it.
        let (index, deadline) = self.pending[priority]
            .iter()
            .map(Entry::deadline)
            .enumerate()
            .min_by_key(|&(_, deadline)| (deadline.is_none(), deadline))?;
        let mut entry = self.pending[priority].remove(index).unwrap();
        self.deadline_handles[priority] -= u32::from(entry.deadline.is_some());
        if !entry.started && deadline.is_some_and(|deadline| clock() > deadline) {
            self.usage.deadline_misses += 1;
        }
        entry.started = true;
        Some(entry)
    }
    pub fn take(&mut self, id: u64) -> Option<Entry<R>> {
        for (priority, queue) in self.pending.iter_mut().enumerate() {
            if let Some(index) = queue.iter().position(|e| e.slot.id() == id) {
                let entry = queue.remove(index).unwrap();
                self.deadline_handles[priority] -= u32::from(entry.deadline.is_some());
                return Some(entry);
            }
        }
        None
    }
    /// Return a continuation to its original priority using the slot reserved at admission.
    pub fn requeue(&mut self, entry: Entry<R>) {
        let lane = entry.slot.priority as usize;
        self.deadline_handles[lane] += u32::from(entry.deadline.is_some());
        self.pending[lane].push_back(entry);
    }
    /// Publish one terminal. Its request and byte reservations remain held until consumed.
    pub fn finish(&mut self, event: E, slot: CompletionSlot) {
        self.events.push_back(Finished { event, slot });
    }
    pub fn drain(&mut self, out: &mut Vec<E>, limit: usize) {
        for _ in 0..limit {
            let Some(f) = self.events.pop_front() else {
                break;
            };
            self.release(f.slot);
            out.push(f.event);
        }
    }
    /// Removes one terminal owned by the selected consumer, releasing its global
    /// request/byte reservation. Unselected terminals keep their reservations.
    pub fn take_finished(&mut self, owns: impl Fn(&E) -> bool) -> Option<E> {
        let index = self
            .events
            .iter()
            .position(|finished| owns(&finished.event))?;
        let finished = self.events.remove(index).expect("selected terminal exists");
        self.release(finished.slot);
        Some(finished.event)
    }
    /// Settles a terminal whose owning consumer has closed, without queuing it.
    pub fn discard(&mut self, slot: CompletionSlot) {
        self.release(slot);
    }
    fn release(&mut self, slot: CompletionSlot) {
        self.usage.requests -= 1;
        self.owners[slot.priority as usize] -= 1;
        self.usage.bytes -= slot.bytes;
    }
    pub fn usage(&self) -> QueueUsage {
        QueueUsage {
            pending: self.pending.iter().map(VecDeque::len).sum(),
            completed: self.events.len(),
            ..self.usage
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admission_keeps_room_for_a_running_continuation() {
        let mut queue = Queue::<(), ()>::new(QueueLimits {
            max_requests: u32::MAX,
            max_bytes: u64::MAX,
        });
        let lane = Priority::Visible as usize;
        queue.accept(0, (), 1, Priority::Visible).unwrap();
        let capacity = queue.pending[lane].capacity() as u64;
        for id in 1..capacity {
            queue.accept(id, (), 1, Priority::Visible).unwrap();
        }
        let running = queue.pop().unwrap();
        queue.accept(capacity, (), 1, Priority::Visible).unwrap();
        let reserved = queue.pending[lane].capacity();
        queue.requeue(running);
        assert_eq!(queue.pending[lane].capacity(), reserved);
        assert_eq!(queue.usage().pending, capacity as usize + 1);

        let done = queue.pop().unwrap();
        queue.finish((), done.slot);
        while let Some(entry) = queue.pop() {
            queue.discard(entry.slot);
        }
        assert_eq!(queue.usage().requests, 1);
        assert_eq!(queue.take_finished(|_| true), Some(()));
        assert_eq!(queue.usage().bytes, 0);
        assert_eq!(queue.owners, [0; LANE_COUNT]);
    }

    #[test]
    fn fifo_skips_clock_and_counts_cover_active_cancelled_and_paused_owners() {
        let mut queue = Queue::<u8, u8>::new(QueueLimits {
            max_requests: 3,
            max_bytes: 3,
        });
        queue.accept(1, 1, 1, Priority::Normal).unwrap();
        let hint = ReadDeadline::default();
        queue
            .accept_before(2, 2, 1, Priority::Normal, Some(hint.clone()))
            .unwrap();
        queue
            .accept_before(3, 3, 1, Priority::Realtime, Some(hint.clone()))
            .unwrap();
        assert_eq!(queue.deadline_handles, [1, 0, 1]);
        // Cancellation removes a pending handle, and its terminal slot stays owned.
        let cancelled = queue.take(3).unwrap();
        assert_eq!(queue.deadline_handles, [1, 0, 0]);
        queue.finish(3, cancelled.slot);
        let active = queue.take(2).unwrap();
        assert_eq!(queue.deadline_handles, [0; LANE_COUNT]);
        let ordinary = queue
            .pop_with_clock(|| panic!("FIFO must not read time"))
            .unwrap();
        assert_eq!(ordinary.request, 1);
        queue.requeue(ordinary);
        queue.requeue(active);
        assert_eq!(queue.deadline_handles, [1, 0, 0]);
        hint.pause(true);
        let ordinary = queue
            .pop_with_clock(|| panic!("paused hint has no miss time"))
            .unwrap();
        assert_eq!(ordinary.request, 1);
        queue.requeue(ordinary);
        hint.pause(false);
        let active = queue.pop().unwrap();
        assert_eq!(
            active.request, 2,
            "paused handle dynamically becomes urgent"
        );
        assert_eq!(queue.deadline_handles, [0; LANE_COUNT]);
        queue.discard(active.slot);
        assert!(queue.earliest_deadline().is_none());
        assert_eq!(
            queue
                .pop_with_clock(|| panic!("last-handle removal restores FIFO"))
                .unwrap()
                .request,
            1
        );
    }
}
