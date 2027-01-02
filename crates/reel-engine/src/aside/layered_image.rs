//! Dependency-driven image slots built from ordinary stage nodes. All retained
//! state belongs to the VM heap, including work suspended between native slices.
use super::*;

use aside_host::PropertySchema;
use aside_vm::bytecode::Const;
use aside_vm::{Heap, ObjectKind, PropertyId, ValueTag};
use stage::{NodeProperty, appearance::ImageField};

#[derive(Clone, Copy)]
#[repr(u32)]
enum State {
    Node,
    Defaults,
    Slots,
    Descriptions,
}

#[derive(Clone, Copy)]
#[repr(u64)]
enum Phase {
    Source,
    Read,
    Apply,
}

struct Work {
    output: Value,
    state: Value,
    source: Value,
    descriptions: Value,
    slots: Value,
    children: Value,
    index: u32,
    version: u64,
}

impl Work {
    fn load(values: &[Value]) -> Self {
        Self {
            output: values[0],
            state: values[1],
            source: values[2],
            descriptions: values[3],
            slots: values[4],
            children: values[5],
            index: values[6].as_int().unwrap() as u32,
            version: values[7].as_int().unwrap() as u64,
        }
    }
    fn values(&self) -> [Value; 8] {
        [
            self.output,
            self.state,
            self.source,
            self.descriptions,
            self.slots,
            self.children,
            Value::int(i64::from(self.index)),
            Value::int(self.version as i64),
        ]
    }
    fn state(&self, heap: &Heap, slot: State) -> Result<Value, HeapError> {
        heap.sequence_get(self.state, slot as u32)
    }
}

fn defaults(heap: &mut Heap, container: Value) -> Result<Value, HeapError> {
    let mut values = [Value::NULL; ImageField::PROPERTIES.len() + NodeProperty::PROPERTIES.len()];
    for (index, property) in ImageField::PROPERTIES
        .iter()
        .chain(NodeProperty::PROPERTIES)
        .enumerate()
    {
        // Share a single reference per adjustment. Color writes update the image
        // slots directly without re-evaluating descriptors or reconciling children.
        if ImageField::COLORS.contains(&index) {
            let reference = heap.alloc_property_ref(
                PropertyId {
                    host: container,
                    field: (index - ImageField::COLORS.start) as u32,
                },
                false,
            )?;
            values[index] = reference;
            continue;
        }
        let value = match (property.default)() {
            Const::Null => Value::NULL,
            Const::Bool(v) => Value::bool(v),
            Const::Int(v) => heap.int(v)?,
            Const::FloatBits(v) => Value::float(f64::from_bits(v)),
            Const::Utf8(v) => heap.alloc_string(&v)?,
            _ => unreachable!("scalar image and stage property default"),
        };
        values[index] = value;
    }
    heap.alloc_array(&values)
}

fn update_slot_field(heap: &mut Heap, property: PropertyId, value: Value) -> Result<(), HeapError> {
    if ImageField::COLORS.contains(&(property.field as usize)) {
        let binding = heap.property_binding(property)?;
        // Authored bindings are resolved by Description. Only an inherited
        // color reaches this point as a reference.
        if heap.is_property_ref(value) {
            if !binding.same_bits(value) {
                heap.bind_host_property(property, value)?;
            }
            return Ok(());
        }
        // Equal numbers can have different ownership. Detach even when an
        // explicit adjustment matches the current inherited value.
        if binding.tag() != ValueTag::Null {
            let reference = heap.alloc_property_ref(property, true)?;
            heap.unbind_property(reference)?;
        }
    }
    if !heap.host_property(property)?.same_bits(value) {
        heap.write_host_property(property, value, true)?;
    }
    Ok(())
}

fn observe_binding(heap: &mut Heap, value: Value) -> Result<(), HeapError> {
    if heap.is_property_ref(value) {
        let (property, _) = heap.property_ref(value)?;
        heap.observe_read(property.host, Some(property.field))?;
    }
    Ok(())
}

fn observed(heap: &mut Heap, value: Value) -> Result<Value, HeapError> {
    observe_binding(heap, value)?;
    heap.property_argument(value)
}

// Key lookup determines the charge. Keep raw values in the existing scratch
// list so a refused grant creates neither VM objects nor reactive dependencies.
enum Description {
    Empty,
    Reuse(Value),
    Fields {
        version: Value,
        fields: Vec<(usize, Value)>,
    },
}

