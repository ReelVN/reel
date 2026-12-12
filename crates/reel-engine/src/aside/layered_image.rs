//! Dependency-driven image slots built from ordinary stage nodes. All retained
//! state belongs to the VM heap, including work suspended between native slices.
use super::*;

aside_host::native_documentation! {
    pub(super) fn documentation {
        /// Compose a stable container from an array of image descriptors or null slots.
        /// The array, a slot or an individual image property can be a binding.
        /// Array position identifies the slot. Descriptors use image constructor fields.
        /// Reusing a slot updates its existing node. A null slot hides its previous node
        /// while retaining that node and its source; shortening the array retires its tail.
        /// Observable descriptor fields participate in dependency tracking.
        /// Each slot inherits saturation, brightness and color_offset from the container
        /// before blending. A descriptor overrides only the fields it specifies.
        /// Replacing the descriptor without an override reconnects that field.
        /// Update the container by assigning its properties or calling `with`.
        ///
        /// ```aside
        /// fn main() {
        ///     let portrait = layered_image([
        ///         {source: "body.png"},
        ///         {source: "face.png", brightness: 1.1},
        ///     ], saturation: 0);
        ///     portrait.saturation = 1;
        ///     portrait.brightness = [0.8, 0.9, 1];
        ///     portrait.color_offset = 0.05;
        ///     stage.replace(portrait);
        /// }
        /// ```
        "reel::layered_image";
    }
}
use aside_host::PropertySchema;
use aside_vm::bytecode::Const;
use aside_vm::executor::{Continuation, FaultRetention};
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
    let values = heap.alloc_array(&[])?;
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
            heap.array_push(values, reference)?;
            continue;
        }
        let value = match (property.default)() {
            Const::Null => Value::NULL,
            Const::Bool(v) => Value::bool(v),
            Const::Int(v) => Value::int(v),
            Const::FloatBits(v) => Value::float(f64::from_bits(v)),
            Const::Utf8(v) => heap.alloc_string(&v)?,
            _ => unreachable!("scalar image and stage property default"),
        };
        heap.array_push(values, value)?;
    }
    Ok(values)
}

