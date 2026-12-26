//! Iterative tree execution. A leaf owns properties only while it is active.
use super::*;
use action::Kind;
use std::ops::Bound::{Excluded, Unbounded};

impl Run {
    fn child(&mut self, parent: usize, slot: usize) -> Option<usize> {
        let &child = self.parts[parent].children.get(slot)?;
        self.parts[child].parent = Some((parent, slot));
        Some(child)
    }
}

impl Activities {
    pub fn set_skipping(&mut self, skipping: Option<ReadingId>) {
        if self.skipping != skipping && skipping.is_some() && self.has_active() {
            self.skip_pending = skipping;
            self.begin_round(self.time);
        }
        self.skipping = skipping;
    }
    pub fn has_active(&self) -> bool {
        !self.live.is_empty()
    }
    pub fn needs_time(&self) -> bool {
        self.events.len() > self.drivers || self.springs_moving
    }
    pub fn continuous_time_pending(&self) -> bool {
        self.sampling != 0 || self.clock_events != 0 || self.springs_moving
    }
    pub fn poll_after(&self, sampling: std::time::Duration) -> Option<std::time::Duration> {
        if !self.needs_time() {
            return None;
        }
        let sample = (self.sampling != 0 || self.springs_moving).then_some(sampling);
        // The queue is in time order. Loop boundaries crossed before the
        // sample run in Round::Events, without requesting extra frames.
        for key in &self.events {
            let after = self.deadline_after(key.time());
            if sample.is_some_and(|interval| interval <= after) {
                break;
            }
            if key.needs_wake() {
                return Some(after);
            }
        }
        sample
    }

    /// Finite endpoints and clocks with a pending next() consumer keep their
    /// deadlines when a drawing already occupies the next production slot.
    pub fn deadline_poll_after(&self, vm: &Vm) -> Option<std::time::Duration> {
        let revision = vm.wait_revision();
        if let Some((checked, deadline)) = self.deadline_cache.get()
            && checked == revision
        {
            return deadline.map(|deadline| self.deadline_after(deadline));
        }
        let deadline = self.events.iter().find_map(|key| {
            if !key.needs_wake() {
                return None;
            }
            let required = key.timing != Timing::Clock || {
                let activity = self.live[&key.serial].activity;
                self.waits.iter().any(|&(wait, owner, tick)| {
                    tick.is_some() && owner.same_bits(activity) && vm.wait_is_pending(wait)
                })
            };
            required.then(|| key.time())
        });
        self.deadline_cache.set(Some((revision, deadline)));
        deadline.map(|deadline| self.deadline_after(deadline))
    }

    fn deadline_after(&self, deadline: f64) -> std::time::Duration {
        let seconds = (deadline - self.time).max(0.);
        let mut deadline =
            std::time::Duration::try_from_secs_f64(seconds).unwrap_or(std::time::Duration::MAX);
        // Host clocks use whole nanoseconds. Preserve a future activity deadline
        // when its floating-point remainder rounds below that clock resolution.
        if deadline.as_secs_f64() < seconds {
            deadline = deadline.saturating_add(std::time::Duration::from_nanos(1));
        }
        deadline
    }
    pub fn pending(&self) -> bool {
        self.round.is_some()
    }

    /// Script turns may retire targets or write properties while every producer
    /// is paused. Settle those changes even when no clock wake is scheduled.
    pub fn after_script(&mut self) {
        if self.has_active() {
            self.begin_round(self.time);
        }
    }
    pub(super) fn queue(&mut self, serial: u64, index: usize, time: f64, job: Job) {
        self.jobs.push_back(Work {
            serial,
            index,
            time,
            job,
        });
    }

    fn remove_event(&mut self, key: EventKey) {
        self.events.remove(&key);
        self.deadline_cache.set(None);
        match key.timing {
            Timing::Animation | Timing::Loop => self.sampling -= 1,
            Timing::Clock => self.clock_events -= 1,
            Timing::Driver => {
                self.drivers -= 1;
                if self.drivers == 0 {
                    self.springs_moving = false;
                }
            }
            Timing::Timer => {}
        }
    }

