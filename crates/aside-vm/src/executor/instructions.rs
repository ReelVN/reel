//! Bytecode instruction execution.
use super::*;

impl Vm {
    pub(super) fn create_property_ref(
        &mut self,
        s: &ScriptFrame,
        property: crate::PropertyId,
        action: DictAction,
    ) -> Result<Value, FaultKind> {
        match action {
            DictAction::PropertyRef { writable, .. } => {
                self.heap.alloc_property_ref(property, writable)
            }
            DictAction::NumericPropertyRef { scale, offset, .. } => {
                let (scale, offset) = self.read_pair(s.regs, scale.0, offset.0)?;
                self.heap
                    .alloc_numeric_property_ref(property, scale, offset)
            }
            _ => unreachable!(),
        }
        .map_err(heap_fault)
    }

    /// All opcode identities and operand positions come from bytecode::instruction_spec.
    pub(super) fn execute(
        &mut self,
        s: &mut ScriptFrame,
        op: Opcode,
        a: u32,
        b: u32,
        c: u32,
        next_pc: Pc,
    ) -> Result<bool, FaultKind> {
        let r = |n| Reg(n);
        let f = &self.program.package().functions[s.code.function.index()];
        if op == Opcode::MakeClosure {
            let Descriptor::Closure { function, .. } = &f.descriptors[b as usize] else {
                unreachable!()
            };
            if matches!(
                self.program.package().functions[function.index()].kind,
                FunctionKind::Native(_)
            ) {
                let index = self
                    .native_values
                    .data
                    .binary_search_by_key(function, |(id, _)| *id)
                    .unwrap();
                let value = self
                    .slots
                    .read_vm(at(self.constants, self.native_values.data[index].1))
                    .map_err(heap_fault)?;
                self.write(s.regs, r(a), value)?;
                s.pc = next_pc;
                return Ok(true);
            }
        }
        if matches!(
            op,
            Opcode::CellWrite
                | Opcode::GlobalWrite
                | Opcode::GlobalInit
                | Opcode::IndexSet
                | Opcode::MemberSet
        ) {
            let allowed = if s.context.derived {
                match op {
                    Opcode::CellWrite | Opcode::IndexSet | Opcode::MemberSet => {
                        self.heap.derived_write_allowed(self.read(s.regs, r(a))?)
                    }
                    _ => false,
                }
            } else {
                s.effects.0 & Effects::WRITE != 0
            };
            if !allowed {
                return Err(FaultKind::Effect);
            }
        }
        if matches!(
            op,
            Opcode::PropertyRef
                | Opcode::MakeClass
                | Opcode::SuperRef
                | Opcode::CellNew
                | Opcode::MakeClosure
                | Opcode::MakeTuple
                | Opcode::MakeArray
                | Opcode::MakeTypedArray
                | Opcode::MakeDict
                | Opcode::ArgsNew
                | Opcode::ArgsPush
                | Opcode::ArgsNamed
                | Opcode::ArgsSpread
                | Opcode::ArraySpread
                | Opcode::ChildrenSpread
                | Opcode::DictSpread
                | Opcode::ArrayPush
                | Opcode::ChildrenPush
                | Opcode::TextNew
                | Opcode::TextPush
                | Opcode::MakeRange
                | Opcode::MakeRangeInclusive
                | Opcode::IterInit
                | Opcode::IterNext
        ) && s.effects.0 & Effects::ALLOCATE == 0
        {
            return Err(FaultKind::Effect);
        }
        match op {
            Opcode::MakeClass => {
                self.start_class(s, r(a), DescriptorId(b))?;
                return Ok(false);
            }
            Opcode::SuperRef => {
                let value = self.super_ref(*s)?;
                self.write(s.regs, r(a), value)?;
            }
            Opcode::TextNew => {
                let value = self.heap.alloc_byte_buffer(&[]).map_err(heap_fault)?;
                self.write(s.regs, r(a), value)?;
            }
            Opcode::TextPush => {
                let builder = self.read(s.regs, r(a))?;
                if self.heap.read_object(builder).map_err(heap_fault)?.kind()
                    != ObjectKind::ByteBuffer
                {
                    return Err(FaultKind::Type);
                }
                s.phase = ScriptPhase::TextPush {
                    builder: r(a),
                    input: r(b),
                    offset: 0,
                };
                return Ok(false);
            }
            Opcode::TextFinish => {
                let value = self.read(s.regs, r(b))?;
                let info = self.heap.info(value).map_err(heap_fault)?;
                if info.kind != ObjectKind::ByteBuffer {
                    return Err(FaultKind::Type);
                }
                s.phase = ScriptPhase::TextFinish {
                    dest: r(a),
                    input: r(b),
                    offset: 0,
                    version: info.content_version,
                    utf8: Default::default(),
                };
                return Ok(false);
            }
            Opcode::ChildrenPush => {
                let (array, child) = self.read_pair(s.regs, a, b)?;
                self.push_child(array, child)?;
            }
            Opcode::ArrayPush => {
                let (array, value) = self.read_pair(s.regs, a, b)?;
                self.heap.array_push(array, value).map_err(heap_fault)?;
            }
            Opcode::DictSpread => {
                let dict = self.read(s.regs, r(a))?;
                self.start_dict_spread(s, dict, r(b), collections::DictFinish::Instruction)?;
                return Ok(false);
            }
            Opcode::MakeRange | Opcode::MakeRangeInclusive => {
                let start = self.read(s.regs, r(b))?.as_int().ok_or(FaultKind::Type)?;
                let end = self.read(s.regs, r(c))?.as_int().ok_or(FaultKind::Type)?;
                let value = self
                    .heap
                    .alloc_record(
                        ObjectKind::Range,
                        &[
                            Value::int(start),
                            Value::int(end),
                            Value::bool(op == Opcode::MakeRangeInclusive),
                        ],
                    )
                    .map_err(heap_fault)?;
                self.write(s.regs, r(a), value)?;
            }
            Opcode::IterInit => {
                let source = self.read(s.regs, r(b))?;
                let iterator = self.iterator_new(source).map_err(heap_fault)?;
                self.write(s.regs, r(a), iterator)?;
            }
            Opcode::IterNext => {
                let iterator = self.read(s.regs, r(b))?;
                let read = self.heap.read_object(iterator).map_err(heap_fault)?;
                if read.kind() == ObjectKind::Generator {
                    self.generator_begin(s, iterator, GeneratorAction::Pair(r(a)))?;
                    return Ok(false);
                }
                let step = iterators::Iteration::peek(&self.heap, read).map_err(heap_fault)?;
                let value = self
                    .heap
                    .alloc_tuple(&[Value::bool(step.done), step.value])
                    .map_err(heap_fault)?;
                let (field, next) = step.cursor_update();
                self.heap
                    .set_field(iterator, field, next)
                    .map_err(heap_fault)?;
                self.write(s.regs, r(a), value)?;
            }
            Opcode::IterAdvance => {
                let iterator = self.read(s.regs, r(b))?;
                let read = self.heap.read_object(iterator).map_err(heap_fault)?;
                if read.kind() == ObjectKind::Generator {
                    self.generator_begin(
                        s,
                        iterator,
                        GeneratorAction::Advance {
                            done: r(a),
                            value: r(c),
                        },
                    )?;
                    return Ok(false);
                }
                let step = iterators::Iteration::peek(&self.heap, read).map_err(heap_fault)?;
                step.advance(
                    &mut body_operations::Checked {
                        slots: &mut self.slots,
                        heap: &mut self.heap,
                        registers: s.regs,
                        environment: s.env,
                    },
                    iterator,
                    a,
                    c,
                )?;
            }
            Opcode::IterClose => {
                let iterator = self.read(s.regs, r(a))?;
                let kind = self.heap.read_object(iterator).map_err(heap_fault)?.kind();
                if kind == ObjectKind::Generator {
                    self.generator_begin(s, iterator, GeneratorAction::Close(None))?;
                    return Ok(false);
                }
                if kind != ObjectKind::Iterator {
                    return Err(FaultKind::Type);
                }
                self.heap
                    .set_field(iterator, 0, Value::NULL)
                    .map_err(heap_fault)?;
            }
            Opcode::MakeTuple | Opcode::MakeArray | Opcode::MakeTypedArray => {
                let Descriptor::Sequence(window) = f.descriptors[b as usize] else {
                    unreachable!()
                };
                let builder = if op == Opcode::MakeTypedArray {
                    self.heap.alloc_typed_array(TypeId(c))
                } else {
                    self.heap.alloc_array(&[])
                }
                .map_err(heap_fault)?;
                self.put(s.env, 1, builder).map_err(vm_fault)?;
                s.phase = ScriptPhase::Sequence {
                    dest: r(a),
                    window,
                    index: 0,
                    tuple: op == Opcode::MakeTuple,
                };
                return Ok(false);
            }
            Opcode::MakeDict => {
                let dict = self.heap.alloc_dict().map_err(heap_fault)?;
                self.put(s.env, 1, dict).map_err(vm_fault)?;
                self.next_dict_field(s, r(a), DescriptorId(b), 0)
                    .map_err(vm_fault)?;
                return Ok(false);
            }
            Opcode::PropertyRef => {
                let host = self.read(s.regs, r(b))?;
                let (key, action) = match self.program.package().functions[s.code.function.index()]
                    .descriptors[c as usize]
                {
                    Descriptor::Property { key, writable } => (
                        key,
                        DictAction::PropertyRef {
                            dest: r(a),
                            object: r(b),
                            writable,
                        },
                    ),
                    Descriptor::NumericProperty { key, scale, offset } => (
                        key,
                        DictAction::NumericPropertyRef {
                            dest: r(a),
                            object: r(b),
                            scale,
                            offset,
                        },
                    ),
                    _ => unreachable!(),
                };
                let key = self.read(s.regs, key)?;
                if matches!(
                    self.heap.read_object(host).map_err(heap_fault)?.kind(),
                    ObjectKind::Instance | ObjectKind::Super
                ) {
                    let property = self.class_property(host, key)?;
                    let reference = self.create_property_ref(s, property, action)?;
                    self.write(s.regs, r(a), reference)?;
                    s.pc = next_pc;
                    return Ok(true);
                }
                let fields = self.heap.property_fields(host).map_err(heap_fault)?;
                self.start_dict(s, fields, key, action)?;
                return Ok(false);
            }
            Opcode::MemberGet | Opcode::MemberSet => {
                let object = self.read(s.regs, r(if op == Opcode::MemberGet { b } else { a }))?;
                let object_read = self.heap.read_object(object).map_err(heap_fault)?;
                let kind = object_read.kind();
                if matches!(
                    kind,
                    ObjectKind::FaultEnvelope
                        | ObjectKind::FaultStack
                        | ObjectKind::FaultCause
                        | ObjectKind::CoreError
                ) {
                    if op == Opcode::MemberSet {
                        return Err(FaultKind::ReadOnly);
                    }
                    let value = self
                        .heap
                        .fault_member(object, &self.program.package().symbols[c as usize])
                        .map_err(heap_fault)?
                        .ok_or(FaultKind::MissingKey)?;
                    self.write(s.regs, r(a), value)?;
                    s.pc = next_pc;
                    return Ok(true);
                }
                if matches!(
                    kind,
                    ObjectKind::Class | ObjectKind::Instance | ObjectKind::Super
                ) {
                    let value = if op == Opcode::MemberSet {
                        Some(self.read(s.regs, r(b))?)
                    } else {
                        None
                    };
                    let result = self.class_member(object, SymbolId(c), value, s.effects)?;
                    if op == Opcode::MemberGet {
                        self.write(s.regs, r(a), result)?;
                    }
                    s.pc = next_pc;
                    return Ok(true);
                }
                if op == Opcode::MemberGet && self.heap.is_property_ref(object) {
                    if self.program.package().symbols[c as usize] != "value" {
                        return Err(FaultKind::MissingKey);
                    }
                    let (property, _) = self.heap.property_ref(object).map_err(heap_fault)?;
                    self.heap
                        .observe_read(property.host, Some(property.field))
                        .map_err(heap_fault)?;
                    let value = self.heap.host_property(property).map_err(heap_fault)?;
                    let value = self
                        .heap
                        .map_property_value(object, value)
                        .map_err(heap_fault)?;
                    self.write(s.regs, r(a), value)?;
                    s.pc = next_pc;
                    return Ok(true);
                }
                if op == Opcode::MemberGet
                    && matches!(
                        kind,
                        ObjectKind::Array
                            | ObjectKind::Tuple
                            | ObjectKind::String
                            | ObjectKind::Generator
                            | ObjectKind::Bytes
                    )
                {
                    let method = Builtin::lookup(kind, &self.program.package().symbols[c as usize])
                        .ok_or(FaultKind::MissingKey)?;
                    let value = self.bound_builtin(object, method, s.effects)?;
                    self.write(s.regs, r(a), value)?;
                    s.pc = next_pc;
                    return Ok(false);
                }
                let host = kind == ObjectKind::Host;
                let object = if host {
                    match object_read.host_fields() {
                        Ok(fields) => fields,
                        Err(HeapError::RetiredHost) if op == Opcode::MemberGet => {
                            let key = self.value(self.constants, c).map_err(vm_fault)?;
                            self.start_host_method(s, r(b), r(a), key)?;
                            return Ok(false);
                        }
                        Err(error) => return Err(heap_fault(error)),
                    }
                } else {
                    object
                };
                let key = self.value(self.constants, c).map_err(vm_fault)?;
                let action = if op == Opcode::MemberGet {
                    if host {
                        DictAction::GetHost {
                            object: r(b),
                            dest: r(a),
                        }
                    } else {
                        DictAction::MemberGet {
                            dest: r(a),
                            symbol: SymbolId(c),
                        }
                    }
                } else if host {
                    DictAction::SetHost {
                        object: r(a),
                        value: r(b),
                    }
                } else {
                    DictAction::Set(r(b))
                };
                self.start_dict(s, object, key, action)?;
                return Ok(false);
            }
            Opcode::IndexGet => {
                let (object, index) = self.read_pair(s.regs, b, c)?;
                if self.is_text(object, ObjectKind::Host) {
                    let fields = match self.heap.host_fields(object) {
                        Ok(fields) => fields,
                        Err(HeapError::RetiredHost) => {
                            self.start_host_method(s, r(b), r(a), index)?;
                            return Ok(false);
                        }
                        Err(error) => return Err(heap_fault(error)),
                    };
                    self.start_dict(
                        s,
                        fields,
                        index,
                        DictAction::GetHost {
                            object: r(b),
                            dest: r(a),
                        },
                    )?;
                    return Ok(false);
                }
                if self.is_text(object, ObjectKind::Dict) {
                    self.start_dict(s, object, index, DictAction::Get(r(a)))?;
                    return Ok(false);
                }
                let value = self.sequence_get(object, index)?;
                self.write(s.regs, r(a), value)?;
            }
            Opcode::IndexSet => {
                let (object, index) = self.read_pair(s.regs, a, b)?;
                if self.is_text(object, ObjectKind::Host) {
                    let fields = self.heap.host_fields(object).map_err(heap_fault)?;
                    self.start_dict(
                        s,
                        fields,
                        index,
                        DictAction::SetHost {
                            object: r(a),
                            value: r(c),
                        },
                    )?;
                    return Ok(false);
                }
                if self.is_text(object, ObjectKind::Dict) {
                    self.start_dict(s, object, index, DictAction::Set(r(c)))?;
                    return Ok(false);
                }
                let value = self.read(s.regs, r(c))?;
                self.sequence_set(object, index, value)?;
            }
            Opcode::Move => {
                let v = self.read(s.regs, r(b))?;
                self.write(s.regs, r(a), v)?;
            }
            Opcode::Clear | Opcode::Clear2 | Opcode::Clear3 => {
                match op {
                    Opcode::Clear => self.slots.clear_vm(&mut self.heap, at(s.regs, a)),
                    Opcode::Clear2 => self
                        .slots
                        .clear_registers_vm(&mut self.heap, s.regs, [a, b]),
                    _ => self
                        .slots
                        .clear_registers_vm(&mut self.heap, s.regs, [a, b, c]),
                }
                .map_err(heap_fault)?;
            }
            Opcode::CellNew => {
                let binding = f.bindings[a as usize].clone();
                let cell = self
                    .heap
                    .alloc_language_cell(self.contract(
                        ModuleId(s.module.0),
                        binding.ty,
                        binding.mutable,
                    ))
                    .map_err(heap_fault)?;
                self.write(s.regs, binding.storage.reg(), cell)?;
            }
            Opcode::CellRead => {
                let cell = self.read(s.regs, r(b))?;
                let v = self.heap.cell_read(cell).map_err(heap_fault)?;
                self.write(s.regs, r(a), v)?;
            }
            Opcode::CellWrite => {
                let (cell, v) = self.read_pair(s.regs, a, b)?;
                let contract = self.heap.cell_info(cell).map_err(heap_fault)?.contract;
                self.check_cell_type(contract, v)?;
                self.heap.cell_write(cell, v).map_err(heap_fault)?;
            }
            Opcode::BindInit | Opcode::BindWrite => {
                body_operations::bind(
                    &mut body_operations::Checked {
                        slots: &mut self.slots,
                        heap: &mut self.heap,
                        registers: s.regs,
                        environment: s.env,
                    },
                    &self.program,
                    &self.type_checks,
                    &f.bindings[a as usize],
                    (s.context, s.effects),
                    op,
                    b,
                )?;
            }
            Opcode::BindRead => {
                let binding = f.bindings[b as usize].clone();
                let mut v = self.read(s.regs, binding.storage.reg())?;
                if matches!(binding.storage, BindingStorage::Cell(_)) {
                    v = self.heap.cell_read(v).map_err(heap_fault)?;
                }
                self.write(s.regs, r(a), v)?;
            }
            Opcode::CaptureRead => {
                body_operations::capture(
                    &mut body_operations::Checked {
                        slots: &mut self.slots,
                        heap: &mut self.heap,
                        registers: s.regs,
                        environment: s.env,
                    },
                    s.closure,
                    a,
                    b,
                )?;
            }
            Opcode::GlobalRead | Opcode::GlobalInit | Opcode::GlobalWrite => {
                let Descriptor::Global { module, global } = f.descriptors[b as usize] else {
                    unreachable!()
                };
                let binding = self
                    .program
                    .global_binding(module, global)
                    .expect("verified module binding");
                let cell = self
                    .slots
                    .read_vm(at(self.globals, binding.offset))
                    .map_err(heap_fault)?;
                if op == Opcode::GlobalRead {
                    let v = self.heap.cell_read(cell).map_err(|error| {
                        if s.context.init && matches!(error, HeapError::UninitializedCell) {
                            FaultKind::ModuleInitializationCycle
                        } else {
                            heap_fault(error)
                        }
                    })?;
                    self.write(s.regs, r(a), v)?;
                } else {
                    let v = self.read(s.regs, r(a))?;
                    if binding.imported {
                        return Err(FaultKind::ReadOnly);
                    }
                    self.check_type(binding.ty, v)?;
                    if op == Opcode::GlobalInit {
                        self.heap.cell_initialize(cell, v)
                    } else {
                        self.heap.cell_write(cell, v)
                    }
                    .map_err(heap_fault)?;
                }
            }
            Opcode::Jump | Opcode::BranchBool | Opcode::BranchNull => {
                s.pc = scalars::branch_target(op, [a, b, c], |register| {
                    self.read(s.regs, r(register))
                })?;
                return Ok(false);
            }
            Opcode::Neg | Opcode::Pos | Opcode::Not | Opcode::BitNot => {
                let v = unary(op, self.read(s.regs, r(b))?)?;
                self.write(s.regs, r(a), v)?;
            }
            Opcode::Is => {
                let v = self.read(s.regs, r(b))?;
                let result = self.check_type(TypeId(c), v).is_ok();
                self.write(s.regs, r(a), Value::bool(result))?;
            }
            Opcode::EqNumber => {
                let subject = self.read(s.regs, r(b))?;
                let result = number_matches(subject, &self.program.package().constants[c as usize]);
                self.write(s.regs, r(a), Value::bool(result))?;
            }
            Opcode::CheckType => self.check_type(TypeId(b), self.read(s.regs, r(a))?)?,
            Opcode::Add
            | Opcode::Sub
            | Opcode::Mul
            | Opcode::Div
            | Opcode::Rem
            | Opcode::BitAnd
            | Opcode::BitOr
            | Opcode::BitXor
            | Opcode::Shl
            | Opcode::Shr
            | Opcode::Eq
            | Opcode::Ne
            | Opcode::Lt
            | Opcode::Le
            | Opcode::Gt
            | Opcode::Ge => {
                let (left, right) = self.read_pair(s.regs, b, c)?;
                if matches!(op, Opcode::Eq | Opcode::Ne)
                    && left.tag() == ValueTag::Object
                    && right.tag() == ValueTag::Object
                    && matches!(
                        self.heap.read_object(left).map_err(heap_fault)?.kind(),
                        ObjectKind::Tuple | ObjectKind::String | ObjectKind::Bytes
                    )
                {
                    self.active.equality_cursors.data.clear();
                    self.put(self.active.equality_roots, 0, left)
                        .map_err(vm_fault)?;
                    self.put(self.active.equality_roots, 1, right)
                        .map_err(vm_fault)?;
                    self.active.equality_cursors.data.push(0);
                    s.phase = ScriptPhase::Equality {
                        dest: r(a),
                        negated: op == Opcode::Ne,
                    };
                    return Ok(false);
                }
                if op == Opcode::Add
                    && self.is_text(left, ObjectKind::String)
                    && self.is_text(right, ObjectKind::String)
                {
                    if s.effects.0 & Effects::ALLOCATE == 0 {
                        return Err(FaultKind::Effect);
                    }
                    self.heap
                        .info(left)
                        .map_err(heap_fault)?
                        .len
                        .checked_add(self.heap.info(right).map_err(heap_fault)?.len)
                        .ok_or(FaultKind::Resource)?;
                    let builder = self.heap.alloc_byte_buffer(&[]).map_err(heap_fault)?;
                    self.put(s.env, 1, builder).map_err(vm_fault)?;
                    s.phase = ScriptPhase::Concat {
                        dest: r(a),
                        left: r(b),
                        right: r(c),
                        offset: 0,
                    };
                    return Ok(false);
                }
                let v = binary(op, left, right)?;
                self.write(s.regs, r(a), v)?;
            }
            Opcode::MakeClosure => {
                let Descriptor::Closure { function, captures } = &f.descriptors[b as usize] else {
                    unreachable!()
                };
                let function = *function;
                self.scratch.data.clear();
                self.scratch.data.extend([
                    Value::int(function.0 as i64),
                    Value::int(s.code.version as i64),
                    Value::int(self.program.package().functions[function.index()].module.0 as i64),
                ]);
                for source in captures {
                    let value = match *source {
                        CaptureSource::Binding(id) => {
                            let binding = &f.bindings[id.index()];
                            self.read(s.regs, binding.storage.reg())?
                        }
                        CaptureSource::Capture(id) => {
                            let closure = self
                                .script_closure(
                                    self.slots.read_vm(at(s.env, 0)).map_err(heap_fault)?,
                                )
                                .map_err(vm_fault)?;
                            self.heap.get_field(closure, id.0 + 3).map_err(heap_fault)?
                        }
                    };
                    self.scratch.data.push(value);
                }
                let closure = self
                    .heap
                    .alloc_record(ObjectKind::Closure, &self.scratch.data)
                    .map_err(heap_fault)?;
                self.scratch.data.clear();
                self.write(s.regs, r(a), closure)?;
            }
            Opcode::ArgsNew => {
                let packed = self.heap.alloc_array(&[]).map_err(heap_fault)?;
                self.write(s.regs, r(a), packed)?;
            }
            Opcode::ArgsPush | Opcode::ArgsNamed => {
                let (packed, v) = self.read_pair(s.regs, a, b)?;
                let len = self.heap.packed_array_len(packed).map_err(heap_fault)?;
                if len / 2 >= self.limits.max_arguments {
                    return Err(FaultKind::Resource);
                }
                self.heap
                    .packed_pair_push(
                        packed,
                        Value::int(if op == Opcode::ArgsNamed {
                            c as i64
                        } else {
                            -1
                        }),
                        v,
                    )
                    .map_err(heap_fault)?;
            }
            Opcode::ArgsSpread | Opcode::ArraySpread | Opcode::ChildrenSpread => {
                let (packed, source) = self.read_pair(s.regs, a, b)?;
                let arguments = op == Opcode::ArgsSpread;
                let named = arguments && self.is_text(source, ObjectKind::Dict);
                if !named
                    && !self.is_text(source, ObjectKind::Array)
                    && !self.is_text(source, ObjectKind::Tuple)
                {
                    return Err(FaultKind::Type);
                }
                let info = self.heap.info(source).map_err(heap_fault)?;
                if !self.is_text(packed, ObjectKind::Array) {
                    return Err(FaultKind::Type);
                }
                let destination_version =
                    self.heap.info(packed).map_err(heap_fault)?.content_version;
                if arguments {
                    let count = self.heap.packed_array_len(packed).map_err(heap_fault)? / 2;
                    if info.len > self.limits.max_arguments.saturating_sub(count) {
                        return Err(FaultKind::Resource);
                    }
                }
                self.put(s.env, 1, packed).map_err(vm_fault)?;
                self.put(s.env, 2, source).map_err(vm_fault)?;
                s.phase = ScriptPhase::Spread(collections::SpreadCapture {
                    kind: if named {
                        collections::CaptureKind::NamedArguments
                    } else if arguments {
                        collections::CaptureKind::PositionalArguments
                    } else if op == Opcode::ChildrenSpread {
                        collections::CaptureKind::Children
                    } else {
                        collections::CaptureKind::Elements
                    },
                    index: 0,
                    len: info.len,
                    version: info.content_version,
                    destination_version,
                });
                return Ok(false);
            }
            Opcode::Call | Opcode::CallNoWait => {
                return self.execute_call(s, op, a, b, next_pc, None);
            }
            Opcode::Await => {
                self.start_await(s, r(a), r(b))?;
                return Ok(true);
            }
            Opcode::Yield => {
                self.generator_yield(s, r(a), r(b))?;
                return Ok(false);
            }
            Opcode::Return => {
                let v = self.read(s.regs, r(a))?;
                let signature = self.program.package().functions[s.code.function.index()].signature;
                self.check_type(
                    self.program.package().signatures[signature.index()].return_type,
                    v,
                )?;
                self.slots
                    .write_vm(&mut self.heap, at(s.env, 1), v)
                    .map_err(heap_fault)?;
                s.phase = ScriptPhase::Exit {
                    origin: s.pc,
                    reason: ExitReason::Return,
                    skip: None,
                };
                return Ok(false);
            }
            Opcode::PatternRequire => {
                if !self.read(s.regs, r(a))?.as_bool().ok_or(FaultKind::Type)? {
                    return Err(FaultKind::PatternMismatch);
                }
            }
            Opcode::PatternField => {
                let (dict, key) = self.read_pair(s.regs, b, a)?;
                let action = if a == c {
                    DictAction::HasOwn(r(a))
                } else {
                    DictAction::PatternRead {
                        present: r(a),
                        dest: r(c),
                    }
                };
                self.start_dict(s, dict, key, action)?;
                return Ok(false);
            }
            Opcode::MatchFail => return Err(FaultKind::MatchError),
            Opcode::Throw => {
                let v = self.read(s.regs, r(a))?;
                self.put(s.env, 1, v).map_err(vm_fault)?;
                self.clear(s.env, 2).map_err(vm_fault)?;
                s.phase = ScriptPhase::Exit {
                    origin: s.pc,
                    reason: ExitReason::Throw(FaultSeed {
                        kind: FaultKind::Thrown,
                        location: self.loc(s.code, s.pc),
                        fault: None,
                        explicit: None,
                        author_value: true,
                        awaited: None,
                    }),
                    skip: None,
                };
                return Ok(false);
            }
            Opcode::Rethrow => {
                let region = f
                    .regions
                    .iter()
                    .enumerate()
                    .filter_map(|(id, r)| {
                        r.catch
                            .as_ref()
                            .filter(|c| c.range.contains(s.pc))
                            .map(|c| (RegionId(id as u32), c.range.end.0 - c.range.start.0))
                    })
                    .min_by_key(|(_, width)| *width)
                    .map(|(id, _)| id)
                    .ok_or(FaultKind::InvalidState)?;
                let seed = self
                    .active
                    .caught
                    .data
                    .iter()
                    .find(|c| c.frame == s.id && c.region == region)
                    .map(|c| c.info)
                    .ok_or(FaultKind::InvalidState)?;
                let id = seed.fault.ok_or(FaultKind::InvalidState)?;
                let value = self.heap.fault_value(id).map_err(heap_fault)?;
                self.put(s.env, 1, value).map_err(vm_fault)?;
                self.put(s.env, 2, id.as_value()).map_err(vm_fault)?;
                s.phase = ScriptPhase::Exit {
                    origin: s.pc,
                    reason: ExitReason::Throw(seed),
                    skip: None,
                };
                return Ok(false);
            }
            Opcode::Leave => {
                self.slots
                    .write_vm(&mut self.heap, at(s.env, 1), Value::NULL)
                    .map_err(heap_fault)?;
                s.phase = ScriptPhase::Exit {
                    origin: s.pc,
                    reason: ExitReason::Leave(Pc(a)),
                    skip: None,
                };
                return Ok(false);
            }
            Opcode::EndFinally => {
                let Some(u) = self
                    .active
                    .unwinds
                    .data
                    .last()
                    .copied()
                    .filter(|u| u.frame == s.id && u.region == RegionId(a))
                else {
                    return Err(FaultKind::InvalidState);
                };
                let value = self.slots.read_vm(at(u.value, 0)).map_err(heap_fault)?;
                self.slots
                    .write_vm(&mut self.heap, at(s.env, 1), value)
                    .map_err(heap_fault)?;
                if matches!(u.reason,ExitReason::Throw(info) if info.fault.is_some()) {
                    let cause = self.value(u.value, 1).map_err(vm_fault)?;
                    self.put(s.env, 2, cause).map_err(vm_fault)?;
                } else {
                    self.clear(s.env, 2).map_err(vm_fault)?;
                }
                self.slots
                    .release(&mut self.heap, u.value)
                    .map_err(heap_fault)?;
                self.active.unwinds.data.pop();
                s.phase = ScriptPhase::Exit {
                    origin: u.origin,
                    reason: u.reason,
                    skip: Some(u.region),
                };
                return Ok(false);
            }
            _ => return Err(FaultKind::InvalidState),
        }
        s.pc = next_pc;
        Ok(false)
    }
    pub(super) fn is_text(&self, v: Value, kind: ObjectKind) -> bool {
        v.tag() == ValueTag::Object
            && self
                .heap
                .read_object(v)
                .is_ok_and(|read| read.kind() == kind)
    }
}
