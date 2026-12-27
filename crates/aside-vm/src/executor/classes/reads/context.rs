//! Read-only class resolution shared by the driver and borrowed Body execution.
use super::*;

impl Vm {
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
    ) -> Result<ReadTarget<'a>, FaultKind> {
        let (receiver, receiver_read, class, is_static) = match object_read.kind() {
            ObjectKind::Instance => (
                object,
                object_read,
                object_read.instance_class().map_err(heap_fault)?,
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
        if receiver_read.construction_state().map_err(heap_fault)? == State::Failed {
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
        let (member, _) = self
            .member_find_in(members_read, info.len, key)
            .map_err(heap_fault)?;
        if member.same_bits(Value::NULL) {
            return Err(FaultKind::MissingKey);
        }
        let member_read = self.heap.read_object(member).map_err(heap_fault)?;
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
            Ok(FieldStorage::StaticCell(
                self.heap.get_field(statics, index)?,
            ))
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
    ) -> Result<(ClassRead, Option<crate::PropertyId>), FaultKind> {
        use member_hints::Binding;
        let version = self.heap.changes.class_layout_version;
        let class = if read.kind() == ObjectKind::Instance {
            Some(read.instance_class().map_err(heap_fault)?)
        } else {
            None
        };
        if let Some(key) = class.and_then(Value::object_key)
            && let Some((binding, work)) = self.class_members.get(key, version, name)
        {
            if read.construction_state().map_err(heap_fault)? == State::Failed {
                return Err(FaultKind::ConstructionFailed);
            }
            let storage = match binding {
                Binding::Field { offset, contract } => FieldStorage::InstanceField {
                    instance: object,
                    offset,
                    contract: Some(contract),
                },
                Binding::Method { closure, owner } => {
                    FieldStorage::Method([closure, object, owner])
                }
            };
            return self.finish_member_read(read, storage, work);
        }

        let target = self.read_member_target(object, read, name)?;
        let member = target.member_read;
        let ready = class.filter(|&class| {
            self.heap
                .get_field(class, ClassSlot::State as u32)
                .ok()
                .and_then(Value::as_int)
                == Some(State::Ready as i64)
        });
        let storage = if member
            .field(MemberSlot::Method as u32)
            .map_err(heap_fault)?
            .as_bool()
            == Some(true)
        {
            let owner = member.field(MemberSlot::Owner as u32).map_err(heap_fault)?;
            let index = member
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
            if let Some(key) = ready.and_then(Value::object_key) {
                self.class_members.remember(
                    key,
                    version,
                    name,
                    Binding::Method { closure, owner },
                    target.work,
                );
            }
            FieldStorage::Method([closure, receiver, owner])
        } else {
            let index = member
                .field(MemberSlot::Offset as u32)
                .map_err(heap_fault)?
                .as_int()
                .unwrap() as u32;
            let mut storage = self
                .member_storage_from(target.receiver, target.receiver_read, member, index)
                .map_err(heap_fault)?;
            if let Some(class) = ready
                && let Some(key) = class.object_key()
                && let Ok(field) = self.heap.class_field_contract(class, index)
                && let FieldStorage::InstanceField {
                    ref mut contract, ..
                } = storage
            {
                let ty = (field.mutable, field.ty, field.type_id);
                *contract = Some(ty);
                self.class_members.remember(
                    key,
                    version,
                    name,
                    Binding::Field {
                        offset: index,
                        contract: ty,
                    },
                    target.work,
                );
            }
            storage
        };
        self.finish_member_read(target.receiver_read, storage, target.work)
    }

    #[inline]
    fn finish_member_read(
        &self,
        receiver: ObjectRead<'_>,
        storage: FieldStorage,
        work: u64,
    ) -> Result<(ClassRead, Option<crate::PropertyId>), FaultKind> {
        let property = if self.heap.reactive_evaluating() {
            match storage {
                FieldStorage::InstanceField {
                    instance, offset, ..
                } if receiver.is_model() => Some(crate::PropertyId {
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
        Ok((ClassRead { storage, work }, property))
    }
}