    fn schedule(&mut self, heap: &Heap, serial: u64, index: usize) -> Result<(), AdapterError> {
        let run = self.live.get_mut(&serial).unwrap();
        let continuous = run.parts[0].duration.is_infinite();
        let part = &mut run.parts[index];
        let start = part.started.unwrap();
        let mut duration = part.duration;
        let mut minimum = start;
        let (phase, timing) = match part.kind {
            Kind::Clock => {
                duration *= clock_ticks(heap, run.activity)? as f64 + 1.;
                minimum = self.target_time.max(start);
                self.clock_events += 1;
                (0, Timing::Clock)
            }
            Kind::Spring | Kind::Blend => {
                self.drivers += 1;
                (if part.kind == Kind::Blend { 1 } else { 2 }, Timing::Driver)
            }
            _ if part.motion.as_ref().is_some_and(|m| !m.tracks.is_empty()) => {
                self.sampling += 1;
                (
                    0,
                    if continuous {
                        Timing::Loop
                    } else {
                        Timing::Animation
                    },
                )
            }
            _ => (0, Timing::Timer),
        };
        let deadline = (start + duration).max(minimum.next_up()).to_bits();
        let key = EventKey {
            serial,
            index,
            deadline,
            phase,
            timing,
        };
        self.events.insert(key);
        self.deadline_cache.set(None);
        part.event = Some(key);
        Ok(())
    }

    pub(super) fn retire(
        &mut self,
        heap: &mut Heap,
        serial: u64,
        mut result: State,
        freeze: Option<f64>,
    ) -> Result<(), AdapterError> {
        let mut run = self.live.remove(&serial).unwrap();
        let activity = run.activity;
        for index in run.active {
            let part = &mut run.parts[index];
            if let Some(key) = part.event.take() {
                self.remove_event(key);
            }
            if let Some(motion) = &mut part.motion {
                if let Some(time) = freeze
                    && let Some(start) = &mut part.started
                    && !part.kind.is_driver()
                    && motion
                        .sample(
                            heap,
                            start,
                            run.paused.unwrap_or(time),
                            part.duration,
                            false,
                            false,
                        )
                        .is_err()
                {
                    result = State::Failed;
                }
                motion.release(heap, activity)?;
            }
        }
        root_set(heap, activity, RootSlot::State, Value::int(result as i64))?;
        root_set(heap, activity, RootSlot::Description, Value::NULL)?;
        root_set(heap, activity, RootSlot::Owner, Value::NULL)?;
        self.waits_dirty = true;
        heap.release_root(run.root)?;
        Ok(())
    }

    fn activate(
        &mut self,
        heap: &mut Heap,
        serial: u64,
        index: usize,
        time: f64,
    ) -> Result<(), AdapterError> {
        let run = self.live.get_mut(&serial).unwrap();
        run.started = true;
        let activity = run.activity;
        let forcing = run.forcing;
        if let Some((parent, slot)) = run.parts[index].parent
            && run.parts[parent].kind == Kind::Parallel
            && let Some(next) = run.child(parent, slot + 1)
        {
            self.jobs.push_back(Work {
                serial,
                index: next,
                time,
                job: Job::Activate,
            });
        }
        let part = &mut run.parts[index];
        if !part.kind.is_leaf() {
            part.remaining = part.children.len();
            part.iteration = if forcing {
                part.times.unwrap_or(1).saturating_sub(1)
            } else {
                0
            };
            let child = run.child(index, 0).unwrap();
            self.queue(serial, child, time, Job::Activate);
            return Ok(());
        }
        let immediate = forcing || part.duration == 0.;
        if let Some(motion) = &mut part.motion {
            let Ok(displaced) = motion.prepare(heap, activity) else {
                return self.retire(heap, serial, State::Failed, None);
            };
            for old in displaced {
                let prior = super::serial(heap, old)?;
                self.retire(heap, prior, State::Stopped, Some(time))?;
            }
        }
        let run = self.live.get_mut(&serial).unwrap();
        let part = &mut run.parts[index];
        part.active_slot = run.active.len();
        run.active.push(index);
        part.started = Some(time);
        if let Some(motion) = &mut part.motion
            && motion.start(heap, activity, immediate).is_err()
        {
            return self.retire(heap, serial, State::Failed, None);
        }
        if immediate {
            self.leaf_done(heap, serial, index, time)
        } else {
            self.schedule(heap, serial, index)
        }
    }

