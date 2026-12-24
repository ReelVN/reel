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
            (read.field(MemberSlot::Key as u32).ok()?.as_int() == Some(key))
                .then_some((member, read))
        });
        let (member, member_read) = if let Some(member) = cached {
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
            (member, self.heap.read_object(member).map_err(heap_fault)?)
        };
        Ok(ReadTarget {
            receiver,
            receiver_read,
            member,
            member_read,
            work: 12 + u64::from(info.len.checked_ilog2().unwrap_or(0)) * 3,
        })
    }

    pub(in crate::executor) fn cached_script_method(
        &self,
        receiver: Value,
        member: Value,
        method_bindings: &method_bindings::MethodBindings,
    ) -> Result<Option<Value>, HeapError> {
        let member = self.heap.read_object(member)?;
        let owner = member.field(MemberSlot::Owner as u32)?;
        let index = member.field(MemberSlot::Index as u32)?.as_int().unwrap() as u32;
        let closures = self.heap.get_field(owner, ClassSlot::Closures as u32)?;
        let closure = self.heap.get_field(closures, index)?;
        let receiver = if self.heap.read_object(receiver)?.kind() == ObjectKind::Class {
            Value::NULL
        } else {
            receiver
        };
        let key = method_bindings::MethodKey::script(
            closure.object_parts().unwrap().1,
            receiver.object_parts().map_or(0, |(_, key)| key),
            owner.object_parts().unwrap().1,
        );
        let Some(callable) = method_bindings.get(key) else {
            return Ok(None);
        };
        let value = Value::object(self.heap.id(), callable);
        Ok(self.heap.read_object(value).is_ok().then_some(value))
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

    #[inline(always)]
    pub(in crate::executor) fn class_read_from(
        &self,
        object: Value,
        read: ObjectRead<'_>,
        name: SymbolId,
        site: Option<(FunctionId, Pc)>,
    ) -> Result<(ClassRead, Option<crate::PropertyId>), FaultKind> {
        let result = self.class_read_inner(object, read, name, site);
        result
    }
    fn class_read_inner(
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
                    self.heap.class_layout_version,
                    name.0,
                )
            {
                let member = Value::object(self.heap.id(), hit.member_raw);
                if hit.is_method {
                    return Ok((
                        ClassRead {
                            receiver: object,
                            member,
                            storage: FieldStorage::Method,
                            work: u64::from(hit.work),
                            method_cache: Some((hit.closure_raw, hit.owner_raw)),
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
                        receiver: object,
                        member,
                        storage: FieldStorage::InstanceField {
                            instance: object,
                            offset: hit.offset,
                            contract: Some((hit.mutable, hit.builtin_ty, hit.type_id)),
                        },
                        work: u64::from(hit.work),
                        method_cache: None,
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
            let mut method_cache = None;
            if ic_enabled
                && read.kind() == ObjectKind::Instance
                && let Some((function, pc)) = site
                && let Ok(class) = read.field(InstanceSlot::Class as u32)
                && let Ok(class_read) = self.heap.read_object(class)
                && class_read.field(ClassSlot::State as u32).ok().and_then(Value::as_int)
                    == Some(State::Ready as i64)
                && let Some((_, class_raw)) = class.object_parts()
                && let Some((_, member_raw)) = target.member.object_parts()
                && let Ok(owner) = target.member_read.field(MemberSlot::Owner as u32)
                && let Some((_, owner_raw)) = owner.object_parts()
                && let Ok(index_val) = target.member_read.field(MemberSlot::Index as u32)
                && let Some(index) = index_val.as_int()
                && let Ok(closures) = self.heap.get_field(owner, ClassSlot::Closures as u32)
                && let Ok(closure) = self.heap.get_field(closures, index as u32)
                && let Some((_, closure_raw)) = closure.object_parts()
            {
                method_cache = Some((closure_raw, owner_raw));
                self.class_ic.remember(member_hints::ClassIcSlot {
                    function: function.0,
                    pc: pc.0,
                    class_raw,
                    layout_version: self.heap.class_layout_version,
                    name: name.0,
                    offset: index as u32,
                    is_method: true,
                    mutable: false,
                    builtin_ty: BuiltinType::Any,
                    type_id: None,
                    work: target.work as u32,
                    member_raw,
                    closure_raw,
                    owner_raw,
                });
            }
            return Ok((
                ClassRead {
                    receiver: target.receiver,
                    member: target.member,
                    storage: FieldStorage::Method,
                    work: target.work,
                    method_cache,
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
            && class_read.field(ClassSlot::State as u32).ok().and_then(Value::as_int)
                == Some(State::Ready as i64)
            && let Some((_, class_raw)) = class.object_parts()
            && let Some((_, member_raw)) = target.member.object_parts()
            && let Ok(contract) = self.heap.class_field_contract(class, index)
        {
            cached_contract = Some((contract.mutable, contract.ty, contract.type_id));
            self.class_ic.remember(member_hints::ClassIcSlot {
                function: function.0,
                pc: pc.0,
                class_raw,
                layout_version: self.heap.class_layout_version,
                name: name.0,
                offset: index,
                is_method: false,
                mutable: contract.mutable,
                builtin_ty: contract.ty,
                type_id: contract.type_id,
                work: target.work as u32,
                member_raw,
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
                receiver: target.receiver,
                member: target.member,
                storage,
                work: target.work,
                method_cache: None,
            },
            property,
        ))
    }
}
