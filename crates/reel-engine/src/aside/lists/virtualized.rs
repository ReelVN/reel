//! Viewport materialization shares the keyed list's VM graph and native frame.
//! The source observer indexes data; a second observer reacts only to layout.
use super::*;
use reel_ui::stage::{
    NodeId, NodeKind, NodeVirtualList, VirtualListNavigation, VirtualListView, VirtualRow,
};
use std::sync::Arc;
mod feedback;
mod index;
mod scroll_owners;
pub(in crate::aside) use scroll_owners::{ScrollGeometry, ScrollOwners};
mod target;
mod window;
use index::*;
pub(in crate::aside) use target::presentation_current;
use window::WindowWork;

#[derive(Clone, Copy)]
#[repr(u32)]
enum S {
    Node,
    Sorted,
    Order,
    Tree,
    Source,
    Window,
    Demand,
    Mounted,
    Revision,
    Width,
    Start,
    End,
    Offset,
    Scroll,
    Estimate,
    Epoch,
    AnchorKey,
    AnchorIndex,
    AnchorOffset,
    Pinned,
    Navigation,
    Request,
    AtEnd,
    Initialized,
    Projection,
    Target,
    MeasuredRevision,
    LastNavigation,
    Fault,
    Candidate,
    SourceRevision,
}
const STATE_LEN: usize = S::SourceRevision as usize + 1;
const HEIGHT: u32 = 4;
const INDEX: u32 = 5;
const EPOCH: u32 = 6;
pub(super) const EMPTY_HEIGHT_NODE: [Value; 3] = [Value::int(0), Value::int(0), Value::float(0.)];
pub(super) const INDEX_ROWS: u64 = 2;
const INDEX_HEIGHTS: u64 = 3;
const WINDOW: u64 = 4;
const WINDOW_BUILT: u64 = 5;
const PREPARE_WINDOW: u64 = 6;
const OVERSCAN: f64 = 0.25;
const REFILL: f64 = OVERSCAN * 0.5;
pub(super) const INDEX_SORT: u64 = 7;

fn get(h: &Heap, s: Value, f: S) -> Result<Value, HeapError> {
    h.sequence_get(s, f as u32)
}
fn put(h: &mut Heap, s: Value, f: S, v: Value) -> Result<(), HeapError> {
    h.set_field(s, f as u32, v)
}
fn num(h: &Heap, s: Value, f: S) -> Result<f64, AdapterError> {
    stage::number(get(h, s, f)?)
}
fn int(h: &Heap, s: Value, f: S) -> Result<i64, HeapError> {
    Ok(get(h, s, f)?.as_int().unwrap())
}
fn node(h: &Heap, s: Value) -> Result<Value, HeapError> {
    get(h, s, S::Node)
}
fn state(h: &Heap, host: Value) -> Result<Value, HeapError> {
    h.derived_state(h.host_payload(host, stage::node_payload::VIEW_OR_INPUT)?)
}
fn count(h: &Heap, s: Value) -> Result<u32, HeapError> {
    h.sequence_len(get(h, s, S::Order)?)
}

// Movement can change the request while the current window still covers it.
// A source rebuild publishes the revision through its own observer.
fn advance_window_request(heap: &mut Heap, state: Value) -> Result<Value, HeapError> {
    let request = Value::int(int(heap, state, S::Request)? + 1);
    put(heap, state, S::Request, request)?;
    Ok(request)
}

fn request_window(heap: &mut Heap, state: Value) -> Result<(), AdapterError> {
    let request = advance_window_request(heap, state)?;
    let demand = get(heap, state, S::Demand)?;
    observable::publish(heap, demand, 0, request)
}