    /// Rebase only the clock whose foreground wait just replayed. Its next
    /// live deadline is one interval after the restored reading boundary.
    pub(in crate::aside) fn replay_tick(
        &mut self,
        heap: &mut Heap,
        clock: Value,
        count: Value,
    ) -> Result<(), AdapterError> {
        tagged(heap, clock, ACTIVITY)?;
        let ticks = heap
            .as_int(count)
            .ok_or(AdapterError::Input("invalid clock tick"))?;
        let part = self
            .live
            .get_mut(&serial(heap, clock)?)
            .filter(|run| run.activity.same_bits(clock))
            .map(|run| &mut run.parts[0])
            .ok_or(AdapterError::Input("expected a running clock"))?;
        let key = part
            .event
            .filter(|event| event.timing == Timing::Clock)
            .ok_or(AdapterError::Input("expected a running clock"))?;
        let elapsed = ticks as f64 * part.duration;
        if ticks <= clock_ticks(heap, clock)? || !elapsed.is_finite() {
            return Err(AdapterError::Input("invalid clock tick"));
        }
        part.started = Some(self.time - elapsed);
        self.waits_dirty = true;
        self.publish_tick(heap, key, ticks)
    }

    fn publish_tick(
        &mut self,
        heap: &mut Heap,
        key: EventKey,
        ticks: i64,
    ) -> Result<(), AdapterError> {
        let run = &self.live[&key.serial];
        let elapsed = ticks as f64 * run.parts[key.index].duration;
        let value = heap.int(ticks)?;
        observable::publish(heap, run.activity, CLOCK_TICKS, value)?;
        observable::publish(heap, run.activity, CLOCK_ELAPSED, Value::float(elapsed))?;
        self.remove_event(key);
        self.schedule(heap, key.serial, key.index)
    }

    fn leaf_done(
        &mut self,
        heap: &mut Heap,
        serial: u64,
        index: usize,
        time: f64,
    ) -> Result<(), AdapterError> {
        let run = self.live.get_mut(&serial).unwrap();
        let activity = run.activity;
        let part = &mut run.parts[index];
        let start = part.started.unwrap();
        let key = part.event.take();
        if part.kind == Kind::Clock {
            let ticks = ((self.target_time.max(time) - start) / part.duration).floor();
            if ticks >= i64::MAX as f64 {
                return Err(AdapterError::Input("clock tick count overflow"));
            }
            return self.publish_tick(heap, key.unwrap(), ticks as i64);
        }
        let failed = if let Some(motion) = &mut part.motion {
            let failed = motion
                .sample(
                    heap,
                    part.started.as_mut().unwrap(),
                    time,
                    part.duration,
                    true,
                    false,
                )
                .is_err();
            motion.release(heap, activity)?;
            failed
        } else {
            false
        };
        let slot = part.active_slot;
        part.started = None;
        run.active.swap_remove(slot);
        if let Some(&moved) = run.active.get(slot) {
            run.parts[moved].active_slot = slot;
        }
        if let Some(key) = key {
            self.remove_event(key);
        }
        if failed {
            return self.retire(heap, serial, State::Failed, None);
        }
        self.queue(serial, index, time, Job::Complete);
        Ok(())
    }

    fn complete(
        &mut self,
        heap: &mut Heap,
        serial: u64,
        index: usize,
        time: f64,
    ) -> Result<(), AdapterError> {
        let run = self.live.get_mut(&serial).unwrap();
        let Some((parent, slot)) = run.parts[index].parent else {
            return self.retire(heap, serial, State::Completed, None);
        };
        let group = &mut run.parts[parent];
        match group.kind {
            Kind::Sequence => {
                if let Some(next) = run.child(parent, slot + 1) {
                    self.queue(serial, next, time, Job::Activate);
                    return Ok(());
                }
            }
            Kind::Parallel => {
                group.remaining -= 1;
                if group.remaining > 0 {
                    return Ok(());
                }
            }
            Kind::Repeat => {
                if group.times.is_none_or(|times| group.iteration < times - 1) {
                    if let Some(times) = group.times {
                        group.iteration = if run.forcing {
                            times - 1
                        } else {
                            group.iteration + 1
                        };
                    }
                    self.queue(serial, index, time, Job::Activate);
                    return Ok(());
                }
            }
            _ => unreachable!("leaf has children"),
        }
        self.queue(serial, parent, time, Job::Complete);
        Ok(())
    }