fn update_slot_field(heap: &mut Heap, property: PropertyId, value: Value) -> Result<(), HeapError> {
    if ImageField::COLORS.contains(&(property.field as usize)) {
        let binding = heap.property_binding(property)?;
        // Authored bindings are resolved by description(). Only an inherited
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

fn observed(heap: &mut Heap, value: Value) -> Result<Value, HeapError> {
    if !heap.is_property_ref(value) {
        return Ok(value);
    }
    let (property, _) = heap.property_ref(value)?;
    heap.observe_read(property.host, Some(property.field))?;
    heap.property_argument(value)
}

// The first two entries identify a reusable scalar descriptor. Remaining pairs
// hold only its authored property indices and values, in constructor order.
fn description(
    heap: &mut Heap,
    part: Value,
    previous: Value,
) -> Result<(Value, u32), AdapterError> {
    let part = observed(heap, part)?;
    if part.tag() == ValueTag::Null {
        return Ok((Value::NULL, 1));
    }
    let count = heap.table_len(part)?;
    if count as usize > registry::IMAGE_PREFIX.len() + NodeProperty::PROPERTIES.len() {
        return Err(AdapterError::Input("unknown image layer property"));
    }
    heap.observe_read(part, None)?;
    let version = Value::int(heap.info(part)?.content_version as i64);
    if previous.tag() != ValueTag::Null
        && heap.sequence_get(previous, 0)?.same_bits(part)
        && heap.sequence_get(previous, 1)?.same_bits(version)
    {
        return Ok((previous, 3));
    }
    let mut fields = Vec::with_capacity(count as usize);
    let mut reusable = true;
    let mut work = 3;
    for i in 0..count {
        let (key, raw) = heap.table_entry(part, i)?;
        let (field, compared) = image_field(heap, key)?;
        work += compared + 1;
        let value = observed(heap, raw)?;
        stage::validate_image_property(heap, field as u32, value)?;
        reusable &= raw.tag() != ValueTag::Object
            || matches!(heap.info(raw)?.kind, ObjectKind::String | ObjectKind::Bytes);
        fields.push((field, value));
    }
    fields.sort_unstable_by_key(|&(field, _)| field);
    if fields.first().map(|&(field, _)| field) != Some(0) {
        return Err(AdapterError::Input("image layer requires a source"));
    }
    let mut values = Vec::with_capacity(2 + 2 * fields.len());
    values.extend([if reusable { part } else { Value::NULL }, version]);
    for (field, value) in fields {
        values.extend([Value::int(field as i64), value]);
    }
    Ok((heap.alloc_array(&values)?, work))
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

impl SessionVm {
    fn layered_continue(
        &mut self,
        ticket: HostTicket,
        work: &Work,
        phase: Phase,
    ) -> Result<(), AdapterError> {
        self.vm.respond(
            ticket,
            HostResponse::Continue(Continuation {
                version: 1,
                stage: phase as u64,
                values: &work.values(),
                faults: FaultRetention::Preserve,
            }),
        )?;
        Ok(())
    }

    pub(super) fn dispatch_layered_image(
        &mut self,
        ticket: HostTicket,
    ) -> Result<u32, AdapterError> {
        let result = self.layered_step(ticket);
        if result.is_err() && ticket.input != NativeInput::Entry {
            let output = self.vm.host_continuation(ticket)?[0];
            self.vm.heap_mut().end_derived(output)?;
        }
        if result.is_ok() {
            self.issued = None;
        }
        result
    }

    fn layered_step(&mut self, ticket: HostTicket) -> Result<u32, AdapterError> {
        if ticket.input == NativeInput::Entry {
            let args = self.vm.host_arguments(ticket)?.to_vec();
            let (output, state) = if let Some(output) = self.vm.reactive_output(ticket)? {
                let state = self.vm.heap().derived_state(output)?;
                let node = self.vm.heap().sequence_get(state, State::Node as u32)?;
                if self.stage.id(self.vm.heap(), node).is_err() {
                    self.vm.heap_mut().disconnect_derived(output)?;
                    self.vm.respond(ticket, HostResponse::Ready(Value::NULL))?;
                    return Ok(1);
                }
                (output, state)
            } else {
                // The public constructor appends color after the original layout
                // parameters. The stage stores node-specific properties first.
                let mut layout = args[1..].to_vec();
                layout.rotate_right(ImageField::COLOR_COUNT);
                layout.push(Value::NULL);
                let origin = self.stage_origin(ticket);
                let node = self.stage.dispatch(
                    &mut self.vm,
                    self.root_owner,
                    "reel::layered_image",
                    &layout,
                    self.read_limit,
                    origin,
                )?;
                let output = self.vm.heap_mut().alloc_derived(Value::NULL)?;
                let defaults = defaults(self.vm.heap_mut(), node)?;
                let slots = self.vm.heap_mut().alloc_array(&[])?;
                let descriptions = self.vm.heap_mut().alloc_array(&[])?;
                let state =
                    self.vm
                        .heap_mut()
                        .alloc_array(&[node, defaults, slots, descriptions])?;
                self.vm.heap_mut().set_derived_state(output, state)?;
                self.vm.heap_mut().set_host_payload(node, 3, output)?;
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
            self.vm.begin_reactive(
                ticket,
                output,
                true,
                Continuation {
                    version: 1,
                    stage: Phase::Source as u64,
                    values: &work.values(),
                    faults: FaultRetention::Preserve,
                },
            )?;
            return Ok((NodeProperty::PROPERTIES.len() + ImageField::COLOR_COUNT) as u32);
        }

        let mut work = Work::load(self.vm.host_continuation(ticket)?);
        let mut cost = 1;
        match ticket.continuation.unwrap().stage {
            phase if phase == Phase::Source as u64 => {
                let input = self.vm.host_arguments(ticket)?[0];
                work.source = observed(self.vm.heap_mut(), input)?;
                if self.vm.heap().info(work.source)?.kind != ObjectKind::Array {
                    return Err(AdapterError::Input(
                        "layered_image expects an array of image descriptors",
                    ));
                }
                work.version = self.vm.heap().info(work.source)?.content_version;
                self.vm.heap_mut().observe_read(work.source, None)?;
                self.layered_continue(ticket, &work, Phase::Read)?;
            }
            phase if phase == Phase::Read as u64 => {
                if self.vm.heap().info(work.source)?.content_version != work.version {
                    return Err(HeapError::ConcurrentModification.into());
                }
                if work.index < self.vm.heap().sequence_len(work.source)? {
                    let part = self.vm.heap().sequence_get(work.source, work.index)?;
                    let old = work.state(self.vm.heap(), State::Descriptions)?;
                    let previous = if work.index < self.vm.heap().sequence_len(old)? {
                        self.vm.heap().sequence_get(old, work.index)?
                    } else {
                        Value::NULL
                    };
                    let (args, work_cost) = description(self.vm.heap_mut(), part, previous)?;
                    cost += work_cost;
                    self.vm.heap_mut().array_push(work.descriptions, args)?;
                    work.index += 1;
                    self.layered_continue(ticket, &work, Phase::Read)?;
                } else {
                    let node = work.state(self.vm.heap(), State::Node)?;
                    self.vm.heap_mut().commit_derived(work.output, node)?;
                    self.vm.heap_mut().begin_untracked(work.output)?;
                    work.index = 0;
                    self.layered_continue(ticket, &work, Phase::Apply)?;
                }
            }
            phase if phase == Phase::Apply as u64 => {
                if work.index < self.vm.heap().sequence_len(work.descriptions)? {
                    cost += self.apply_image_slot(ticket, &work)?;
                    work.index += 1;
                    self.layered_continue(ticket, &work, Phase::Apply)?;
                } else {
                    let node = work.state(self.vm.heap(), State::Node)?;
                    cost += self.vm.heap().sequence_len(work.children)?;
                    self.stage.reconcile_list(
                        self.vm.heap_mut(),
                        node,
                        work.children,
                        self.read_limit,
                    )?;
                    self.vm
                        .heap_mut()
                        .set_field(work.state, State::Slots as u32, work.slots)?;
                    self.vm.heap_mut().set_field(
                        work.state,
                        State::Descriptions as u32,
                        work.descriptions,
                    )?;
                    self.vm.heap_mut().end_derived(work.output)?;
                    self.vm.respond(ticket, HostResponse::Ready(node))?;
                }
            }
            _ => return Err(AdapterError::Input("layered image continuation")),
        }
        Ok(cost)
    }

    fn apply_image_slot(&mut self, ticket: HostTicket, work: &Work) -> Result<u32, AdapterError> {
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
        let mut cost = 2;
        let unchanged = if node.tag() != ValueTag::Null && args.tag() != ValueTag::Null {
            let heap = self.vm.heap();
            let previous = work.state(heap, State::Descriptions)?;
            heap.sequence_get(previous, work.index)?.same_bits(args)
                && heap.sequence_get(old, slot + 1)?.as_int()
                    == Some(heap.info(heap.host_fields(node)?)?.content_version as i64)
        } else {
            false
        };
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
        } else if !unchanged {
            let defaults = work.state(self.vm.heap(), State::Defaults)?;
            let field_count = self.vm.heap().sequence_len(defaults)?;
            cost += field_count;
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
                node = self.stage.dispatch(
                    &mut self.vm,
                    self.root_owner,
                    "reel::image",
                    &constructor,
                    self.read_limit,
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
        Ok(cost)
    }
}
