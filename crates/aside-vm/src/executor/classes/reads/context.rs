//! Read-only class resolution shared by the driver and borrowed Body execution.
use super::*;

pub(in crate::executor) struct ClassReadContext<'a> {
    pub(in crate::executor) heap: &'a Heap,
    pub(in crate::executor) class_member_hints:
        &'a member_hints::MemberHints<{ member_hints::CLASS_SLOTS }>,
    pub(in crate::executor) class_ic: &'a member_hints::ClassIc,
}

impl ClassReadContext<'_> {
    pub(super) fn member_find_in(
        &self,
        members: ObjectRead<'_>,
        len: u32,
        key: i64,
    ) -> Result<(Value, u32), HeapError> {
        let mut lo = 0;
        let mut hi = len;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let member = members.field(mid)?;
            if self
                .heap
                .get_field(member, MemberSlot::Key as u32)?
                .as_int()
                .unwrap()
                < key
            {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let found = if lo < len {
            let member = members.field(lo)?;
            (self
                .heap
                .get_field(member, MemberSlot::Key as u32)?
                .as_int()
                == Some(key))
            .then_some(member)
        } else {
            None
        };
        Ok((found.unwrap_or(Value::NULL), lo))
    }

    pub(super) fn read_member_target<'a>(
        &'a self,
        object: Value,
        object_read: ObjectRead<'a>,
        name: SymbolId,
        site: Option<(FunctionId, Pc)>,
    ) -> Result<ReadTarget<'a>, FaultKind> {
        let (receiver, receiver_read, class, is_static) = match object_read.kind() {
            ObjectKind::Instance => (
                object,
                object_read,
                object_read
                    .field(InstanceSlot::Class as u32)
                    .map_err(heap_fault)?,
                false,
            ),
            ObjectKind::Class => (object, object_read, object, true),
            ObjectKind::Super => {
                let receiver = object_read.field(0).map_err(heap_fault)?;
                let class = object_read.field(1).map_err(heap_fault)?;
                let read = self.heap.read_object(receiver).map_err(heap_fault)?;
                (receiver, read, class, false)
            }
            _ => return Err(FaultKind::Type),
        };
        let state = match receiver_read.kind() {
            ObjectKind::Class => ClassSlot::State as u32,
            ObjectKind::Instance => InstanceSlot::State as u32,
            _ => return Err(FaultKind::Type),
        };
        if receiver_read.field(state).map_err(heap_fault)?.as_int() == Some(State::Failed as i64) {
            return Err(FaultKind::ConstructionFailed);
        }
        let class_read = if class.same_bits(receiver) {
            receiver_read
        } else {
            self.heap.read_object(class).map_err(heap_fault)?
        };
        let members = class_read
            .field(ClassSlot::Members as u32)
            .map_err(heap_fault)?;
        let members_read = self.heap.read_object(members).map_err(heap_fault)?;
        let info = members_read.info();
        let key = i64::from(name.0) * 2 + i64::from(is_static);
        let cached = site.and_then(|(function, pc)| {
            let (entry, true) =
                self.class_member_hints
                    .get(function, pc, members, info.content_version)?
            else {
                return None;
            };
            if entry >= info.len {
                return None;
            }
            let member = members_read.field(entry).ok()?;
            let read = self.heap.read_object(member).ok()?;
            (read.field(MemberSlot::Key as u32).ok()?.as_int() == Some(key)).then_some(read)
        });
        let member_read = if let Some(member) = cached {
            member
        } else {
            let (member, entry) = self
                .member_find_in(members_read, info.len, key)
                .map_err(heap_fault)?;
            if member.same_bits(Value::NULL) {
                return Err(FaultKind::MissingKey);
            }
            if let Some((function, pc)) = site {
                self.class_member_hints.remember(
                    function,
                    pc,
                    entry,
                    members,
                    info.content_version,
                );
            }
            self.heap.read_object(member).map_err(heap_fault)?
        };
        Ok(ReadTarget {
            receiver,
            receiver_read,
            member_read,
            work: 12 + u64::from(info.len.checked_ilog2().unwrap_or(0)) * 3,
        })
    }

    pub(super) fn member_storage_from(
        &self,
        receiver_val: Value,
        receiver: ObjectRead<'_>,
        member: ObjectRead<'_>,
        index: u32,
    ) -> Result<FieldStorage, HeapError> {
        if receiver.kind() == ObjectKind::Class {
            let owner = member.field(MemberSlot::Owner as u32)?;
            let statics = self.heap.get_field(owner, ClassSlot::Statics as u32)?;
            Ok(FieldStorage::StaticCell(self.heap.get_field(statics, index)?))
        } else {
            Ok(FieldStorage::InstanceField {
                instance: receiver_val,
                offset: index,
                contract: None,
            })
        }
    }

    pub(in crate::executor) fn class_read_from(
        &self,
        object: Value,
        read: ObjectRead<'_>,
        name: SymbolId,
        site: Option<(FunctionId, Pc)>,
    ) -> Result<(ClassRead, Option<crate::PropertyId>), FaultKind> {
        // Fast direct-IC path for Instance reads/writes: skips class, members, and member lookups.
        #[cfg(test)]
        let ic_enabled = self.class_member_hints.identities;
        #[cfg(not(test))]
        let ic_enabled = true;
        if ic_enabled
            && read.kind() == ObjectKind::Instance
            && let Some((function, pc)) = site
        {
            if read
                .field(InstanceSlot::State as u32)
                .map_err(heap_fault)?
                .as_int()
                == Some(State::Failed as i64)
            {
                return Err(FaultKind::ConstructionFailed);
            }
            let class = read.field(InstanceSlot::Class as u32).map_err(heap_fault)?;
            if let Some((_, class_raw)) = class.object_parts()
                && let Some(hit) = self.class_ic.get(
                    function,
                    pc,
                    class_raw,
                    self.heap.changes.class_layout_version,
                    name.0,
                )
            {
                if hit.is_method {
                    return Ok((
                        ClassRead {
                            storage: FieldStorage::Method([
                                Value::object(self.heap.id(), hit.closure_raw),
                                object,
                                Value::object(self.heap.id(), hit.owner_raw),
                            ]),
                            work: u64::from(hit.work),
                        },
                        None,
                    ));
                }
                let property = (self.heap.reactive_evaluating() && read.is_model()).then_some(
                    crate::PropertyId {
                        host: object,
                        field: hit.offset,
                    },
                );
                return Ok((
                    ClassRead {
                        storage: FieldStorage::InstanceField {
                            instance: object,
                            offset: hit.offset,
                            contract: Some((hit.mutable, hit.builtin_ty, hit.type_id)),
                        },
                        work: u64::from(hit.work),
                    },
                    property,
                ));
            }
        }
        let target = self.read_member_target(object, read, name, site)?;
        let is_method = target
            .member_read
            .field(MemberSlot::Method as u32)
            .map_err(heap_fault)?
            .as_bool()
            == Some(true);
        if is_method {
            let owner = target
                .member_read
                .field(MemberSlot::Owner as u32)
                .map_err(heap_fault)?;
            let index = target
                .member_read
                .field(MemberSlot::Index as u32)
                .map_err(heap_fault)?
                .as_int()
                .unwrap() as u32;
            let closures = self
                .heap
                .get_field(owner, ClassSlot::Closures as u32)
                .map_err(heap_fault)?;
            let closure = self.heap.get_field(closures, index).map_err(heap_fault)?;
            let receiver = if target.receiver_read.kind() == ObjectKind::Class {
                Value::NULL
            } else {
                target.receiver
            };
            if ic_enabled
                && read.kind() == ObjectKind::Instance
                && let Some((function, pc)) = site
                && let Ok(class) = read.field(InstanceSlot::Class as u32)
                && let Ok(class_read) = self.heap.read_object(class)
                && class_read
                    .field(ClassSlot::State as u32)
                    .ok()
                    .and_then(Value::as_int)
                    == Some(State::Ready as i64)
                && let Some((_, class_raw)) = class.object_parts()
                && let Some((_, owner_raw)) = owner.object_parts()
                && let Some((_, closure_raw)) = closure.object_parts()
            {
                self.class_ic.remember(member_hints::ClassIcSlot {
                    function: function.0,
                    pc: pc.0,
                    class_raw,
                    layout_version: self.heap.changes.class_layout_version,
                    name: name.0,
                    offset: index,
                    is_method: true,
                    mutable: false,
                    builtin_ty: BuiltinType::Any,
                    type_id: None,
                    work: target.work as u32,

                    closure_raw,
                    owner_raw,
                });
            }
            return Ok((
                ClassRead {
                    storage: FieldStorage::Method([closure, receiver, owner]),
                    work: target.work,
                },
                None,
            ));
        }
        let index = target
            .member_read
            .field(MemberSlot::Offset as u32)
            .map_err(heap_fault)?
            .as_int()
            .unwrap() as u32;
        let mut cached_contract = None;
        if ic_enabled
            && read.kind() == ObjectKind::Instance
            && let Some((function, pc)) = site
            && let Ok(class) = read.field(InstanceSlot::Class as u32)
            && let Ok(class_read) = self.heap.read_object(class)
            && class_read
                .field(ClassSlot::State as u32)
                .ok()
                .and_then(Value::as_int)
                == Some(State::Ready as i64)
            && let Some((_, class_raw)) = class.object_parts()
            && let Ok(contract) = self.heap.class_field_contract(class, index)
        {
            cached_contract = Some((contract.mutable, contract.ty, contract.type_id));
            self.class_ic.remember(member_hints::ClassIcSlot {
                function: function.0,
                pc: pc.0,
                class_raw,
                layout_version: self.heap.changes.class_layout_version,
                name: name.0,
                offset: index,
                is_method: false,
                mutable: contract.mutable,
                builtin_ty: contract.ty,
                type_id: contract.type_id,
                work: target.work as u32,

                closure_raw: 0,
                owner_raw: 0,
            });
        }
        let mut storage = self
            .member_storage_from(target.receiver, target.receiver_read, target.member_read, index)
            .map_err(heap_fault)?;
        if let FieldStorage::InstanceField {
            ref mut contract, ..
        } = storage
        {
            *contract = cached_contract;
        }
        let property = if self.heap.reactive_evaluating() {
            match storage {
                FieldStorage::InstanceField {
                    instance, offset, ..
                } if target.receiver_read.is_model() => Some(crate::PropertyId {
                    host: instance,
                    field: offset,
                }),
                FieldStorage::StaticCell(cell)
                    if self.heap.is_model_cell(cell).map_err(heap_fault)? =>
                {
                    Some(crate::PropertyId {
                        host: cell,
                        field: 0,
                    })
                }
                _ => None,
            }
        } else {
            None
        };
        Ok((
            ClassRead {
                storage,
                work: target.work,
            },
            property,
        ))
    }
}