pub(in crate::aside) fn project(h: &Heap, host: Value) -> Result<VirtualListView, AdapterError> {
    let s = state(h, host)?;
    let projection = get(h, s, S::Projection)?;
    let mut rows = Vec::new();
    for i in (5..h.sequence_len(projection)?).step_by(3) {
        let child = h.sequence_get(projection, i)?;
        rows.push(VirtualRow {
            node: NodeId(
                h.host_payload(child, stage::node_payload::ID)?
                    .as_int()
                    .unwrap() as u64,
            ),
            index: h.sequence_get(projection, i + 1)?.as_int().unwrap() as usize,
            offset: stage::number(h.sequence_get(projection, i + 2)?)?,
        });
    }
    let nav = h.sequence_get(projection, 3)?;
    let navigation = if nav.tag() == ValueTag::Null {
        None
    } else {
        Some(VirtualListNavigation {
            request: h.sequence_get(nav, 3)?.as_int().unwrap() as u64,
            ready: h.sequence_get(nav, 4)?.as_bool().unwrap(),
            index: h.sequence_get(nav, 0)?.as_int().unwrap() as usize,
            forward: h.sequence_get(nav, 1)?.as_bool().unwrap(),
            resolved_index: h.sequence_get(nav, 2)?.as_int().unwrap() as usize,
        })
    };
    Ok(VirtualListView {
        revision: h.sequence_get(projection, 0)?.as_int().unwrap() as u64,
        total_height: stage::number(h.sequence_get(projection, 1)?)?,
        total_rows: h.sequence_get(projection, 2)?.as_int().unwrap() as usize,
        rows: Arc::from(rows),
        navigation,
    })
}

// Keep the last committed geometry separate from a source/window continuation.
// Restoring while a source shrinks or a row factory runs must publish neither
// its new index nor its detached candidates before reconciliation succeeds.
fn commit_projection(h: &mut Heap, s: Value, new_window: bool) -> Result<(), AdapterError> {
    let header = [
        get(h, s, S::Revision)?,
        Value::float(total(h, s)?),
        Value::int(i64::from(count(h, s)?)),
        get(h, s, S::Navigation)?,
        get(h, s, S::SourceRevision)?,
    ];
    let projection = h.alloc_array(&header)?;
    let mounted = get(h, s, S::Mounted)?;
    for i in 0..h.sequence_len(mounted)? {
        let e = h.sequence_get(mounted, i)?;
        let index = h.sequence_get(e, INDEX)?;
        for value in [
            entry(h, e, Entry::Node)?,
            index,
            Value::float(prefix(h, s, index.as_int().unwrap() as u32)?),
        ] {
            h.array_push(projection, value)?;
        }
    }
    if new_window {
        let old = get(h, s, S::Projection)?;
        let len = h.sequence_len(projection)?;
        let mut changed = header[0].as_int() == Some(0)
            || get(h, s, S::Target)?.tag() != ValueTag::Null
            || header[3].tag() != ValueTag::Null
            || h.sequence_len(old)? != len;
        if !changed {
            for i in (1..len).filter(|&i| i != 4) {
                if !h
                    .sequence_get(old, i)?
                    .same_bits(h.sequence_get(projection, i)?)
                {
                    changed = true;
                    break;
                }
            }
        }
        if changed {
            let revision = Value::int(header[0].as_int().unwrap() + 1);
            h.set_field(projection, 0, revision)?;
            put(h, s, S::Revision, revision)?;
        } else if header[4].same_bits(h.sequence_get(old, 4)?) {
            return Ok(());
        }
    }
    put(h, s, S::Projection, projection)?;
    Ok(())
}

pub(super) fn new_entry(
    heap: &mut Heap,
    key: Value,
    item: Value,
    index: u32,
) -> Result<Value, HeapError> {
    heap.alloc_array(&[
        key,
        item,
        Value::NULL,
        Value::NULL,
        Value::float(0.),
        Value::int(i64::from(index)),
        Value::int(-1),
    ])
}

impl SessionVm {
    pub(super) fn dispatch_virtual_list(
        &mut self,
        t: HostTicket,
        budget: NativeBudget,
    ) -> Result<NativeDispatch, AdapterError> {
        let result = if t.input != NativeInput::Entry && t.continuation.unwrap().stage == INDEX_SORT
        {
            self.sort_list(t, budget, ListMode::Virtual)
        } else {
            self.dispatch_virtual_list_work(t)
                .map(|()| NativeDispatch::Ready { work: 1 })
        };
        if result.is_err()
            && t.input != NativeInput::Entry
            && let Some(candidate) =
                WindowWork::active(self.vm.heap(), self.vm.host_continuation(t)?)?
            && candidate.rows.tag() != ValueTag::Null
        {
            self.virtual_discard_candidate(&candidate)?;
        }
        result
    }

