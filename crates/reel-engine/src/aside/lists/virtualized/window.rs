use super::*;

// Window construction has its own continuation layout. Saved candidates use
// the same slots when row construction yields to other observers.
pub(super) struct WindowWork {
    output: Value,
    state: Value,
    pub(super) rows: Value,
    source_revision: Value,
    constraints: Value,
    children: Value,
    index: u32,
    request: i64,
}

impl WindowWork {
    pub(super) fn load(values: &[Value]) -> Self {
        Self {
            output: values[0],
            state: values[1],
            rows: values[2],
            source_revision: values[3],
            constraints: values[4],
            children: values[5],
            index: values[6].as_int().unwrap() as u32,
            request: values[7].as_int().unwrap(),
        }
    }

    fn values(&self) -> [Value; 8] {
        [
            self.output,
            self.state,
            self.rows,
            self.source_revision,
            self.constraints,
            self.children,
            Value::int(i64::from(self.index)),
            Value::int(self.request),
        ]
    }

    pub(super) fn saved(heap: &Heap, state: Value) -> Result<Option<Self>, HeapError> {
        let candidate = get(heap, state, S::Candidate)?;
        if candidate.tag() == ValueTag::Null {
            return Ok(None);
        }
        let mut values = [Value::NULL; 8];
        for (index, value) in values.iter_mut().enumerate() {
            *value = heap.sequence_get(candidate, index as u32)?;
        }
        Ok(Some(Self::load(&values)))
    }

    // Index and window failures share the same native entry. Only the window
    // observer owns detached rows that can be discarded.
    pub(super) fn active(heap: &Heap, values: &[Value]) -> Result<Option<Self>, HeapError> {
        let (output, state) = (values[0], values[1]);
        if output.same_bits(get(heap, state, S::Window)?) {
            Ok(Some(Self::load(values)))
        } else {
            Ok(None)
        }
    }
}

