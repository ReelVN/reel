//! Keyed reconciliation. Persistent and in-flight values live in the VM heap;
//! key indexing and reconciliation resume through the same native roots.
use super::keys::{find, sort};

aside_host::native_documentation! {
    pub(super) fn documentation {
        /// Create a keyed list from `items()`, `key(item)` and `build(row)`.
        /// The builder receives observable row fields `value` and `index`. The editor
        /// infers inline callback parameter types from known `items()` elements.
        /// Keys must be unique: scalars preserve their type, strings compare by content, and other
        /// objects compare by identity. Stable keys retain mounted rows through reordering.
        /// With `virtual: true`, mount the nearest enclosing scroll's visible window and
        /// navigation targets through ordinary containers, accounting for their layout,
        /// transforms and clipping. An empty viewport retains only pinned targets.
        /// Retire rows outside that window. Keep persistent row state in the
        /// item model because remounting creates fresh row nodes. The returned
        /// VirtualListNode exposes scroll_to(key, align: "nearest"). Key indexing
        /// and duplicate validation use bounded native continuations, including
        /// long string comparisons. Source changes invalidate the private index.
        "reel::list";
        /// Locate a keyed virtual row, scroll it into view, then return its mounted node
        /// after presentation. Align accepts nearest, start, center or end. Removing the
        /// key, retiring the list, starting another request, or user scrolling/navigation
        /// that supersedes this target cancels the pending request. The result is owned by
        /// the list; cancelling one consumer's await does not cancel the producer.
        /// Positioning uses the owner's logical vertical axis, including container
        /// scaling. An unreachable target reports a source-located native error.
        "reel::list::scroll_to";
    }
}
use super::*;
use aside_vm::{Heap, ObjectKind, ValueTag};
pub(super) mod virtualized;

pub(super) fn describe(api: &mut aside_host::source::Api) {
    use aside_compiler::semantic::{
        SequenceCallback, SequenceCallbackArgument, SequenceCallbackContext, TypeHint,
    };
    use aside_host::source::{Member, NamedType, named};
    let type_name = "reel::types::VirtualListNode";
    api.refine(
        "reel::list::scroll_to",
        named("reel::types::Presentation"),
        &[("list", named(type_name)), ("align", TypeHint::String)],
    );
    let base = api
        .types
        .iter()
        .find(|ty| ty.name == "reel::types::Node")
        .unwrap();
    let descriptor = NamedType::new(
        type_name,
        "A keyed virtual list with mounted-row scrolling and the shared node properties.",
        vec![Member::method(
            api.native("reel::list::scroll_to")
                .clone()
                .bound("scroll_to"),
        )],
    )
    .extends(base);
    api.types.push(descriptor);
    let declaration = api.native_mut("reel::list");
    declaration.symbol.sequence_callbacks = Some(SequenceCallbackContext {
        provider: "items",
        callbacks: &[
            SequenceCallback {
                parameter: "key",
                argument: SequenceCallbackArgument::Element,
            },
            SequenceCallback {
                parameter: "build",
                argument: SequenceCallbackArgument::Record {
                    element: "value",
                    index: "index",
                },
            },
        ],
    });
    declaration.result_cases(&[
        (
            "virtual",
            aside_vm::bytecode::Const::Bool(true),
            named(type_name),
        ),
        (
            "virtual",
            aside_vm::bytecode::Const::Bool(false),
            named("reel::types::Node"),
        ),
    ]);
}

#[derive(Clone, Copy)]
#[repr(u32)]
enum Entry {
    Key,
    Item,
    Row,
    Node,
}
const _: () = assert!(Entry::Key as u32 == keys::ENTRY_KEY);

#[derive(Clone, Copy)]
#[repr(u32)]
enum State {
    Node,
    Entries,
}
const SOURCE: u64 = 0;
const KEY: u64 = 1;
const BUILD: u64 = 2;
const BUILT: u64 = 3;
const PUBLISH: u64 = 4;
const SORT: u64 = 5;

#[derive(Clone, Copy)]
#[repr(u32)]
enum RowField {
    Value = 1,
    Index,
}