    pub(super) fn command(
        &mut self,
        heap: &mut Heap,
        serial: u64,
        command: Command,
    ) -> Result<(), AdapterError> {
        let run = self.live.get_mut(&serial).unwrap();
        let job = match command {
            Command::Pause if run.paused.is_none() => {
                run.paused = Some(self.time);
                Job::Pause
            }
            Command::Resume if run.paused.is_some() => {
                let shift = self.time - run.paused.take().unwrap();
                if run.skip.is_some() && self.skipping == run.skip {
                    run.forcing = true;
                    Job::Finish
                } else {
                    Job::Resume(shift)
                }
            }
            Command::Finish if !run.forcing => {
                run.paused = None;
                run.forcing = true;
                Job::Finish
            }
            Command::Stop => return self.retire(heap, serial, State::Stopped, None),
            _ => return Ok(()),
        };
        if !run.started {
            if run.paused.is_none() {
                self.queue(serial, 0, self.time, Job::Activate);
            }
        } else {
            for &index in &run.active {
                self.jobs.push_back(Work {
                    serial,
                    index,
                    time: self.time,
                    job,
                });
            }
        }
        Ok(())
    }

    fn execute(&mut self, heap: &mut Heap, work: Work) -> Result<(), AdapterError> {
        let Work {
            serial,
            index,
            time,
            job,
        } = work;
        let Some(run) = self.live.get_mut(&serial) else {
            return Ok(());
        };
        match job {
            Job::Activate => self.activate(heap, serial, index, time),
            Job::Complete => self.complete(heap, serial, index, time),
            Job::Finish => self.leaf_done(heap, serial, index, time),
            Job::Pause => {
                if let Some(key) = run.parts[index].event.take() {
                    self.remove_event(key);
                }
                Ok(())
            }
            Job::Resume(shift) => {
                *run.parts[index].started.as_mut().unwrap() += shift;
                self.schedule(heap, serial, index)
            }
        }
    }

    pub(super) fn begin_round(&mut self, target: f64) {
        if self.round.is_none() {
            self.clock_round = false;
            self.target_time = target;
            self.round = Some(Round::CheckHosts);
        }
    }

    fn reconcile(
        &mut self,
        heap: &mut Heap,
        serial: u64,
        index: usize,
        skipping: Option<ReadingId>,
    ) -> Result<(), AdapterError> {
        let run = &self.live[&serial];
        let owner_lost = if index == 0 {
            let owner = root_get(heap, run.activity, RootSlot::Owner)?;
            present(owner) && heap.host_fields(owner).is_err()
        } else {
            false
        };
        let status = if owner_lost {
            Some(State::Cancelled)
        } else {
            run.parts[index]
                .motion
                .as_ref()
                .and_then(|motion| motion.status(heap, run.activity))
        };
        if status.is_none() && index + 1 < run.parts.len() {
            self.round = Some(Round::Reconcile {
                serial,
                index: index + 1,
                skipping,
            });
        } else {
            self.round = Some(
                match self.live.range((Excluded(serial), Unbounded)).next() {
                    Some((&next, _)) => Round::Reconcile {
                        serial: next,
                        index: 0,
                        skipping,
                    },
                    None => Round::Events,
                },
            );
            if let Some(result) = status {
                self.retire(heap, serial, result, None)?;
            } else if skipping.is_some()
                && run.skip == skipping
                && run.paused.is_none()
                && run.started
            {
                self.command(heap, serial, Command::Finish)?;
            }
        }
        Ok(())
    }