impl SessionVm {
    fn virtual_window_fault(&self, s: Value) -> Result<(), AdapterError> {
        let fault = get(self.vm.heap(), s, S::Fault)?;
        if fault.as_bool() == Some(true) {
            return Err(AdapterError::Input(
                "virtual list rows must have positive natural height",
            ));
        }
        match fault.as_int() {
            Some(1) => Err(AdapterError::Input(
                "virtual list target cannot be reached along its scroll owner's vertical axis",
            )),
            Some(2) => Err(AdapterError::Input(
                "virtual list target is outside its scroll owner's reachable range",
            )),
            _ => Ok(()),
        }
    }
    pub(super) fn virtual_window(&mut self, t: HostTicket, s: Value) -> Result<(), AdapterError> {
        self.virtual_window_fault(s)?;
        if let Some(candidate) = WindowWork::saved(self.vm.heap(), s)? {
            self.vm.heap_mut().begin_untracked(candidate.output)?;
            return self.continue_at(t, WINDOW, &candidate.values());
        }
        let output = get(self.vm.heap(), s, S::Window)?;
        let work = WindowWork {
            output,
            state: s,
            rows: Value::NULL,
            source_revision: Value::NULL,
            constraints: Value::NULL,
            children: Value::NULL,
            index: 0,
            request: 0,
        };
        self.begin_reactive(t, output, false, PREPARE_WINDOW, &work.values())
    }
    fn virtual_prepare_window(&mut self, t: HostTicket, s: Value) -> Result<(), AdapterError> {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::VirtualListPrepare);
        let target_row = self.virtual_target_position(s)?;
        self.virtual_window_fault(s)?;
        let output = get(self.vm.heap(), s, S::Window)?;
        let source = get(self.vm.heap(), s, S::Source)?;
        let demand = get(self.vm.heap(), s, S::Demand)?;
        self.vm.heap_mut().observe_read(source, Some(0))?;
        self.vm.heap_mut().observe_read(demand, Some(0))?;
        let host = node(self.vm.heap(), s)?;
        self.vm.heap_mut().commit_derived(output, host)?;
        self.vm.heap_mut().begin_untracked(output)?;
        let n = count(self.vm.heap(), s)?;
        let start = num(self.vm.heap(), s, S::Start)?;
        let end = num(self.vm.heap(), s, S::End)?;
        let reserve = (end - start) * OVERSCAN;
        let first = locate(self.vm.heap(), s, (start - reserve).max(0.))?;
        let last = if end > start {
            locate(self.vm.heap(), s, end + reserve)?
        } else {
            first
        };
        let candidates = self.vm.heap_mut().alloc_array(&[])?;
        let order = get(self.vm.heap(), s, S::Order)?;
        let pins = get(self.vm.heap(), s, S::Pinned)?;
        let nav = get(self.vm.heap(), s, S::Navigation)?;
        let visible = end > start || get(self.vm.heap(), s, S::Scroll)?.tag() == ValueTag::Null;
        let pin_count = self.vm.heap().sequence_len(pins)?;
        let capacity = if visible {
            usize::try_from(last.saturating_sub(first) + 1).unwrap()
        } else {
            0
        } + pin_count as usize
            + 1;
        let _reservation = self
            .vm
            .heap()
            .budget_usage()
            .reserve((capacity * size_of::<u32>()) as u64)?;
        let mut indices = Vec::new();
        indices
            .try_reserve_exact(capacity)
            .map_err(|_| AdapterError::Allocation)?;
        if n > 0 && visible {
            indices.extend(first..=last.min(n - 1));
        }
        for i in 0..pin_count {
            let key = self.vm.heap().sequence_get(pins, i)?;
            if let Some(e) = find(
                self.vm.heap(),
                get(self.vm.heap(), s, S::Sorted)?,
                key,
                self.read_limit,
            )? {
                indices.push(self.vm.heap().sequence_get(e, INDEX)?.as_int().unwrap() as u32);
            }
        }
        if nav.tag() != ValueTag::Null {
            let i = self.vm.heap().sequence_get(nav, 2)?.as_int().unwrap() as u32;
            if i < n {
                indices.push(i);
            }
        }
        if let Some(row) = target_row {
            let index = self.vm.heap().sequence_get(row, INDEX)?.as_int().unwrap() as u32;
            // Navigation normally requested this same row.
            if indices.last() != Some(&index) {
                indices.push(index);
            }
        }
        indices.sort_unstable();
        indices.dedup();
        for i in indices {
            let e = self.vm.heap().sequence_get(order, i)?;
            self.vm.heap_mut().array_push(candidates, e)?;
        }
        let children = self.vm.heap_mut().alloc_array(&[])?;
        let constraints = [
            get(self.vm.heap(), s, S::Width)?,
            get(self.vm.heap(), s, S::Target)?,
            Value::int(i64::from(first)),
            Value::int(i64::from(last.min(n.saturating_sub(1)))),
            nav,
        ];
        let constraints = self.vm.heap_mut().alloc_tuple(&constraints)?;
        let work = WindowWork {
            output,
            state: s,
            rows: candidates,
            // Advance only on successful source publication, independently of
            // viewport requests, including edits to the same input array.
            source_revision: get(self.vm.heap(), s, S::SourceRevision)?,
            constraints,
            children,
            index: 0,
            request: int(self.vm.heap(), s, S::Request)?,
        };
        let values = work.values();
        let saved = self.vm.heap_mut().alloc_array(&values)?;
        put(self.vm.heap_mut(), s, S::Candidate, saved)?;
        self.continue_at(t, WINDOW, &values)
    }

    pub(super) fn virtual_discard_candidate(
        &mut self,
        work: &WindowWork,
    ) -> Result<(), AdapterError> {
        for i in 0..self.vm.heap().sequence_len(work.rows)? {
            let e = self.vm.heap().sequence_get(work.rows, i)?;
            let child = entry(self.vm.heap(), e, Entry::Node)?;
            if child.tag() != ValueTag::Null
                && self.stage.discard_unmounted(self.vm.heap_mut(), child)?
            {
                clear_row(self.vm.heap_mut(), e)?;
            }
        }
        put(self.vm.heap_mut(), work.state, S::Candidate, Value::NULL)?;
        Ok(())
    }
    fn refresh_window_request(&self, work: &mut WindowWork) -> Result<bool, AdapterError> {
        let h = self.vm.heap();
        let s = work.state;
        if !work
            .source_revision
            .same_bits(get(h, s, S::SourceRevision)?)
            || h.derived_is_queued(get(h, s, S::Source)?)?
            || !h
                .sequence_get(work.constraints, 0)?
                .same_bits(get(h, s, S::Width)?)
            || !h
                .sequence_get(work.constraints, 1)?
                .same_bits(get(h, s, S::Target)?)
            || !h
                .sequence_get(work.constraints, 4)?
                .same_bits(get(h, s, S::Navigation)?)
        {
            return Ok(false);
        }
        let request = int(h, s, S::Request)?;
        if work.request == request {
            return Ok(true);
        }
        let end = num(h, s, S::End)?;
        let start = num(h, s, S::Start)?;
        if end <= start && get(h, s, S::Scroll)?.tag() != ValueTag::Null {
            return Ok(false);
        }
        if count(h, s)? > 0 && end > start {
            let first = i64::from(locate(h, s, start.max(0.))?);
            let last = i64::from(locate(h, s, end.max(0.))?);
            if first < h.sequence_get(work.constraints, 2)?.as_int().unwrap()
                || last > h.sequence_get(work.constraints, 3)?.as_int().unwrap()
                || row_at_index(h, work.rows, first)?.is_none()
                || row_at_index(h, work.rows, last)?.is_none()
            {
                return Ok(false);
            }
        }
        let pins = get(h, s, S::Pinned)?;
        for i in 0..h.sequence_len(pins)? {
            let key = h.sequence_get(pins, i)?;
            if let Some(entry) = find(h, get(h, s, S::Sorted)?, key, self.read_limit)? {
                let index = h.sequence_get(entry, INDEX)?.as_int().unwrap();
                if row_at_index(h, work.rows, index)?.is_none() {
                    return Ok(false);
                }
            }
        }
        // The unchanged target was included at preparation. A replacement or
        // cancellation fails the identity constraint above.
        work.request = request;
        Ok(true)
    }
    pub(super) fn virtual_build_window(
        &mut self,
        t: HostTicket,
        mut work: WindowWork,
        phase: u64,
    ) -> Result<(), AdapterError> {
        match phase {
            PREPARE_WINDOW => self.virtual_prepare_window(t, work.state)?,
            WINDOW => {
                if !self.refresh_window_request(&mut work)? {
                    self.virtual_discard_candidate(&work)?;
                    self.vm.heap_mut().end_derived(work.output)?;
                    if self.vm.heap().derived_is_queued(get(
                        self.vm.heap(),
                        work.state,
                        S::Source,
                    )?)? {
                        self.respond_ready(t, node(self.vm.heap(), work.state)?)?;
                    } else {
                        self.virtual_window(t, work.state)?;
                    }
                } else if work.index < self.vm.heap().sequence_len(work.rows)? {
                    let e = self.vm.heap().sequence_get(work.rows, work.index)?;
                    let child = entry(self.vm.heap(), e, Entry::Node)?;
                    if child.tag() != ValueTag::Null {
                        self.vm.heap_mut().array_push(work.children, child)?;
                        work.index += 1;
                        self.continue_at(t, WINDOW, &work.values())?;
                    } else {
                        let _timing = reel_core::profile::Scope::new(
                            reel_core::profile::Phase::VirtualListRow,
                        );
                        let key = entry(self.vm.heap(), e, Entry::Key)?;
                        let item = entry(self.vm.heap(), e, Entry::Item)?;
                        let index = self.vm.heap().sequence_get(e, INDEX)?;
                        let row = attach_row(self.vm.heap_mut(), e, key, item, index)?;
                        let build = self.vm.host_arguments(t)?[2];
                        self.call_script(t, build, &[row], WINDOW_BUILT, &work.values())?;
                    }
                } else {
                    let mount =
                        reel_core::profile::Scope::new(reel_core::profile::Phase::VirtualListMount);
                    let old = get(self.vm.heap(), work.state, S::Mounted)?;
                    for i in 0..self.vm.heap().sequence_len(work.rows)? {
                        let e = self.vm.heap().sequence_get(work.rows, i)?;
                        let row = entry(self.vm.heap(), e, Entry::Row)?;
                        let item = entry(self.vm.heap(), e, Entry::Item)?;
                        let index = self.vm.heap().sequence_get(e, INDEX)?;
                        publish_row(self.vm.heap_mut(), row, item, index)?;
                    }
                    self.vm.heap_mut().end_derived(work.output)?;
                    let host = node(self.vm.heap(), work.state)?;
                    self.stage.reconcile_list(
                        self.vm.heap_mut(),
                        host,
                        work.children,
                        self.read_limit,
                    )?;
                    drop(mount);
                    let retire = reel_core::profile::Scope::new(
                        reel_core::profile::Phase::VirtualListRetire,
                    );
                    for i in 0..self.vm.heap().sequence_len(old)? {
                        let e = self.vm.heap().sequence_get(old, i)?;
                        if mounted_contains(self.vm.heap(), work.rows, e)? {
                            continue;
                        }
                        let key = entry(self.vm.heap(), e, Entry::Key)?;
                        let sorted = get(self.vm.heap(), work.state, S::Sorted)?;
                        if let Some(current) = find(self.vm.heap(), sorted, key, self.read_limit)?
                            && !mounted_contains(self.vm.heap(), work.rows, current)?
                        {
                            clear_row(self.vm.heap_mut(), current)?;
                        }
                        clear_row(self.vm.heap_mut(), e)?;
                    }
                    drop(retire);
                    put(self.vm.heap_mut(), work.state, S::Mounted, work.rows)?;
                    commit_projection(self.vm.heap_mut(), work.state, true)?;
                    self.stage.publish_virtual(self.vm.heap(), host)?;
                    put(self.vm.heap_mut(), work.state, S::Candidate, Value::NULL)?;
                    self.virtual_target_arm(work.state)?;
                    self.respond_ready(t, host)?;
                }
            }
            WINDOW_BUILT => {
                let child = self.vm.host_resume_value(t)?;
                if child.tag() == ValueTag::Null {
                    return Err(AdapterError::Input("virtual list build must return a node"));
                }
                self.stage.id(self.vm.heap(), child)?;
                let e = self.vm.heap().sequence_get(work.rows, work.index)?;
                self.vm.heap_mut().set_field(e, Entry::Node as u32, child)?;
                self.vm.heap_mut().array_push(work.children, child)?;
                work.index += 1;
                if int(self.vm.heap(), work.state, S::Revision)? == 0 {
                    return self.continue_at(t, WINDOW, &work.values());
                }
                let saved = get(self.vm.heap(), work.state, S::Candidate)?;
                for (i, value) in work.values().into_iter().enumerate() {
                    self.vm.heap_mut().set_field(saved, i as u32, value)?;
                }
                // A whole row factory has returned. Drain ordinary observers
                // before continuing, without publishing detached candidate rows.
                self.vm.heap_mut().end_derived(work.output)?;
                self.vm.heap_mut().schedule_derived(work.output)?;
                self.respond_ready(t, node(self.vm.heap(), work.state)?)?;
            }
            _ => unreachable!("window continuation phase"),
        }
        Ok(())
    }

    pub(in crate::aside) fn virtual_feedback_output(&self, output: Value) -> bool {
        let check = || -> Result<bool, AdapterError> {
            let h = self.vm.heap();
            let s = h.derived_state(output)?;
            if s.tag() == ValueTag::Null || !output.same_bits(get(h, s, S::Window)?) {
                return Ok(false);
            }
            let host = node(h, s)?;
            let id = self.stage.id(h, host)?;
            if !matches!(
                self.stage.scene.node(id).map(|n| &n.kind),
                Some(NodeKind::VirtualList(_))
            ) || get(h, s, S::Target)?.tag() != ValueTag::Null
                || get(h, s, S::Navigation)?.tag() != ValueTag::Null
                || h.derived_is_queued(get(h, s, S::Source)?)?
            {
                return Ok(false);
            }
            let projection = get(h, s, S::Projection)?;
            Ok(h.sequence_get(projection, 4)?
                .same_bits(get(h, s, S::SourceRevision)?)
                && int(h, s, S::Revision)? > 0)
        };
        check().unwrap_or(false)
    }
}

