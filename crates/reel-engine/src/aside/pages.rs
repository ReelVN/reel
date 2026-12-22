//! Native compositions keep their cache, observer and construction cursors in the VM graph.
use super::keys::{find, sort};
use super::stage::defaults::layout;
use super::*;
use aside_vm::{Heap, ObjectKind, PropertyId, ValueTag};
use reel_ui::stage::{NodeKind, NodeProps, NodeSemantics};

mod api;
mod prediction;
mod stack;
mod tabs;
pub(super) use api::{contracts, describe, documentation, is_stack_operation};
pub(super) use prediction::NavigationPrediction;

#[derive(aside_host::Properties)]
pub(super) enum PageField {
    /// Selected stable key; null displays no page. Accepts a writable binding.
    #[aside(name="value", ty=Any, default=null)]
    Value,
    /// Fixed unique {key, build} descriptors, copied when this node is constructed.
    #[aside(name="items", ty=Array, readonly)]
    Items,
}
#[derive(aside_host::Properties)]
pub(super) enum TabField {
    /// Selected stable key. Bind the same property to a page stack or another view.
    #[aside(name="value", ty=Any, default=null)]
    Value,
    /// Fixed unique {key, label} descriptors; labels may be bound properties.
    #[aside(name="items", ty=Array, readonly)]
    Items,
    /// Optional no-wait content factory: fn(TabItem) -> (Node | null).
    /// Unannotated lambda parameters inherit the read-only observable TabItem type.
    #[aside(name="build", ty=Any, doc_type=api::tab_factory_type(), default=null, readonly)]
    Build,
    /// Navigation and flow axis: horizontal or vertical.
    #[aside(name="orientation", ty=String, default="horizontal", readonly)]
    Orientation,
    /// Automatic selects on arrows; manual moves focus and selects on confirmation.
    #[aside(name="activation", ty=String, default="automatic", readonly)]
    Activation,
    /// Receives a requested key in event.value. The callback decides when to
    /// assign the selected value and can await page preparation first.
    #[aside(name="on_select", ty=Any, doc_type=aside_host::source::nullable(aside_compiler::semantic::TypeHint::Closure), default=null, validate=stage::validate_callback)]
    OnSelect,
}

const PAGE: i64 = super::host_tag::HostTag::Page as i64;
const TAB: i64 = super::host_tag::HostTag::Tab as i64;
#[derive(Clone, Copy)]
#[repr(u32)]
enum S {
    Tag,
    Root,
    Entries,
    Sorted,
    Selected,
    Initialized,
    Items,
    SourceVersion,
    SelectionRequest,
}
#[derive(Clone, Copy)]
#[repr(u32)]
enum E {
    Key,
    Build,
    Label,
    Row,
    Node,
    Wrapper,
    Task,
}
const _: () = assert!(E::Key as u32 == keys::ENTRY_KEY);

const COPY: u64 = 0;
const SORT: u64 = 1;
const WATCH: u64 = 2;
const TAB_BUILD: u64 = 3;
const TAB_BUILT: u64 = 4;
const TAB_ABORT: u64 = 5;
const TAB_ABORT_ERROR: u64 = 100;