    pub(in crate::aside) fn drain(
        &mut self,
        vm: &mut Vm,
        budget: u32,
    ) -> Result<ActivityProgress, AdapterError> {
        let mut work = 0;
        let heap = vm.heap_mut();
        while let Some(round) = self.round
            && work < budget
        {
            match round {
                Round::CheckHosts => {
                    let skipping = self.skip_pending.take().or(self.skipping);
                    let revisions = (
                        heap.host_retirement_revision(),
                        heap.claim_revision(),
                        heap.binding_revision(),
                        skipping,
                    );
                    self.round = Some(Round::Events);
                    if self.reconciled_hosts != Some(revisions) {
                        self.reconciled_hosts = Some(revisions);
                        if let Some((&serial, _)) = self.live.first_key_value() {
                            self.round = Some(Round::Reconcile {
                                serial,
                                index: 0,
                                skipping,
                            });
                        }
                    }
                    continue;
                }
                Round::Reconcile {
                    serial,
                    index,
                    skipping,
                } => self.reconcile(heap, serial, index, skipping)?,
                Round::Events => {
                    let until = self
                        .jobs
                        .front()
                        .map_or(self.target_time, |job| self.target_time.min(job.time));
                    if let Some(&key) = self.events.first()
                        && key.time() <= until
                    {
                        self.leaf_done(heap, key.serial, key.index, key.time())?;
                        self.waits_dirty |= key.timing == Timing::Clock;
                    } else if let Some(job) = self.jobs.pop_front() {
                        self.execute(heap, job)?;
                    } else {
                        self.springs_moving = false;
                        if self.sampling == 0 && self.drivers == 0 {
                            self.finish_sample();
                        } else {
                            self.round = Some(Round::Sample(None));
                        }
                        continue;
                    }
                }
                Round::Sample(after) => {
                    let next = match after {
                        None => self.events.first(),
                        Some(key) => self.events.range((Excluded(key), Unbounded)).next(),
                    };
                    let Some(&key) = next else {
                        self.finish_sample();
                        continue;
                    };
                    self.round = Some(Round::Sample(Some(key)));
                    let part = &mut self.live.get_mut(&key.serial).unwrap().parts[key.index];
                    if let Some(motion) = &mut part.motion {
                        let earlier_driver =
                            after.is_some_and(|prev| prev.timing == Timing::Driver);
                        match motion.sample(
                            heap,
                            part.started.as_mut().unwrap(),
                            self.target_time,
                            part.duration,
                            false,
                            earlier_driver,
                        ) {
                            Ok(moving) => self.springs_moving |= moving,
                            Err(_) => self.retire(heap, key.serial, State::Failed, None)?,
                        }
                    }
                }
            }
            work += 1;
        }
        Ok(ActivityProgress {
            work,
            pending: self.round.is_some(),
            woke: false,
        })
    }
    fn finish_sample(&mut self) {
        self.time = self.target_time;
        self.round = self.skip_pending.map(|_| Round::CheckHosts);
    }

    pub(in crate::aside) fn observe_time(&mut self, seconds: f64) -> Result<(), AdapterError> {
        if !seconds.is_finite() || seconds < self.observed_time {
            return Err(AdapterError::Input(
                "activity clock must be finite and monotonic",
            ));
        }
        self.observed_time = seconds;
        Ok(())
    }

    pub fn advance(&mut self, vm: &mut Vm, budget: u32) -> Result<ActivityProgress, AdapterError> {
        let seconds = self.observed_time;
        let mut work = 0;
        // Maintenance has no elapsed time of its own. Finish it before sampling
        // this host clock, while a partially sampled clock round keeps its time.
        if self.round.is_some() && !self.clock_round {
            let progress = self.drain(vm, budget)?;
            if progress.pending {
                return Ok(progress);
            }
            work = progress.work;
        }
        if self.round.is_none() {
            // Commands and script writes explicitly start maintenance rounds.
            // Once those settle, an unchanged clock must yield to script work.
            if !self.has_active() || seconds == self.time {
                self.time = seconds;
                return Ok(ActivityProgress {
                    work,
                    pending: false,
                    woke: false,
                });
            }
            self.begin_round(seconds);
            self.clock_round = true;
        }
        let mut progress = self.drain(vm, budget - work)?;
        progress.work += work;
        Ok(progress)
    }
}