/// Candidate rows are ordered by their current logical index, including pinned rows.
fn row_at_index(heap: &Heap, rows: Value, wanted: i64) -> Result<Option<Value>, HeapError> {
    let mut lo = 0;
    let mut hi = heap.sequence_len(rows)?;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let entry = heap.sequence_get(rows, mid)?;
        match heap
            .sequence_get(entry, INDEX)?
            .as_int()
            .unwrap()
            .cmp(&wanted)
        {
            std::cmp::Ordering::Less => lo = mid + 1,
            std::cmp::Ordering::Greater => hi = mid,
            std::cmp::Ordering::Equal => return Ok(Some(entry)),
        }
    }
    Ok(None)
}

/// Identity distinguishes an obsolete entry from its keyed replacement.
fn mounted_contains(heap: &Heap, rows: Value, needle: Value) -> Result<bool, HeapError> {
    let index = heap.sequence_get(needle, INDEX)?.as_int().unwrap();
    Ok(row_at_index(heap, rows, index)?.is_some_and(|row| row.same_bits(needle)))
}

fn clear_row(heap: &mut Heap, entry: Value) -> Result<(), HeapError> {
    heap.set_field(entry, Entry::Row as u32, Value::NULL)?;
    heap.set_field(entry, Entry::Node as u32, Value::NULL)
}