fn get(h: &Heap, a: Value, i: impl Into<u32>) -> Result<Value, HeapError> {
    h.sequence_get(a, i.into())
}
impl From<S> for u32 {
    fn from(v: S) -> u32 {
        v as u32
    }
}
impl From<E> for u32 {
    fn from(v: E) -> u32 {
        v as u32
    }
}
fn put(h: &mut Heap, a: Value, i: impl Into<u32>, v: Value) -> Result<(), HeapError> {
    h.set_field(a, i.into(), v)
}
fn state(h: &Heap, root: Value) -> Result<Value, HeapError> {
    h.derived_state(h.host_payload(root, stage::node_payload::VIEW_OR_INPUT)?)
}
fn field(h: &Heap, root: Value, i: u32) -> Result<Value, HeapError> {
    h.host_property(PropertyId {
        host: root,
        field: i,
    })
}
fn descriptor(
    heap: &Heap,
    object: Value,
    field_name: &str,
    limit: usize,
) -> Result<(Value, Value), AdapterError> {
    let table = match heap.info(object)?.kind {
        ObjectKind::Table => object,
        ObjectKind::Host => heap.host_fields(object)?,
        _ => return Err(AdapterError::Input("page/tab item must be a record")),
    };
    let table = heap.table_read(table)?;
    let mut key = None;
    let mut detail = None;
    for index in 0..table.len() {
        let (name, value) = table.entry(index)?;
        let name = text::read_string(heap, name, limit)?;
        if name == "key" && key.is_none() {
            if value.tag() == ValueTag::Null {
                return Err(AdapterError::Input("page/tab key must not be null"));
            }
            key = Some(value);
        } else if name == field_name && detail.is_none() {
            detail = Some(value);
        }
        if let (Some(key), Some(detail)) = (key, detail) {
            return Ok((key, detail));
        }
    }
    Err(AdapterError::Input(
        "page/tab item is missing a required field",
    ))
}
pub(super) fn tab_kind(h: &Heap, fields: Value, limit: usize) -> Result<NodeKind, AdapterError> {
    let fields = h.table_read(fields)?;
    let orientation = fields.value(TabField::Orientation.index() as u32)?;
    let activation = fields.value(TabField::Activation.index() as u32)?;
    let orientation = text::read_string(h, orientation, limit)?;
    let activation = text::read_string(h, activation, limit)?;
    if !matches!(activation.as_str(), "automatic" | "manual") {
        return Err(AdapterError::Input(
            "tab activation must be automatic or manual",
        ));
    }
    match orientation.as_str() {
        "horizontal" => Ok(NodeKind::Row(Default::default())),
        "vertical" => Ok(NodeKind::Column(Default::default())),
        _ => Err(AdapterError::Input(
            "tab orientation must be horizontal or vertical",
        )),
    }
}
pub(super) fn semantics(shape: stage::shape::Shape, kind: &NodeKind, props: &mut NodeProps) {
    props.semantics = if shape == stage::shape::Shape::TabBar {
        NodeSemantics::TabList
    } else if matches!(kind, NodeKind::Radio { tabs: Some(_), .. }) {
        NodeSemantics::Tab
    } else {
        NodeSemantics::Generic
    };
}
pub(super) fn tab_group(
    h: &Heap,
    value: Value,
) -> Result<
    Option<(
        reel_ui::core::SelectionGroupId,
        reel_ui::core::TabNavigation,
    )>,
    AdapterError,
> {
    let parent = h.host_payload(value, stage::node_payload::PARENT)?;
    if parent.tag() == ValueTag::Null {
        return Ok(None);
    }
    let output = h.host_payload(parent, stage::node_payload::VIEW_OR_INPUT)?;
    if output.tag() == ValueTag::Null {
        return Ok(None);
    }
    let Ok(s) = h.derived_state(output) else {
        return Ok(None);
    };
    if s.tag() == ValueTag::Null || get(h, s, S::Tag).ok().and_then(Value::as_int) != Some(TAB) {
        return Ok(None);
    }
    let vertical = text::read_string(
        h,
        field(h, parent, TabField::Orientation.index() as u32)?,
        16,
    )? == "vertical";
    let manual = text::read_string(
        h,
        field(h, parent, TabField::Activation.index() as u32)?,
        16,
    )? == "manual";
    Ok(Some((
        reel_ui::core::SelectionGroupId(h.handle(parent)?.key, 0),
        reel_ui::core::TabNavigation { vertical, manual },
    )))
}

pub(in crate::aside) struct PageMethods {
    get: FunctionId,
    ensure: FunctionId,
    evict: FunctionId,
    select: FunctionId,
    produce: FunctionId,
    commit_selection: FunctionId,
    observe_label: FunctionId,
    await_task: FunctionId,
}

impl PageMethods {
    fn resolve(program: &VerifiedProgram) -> Option<Self> {
        let mut get = None;
        let mut ensure = None;
        let mut evict = None;
        let mut select = None;
        let mut produce = None;
        let mut commit_selection = None;
        let mut observe_label = None;
        let mut await_task = None;
        let package = program.package();
        // Page bindings use the last callable for each registration in function order.
        for (index, function) in package.functions.iter().enumerate() {
            let aside_vm::bytecode::FunctionKind::Native(native) = function.kind else {
                continue;
            };
            let symbol = package.natives[native.index()].symbol;
            let slot = match package.symbols[symbol.index()].as_str() {
                "reel::page_stack::get" => &mut get,
                "reel::page_stack::ensure" => &mut ensure,
                "reel::page_stack::evict" => &mut evict,
                "reel::page_stack::select" => &mut select,
                "reel::page_stack::produce" => &mut produce,
                "reel::page_stack::commit_selection" => &mut commit_selection,
                "reel::tab_bar::observe_label" => &mut observe_label,
                "reel::completion::await" => &mut await_task,
                _ => continue,
            };
            *slot = Some(FunctionId(index as u32));
        }
        Some(Self {
            get: get?,
            ensure: ensure?,
            evict: evict?,
            select: select?,
            produce: produce?,
            commit_selection: commit_selection?,
            observe_label: observe_label?,
            await_task: await_task?,
        })
    }
}