#[derive(Clone, Copy)]
enum ListMode {
    Eager,
    Virtual,
}

impl ListMode {
    fn sort_stage(self) -> u64 {
        match self {
            Self::Eager => SORT,
            Self::Virtual => virtualized::INDEX_SORT,
        }
    }
}

struct Work {
    output: Value,
    state: Value,
    source: Value,
    entries: Value,
    sorted: Value,
    // Child nodes for an eager list, the height tree for a virtual index.
    pending_layout: Value,
    index: u32,
    version: u64,
}
impl Work {
    fn load(values: &[Value]) -> Self {
        Self {
            output: values[0],
            state: values[1],
            source: values[2],
            entries: values[3],
            sorted: values[4],
            pending_layout: values[5],
            index: values[6].as_int().unwrap() as u32,
            version: values[7].as_int().unwrap() as u64,
        }
    }
    fn values(&self) -> [Value; 8] {
        [
            self.output,
            self.state,
            self.source,
            self.entries,
            self.sorted,
            self.pending_layout,
            Value::int(i64::from(self.index)),
            Value::int(self.version as i64),
        ]
    }
    fn check_source(&self, heap: &Heap) -> Result<u32, AdapterError> {
        let source = heap.info(self.source)?;
        if source.content_version != self.version {
            return Err(HeapError::ConcurrentModification.into());
        }
        Ok(source.len)
    }
}

fn entry(heap: &Heap, value: Value, field: Entry) -> Result<Value, HeapError> {
    heap.sequence_get(value, field as u32)
}

fn attach_row(
    heap: &mut Heap,
    candidate: Value,
    key: Value,
    item: Value,
    index: Value,
) -> Result<Value, AdapterError> {
    let row = observable::record(
        heap,
        &[("key", key), ("value", item), ("index", index)],
        &[],
    )?;
    heap.set_field(candidate, Entry::Row as u32, row)?;
    Ok(row)
}

fn publish_row(heap: &mut Heap, row: Value, item: Value, index: Value) -> Result<(), AdapterError> {
    observable::publish(heap, row, RowField::Value as u32, item)?;
    observable::publish(heap, row, RowField::Index as u32, index)
}

impl SessionVm {
    fn begin_list_index(
        &mut self,
        ticket: HostTicket,
        output: Value,
        state: Value,
        source: Value,
        mode: ListMode,
    ) -> Result<(), AdapterError> {
        let initial_layout: &[Value] = match mode {
            ListMode::Eager => &[],
            ListMode::Virtual => &virtualized::EMPTY_HEIGHT_NODE,
        };
        let work = Work {
            output,
            state,
            source: Value::NULL,
            entries: self.vm.heap_mut().alloc_array(&[])?,
            sorted: Value::NULL,
            pending_layout: self.vm.heap_mut().alloc_array(initial_layout)?,
            index: 0,
            version: 0,
        };
        self.call_reactive(ticket, output, source, false, &work.values())
    }

    fn collect_list_keys(
        &mut self,
        ticket: HostTicket,
        mut work: Work,
        mode: ListMode,
    ) -> Result<(), AdapterError> {
        // Check once per resume. No script runs while appending to the index's
        // private candidate array, which cannot alias the returned source.
        let source_len = if ticket.continuation.unwrap().stage == SOURCE {
            work.source = self.vm.host_resume_value(ticket)?;
            let info = self.vm.heap().info(work.source)?;
            if info.kind != ObjectKind::Array {
                return Err(AdapterError::Input("list source must return an array"));
            }
            work.version = info.content_version;
            self.vm.heap_mut().observe_read(work.source, None)?;
            info.len
        } else {
            let len = work.check_source(self.vm.heap())?;
            let key = self.vm.host_resume_value(ticket)?;
            let item = self.vm.heap().sequence_get(work.source, work.index)?;
            let heap = self.vm.heap_mut();
            let candidate = match mode {
                ListMode::Eager => heap.alloc_array(&[key, item, Value::NULL, Value::NULL])?,
                ListMode::Virtual => virtualized::new_entry(heap, key, item, work.index)?,
            };
            heap.array_push(work.entries, candidate)?;
            work.index += 1;
            len
        };

        if work.index < source_len {
            let item = self.vm.heap().sequence_get(work.source, work.index)?;
            let key = self.vm.host_arguments(ticket)?[1];
            self.call_script(ticket, key, &[item], KEY, &work.values())
        } else {
            work.sorted = Value::NULL;
            self.continue_at(ticket, mode.sort_stage(), &work.values())
        }
    }