    fn dispatch_virtual_list_work(&mut self, t: HostTicket) -> Result<(), AdapterError> {
        if t.input == NativeInput::Entry {
            let source = self.vm.host_arguments(t)?[0];
            let (output, s) = if let Some(output) = self.vm.reactive_output(t)? {
                let s = self.vm.heap().derived_state(output)?;
                if self
                    .stage
                    .id(self.vm.heap(), node(self.vm.heap(), s)?)
                    .is_err()
                {
                    self.vm.heap_mut().disconnect_derived(output)?;
                    return self.respond_ready(t, Value::NULL);
                }
                if output.same_bits(get(self.vm.heap(), s, S::Window)?) {
                    return self.virtual_window(t, s);
                }
                // A new source must not adopt detached rows from an obsolete
                // window. Retire that candidate before copying keyed entries.
                if let Some(candidate) = WindowWork::saved(self.vm.heap(), s)? {
                    self.virtual_discard_candidate(&candidate)?;
                }
                (output, s)
            } else {
                let origin = self.stage_origin(t);
                let (args, heap) = self.vm.host_arguments_and_heap(t)?;
                let host = self.stage.create(
                    heap,
                    (stage::shape::Shape::Stack, "reel::types::VirtualListNode"),
                    &args[4..],
                    self.read_limit,
                    origin,
                )?;
                let output = heap.alloc_derived(source)?;
                let window = heap.alloc_derived(source)?;
                let demand =
                    observable::record(self.vm.heap_mut(), &[("revision", Value::int(0))], &[])?;
                let empty = self.vm.heap_mut().alloc_array(&[])?;
                let tree = self.vm.heap_mut().alloc_array(&EMPTY_HEIGHT_NODE)?;
                let projection = self.vm.heap_mut().alloc_array(&[
                    Value::int(0),
                    Value::float(0.),
                    Value::int(0),
                    Value::NULL,
                    Value::int(0),
                ])?;
                let mut values = [Value::NULL; STATE_LEN];
                for (f, v) in [
                    (S::Node, host),
                    (S::Sorted, empty),
                    (S::Order, empty),
                    (S::Tree, tree),
                    (S::Source, output),
                    (S::Window, window),
                    (S::Demand, demand),
                    (S::Mounted, empty),
                    (S::Pinned, empty),
                    (S::Estimate, Value::float(48.)),
                    (S::AnchorIndex, Value::int(-1)),
                ] {
                    values[f as usize] = v;
                }
                for f in [
                    S::Revision,
                    S::Epoch,
                    S::Request,
                    S::LastNavigation,
                    S::SourceRevision,
                ] {
                    values[f as usize] = Value::int(0);
                }
                for f in [S::Width, S::Start, S::End, S::Offset, S::AnchorOffset] {
                    values[f as usize] = Value::float(0.);
                }
                values[S::Projection as usize] = projection;
                let s = self.vm.heap_mut().alloc_array(&values)?;
                self.vm.heap_mut().set_derived_state(output, s)?;
                self.vm.heap_mut().set_derived_state(window, s)?;
                self.vm.heap_mut().set_host_payload(
                    host,
                    stage::node_payload::VIEW_OR_INPUT,
                    window,
                )?;
                self.stage.make_virtual(self.vm.heap(), host)?;
                (output, s)
            };
            self.virtual_target_invalidate(s)?;
            self.begin_list_index(t, output, s, source, ListMode::Virtual)?;
        } else {
            let values = self.vm.host_continuation(t)?;
            if t.input == NativeInput::CallbackFault {
                let output = values[0];
                if let Some(candidate) = WindowWork::active(self.vm.heap(), values)? {
                    self.virtual_discard_candidate(&candidate)?;
                }
                self.vm.heap_mut().end_derived(output)?;
                return self.forward_host_fault(t);
            }
            let phase = t.continuation.unwrap().stage;
            if matches!(phase, PREPARE_WINDOW | WINDOW | WINDOW_BUILT) {
                let work = WindowWork::load(values);
                return self.virtual_build_window(t, work, phase);
            }
            let mut w = Work::load(values);
            match phase {
                SOURCE | KEY => self.collect_list_keys(t, w, ListMode::Virtual)?,
                INDEX_ROWS => {
                    w.check_source(self.vm.heap())?;
                    if w.index < self.vm.heap().sequence_len(w.entries)? {
                        let e = self.vm.heap().sequence_get(w.entries, w.index)?;
                        let key = entry(self.vm.heap(), e, Entry::Key)?;
                        if let Some(old) = find(
                            self.vm.heap(),
                            get(self.vm.heap(), w.state, S::Sorted)?,
                            key,
                            self.read_limit,
                        )? {
                            for field in [Entry::Row as u32, Entry::Node as u32, HEIGHT, EPOCH] {
                                let value = self.vm.heap().sequence_get(old, field)?;
                                self.vm.heap_mut().set_field(e, field, value)?;
                            }
                            if !entry(self.vm.heap(), e, Entry::Item)?.same_bits(entry(
                                self.vm.heap(),
                                old,
                                Entry::Item,
                            )?) {
                                self.vm.heap_mut().set_field(e, EPOCH, Value::int(-1))?;
                            }
                        }
                        for value in EMPTY_HEIGHT_NODE {
                            self.vm.heap_mut().array_push(w.pending_layout, value)?;
                        }
                        w.index += 1;
                        self.continue_at(t, INDEX_ROWS, &w.values())?;
                    } else {
                        w.index = 0;
                        self.continue_at(t, INDEX_HEIGHTS, &w.values())?;
                    }
                }
                INDEX_HEIGHTS => {
                    let n = self.vm.heap().sequence_len(w.entries)?;
                    if w.index < n {
                        let e = self.vm.heap().sequence_get(w.entries, w.index)?;
                        let epoch = int(self.vm.heap(), w.state, S::Epoch)?;
                        if self.vm.heap().sequence_get(e, EPOCH)?.as_int() == Some(epoch) {
                            let value = stage::number(self.vm.heap().sequence_get(e, HEIGHT)?)?;
                            add(
                                self.vm.heap_mut(),
                                w.pending_layout,
                                n,
                                w.index,
                                epoch,
                                1,
                                value,
                            )?;
                        }
                        w.index += 1;
                        self.continue_at(t, INDEX_HEIGHTS, &w.values())?;
                    } else {
                        let source_revision = int(self.vm.heap(), w.state, S::SourceRevision)? + 1;
                        put(
                            self.vm.heap_mut(),
                            w.state,
                            S::SourceRevision,
                            Value::int(source_revision),
                        )?;
                        put(self.vm.heap_mut(), w.state, S::Sorted, w.sorted)?;
                        put(self.vm.heap_mut(), w.state, S::Order, w.entries)?;
                        put(self.vm.heap_mut(), w.state, S::Tree, w.pending_layout)?;
                        refresh_estimate(self.vm.heap_mut(), w.state)?;
                        self.virtual_target_invalidate(w.state)?;
                        if self.virtual_target_position(w.state)?.is_none() {
                            self.virtual_anchor(w.state)?;
                        }
                        let request = advance_window_request(self.vm.heap_mut(), w.state)?;
                        self.vm.heap_mut().commit_derived(w.output, request)?;
                        if get(self.vm.heap(), w.state, S::Initialized)?.as_bool() != Some(true) {
                            put(
                                self.vm.heap_mut(),
                                w.state,
                                S::Initialized,
                                Value::bool(true),
                            )?;
                            self.virtual_window(t, w.state)?;
                        } else {
                            self.respond_ready(t, node(self.vm.heap(), w.state)?)?;
                        }
                    }
                }
                _ => return Err(AdapterError::Input("virtual list continuation")),
            }
        }
        Ok(())
    }
}
