//! Iterative tree execution. A leaf owns properties only while it is active.
use super::*;
use action::Kind;
use graph::{Job, Phase, Slot, Track, get, int, kind, node, phase, set, track, track_source};

impl Activities {
    pub fn recent_completion_waits(&self) -> (Option<WaitId>, impl Iterator<Item = WaitId> + '_) {
        // The VM revision invalidates completed waits. New registrations are
        // identified separately by the last subscription in this activity list.
        let newest = self.waits.last().map(|&(wait, _, _)| wait);
        let completions = self
            .waits
            .iter()
            .rev()
            .take(8)
            .filter_map(|&(wait, _, tick)| tick.is_none().then_some(wait));
        (newest, completions)
    }

    pub fn set_skipping(&mut self, skipping: Option<ReadingId>) {
        if self.skipping != skipping && skipping.is_some() && self.has_active() {
            self.skip_pending = skipping;
            self.begin_round(self.time);
        }
        self.skipping = skipping;
    }
    pub fn has_active(&self) -> bool {
        self.head.is_some()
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
        for key in self.events.keys() {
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
        let heap = vm.heap();
        let deadline = self.events.iter().find_map(|(key, &leaf)| {
            if !key.needs_wake() {
                return None;
            }
            let required = key.timing != Timing::Clock || {
                let activity = get(heap, leaf, Slot::Activity).expect("indexed clock owner");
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

    pub(super) fn first(&self, heap: &Heap) -> Result<Value, AdapterError> {
        Ok(self
            .head
            .map(|root| heap.root_value(root))
            .transpose()?
            .unwrap_or(Value::NULL))
    }

    pub(super) fn job_head(&self, heap: &Heap) -> Result<Value, AdapterError> {
        Ok(self
            .jobs
            .map(|root| heap.root_value(root))
            .transpose()?
            .unwrap_or(Value::NULL))
    }

    pub(super) fn queue(
        &mut self,
        heap: &mut Heap,
        leaf: Value,
        job: Job,
        time: f64,
        front: bool,
    ) -> Result<(), AdapterError> {
        set(heap, leaf, Slot::JobKind, Value::int(job as i64))?;
        set(heap, leaf, Slot::JobTime, Value::float(time))?;
        if front {
            set(heap, leaf, Slot::JobNext, self.job_head(heap)?)?;
            heap.set_root(self.jobs.unwrap(), leaf)?;
            if self.job_tail.is_none() {
                self.job_tail = Some(leaf);
            }
        } else {
            set(heap, leaf, Slot::JobNext, Value::NULL)?;
            if let Some(tail) = self.job_tail {
                set(heap, tail, Slot::JobNext, leaf)?;
            } else {
                heap.set_root(self.jobs.unwrap(), leaf)?;
            }
            self.job_tail = Some(leaf);
        }
        Ok(())
    }

    fn pop_job(&mut self, heap: &mut Heap) -> Result<(Value, Job, f64), AdapterError> {
        let leaf = self.job_head(heap)?;
        let next = get(heap, leaf, Slot::JobNext)?;
        let job = match int(heap, leaf, Slot::JobKind)? {
            0 => Job::Activate,
            1 => Job::Complete,
            _ => unreachable!("private job schema"),
        };
        let time = get(heap, leaf, Slot::JobTime)?.as_float().unwrap();
        heap.set_root(self.jobs.unwrap(), next)?;
        if !present(next) {
            self.job_tail = None;
        }
        set(heap, leaf, Slot::JobNext, Value::NULL)?;
        set(heap, leaf, Slot::JobKind, Value::NULL)?;
        Ok((leaf, job, time))
    }

    fn event_key(
        heap: &Heap,
        leaf: Value,
        kind: Kind,
        deadline: f64,
    ) -> Result<EventKey, AdapterError> {
        let activity = get(heap, leaf, Slot::Activity)?;
        let (phase, timing) = match kind {
            Kind::Blend => (1, Timing::Driver),
            Kind::Spring => (2, Timing::Driver),
            Kind::Clock => (0, Timing::Clock),
            Kind::Tween | Kind::Keyframes
                if heap.sequence_len(get(heap, leaf, Slot::Tracks)?)? != 0 =>
            {
                let action = root_get(heap, activity, RootSlot::Description)?;
                if action::duration(heap, action)?.is_infinite() {
                    (0, Timing::Loop)
                } else {
                    (0, Timing::Animation)
                }
            }
            _ => (0, Timing::Timer),
        };
        Ok(EventKey {
            deadline: deadline.to_bits(),
            phase,
            serial: root_get(heap, activity, RootSlot::Serial)?
                .as_int()
                .unwrap() as u64,
            index: int(heap, leaf, Slot::Index)? as u32,
            timing,
        })
    }

    fn remove_event(&mut self, heap: &mut Heap, leaf: Value) -> Result<(), AdapterError> {
        if let Some(deadline) = get(heap, leaf, Slot::Event)?.as_float() {
            let key = Self::event_key(heap, leaf, kind(heap, leaf)?, deadline)?;
            self.deadline_cache.set(None);
            self.events.remove(&key);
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
            set(heap, leaf, Slot::Event, Value::NULL)?;
        }
        Ok(())
    }

    pub(super) fn schedule(&mut self, heap: &mut Heap, leaf: Value) -> Result<(), AdapterError> {
        let start = get(heap, leaf, Slot::StartedAt)?.as_float().unwrap();
        let action = get(heap, leaf, Slot::Action)?;
        let kind = action::kind(heap, action)?;
        let clock = kind == Kind::Clock;
        let duration = if clock {
            let activity = get(heap, leaf, Slot::Activity)?;
            let ticks = heap
                .host_property(PropertyId {
                    host: activity,
                    field: 0,
                })?
                .as_int()
                .unwrap();
            (ticks as f64 + 1.) * payload(heap, action, action::TIMES)?.as_float().unwrap()
        } else {
            action::duration(heap, action)?
        };
        // A positive duration must move the clock even below its current ULP.
        let minimum = if clock {
            self.target_time.max(start)
        } else {
            start
        };
        let deadline = (start + duration).max(minimum.next_up());
        // Current Root may resume a restored leaf before adoption rebases it.
        // Replace its previous deadline and counter contribution together.
        self.remove_event(heap, leaf)?;
        let key = Self::event_key(heap, leaf, kind, deadline)?;
        self.deadline_cache.set(None);
        self.events.insert(key, leaf);
        match key.timing {
            Timing::Animation | Timing::Loop => self.sampling += 1,
            Timing::Clock => self.clock_events += 1,
            Timing::Driver => {
                self.drivers += 1;
                // An adopted spring needs a sample to recover its saved velocity.
                self.springs_moving = true;
            }
            Timing::Timer => {}
        }
        set(heap, leaf, Slot::Event, Value::float(deadline))
    }

    fn sample(heap: &mut Heap, leaf: Value, time: f64, end: bool) -> Result<(), AdapterError> {
        let action = get(heap, leaf, Slot::Action)?;
        let kind = action::kind(heap, action)?;
        if !matches!(kind, Kind::Tween | Kind::Keyframes) {
            return Ok(());
        }
        let duration = action::duration(heap, action)?;
        let start_time = get(heap, leaf, Slot::StartedAt)?.as_float().unwrap();
        let parameters = payload(heap, action, PARAMETERS)?;
        let interval = if kind == Kind::Keyframes && !end {
            Some(action::motion::interval(
                heap,
                parameters,
                time - start_time,
            )?)
        } else {
            None
        };
        let t = if let Some((_, _, fraction)) = interval {
            fraction
        } else if end || duration == 0. {
            1.
        } else {
            ((time - start_time) / duration).clamp(0., 1.)
        };
        let easing = match interval {
            Some((_, row, _)) => heap.sequence_get(row, 1)?,
            None => parameters,
        };
        let t = if t == 0. || t == 1. {
            t
        } else if let Some(code) = easing.as_int() {
            super::easing::Easing::from_code(code).sample(t)
        } else {
            let value = aside_std::sample_curve(heap, easing, t)?;
            if !value.is_finite() {
                return Err(AdapterError::Input("tween curve sample must be finite"));
            }
            value
        };
        let target = payload(heap, action, TARGET)?;
        let tracks = get(heap, leaf, Slot::Tracks)?;
        for (channel, i) in (0..heap.sequence_len(tracks)?)
            .step_by(Track::LEN)
            .enumerate()
        {
            let field = track(heap, tracks, i, Track::Field)?.as_int().unwrap() as u32;
            let (start, end) = if let Some((a, b, _)) = interval {
                let index = channel as u32 + 2;
                (
                    stage::number(heap.sequence_get(a, index)?)?,
                    stage::number(heap.sequence_get(b, index)?)?,
                )
            } else {
                (
                    track(heap, tracks, i, Track::Start)?.as_float().unwrap(),
                    track(heap, tracks, i, Track::End)?.as_float().unwrap(),
                )
            };
            let value = Value::float(if t == 1. {
                end
            } else {
                start * (1. - t) + end * t
            });
            let property = PropertyId {
                host: target,
                field,
            };
            if !value.same_bits(heap.host_property(property)?) {
                heap.write_host_property(property, value, false)?;
            }
        }
        Ok(())
    }

    fn release_claims(heap: &mut Heap, leaf: Value) -> Result<(), AdapterError> {
        let tracks = get(heap, leaf, Slot::Tracks)?;
        for i in (0..heap.sequence_len(tracks)?).step_by(Track::LEN) {
            if let Some(source) = track_source(heap, tracks, i)? {
                if heap.property_fields(source.host).is_ok()
                    && heap.property_claim(source)?.same_bits(leaf)
                {
                    heap.set_property_claim(source, Value::NULL)?;
                }
                heap.set_field(tracks, i + Track::SourceHost as u32, Value::NULL)?;
                heap.set_field(tracks, i + Track::SourceField as u32, Value::NULL)?;
            }
        }
        Ok(())
    }

    fn leaf_done(&mut self, heap: &mut Heap, leaf: Value, time: f64) -> Result<(), AdapterError> {
        if kind(heap, leaf)? == Kind::Clock {
            let action = get(heap, leaf, Slot::Action)?;
            let activity = get(heap, leaf, Slot::Activity)?;
            let start = get(heap, leaf, Slot::StartedAt)?.as_float().unwrap();
            let interval = payload(heap, action, action::TIMES)?.as_float().unwrap();
            let ticks = ((self.target_time.max(time) - start) / interval).floor();
            if ticks >= i64::MAX as f64 {
                return Err(AdapterError::Input("clock tick count overflow"));
            }
            self.remove_event(heap, leaf)?;
            super::super::observable::publish(heap, activity, 0, Value::int(ticks as i64))?;
            super::super::observable::publish(heap, activity, 1, Value::float(ticks * interval))?;
            return self.schedule(heap, leaf);
        }
        if Self::sample(heap, leaf, time, true).is_err() {
            let activity = get(heap, leaf, Slot::Activity)?;
            return self.begin_cleanup(heap, activity, State::Failed, None);
        }
        self.remove_event(heap, leaf)?;
        Self::release_claims(heap, leaf)?;
        self.node_done(heap, leaf, time)
    }

    fn node_done(
        &mut self,
        heap: &mut Heap,
        current: Value,
        time: f64,
    ) -> Result<(), AdapterError> {
        set(heap, current, Slot::Phase, Value::int(Phase::Done as i64))?;
        self.queue(heap, current, Job::Complete, time, false)
    }

    fn activate(&mut self, heap: &mut Heap, current: Value, time: f64) -> Result<(), AdapterError> {
        let activity = get(heap, current, Slot::Activity)?;
        let action = get(heap, current, Slot::Action)?;
        let forcing = root_get(heap, activity, RootSlot::Forcing)?
            .as_bool()
            .unwrap();
        if phase(heap, current)? != Phase::Starting {
            set(
                heap,
                current,
                Slot::Phase,
                Value::int(Phase::Starting as i64),
            )?;
            set(
                heap,
                current,
                Slot::Remaining,
                get(heap, current, Slot::ChildCount)?,
            )?;
            let iteration = if forcing && kind(heap, current)? == Kind::Repeat {
                payload(heap, action, action::TIMES)?
                    .as_int()
                    .unwrap_or(1)
                    .saturating_sub(1)
            } else {
                0
            };
            set(heap, current, Slot::Iteration, Value::int(iteration))?;
            let parent_index = int(heap, current, Slot::Parent)?;
            let sibling = int(heap, current, Slot::Sibling)?;
            if parent_index >= 0
                && sibling >= 0
                && kind(heap, node(heap, activity, parent_index)?)? == Kind::Parallel
            {
                self.queue(
                    heap,
                    node(heap, activity, sibling)?,
                    Job::Activate,
                    time,
                    false,
                )?;
            }
        }
        if !kind(heap, current)?.is_leaf() {
            set(heap, current, Slot::Phase, Value::int(Phase::Active as i64))?;
            let child = int(heap, current, Slot::FirstChild)?;
            return if child < 0 {
                self.node_done(heap, current, time)
            } else {
                self.queue(
                    heap,
                    node(heap, activity, child)?,
                    Job::Activate,
                    time,
                    false,
                )
            };
        }
        if matches!(kind(heap, current)?, Kind::Delay | Kind::Clock) {
            return self.start_leaf(heap, current, time, forcing);
        }
        let target = payload(heap, action, TARGET)?;
        let tracks = get(heap, current, Slot::Tracks)?;
        let goals = payload(heap, action, GOALS)?;
        let action_kind = kind(heap, current)?;
        if action_kind.is_driver()
            && action::motion::driver::check_inputs(heap, action, action_kind).is_err()
        {
            return self.begin_cleanup(heap, activity, State::Cancelled, None);
        }
        // Check this segment before stopping any other producer. Future segments
        // are intentionally read here, after prior segments and script changes.
        for i in (0..heap.sequence_len(tracks)?).step_by(Track::LEN) {
            let field = track(heap, tracks, i, Track::Field)?.as_int().unwrap() as u32;
            let end = track(heap, tracks, i, Track::End)?;
            let explicit =
                heap.sequence_get(goals, i / Track::LEN as u32 * action::GOAL_LEN as u32 + 1)?;
            let start = if present(explicit) {
                explicit
            } else {
                heap.host_property(PropertyId {
                    host: target,
                    field,
                })?
            };
            if stage::number(start).is_err()
                || present(explicit)
                    && heap
                        .validate_property_write(
                            PropertyId {
                                host: target,
                                field,
                            },
                            start,
                        )
                        .is_err()
                || heap
                    .validate_property_write(
                        PropertyId {
                            host: target,
                            field,
                        },
                        end,
                    )
                    .is_err()
            {
                return self.begin_cleanup(heap, activity, State::Failed, None);
            }
        }
        for i in (0..heap.sequence_len(tracks)?).step_by(Track::LEN) {
            let field = track(heap, tracks, i, Track::Field)?.as_int().unwrap() as u32;
            let (source, writable) = heap.property_source(PropertyId {
                host: target,
                field,
            })?;
            if !writable {
                return self.begin_cleanup(heap, activity, State::Failed, None);
            }
            for previous in (0..i).step_by(Track::LEN) {
                let field = track(heap, tracks, previous, Track::Field)?
                    .as_int()
                    .unwrap() as u32;
                let other = heap
                    .property_source(PropertyId {
                        host: target,
                        field,
                    })?
                    .0;
                if other.host.same_bits(source.host) && other.field == source.field {
                    return self.begin_cleanup(heap, activity, State::Failed, None);
                }
            }
            let old = heap.property_claim(source)?;
            if present(old) && !old.same_bits(current) {
                let old_activity = get(heap, old, Slot::Activity)?;
                if old_activity.same_bits(activity) {
                    return self.begin_cleanup(heap, activity, State::Failed, None);
                }
                self.begin_cleanup(heap, old_activity, State::Stopped, Some(time))?;
                return self.queue(heap, current, Job::Activate, time, true);
            }
        }
        for i in (0..heap.sequence_len(tracks)?).step_by(Track::LEN) {
            let field = track(heap, tracks, i, Track::Field)?.as_int().unwrap() as u32;
            let explicit =
                heap.sequence_get(goals, i / Track::LEN as u32 * action::GOAL_LEN as u32 + 1)?;
            let start = stage::number(if present(explicit) {
                explicit
            } else {
                heap.host_property(PropertyId {
                    host: target,
                    field,
                })?
            })?;
            let initial = if action_kind == Kind::Spring {
                0.
            } else {
                start
            };
            heap.set_field(tracks, i + Track::Start as u32, Value::float(initial))?;
            heap.set_field(
                tracks,
                i + Track::Version as u32,
                Value::int(heap.host_write_version(target, field)? as i64),
            )?;
            let source = heap
                .property_source(PropertyId {
                    host: target,
                    field,
                })?
                .0;
            heap.set_field(tracks, i + Track::SourceHost as u32, source.host)?;
            heap.set_field(
                tracks,
                i + Track::SourceField as u32,
                Value::int(i64::from(source.field)),
            )?;
            heap.set_property_claim(source, current)?;
        }
        // Explicit starts belong to activation, including every repeat.
        // Zero duration and finish publish only their endpoint.
        if !forcing && action::duration(heap, action)? != 0. {
            for i in (0..heap.sequence_len(tracks)?).step_by(Track::LEN) {
                let explicit =
                    heap.sequence_get(goals, i / Track::LEN as u32 * action::GOAL_LEN as u32 + 1)?;
                if present(explicit) {
                    let field = track(heap, tracks, i, Track::Field)?.as_int().unwrap() as u32;
                    heap.write_host_property(
                        PropertyId {
                            host: target,
                            field,
                        },
                        explicit,
                        false,
                    )?;
                }
            }
        }
        self.start_leaf(heap, current, time, forcing)
    }

    fn start_leaf(
        &mut self,
        heap: &mut Heap,
        current: Value,
        time: f64,
        forcing: bool,
    ) -> Result<(), AdapterError> {
        let action = get(heap, current, Slot::Action)?;
        set(heap, current, Slot::StartedAt, Value::float(time))?;
        set(heap, current, Slot::Phase, Value::int(Phase::Active as i64))?;
        if forcing || action::duration(heap, action)? == 0. {
            self.leaf_done(heap, current, time)
        } else {
            self.schedule(heap, current)
        }
    }

    fn complete(&mut self, heap: &mut Heap, current: Value, time: f64) -> Result<(), AdapterError> {
        let activity = get(heap, current, Slot::Activity)?;
        let parent_index = int(heap, current, Slot::Parent)?;
        if parent_index < 0 {
            return self.begin_cleanup(heap, activity, State::Completed, None);
        }
        let parent = node(heap, activity, parent_index)?;
        match kind(heap, parent)? {
            Kind::Tween
            | Kind::Keyframes
            | Kind::Blend
            | Kind::Spring
            | Kind::Delay
            | Kind::Clock => {
                unreachable!("leaf actions have no children")
            }
            Kind::Sequence => {
                let sibling = int(heap, current, Slot::Sibling)?;
                if sibling >= 0 {
                    self.queue(
                        heap,
                        node(heap, activity, sibling)?,
                        Job::Activate,
                        time,
                        false,
                    )
                } else {
                    self.node_done(heap, parent, time)
                }
            }
            Kind::Parallel => {
                let remaining = int(heap, parent, Slot::Remaining)? - 1;
                set(heap, parent, Slot::Remaining, Value::int(remaining))?;
                if remaining == 0 {
                    self.node_done(heap, parent, time)?;
                }
                Ok(())
            }
            Kind::Repeat => {
                let action = get(heap, parent, Slot::Action)?;
                let times = payload(heap, action, action::TIMES)?.as_int();
                let iteration = int(heap, parent, Slot::Iteration)?;
                if times.is_some_and(|count| iteration >= count - 1) {
                    return self.node_done(heap, parent, time);
                }
                if let Some(count) = times {
                    let next = if root_get(heap, activity, RootSlot::Forcing)?
                        .as_bool()
                        .unwrap()
                    {
                        count - 1
                    } else {
                        iteration + 1
                    };
                    set(heap, parent, Slot::Iteration, Value::int(next))?;
                }
                self.queue(heap, current, Job::Activate, time, false)
            }
        }
    }

    pub(super) fn begin_cleanup(
        &mut self,
        heap: &mut Heap,
        activity: Value,
        result: State,
        freeze: Option<f64>,
    ) -> Result<(), AdapterError> {
        let status = state(heap, activity)?;
        if terminal(status) || status == State::Cleaning {
            return Ok(());
        }
        debug_assert!(self.cleanup.is_none());
        if self
            .control
            .as_ref()
            .is_some_and(|control| control.activity.same_bits(activity))
        {
            self.control = None;
        }
        root_set(
            heap,
            activity,
            RootSlot::State,
            Value::int(State::Cleaning as i64),
        )?;
        // Paused activities freeze at the time of their pause, not takeover time.
        let freeze = if freeze.is_some() && status == State::Paused {
            Some(
                root_get(heap, activity, RootSlot::PausedAt)?
                    .as_float()
                    .unwrap(),
            )
        } else {
            freeze
        };
        self.cleanup = Some(Cleanup {
            activity,
            index: 0,
            result,
            freeze,
        });
        Ok(())
    }

    fn cleanup_one(&mut self, heap: &mut Heap) -> Result<(), AdapterError> {
        let cleanup = self.cleanup.as_mut().unwrap();
        let activity = cleanup.activity;
        let graph = root_get(heap, activity, RootSlot::Graph)?;
        if cleanup.index < heap.sequence_len(graph)? {
            let current = heap.sequence_get(graph, cleanup.index)?;
            cleanup.index += 1;
            let freeze = cleanup.freeze;
            if kind(heap, current)?.is_leaf() {
                if phase(heap, current)? == Phase::Active {
                    if let Some(time) = freeze
                        && Self::sample(heap, current, time, false).is_err()
                    {
                        cleanup.result = State::Failed;
                    }
                    Self::release_claims(heap, current)?;
                }
                self.remove_event(heap, current)?;
            }
            // Queued tombstones retain only JobNext until they are popped.
            for slot in [Slot::Activity, Slot::Action, Slot::Tracks] {
                set(heap, current, slot, Value::NULL)?;
            }
            return Ok(());
        }
        let result = cleanup.result;
        self.cleanup = None;
        let next = root_get(heap, activity, RootSlot::Next)?;
        let previous = root_get(heap, activity, RootSlot::Previous)?;
        if present(previous) {
            root_set(heap, previous, RootSlot::Next, next)?;
        } else {
            heap.set_root(self.head.unwrap(), next)?;
        }
        if present(next) {
            root_set(heap, next, RootSlot::Previous, previous)?;
        }
        if let Some(Round::Reconcile(scan, _)) = &mut self.round
            && scan.is_some_and(|scan| scan.activity.same_bits(activity))
        {
            *scan = present(next).then_some(Scan {
                activity: next,
                index: 0,
            });
        }
        root_set(heap, activity, RootSlot::State, Value::int(result as i64))?;
        for slot in [
            RootSlot::Description,
            RootSlot::Owner,
            RootSlot::Graph,
            RootSlot::Next,
            RootSlot::Previous,
            RootSlot::SkipReading,
        ] {
            root_set(heap, activity, slot, Value::NULL)?;
        }
        if !present(self.first(heap)?)
            && let Some(root) = self.head.take()
        {
            heap.release_root(root)?;
        }
        Ok(())
    }

    fn reconcile(
        &mut self,
        heap: &mut Heap,
        activity: Value,
        current: Value,
    ) -> Result<(), AdapterError> {
        let owner = root_get(heap, activity, RootSlot::Owner)?;
        if present(owner) && heap.host_fields(owner).is_err() {
            return self.begin_cleanup(heap, activity, State::Cancelled, None);
        }
        let kind = kind(heap, current)?;
        if !kind.has_tracks() {
            return Ok(());
        }
        let action = get(heap, current, Slot::Action)?;
        if kind.is_driver() && action::motion::driver::check_inputs(heap, action, kind).is_err() {
            return self.begin_cleanup(heap, activity, State::Cancelled, None);
        }
        let target = payload(heap, action, TARGET)?;
        if heap.property_fields(target).is_err() {
            return self.begin_cleanup(heap, activity, State::Cancelled, None);
        }
        // Check inactive segments as well. Clearing and repopulating a model
        // may reuse field numbers, but it never revives the old references.
        if heap.is_model_table(target)? {
            let goals = payload(heap, action, GOALS)?;
            for i in (0..heap.sequence_len(goals)?).step_by(action::GOAL_LEN) {
                if heap.property_ref(heap.sequence_get(goals, i)?).is_err() {
                    return self.begin_cleanup(heap, activity, State::Cancelled, None);
                }
            }
        }
        if phase(heap, current)? == Phase::Active {
            let tracks = get(heap, current, Slot::Tracks)?;
            for i in (0..heap.sequence_len(tracks)?).step_by(Track::LEN) {
                let field = track(heap, tracks, i, Track::Field)?.as_int().unwrap() as u32;
                let version = track(heap, tracks, i, Track::Version)?.as_int().unwrap() as u64;
                if heap.host_write_version(target, field)? != version {
                    return self.begin_cleanup(heap, activity, State::Stopped, None);
                }
            }
        }
        Ok(())
    }

    pub(super) fn begin_round(&mut self, target: f64) {
        if self.round.is_none() {
            self.clock_round = false;
            self.target_time = target;
            self.round = Some(Round::CheckHosts);
        }
    }

    fn scan_next(heap: &Heap, scan: Scan) -> Result<Option<Scan>, AdapterError> {
        let count = heap.sequence_len(root_get(heap, scan.activity, RootSlot::Graph)?)?;
        if scan.index + 1 < count {
            return Ok(Some(Scan {
                index: scan.index + 1,
                ..scan
            }));
        }
        let next = root_get(heap, scan.activity, RootSlot::Next)?;
        Ok(present(next).then_some(Scan {
            activity: next,
            index: 0,
        }))
    }

    fn control_one(&mut self, heap: &mut Heap) -> Result<(), AdapterError> {
        let control = self.control.as_mut().unwrap();
        let activity = control.activity;
        if state(heap, activity)? == State::Cleaning || terminal(state(heap, activity)?) {
            self.control = None;
            return Ok(());
        }
        let graph = root_get(heap, activity, RootSlot::Graph)?;
        if control.index == heap.sequence_len(graph)? {
            self.control = None;
            return Ok(());
        }
        let current = heap.sequence_get(graph, control.index)?;
        control.index += 1;
        let command = control.command;
        let shift = control.shift;
        // A direct assignment or retired future target cancels before control writes.
        self.reconcile(heap, activity, current)?;
        if self.cleanup.is_some() {
            return Ok(());
        }
        if int(heap, current, Slot::Index)? == 0
            && phase(heap, current)? == Phase::Inactive
            && matches!(command, Command::Resume | Command::Finish)
        {
            return self.queue(heap, current, Job::Activate, self.time, false);
        }
        if kind(heap, current)?.is_leaf() && phase(heap, current)? == Phase::Active {
            match command {
                Command::Pause => self.remove_event(heap, current)?,
                Command::Resume => {
                    let start = get(heap, current, Slot::StartedAt)?.as_float().unwrap();
                    set(heap, current, Slot::StartedAt, Value::float(start + shift))?;
                    self.schedule(heap, current)?;
                }
                Command::Finish => self.leaf_done(heap, current, self.time)?,
                _ => unreachable!("only pause/resume/finish scan leaves"),
            }
        }
        Ok(())
    }

    pub(in crate::aside) fn drain(
        &mut self,
        vm: &mut Vm,
        budget: u32,
    ) -> Result<ActivityProgress, AdapterError> {
        self.waits_dirty |= self.round.is_some();
        let mut work = 0;
        while self.round.is_some() && work < budget {
            work += 1;
            let heap = vm.heap_mut();
            if self.cleanup.is_some() {
                self.cleanup_one(heap)?;
                continue;
            }
            if self.control.is_some()
                && !matches!(self.round, Some(Round::CheckHosts | Round::Reconcile(..)))
            {
                self.control_one(heap)?;
                continue;
            }
            match self.round.unwrap() {
                Round::CheckHosts => {
                    let skipping = self.skip_pending.take().or(self.skipping);
                    let revisions = (
                        heap.host_retirement_revision(),
                        heap.host_write_revision(),
                        if self.drivers == 0 {
                            0
                        } else {
                            heap.binding_revision()
                        },
                        skipping,
                    );
                    self.round = Some(if self.reconciled_hosts == Some(revisions) {
                        Round::Events
                    } else {
                        let first = self.first(heap)?;
                        // A host change during a budgeted scan still triggers a
                        // check next round, including work already visited.
                        self.reconciled_hosts = Some(revisions);
                        Round::Reconcile(
                            present(first).then_some(Scan {
                                activity: first,
                                index: 0,
                            }),
                            skipping,
                        )
                    });
                }
                Round::Reconcile(Some(scan), skipping) => {
                    let current = node(heap, scan.activity, i64::from(scan.index))?;
                    self.round = Some(Round::Reconcile(Self::scan_next(heap, scan)?, skipping));
                    self.reconcile(heap, scan.activity, current)?;
                    if let Some(reading) = skipping
                        && root_get(heap, scan.activity, RootSlot::SkipReading)?.as_int()
                            == Some(reading.0 as i64)
                        && state(heap, scan.activity)? == State::Running
                    {
                        if scan.index == 0 {
                            root_set(heap, scan.activity, RootSlot::Forcing, Value::bool(true))?;
                        }
                        if kind(heap, current)?.is_leaf() && phase(heap, current)? == Phase::Active
                        {
                            self.leaf_done(heap, current, self.time)?;
                        }
                    }
                }
                Round::Reconcile(None, _) => self.round = Some(Round::Events),
                Round::Events => {
                    let head = self.job_head(heap)?;
                    let job_time = if present(head) {
                        get(heap, head, Slot::JobTime)?.as_float().unwrap()
                    } else {
                        f64::INFINITY
                    };
                    if let Some((&key, &leaf)) = self.events.first_key_value()
                        && key.time() <= self.target_time.min(job_time)
                    {
                        // All leaves ending at this instant release their claims
                        // before any following sequence segment can take over.
                        self.leaf_done(heap, leaf, key.time())?;
                    } else if present(head) {
                        let (current, job, time) = self.pop_job(heap)?;
                        let activity = get(heap, current, Slot::Activity)?;
                        if present(activity) && state(heap, activity)? == State::Running {
                            match job {
                                Job::Activate => self.activate(heap, current, time)?,
                                Job::Complete => self.complete(heap, current, time)?,
                            }
                        }
                    } else if self.sampling == 0 && self.drivers == 0 {
                        // Timers need no work between their deadlines.
                        self.round = Some(Round::SampleDone);
                    } else if self.events.len() == 1 && self.drivers == 0 {
                        // Only running leaves are scheduled. The lone leaf can
                        // sample here without holding a cursor between slices.
                        self.round = Some(Round::SampleDone);
                        if let Some((_, &leaf)) = self.events.first_key_value()
                            && Self::sample(heap, leaf, self.target_time, false).is_err()
                        {
                            let activity = get(heap, leaf, Slot::Activity)?;
                            self.begin_cleanup(heap, activity, State::Failed, None)?;
                        }
                    } else {
                        self.springs_moving = false;
                        self.round = Some(Round::Sample(None));
                    }
                }
                Round::SampleDone => self.finish_sample(),
                Round::Sample(after) => {
                    use std::ops::Bound::{Excluded, Unbounded};
                    // Only active leaves have events. A key, rather than a
                    // borrowed iterator, survives both budget yields and removal.
                    let next = match after {
                        None => self.events.first_key_value(),
                        Some(key) => self.events.range((Excluded(key), Unbounded)).next(),
                    };
                    let Some((&key, &current)) = next else {
                        self.finish_sample();
                        continue;
                    };
                    self.round = Some(Round::Sample(Some(key)));
                    let result = if key.timing == Timing::Driver {
                        let kind = kind(heap, current)?;
                        let earlier_driver = after.is_some_and(|key| key.timing == Timing::Driver);
                        action::motion::driver::sample(
                            heap,
                            current,
                            kind,
                            self.target_time,
                            earlier_driver,
                        )
                    } else {
                        Self::sample(heap, current, self.target_time, false).map(|()| false)
                    };
                    match result {
                        Ok(moving) => self.springs_moving |= moving,
                        Err(_) => {
                            let activity = get(heap, current, Slot::Activity)?;
                            self.begin_cleanup(heap, activity, State::Failed, None)?;
                        }
                    }
                }
            }
        }
        let woke = if self.round.is_none() {
            if self.head.is_none()
                && !present(self.job_head(vm.heap())?)
                && let Some(root) = self.jobs.take()
            {
                vm.heap_mut().release_root(root)?;
            }
            self.maintain(vm)?
        } else {
            false
        };
        Ok(ActivityProgress {
            work,
            pending: self.round.is_some(),
            woke,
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
        let mut woke = false;
        // Maintenance has no elapsed time of its own. Finish it before sampling
        // this host clock, while a partially sampled clock round keeps its time.
        if self.round.is_some() && !self.clock_round {
            let progress = self.drain(vm, budget)?;
            if progress.pending {
                return Ok(progress);
            }
            work = progress.work;
            woke = progress.woke;
        }
        if self.round.is_none() {
            // Commands and script writes explicitly start maintenance rounds.
            // Once those settle, an unchanged clock must yield to script work.
            if !self.has_active() || seconds == self.time {
                self.time = seconds;
                return Ok(ActivityProgress {
                    work,
                    pending: false,
                    woke: woke | self.maintain(vm)?,
                });
            }
            self.begin_round(seconds);
            self.clock_round = true;
        }
        let progress = self.drain(vm, budget - work)?;
        Ok(ActivityProgress {
            work: work + progress.work,
            pending: progress.pending,
            woke: woke | progress.woke,
        })
    }
}