impl Description {
    fn prepare(heap: &Heap, part: Value, previous: Value) -> Result<(Self, u32), AdapterError> {
        if part.tag() == ValueTag::Null {
            return Ok((Self::Empty, 2));
        }
        let count = heap.dict_len(part)?;
        if count as usize > registry::IMAGE_PREFIX.len() + NodeProperty::PROPERTIES.len() {
            return Err(AdapterError::Input("unknown image layer property"));
        }
        let version = Value::int(heap.info(part)?.content_version as i64);
        if previous.tag() != ValueTag::Null
            && heap.sequence_get(previous, 0)?.same_bits(part)
            && heap.sequence_get(previous, 1)?.same_bits(version)
        {
            return Ok((Self::Reuse(previous), 4));
        }
        let mut fields = Vec::with_capacity(count as usize);
        let mut cost = 4;
        for i in 0..count {
            let (key, raw) = heap.dict_entry(part, i)?;
            let (field, compared) = image_field(heap, key)?;
            cost += compared + 1;
            fields.push((field, raw));
        }
        Ok((Self::Fields { version, fields }, cost))
    }

    fn resolve(self, heap: &mut Heap, part: Value) -> Result<Value, AdapterError> {
        if part.tag() != ValueTag::Null {
            heap.observe_read(part, None)?;
        }
        let (version, mut fields) = match self {
            Self::Empty => return Ok(Value::NULL),
            Self::Reuse(previous) => return Ok(previous),
            Self::Fields { version, fields } => (version, fields),
        };
        // Preserve author order for property reads and validation.
        let mut reusable = true;
        for (field, raw) in &mut fields {
            let value = observed(heap, *raw)?;
            stage::image::validate_property(heap, *field as u32, value)?;
            reusable &= raw.tag() != ValueTag::Object
                || matches!(
                    heap.info(*raw)?.kind,
                    ObjectKind::String | ObjectKind::Bytes
                );
            *raw = value;
        }
        fields.sort_unstable_by_key(|&(field, _)| field);
        if fields.first().map(|&(field, _)| field) != Some(0) {
            return Err(AdapterError::Input("image layer requires a source"));
        }
        // The first pair identifies a reusable scalar descriptor. Remaining
        // pairs hold only authored fields, in constructor order.
        let mut values = Vec::with_capacity(2 + 2 * fields.len());
        values.extend([if reusable { part } else { Value::NULL }, version]);
        for (field, value) in fields {
            values.extend([Value::int(field as i64), value]);
        }
        Ok(heap.alloc_array(&values)?)
    }
}

fn image_field(heap: &Heap, key: Value) -> Result<(usize, u32), AdapterError> {
    let info = heap.info(key)?;
    let mut work = 1;
    if info.kind == ObjectKind::String {
        // Schema keys normally fit in one VM segment. Borrow it once for the
        // entire lookup and only fetch a suffix when a key crosses a boundary.
        let prefix = heap.byte_segment(key, 0)?;
        for (index, name) in registry::IMAGE_PREFIX
            .iter()
            .copied()
            .chain(NodeProperty::PROPERTIES.iter().map(|p| p.name))
            .enumerate()
        {
            work += 1;
            if name.len() != info.len as usize || !name.as_bytes().starts_with(prefix) {
                continue;
            }
            let mut offset = prefix.len();
            while offset < name.len() {
                let segment = heap.byte_segment(key, offset as u32)?;
                work += 1;
                if segment.is_empty() || !name.as_bytes()[offset..].starts_with(segment) {
                    break;
                }
                offset += segment.len();
            }
            if offset == name.len() {
                return Ok((index, work));
            }
        }
    }
    Err(AdapterError::Input("unknown image layer property"))
}

impl Session {
    pub(super) fn dispatch_layered_image(
        &mut self,
        ticket: HostTicket,
        budget: NativeBudget,
    ) -> Result<NativeDispatch, AdapterError> {
        let result = self.layered_step(ticket, budget);
        if result.is_err() && ticket.input != NativeInput::Entry {
            let output = self.vm.host_continuation(ticket)?[0];
            self.vm.heap_mut().end_derived(output)?;
        }
        result
    }