    fn list_built(
        &mut self,
        ticket: HostTicket,
        mut work: Work,
        child: Value,
    ) -> Result<(), AdapterError> {
        if child.tag() != ValueTag::Null {
            self.stage.id(self.vm.heap(), child)?;
            self.vm.heap_mut().array_push(work.pending_layout, child)?;
        }
        let candidate = self.vm.heap().sequence_get(work.entries, work.index)?;
        self.vm
            .heap_mut()
            .set_field(candidate, Entry::Node as u32, child)?;
        work.index += 1;
        self.continue_at(ticket, BUILD, &work.values())
    }

    pub(super) fn dispatch_list(
        &mut self,
        ticket: HostTicket,
        budget: NativeBudget,
    ) -> Result<NativeDispatch, AdapterError> {
        if matches!(budget, NativeBudget::Exact(0)) {
            return Ok(NativeDispatch::BudgetYield {
                work: 0,
                required_work: 1,
            });
        }
        if self.vm.host_arguments(ticket)?[3]
            .as_bool()
            .ok_or(AdapterError::Input("list virtual must be bool"))?
        {
            return self.dispatch_virtual_list(ticket, budget);
        }
        if ticket.input != NativeInput::Entry && ticket.continuation.unwrap().stage == SORT {
            return self.sort_list(ticket, budget, ListMode::Eager);
        }
        self.dispatch_list_work(ticket)?;
        Ok(NativeDispatch::Ready { work: 1 })
    }

    fn sort_list(
        &mut self,
        ticket: HostTicket,
        budget: NativeBudget,
        mode: ListMode,
    ) -> Result<NativeDispatch, AdapterError> {
        let mut work = Work::load(self.vm.host_continuation(ticket)?);
        work.check_source(self.vm.heap())?;
        let used = match sort::advance(
            self.vm.heap_mut(),
            work.entries,
            work.sorted,
            budget,
            self.read_limit,
        )? {
            sort::Step::Budget { required_work } => {
                return Ok(NativeDispatch::BudgetYield {
                    work: 0,
                    required_work,
                });
            }
            sort::Step::More { state, work: used } => {
                work.sorted = state;
                self.continue_at(ticket, mode.sort_stage(), &work.values())?;
                used
            }
            sort::Step::Ready { result, work: used } => {
                work.sorted = result;
                work.index = 0;
                let next = match mode {
                    ListMode::Eager => {
                        let node = self
                            .vm
                            .heap()
                            .sequence_get(work.state, State::Node as u32)?;
                        self.vm.heap_mut().commit_derived(work.output, node)?;
                        self.vm.heap_mut().begin_untracked(work.output)?;
                        BUILD
                    }
                    ListMode::Virtual => virtualized::INDEX_ROWS,
                };
                self.continue_at(ticket, next, &work.values())?;
                used
            }
        };
        Ok(NativeDispatch::Ready { work: used })
    }