impl SessionVm {
    fn page_methods(&mut self) -> Result<&PageMethods, AdapterError> {
        if self.natives.page_methods.is_none() {
            self.natives.page_methods = PageMethods::resolve(self.vm.program());
        }
        self.natives
            .page_methods
            .as_ref()
            .ok_or(AdapterError::Input("native page adapter missing"))
    }
    fn begin_page_watch(
        &mut self,
        ticket: HostTicket,
        output: Value,
        state: Value,
    ) -> Result<(), AdapterError> {
        self.begin_reactive(
            ticket,
            output,
            false,
            WATCH,
            &[output, state, Value::int(0), Value::NULL],
        )
    }

    fn observe_page_selection(
        &mut self,
        state: Value,
        index: usize,
        missing: &'static str,
    ) -> Result<(Value, Value), AdapterError> {
        let heap = self.vm.heap_mut();
        let root = get(heap, state, S::Root)?;
        heap.observe_read(root, Some(index as u32))?;
        let key = field(heap, root, index as u32)?;
        let selected = if key.tag() == ValueTag::Null {
            Value::NULL
        } else {
            let sorted = get(heap, state, S::Sorted)?;
            find(heap, sorted, key, self.read_limit)?.ok_or(AdapterError::Input(missing))?
        };
        Ok((root, selected))
    }

