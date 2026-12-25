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
                let (scale, offset) = self.read_pair(s.regs, scale.operand(), offset.operand())?;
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
        let r = |n: u32| Reg(n as u8);
        let f = &self.program.package().functions[s.code.function.index()];
        if op == Opcode::MakeClosure {
            let Descriptor::Closure { function, .. } =
                &self.functions.descriptors(s.code.function.index())[b as usize]
            else {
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
                let value = self.constants[self.native_values.data[index].1 as usize];
                self.write(s.regs, r(a), value)?;
                s.pc = next_pc;
                return Ok(true);
            }
        }
        if matches!(
            op,
            Opcode::CellWrite | Opcode::GlobalWrite | Opcode::GlobalInit
        ) {
            let allowed = if s.context.derived {
                match op {
                    Opcode::CellWrite => self.heap.derived_write_allowed(self.read(s.regs, r(a))?),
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
                | Opcode::MakeConstTable
                | Opcode::MakeConstArray
                | Opcode::MakeArray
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
                s.pending = Some(Pending::TextPush {
                    builder: r(a),
                    input: r(b),
                    offset: 0,
                });
                return Ok(false);
            }
            Opcode::TextFinish => {
                let value = self.read(s.regs, r(b))?;
                let info = self.heap.info(value).map_err(heap_fault)?;
                if info.kind != ObjectKind::ByteBuffer {
                    return Err(FaultKind::Type);
                }
                s.pending = Some(Pending::TextFinish {
                    dest: r(a),
                    input: r(b),
                    offset: 0,
                    version: info.content_version,
                    utf8: Default::default(),
                });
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
                let (start, end) = self.read_pair(s.regs, b, c)?;
                if start.tag() != ValueTag::Int || end.tag() != ValueTag::Int {
                    return Err(FaultKind::Type);
                }
                let value = self
                    .heap
                    .alloc_record(
                        ObjectKind::Range,
                        &[start, end, Value::bool(op == Opcode::MakeRangeInclusive)],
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
                let (field, next) = step.cursor_update(&mut self.heap).map_err(heap_fault)?;
                self.heap
                    .set_field(iterator, field, next)
                    .map_err(heap_fault)?;
                self.write(s.regs, r(a), value)?;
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
            Opcode::MakeConstArray | Opcode::MakeConstTable => {
                let Descriptor::Literal { item, .. } =
                    self.functions.descriptors(s.code.function.index())[b as usize]
                else {
                    unreachable!()
                };
                let builder = match (op, item) {
                    (Opcode::MakeConstTable, _) => self.heap.alloc_dict(),
                    (_, Some(ty)) => self.heap.alloc_typed_array(ty, &[]),
                    _ => self.heap.alloc_array(&[]),
                }
                .map_err(heap_fault)?;
                self.put(s.env, 1, builder).map_err(vm_fault)?;
                self.clear(s.env, 2).map_err(vm_fault)?;
                s.pending = Some(Pending::Literal {
                    dest: r(a),
                    descriptor: DescriptorId(b),
                    index: 0,
                });
                return Ok(false);
            }
            Opcode::MakeTuple | Opcode::MakeArray => {
                let Descriptor::Sequence(window, item) =
                    self.functions.descriptors(s.code.function.index())[b as usize]
                else {
                    unreachable!()
                };
                let values = s
                    .regs
                    .window(&self.active.stack, window.start.operand(), window.len)
                    .map_err(heap_fault)?;
                let value = match (op, item) {
                    (Opcode::MakeTuple, _) => self.heap.alloc_tuple(values),
                    (_, Some(ty)) => self.heap.alloc_typed_array(ty, values),
                    _ => self.heap.alloc_array(values),
                }
                .map_err(heap_fault)?;
                self.write(s.regs, r(a), value)?;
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
                let (key, action) =
                    match self.functions.descriptors(s.code.function.index())[c as usize] {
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
            Opcode::CloseUpvalues => {
                if !s.generator {
                    self.close_upvalues(s.regs.base + a).map_err(heap_fault)?;
                }
            }
            Opcode::CellNew => {
                let binding = &f.bindings[a as usize];
                let reg = binding.storage.reg();
                let contract = self.contract(ModuleId(s.module.0), binding.ty, binding.mutable);
                if f.kind == FunctionKind::Generator {
                    let cell = self
                        .heap
                        .alloc_language_cell(contract)
                        .map_err(heap_fault)?;
                    self.write(s.regs, reg, cell)?;
                } else {
                    self.open_binding(s.regs.base + reg.operand(), contract)
                        .map_err(heap_fault)?;
                }
            }
            Opcode::CellWrite => {
                let (cell, v) = self.read_pair(s.regs, a, b)?;
                let contract = self.heap.cell_info(cell).map_err(heap_fault)?.contract;
                self.check_cell_type(contract, v)?;
                self.store_upvalue(cell, v, false).map_err(heap_fault)?;
            }
            Opcode::GlobalInit | Opcode::GlobalWrite => {
                let Descriptor::Global { module, global } =
                    self.functions.descriptors(s.code.function.index())[b as usize]
                else {
                    unreachable!()
                };
                let binding = self
                    .program
                    .global_binding(module, global)
                    .expect("verified module binding");
                let cell = self.globals[binding.offset as usize];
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
            Opcode::Is => {
                let v = self.read(s.regs, r(b))?;
                let result = self.check_type(TypeId(c), v).is_ok();
                self.write(s.regs, r(a), Value::bool(result))?;
            }
            Opcode::Add => {
                let (left, right) = self.read_pair(s.regs, b, c)?;
                if self.is_text(left, ObjectKind::String) && self.is_text(right, ObjectKind::String)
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
                    s.pending = Some(Pending::Concat {
                        dest: r(a),
                        left: r(b),
                        right: r(c),
                        offset: 0,
                    });
                    return Ok(false);
                }
                return Err(FaultKind::Type);
            }
            Opcode::MakeClosure => {
                let Descriptor::Closure { function, captures } =
                    &self.functions.descriptors(s.code.function.index())[b as usize]
                else {
                    unreachable!()
                };
                let function = *function;
                self.scratch.data.clear();
                self.scratch.data.push(Value::int(i64::from(function.0)));
                for source in captures {
                    let value = match *source {
                        CaptureSource::Binding(id) => {
                            let binding = &f.bindings[id.index()];
                            self.read(s.regs, binding.storage.reg())?
                        }
                        CaptureSource::Capture(id) => {
                            let closure = self
                                .script_closure(s.env.slot_read(self, 0).map_err(heap_fault)?)
                                .map_err(vm_fault)?;
                            self.heap.get_field(closure, id.0 + 1).map_err(heap_fault)?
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
                s.pending = Some(Pending::Spread(collections::SpreadCapture {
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
                }));
                return Ok(false);
            }
            Opcode::Await => {
                if c != 0 && c < s.regs.len {
                    let base = s.regs.base as usize;
                    self.active.stack[base + c as usize..base + s.regs.len as usize]
                        .fill(Value::NULL);
                }
                self.start_await(s, r(a), r(b))?;
                return Ok(true);
            }
            Opcode::GeneratorReady => {
                if s.generator {
                    return Err(FaultKind::InvalidState);
                }
                s.pc = next_pc;
                self.create_generator(s).map_err(vm_fault)?;
                return Ok(false);
            }
            Opcode::Yield => {
                self.generator_yield(s, r(a), r(b))?;
                return Ok(false);
            }
            op if op.is_call() || op == Opcode::Return => {
                unreachable!("the body loop owns calls and returns")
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
                s.pending = Some(Pending::Exit {
                    origin: Some(s.pc),
                    reason: ExitReason::Throw(FaultSeed {
                        kind: FaultKind::Thrown,
                        location: self.loc(s.code, s.pc),
                        fault: None,
                        explicit: None,
                        value_ready: true,
                        awaited: None,
                    }),
                    skip: None,
                });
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
                s.pending = Some(Pending::Exit {
                    origin: Some(s.pc),
                    reason: ExitReason::Throw(seed),
                    skip: None,
                });
                return Ok(false);
            }
            Opcode::Leave => {
                self.put(s.env, 1, Value::NULL).map_err(vm_fault)?;
                s.pending = Some(Pending::Exit {
                    origin: Some(s.pc),
                    reason: ExitReason::Leave(Pc(a)),
                    skip: None,
                });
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
                self.put(s.env, 1, u.value[0]).map_err(vm_fault)?;
                if matches!(u.reason,ExitReason::Throw(info) if info.fault.is_some()) {
                    self.put(s.env, 2, u.value[1]).map_err(vm_fault)?;
                } else {
                    self.clear(s.env, 2).map_err(vm_fault)?;
                }
                self.active.unwinds.data.pop();
                s.pending = Some(Pending::Exit {
                    origin: Some(u.origin),
                    reason: u.reason,
                    skip: Some(u.region),
                });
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