    fn dispatch_list_work(&mut self, ticket: HostTicket) -> Result<(), AdapterError> {
        if ticket.input == NativeInput::Entry {
            let source = self.vm.host_arguments(ticket)?[0];
            let (output, state) = if let Some(output) = self.vm.reactive_output(ticket)? {
                let state = self.vm.heap().derived_state(output)?;
                let node = self.vm.heap().sequence_get(state, State::Node as u32)?;
                if self.stage.id(self.vm.heap(), node).is_err() {
                    self.vm.heap_mut().disconnect_derived(output)?;
                    return self.respond_ready(ticket, Value::NULL);
                }
                (output, state)
            } else {
                let justify = text::alloc_string(self.vm.heap_mut(), "start", self.read_limit)?;
                let properties = &self.vm.host_arguments(ticket)?[4..];
                let mut layout = Vec::with_capacity(3 + properties.len());
                layout.extend([Value::bool(false), justify, Value::NULL]);
                layout.extend_from_slice(properties);
                let origin = self.stage_origin(ticket);
                let node = self.stage.dispatch(
                    self.vm.heap_mut(),
                    self.root_owner,
                    "reel::column",
                    &layout,
                    self.read_limit,
                    origin,
                )?;
                let output = self.vm.heap_mut().alloc_derived(source)?;
                let entries = self.vm.heap_mut().alloc_array(&[])?;
                let state = self.vm.heap_mut().alloc_array(&[node, entries])?;
                self.vm.heap_mut().set_derived_state(output, state)?;
                self.vm.heap_mut().set_host_payload(
                    node,
                    stage::node_payload::VIEW_OR_INPUT,
                    output,
                )?;
                (output, state)
            };
            self.begin_list_index(ticket, output, state, source, ListMode::Eager)?;
        } else {
            let mut work = Work::load(self.vm.host_continuation(ticket)?);
            if ticket.input == NativeInput::CallbackFault {
                self.vm.heap_mut().end_derived(work.output)?;
                return self.forward_host_fault(ticket);
            }
            match ticket.continuation.unwrap().stage {
                SOURCE | KEY => self.collect_list_keys(ticket, work, ListMode::Eager)?,
                BUILD => {
                    work.check_source(self.vm.heap())?;
                    if work.index == self.vm.heap().sequence_len(work.entries)? {
                        self.vm.heap_mut().end_derived(work.output)?;
                        work.index = 0;
                        self.continue_at(ticket, PUBLISH, &work.values())?;
                    } else {
                        let heap = self.vm.heap();
                        let candidate = heap.sequence_get(work.entries, work.index)?;
                        let key = entry(heap, candidate, Entry::Key)?;
                        let old = heap.sequence_get(work.state, State::Entries as u32)?;
                        if let Some(old) = find(heap, old, key, self.read_limit)? {
                            let row = entry(heap, old, Entry::Row)?;
                            let child = entry(heap, old, Entry::Node)?;
                            self.vm
                                .heap_mut()
                                .set_field(candidate, Entry::Row as u32, row)?;
                            self.list_built(ticket, work, child)?;
                        } else {
                            let item = entry(heap, candidate, Entry::Item)?;
                            let row = attach_row(
                                self.vm.heap_mut(),
                                candidate,
                                key,
                                item,
                                Value::int(i64::from(work.index)),
                            )?;
                            let build = self.vm.host_arguments(ticket)?[2];
                            self.call_script(ticket, build, &[row], BUILT, &work.values())?;
                        }
                    }
                }
                BUILT => {
                    let child = self.vm.host_resume_value(ticket)?;
                    self.list_built(ticket, work, child)?;
                }
                PUBLISH => {
                    if work.index < self.vm.heap().sequence_len(work.entries)? {
                        let candidate = self.vm.heap().sequence_get(work.entries, work.index)?;
                        let row = entry(self.vm.heap(), candidate, Entry::Row)?;
                        let item = entry(self.vm.heap(), candidate, Entry::Item)?;
                        publish_row(
                            self.vm.heap_mut(),
                            row,
                            item,
                            Value::int(i64::from(work.index)),
                        )?;
                        work.index += 1;
                        self.continue_at(ticket, PUBLISH, &work.values())?;
                    } else {
                        let node = self
                            .vm
                            .heap()
                            .sequence_get(work.state, State::Node as u32)?;
                        self.stage.reconcile_list(
                            self.vm.heap_mut(),
                            node,
                            work.pending_layout,
                            self.read_limit,
                        )?;
                        self.vm.heap_mut().set_field(
                            work.state,
                            State::Entries as u32,
                            work.sorted,
                        )?;
                        self.respond_ready(ticket, node)?;
                    }
                }
                _ => return Err(AdapterError::Input("list continuation")),
            }
        }
        Ok(())
    }
}