    pub(super) fn dispatch_pages(
        &mut self,
        session: &mut Session,
        t: HostTicket,
        symbol: &str,
        budget: NativeBudget,
    ) -> Result<NativeDispatch, AdapterError> {
        if budget.with_minimum(1) == 0 {
            return Ok(NativeDispatch::BudgetYield {
                work: 0,
                required_work: 1,
            });
        }
        if symbol == "reel::tab_bar::observe_label" {
            self.tab_label(t)?;
        } else if matches!(symbol, "reel::page_stack" | "reel::tab_bar") {
            return self.page_composition(session, t, symbol == "reel::tab_bar", budget);
        } else {
            self.page_operation(session, t, symbol)?;
        }
        Ok(NativeDispatch::Ready { work: 1 })
    }
    fn page_composition(
        &mut self,
        session: &mut Session,
        t: HostTicket,
        tab: bool,
        budget: NativeBudget,
    ) -> Result<NativeDispatch, AdapterError> {
        let items_index = if tab {
            TabField::Items.index()
        } else {
            PageField::Items.index()
        };
        if t.input == NativeInput::Entry {
            let output = if let Some(output) = self.vm.reactive_output(t)? {
                output
            } else {
                let origin = self.stage_origin(t);
                let symbol = if tab {
                    "reel::tab_bar"
                } else {
                    "reel::page_stack"
                };
                let (args, heap) = self.vm.host_arguments_and_heap(t)?;
                let root = self.stage.dispatch(
                    heap,
                    self.root_owner,
                    symbol,
                    args,
                    self.read_limit,
                    origin,
                )?;
                let output = heap.alloc_derived(Value::NULL)?;
                let entries = heap.alloc_array(&[])?;
                let items = observable::array(heap)?;
                let version = heap.info(args[items_index])?.content_version;
                let s = heap.alloc_array(&[
                    Value::int(if tab { TAB } else { PAGE }),
                    root,
                    entries,
                    Value::NULL,
                    Value::NULL,
                    Value::bool(false),
                    items,
                    Value::int(version as i64),
                    Value::int(0),
                ])?;
                heap.set_derived_state(output, s)?;
                heap.set_host_payload(root, stage::node_payload::VIEW_OR_INPUT, output)?;
                if !tab {
                    self.attach_page_methods(root)?;
                }
                output
            };
            let s = self.vm.heap().derived_state(output)?;
            let root = get(self.vm.heap(), s, S::Root)?;
            if self.stage.id(self.vm.heap(), root).is_err() {
                self.vm.heap_mut().disconnect_derived(output)?;
                self.respond_ready(t, Value::NULL)?;
            } else if get(self.vm.heap(), s, S::Initialized)?.as_bool() == Some(true) {
                self.begin_page_watch(t, output, s)?;
            } else {
                self.continue_at(t, COPY, &[output, s, Value::int(0), Value::NULL])?;
            }
        } else {
            let values = self.vm.host_continuation(t)?;
            let (output, s, index, sort) = (
                values[0],
                values[1],
                values[2].as_int().unwrap() as u32,
                values[3],
            );
            if t.input == NativeInput::CallbackFault {
                self.vm.heap_mut().end_derived(output)?;
                if tab {
                    let fault = self.vm.host_callback_fault(t)?.unwrap();
                    self.vm.heap_mut().disconnect_derived(output)?;
                    self.continue_at(t, TAB_ABORT, &[output, s, Value::int(0), fault.as_value()])?;
                } else {
                    self.forward_host_fault(t)?;
                }
            } else {
                match t.continuation.unwrap().stage {
                    COPY => {
                        let source = self.vm.host_arguments(t)?[items_index];
                        if self.vm.heap().info(source)?.content_version
                            != get(self.vm.heap(), s, S::SourceVersion)?.as_int().unwrap() as u64
                        {
                            return Err(HeapError::ConcurrentModification.into());
                        }
                        if index < self.vm.heap().sequence_len(source)? {
                            self.copy_page_item(s, source, index, tab)?;
                            self.continue_at(
                                t,
                                COPY,
                                &[output, s, Value::int(i64::from(index + 1)), sort],
                            )?;
                        } else {
                            self.continue_at(t, SORT, &[output, s, Value::int(0), sort])?;
                        }
                    }
                    SORT => {
                        let entries = get(self.vm.heap(), s, S::Entries)?;
                        match sort::advance(
                            self.vm.heap_mut(),
                            entries,
                            sort,
                            budget,
                            self.read_limit,
                        )? {
                            sort::Step::More { state, work } => {
                                self.continue_at(t, SORT, &[output, s, Value::int(0), state])?;
                                return Ok(NativeDispatch::Ready { work });
                            }
                            sort::Step::Budget { required_work } => {
                                return Ok(NativeDispatch::BudgetYield {
                                    work: 0,
                                    required_work,
                                });
                            }
                            sort::Step::Ready { result, work } => {
                                put(self.vm.heap_mut(), s, S::Sorted, result)?;
                                let root = get(self.vm.heap(), s, S::Root)?;
                                let items = get(self.vm.heap(), s, S::Items)?;
                                let fields = self.vm.heap().host_fields(root)?;
                                let index = items_index as u32;
                                let name = self.vm.heap().table_entry(fields, index)?.0;
                                self.vm.heap_mut().table_store(fields, index, name, items)?;
                                self.begin_page_watch(t, output, s)?;
                                return Ok(NativeDispatch::Ready { work });
                            }
                        }
                    }
                    WATCH => {
                        if tab {
                            self.tabs_watch(t, output, s)?;
                        } else {
                            self.pages_watch(session, t, output, s)?;
                        }
                    }
                    TAB_BUILD | TAB_BUILT => {
                        if let Err(error) = self.tabs_build(
                            session,
                            t,
                            output,
                            s,
                            index,
                            t.continuation.unwrap().stage == TAB_BUILT,
                        ) {
                            self.tabs_abort_error(t, output, s, error)?;
                        }
                    }
                    TAB_ABORT => self.tabs_abort(t, output, s, index, sort, None)?,
                    phase if phase >= TAB_ABORT_ERROR => {
                        let kind = [
                            FaultKind::Type,
                            FaultKind::Resource,
                            FaultKind::ReadOnly,
                            FaultKind::InvalidState,
                            FaultKind::ConcurrentModification,
                            FaultKind::OutOfBounds,
                            FaultKind::Effect,
                        ]
                        .into_iter()
                        .find(|kind| TAB_ABORT_ERROR + *kind as u64 == phase)
                        .ok_or(AdapterError::Input("tab cleanup fault kind"))?;
                        self.tabs_abort(t, output, s, index, sort, Some(kind))?;
                    }
                    _ => return Err(AdapterError::Input("page/tab continuation")),
                }
            }
        }
        Ok(NativeDispatch::Ready { work: 1 })
    }
    fn copy_page_item(
        &mut self,
        s: Value,
        source: Value,
        index: u32,
        tab: bool,
    ) -> Result<(), AdapterError> {
        let item = self.vm.heap().sequence_get(source, index)?;
        let field_name = if tab { "label" } else { "build" };
        let (key, detail) = descriptor(self.vm.heap(), item, field_name, self.read_limit)?;
        let (build, label) = if tab {
            (Value::NULL, detail)
        } else {
            if !self
                .vm
                .heap()
                .accepts_builtin(aside_vm::bytecode::BuiltinType::Closure, detail)?
            {
                return Err(AdapterError::Input("page build must be a function"));
            }
            (detail, Value::NULL)
        };
        let copied_fields = [("key", key), (field_name, detail)];
        let copied = observable::record(self.vm.heap_mut(), &copied_fields, &[])?;
        let items = get(self.vm.heap(), s, S::Items)?;
        self.vm.heap_mut().array_push(items, copied)?;
        let e = self.vm.heap_mut().alloc_array(&[
            key,
            build,
            label,
            Value::NULL,
            Value::NULL,
            Value::NULL,
            Value::NULL,
        ])?;
        self.vm.heap_mut().observe_readonly_collection(e)?;
        let entries = get(self.vm.heap(), s, S::Entries)?;
        self.vm.heap_mut().array_push(entries, e)?;
        Ok(())
    }
}