    fn layered_step(
        &mut self,
        ticket: HostTicket,
        budget: NativeBudget,
    ) -> Result<NativeDispatch, AdapterError> {
        if ticket.input == NativeInput::Entry {
            let existing = if let Some(output) = self.vm.reactive_output(ticket)? {
                let state = self.vm.heap().derived_state(output)?;
                let node = self.vm.heap().sequence_get(state, State::Node as u32)?;
                if self.fg.stage.id(self.vm.heap(), node).is_err() {
                    return budget.run_atomic(1, || {
                        self.vm.heap_mut().disconnect_derived(output)?;
                        self.respond_ready(ticket, Value::NULL)
                    });
                }
                Some((output, state))
            } else {
                None
            };
            let cost = (NodeProperty::PROPERTIES.len() + ImageField::COLOR_COUNT) as u32;
            return budget.run_atomic(cost, || self.begin_layers(ticket, existing));
        }

        let mut work = Work::load(self.vm.host_continuation(ticket)?);
        let mut phase = match ticket.continuation.unwrap().stage {
            n if n == Phase::Source as u64 => Phase::Source,
            n if n == Phase::Read as u64 => Phase::Read,
            n if n == Phase::Apply as u64 => Phase::Apply,
            _ => return Err(AdapterError::Input("layered image continuation")),
        };
        let mut batch = Batch {
            remaining: budget,
            used: 0,
        };
        if matches!(phase, Phase::Source) {
            if !batch.take(1) {
                return Ok(NativeDispatch::need_work(1));
            }
            let input = self.vm.host_arguments(ticket)?[0];
            work.source = observed(self.vm.heap_mut(), input)?;
            let info = self.vm.heap().info(work.source)?;
            if info.kind != ObjectKind::Array {
                return Err(AdapterError::Input(
                    "layered_image expects an array of image descriptors",
                ));
            }
            work.version = info.content_version;
            self.vm.heap_mut().observe_read(work.source, None)?;
            phase = Phase::Read;
        }
        if matches!(phase, Phase::Read)
            && self.vm.heap().info(work.source)?.content_version != work.version
        {
            return Err(HeapError::ConcurrentModification.into());
        }
        let required = loop {
            if matches!(phase, Phase::Read) {
                if work.index < self.vm.heap().sequence_len(work.source)? {
                    if let Some(cost) = self.read_image_slot(&mut work, &mut batch)? {
                        break cost;
                    }
                } else {
                    if !batch.take(1) {
                        break 1;
                    }
                    let node = work.state(self.vm.heap(), State::Node)?;
                    self.vm.heap_mut().commit_derived(work.output, node)?;
                    self.vm.heap_mut().begin_untracked(work.output)?;
                    work.index = 0;
                    phase = Phase::Apply;
                }
            } else if work.index < self.vm.heap().sequence_len(work.descriptions)? {
                if let Some(cost) = self.apply_image_slot(ticket, &mut work, &mut batch)? {
                    break cost;
                }
            } else {
                let cost = 1 + self.vm.heap().sequence_len(work.children)?;
                if !batch.take(cost) {
                    break cost;
                }
                let node = work.state(self.vm.heap(), State::Node)?;
                self.fg.stage
                    .reconcile_list(self.vm.heap_mut(), node, work.children)?;
                self.vm
                    .heap_mut()
                    .set_field(work.state, State::Slots as u32, work.slots)?;
                self.vm.heap_mut().set_field(
                    work.state,
                    State::Descriptions as u32,
                    work.descriptions,
                )?;
                self.vm.heap_mut().end_derived(work.output)?;
                self.respond_ready(ticket, node)?;
                return Ok(NativeDispatch::Ready { work: batch.used });
            }
        };
        if batch.used == 0 {
            return Ok(NativeDispatch::need_work(required));
        }
        self.continue_at(ticket, phase as u64, &work.values())?;
        Ok(NativeDispatch::Ready { work: batch.used })
    }

    fn begin_layers(
        &mut self,
        ticket: HostTicket,
        existing: Option<(Value, Value)>,
    ) -> Result<(), AdapterError> {
        let (output, state) = if let Some(existing) = existing {
            existing
        } else {
            let origin = self.stage_origin(ticket);
            let (args, heap) = self.vm.host_arguments_and_heap(ticket)?;
            let node =
                self.fg.stage
                    .create(heap, stage::shape::Shape::LayeredImage, &args[1..], origin)?;
            let output = self.vm.heap_mut().alloc_derived(Value::NULL)?;
            let defaults = defaults(self.vm.heap_mut(), node)?;
            let slots = self.vm.heap_mut().alloc_array(&[])?;
            let descriptions = self.vm.heap_mut().alloc_array(&[])?;
            let state = self
                .vm
                .heap_mut()
                .alloc_array(&[node, defaults, slots, descriptions])?;
            self.vm.heap_mut().set_derived_state(output, state)?;
            self.vm.heap_mut().set_host_payload(
                node,
                stage::node_payload::VIEW_OR_INPUT,
                output,
            )?;
            (output, state)
        };
        let work = Work {
            output,
            state,
            source: Value::NULL,
            descriptions: self.vm.heap_mut().alloc_array(&[])?,
            slots: self.vm.heap_mut().alloc_array(&[])?,
            children: self.vm.heap_mut().alloc_array(&[])?,
            index: 0,
            version: 0,
        };
        self.begin_reactive(ticket, output, true, Phase::Source as u64, &work.values())
    }

    fn read_image_slot(
        &mut self,
        work: &mut Work,
        batch: &mut Batch,
    ) -> Result<Option<u32>, AdapterError> {
        let heap = self.vm.heap();
        let raw = heap.sequence_get(work.source, work.index)?;
        let part = heap.property_argument(raw)?;
        let old = work.state(heap, State::Descriptions)?;
        let previous = if work.index < heap.sequence_len(old)? {
            heap.sequence_get(old, work.index)?
        } else {
            Value::NULL
        };
        let (description, cost) = Description::prepare(heap, part, previous)?;
        if !batch.take(cost) {
            return Ok(Some(cost));
        }
        let heap = self.vm.heap_mut();
        observe_binding(heap, raw)?;
        let args = description.resolve(heap, part)?;
        heap.array_push(work.descriptions, args)?;
        work.index += 1;
        Ok(None)
    }

    fn apply_image_slot(
        &mut self,
        ticket: HostTicket,
        work: &mut Work,
        batch: &mut Batch,
    ) -> Result<Option<u32>, AdapterError> {
        let old = work.state(self.vm.heap(), State::Slots)?;
        // Store the field revision alongside the node. Script and animation writes
        // invalidate the fast path even when the descriptor itself did not change.
        let slot = work.index * 2;
        let mut node = if slot < self.vm.heap().sequence_len(old)? {
            self.vm.heap().sequence_get(old, slot)?
        } else {
            Value::NULL
        };
        let args = self.vm.heap().sequence_get(work.descriptions, work.index)?;
        let unchanged = if node.tag() != ValueTag::Null && args.tag() != ValueTag::Null {
            let heap = self.vm.heap();
            let previous = work.state(heap, State::Descriptions)?;
            heap.sequence_get(previous, work.index)?.same_bits(args)
                && heap.sequence_get(old, slot + 1)?.as_int()
                    == Some(heap.info(heap.host_fields(node)?)?.content_version as i64)
        } else {
            false
        };
        let update = if args.tag() != ValueTag::Null && !unchanged {
            let defaults = work.state(self.vm.heap(), State::Defaults)?;
            Some((defaults, self.vm.heap().sequence_len(defaults)?))
        } else {
            None
        };
        let cost = 3 + update.map_or(0, |(_, count)| count);
        if !batch.take(cost) {
            return Ok(Some(cost));
        }
        if args.tag() == ValueTag::Null {
            if node.tag() != ValueTag::Null {
                let property = PropertyId {
                    host: node,
                    field: (registry::IMAGE_PREFIX.len() + NodeProperty::Visible.index()) as u32,
                };
                if self.vm.heap().host_property(property)?.as_bool() != Some(false) {
                    self.vm
                        .heap_mut()
                        .write_host_property(property, Value::bool(false), true)?;
                }
            }
        } else if let Some((defaults, field_count)) = update {
            let creating = node.tag() == ValueTag::Null;
            let mut constructor = Vec::new();
            if creating {
                constructor.reserve_exact(field_count as usize);
            }
            let length = self.vm.heap().sequence_len(args)?;
            let next_field = |heap: &Heap, offset| -> Result<Option<i64>, HeapError> {
                if offset < length {
                    Ok(heap.sequence_get(args, offset)?.as_int())
                } else {
                    Ok(None)
                }
            };
            let mut offset = 2;
            let mut authored = next_field(self.vm.heap(), offset)?;
            for field in 0..field_count {
                let value = if authored == Some(i64::from(field)) {
                    let value = self.vm.heap().sequence_get(args, offset + 1)?;
                    offset += 2;
                    authored = next_field(self.vm.heap(), offset)?;
                    value
                } else {
                    self.vm.heap().sequence_get(defaults, field)?
                };
                if creating {
                    constructor.push(value);
                } else {
                    let property = PropertyId { host: node, field };
                    update_slot_field(self.vm.heap_mut(), property, value)?;
                }
            }
            if creating {
                let origin = self.stage_origin(ticket);
                node = self.fg.stage.create(
                    self.vm.heap_mut(),
                    stage::shape::Shape::Image,
                    &constructor,
                    origin,
                )?;
            }
        }
        self.vm.heap_mut().array_push(work.slots, node)?;
        let version = if node.tag() == ValueTag::Null {
            Value::NULL
        } else {
            Value::int(
                self.vm
                    .heap()
                    .info(self.vm.heap().host_fields(node)?)?
                    .content_version as i64,
            )
        };
        self.vm.heap_mut().array_push(work.slots, version)?;
        if node.tag() != ValueTag::Null {
            self.vm.heap_mut().array_push(work.children, node)?;
        }
        work.index += 1;
        Ok(None)
    }
}

// Only the first step can use a retry grant. Later slots share the remainder.
struct Batch {
    remaining: NativeBudget,
    used: u32,
}

impl Batch {
    fn take(&mut self, cost: u32) -> bool {
        let Some(left) = self.remaining.with_minimum(cost).checked_sub(cost) else {
            return false;
        };
        self.remaining = NativeBudget::Exact(left);
        self.used += cost;
        true
    }
}
