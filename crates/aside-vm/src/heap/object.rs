//! Fixed-size hot slots. Only writes and special object state need a side entry.
use super::{changes::Changes, *};

#[derive(Clone)]
pub(crate) struct ObjectExtras {
    pub host_state: u64,
    pub initializers: Value,
    pub host_validator: Option<&'static HostPropertyValidator>,
    pub host_await: Option<crate::bytecode::NativeId>,
    pub host_call: Option<crate::bytecode::FunctionId>,
    pub observable_fields: u32,
    pub observable_writable: u32,
    pub property_owner: Option<ObjRef>,
    pub model_visit: u64,
    pub model_metadata: Value,
    pub reactive_subscribers: Value,
    pub derived_previous: Option<ObjRef>,
    pub derived_next: Option<ObjRef>,
    pub evaluation: u64,
    pub property_generation: u64,
    pub weak: Option<RootHandle>,
    pub class_fields: Option<Box<[crate::CellContract]>>,
    pub class_has_initializers: bool,
}

impl Default for ObjectExtras {
    fn default() -> Self {
        Self {
            host_state: 0,
            initializers: Value::NULL,
            host_validator: None,
            host_await: None,
            host_call: None,
            observable_fields: 0,
            observable_writable: 0,
            property_owner: None,
            model_visit: 0,
            model_metadata: Value::NULL,
            reactive_subscribers: Value::NULL,
            derived_previous: None,
            derived_next: None,
            evaluation: 0,
            property_generation: 0,
            weak: None,
            class_fields: None,
            class_has_initializers: false,
        }
    }
}

#[derive(Clone)]
pub(super) struct Details {
    versions: (u64, u64),
    extras: ObjectExtras,
}

#[derive(Clone)]
pub(crate) struct Object {
    pub payload: Payload,
    pub kind: ObjectKind,
    structure: u8,
    flags: u16,
    word: u32,
}

macro_rules! flag {
    ($get:ident, $set:ident, $bit:literal) => {
        #[inline]
        pub(crate) fn $get(&self) -> bool {
            self.flags & (1 << $bit) != 0
        }
        #[inline]
        pub(crate) fn $set(&mut self, value: bool) {
            self.flags = (self.flags & !(1 << $bit)) | (u16::from(value) << $bit);
        }
    };
}

impl Object {
    flag!(model, set_model, 0);
    flag!(readonly_collection, set_readonly_collection, 1);
    flag!(host_model_value, set_host_model_value, 2);
    flag!(derived, set_derived, 3);
    flag!(derived_dirty, set_derived_dirty, 4);
    flag!(queued, set_queued, 5);
    flag!(dying, set_dying, 6);
    flag!(class_members, set_class_members, 7);
    flag!(watched, set_watched, 8);
    flag!(has_details, set_has_details, 10);
    flag!(color, set_color, 11);

    pub(super) fn new(kind: ObjectKind, payload: Payload, cycle: u64) -> Self {
        let mut object = Self {
            kind,
            payload,
            structure: 0,
            flags: 0,
            word: 0,
        };
        object.set_color(cycle & 1 != 0);
        object
    }

    // Common counts are inline. A structure byte of 255 denotes equal counts
    // so an array built by appending never needs a version allocation.
    #[inline]
    pub(super) fn versions(&self, changes: &Changes) -> (u64, u64) {
        if self.has_details() {
            changes.details[self.word as usize].versions
        } else {
            let count = u64::from(self.word);
            (
                count,
                if self.structure == u8::MAX {
                    count
                } else {
                    u64::from(self.structure)
                },
            )
        }
    }

    #[inline]
    pub(super) fn inline_versions(content: u64, structure: u64) -> bool {
        content <= u64::from(u32::MAX) && (structure < u64::from(u8::MAX) || structure == content)
    }

    #[inline]
    fn spills_on_write(&self, changes: &Changes, structural: bool) -> bool {
        if self.has_details() {
            return false;
        }
        let (content, structure) = self.versions(changes);
        !Self::inline_versions(content + 1, structure + u64::from(structural))
    }

    #[inline]
    pub(super) fn set_versions(&mut self, changes: &mut Changes, content: u64, structure: u64) {
        if !self.has_details() && Self::inline_versions(content, structure) {
            self.word = content as u32;
            self.structure = if structure == content {
                u8::MAX
            } else {
                structure as u8
            };
        } else {
            self.details_mut(changes).versions = (content, structure);
        }
    }

    fn details_mut<'a>(&mut self, changes: &'a mut Changes) -> &'a mut Details {
        if !self.has_details() {
            let versions = self.versions(changes);
            debug_assert!(changes.details.len() < changes.details.capacity());
            self.word = changes.details.insert(Details {
                versions,
                extras: ObjectExtras::default(),
            }) as u32;
            self.set_has_details(true);
        }
        &mut changes.details[self.word as usize]
    }

    pub(super) fn release_details(&self, changes: &mut Changes) {
        if self.has_details() {
            changes.details.remove(self.word as usize);
        }
    }

    #[inline]
    pub(crate) fn extras<'a>(&self, changes: &'a Changes) -> &'a ObjectExtras {
        if self.has_details() {
            &changes.details[self.word as usize].extras
        } else {
            &changes.defaults
        }
    }

    pub(crate) fn extras_mut<'a>(&mut self, changes: &'a mut Changes) -> &'a mut ObjectExtras {
        &mut self.details_mut(changes).extras
    }

    pub(crate) fn owned_bytes(&self, changes: &Changes) -> u64 {
        let contracts = if self.kind == ObjectKind::Class {
            self.extras(changes)
                .class_fields
                .as_deref()
                .map_or(0, std::mem::size_of_val)
        } else {
            0
        };
        self.payload.capacity_bytes() + contracts as u64
    }

    #[inline]
    pub(super) fn observable(&self, changes: &Changes) -> bool {
        let e = self.extras(changes);
        self.model() || e.observable_fields != 0 || e.property_owner.is_some()
    }

    // Every survivor is marked in the preceding cycle. New slots take the
    // current color. The next cycle inverts it for every surviving object.
    #[inline]
    pub(crate) fn marked(&self, cycle: u64) -> bool {
        self.color() == (cycle & 1 != 0)
    }

    #[inline]
    pub(super) fn mark_for_scan(&mut self, cycle: u64, changes: &Changes) -> bool {
        if self.marked(cycle) {
            return false;
        }
        self.set_color(cycle & 1 != 0);
        let e = self.extras(changes);
        let queued = self.payload.has_edges()
            || !e.model_metadata.same_bits(Value::NULL)
            || !e.reactive_subscribers.same_bits(Value::NULL);
        self.set_queued(queued);
        queued
    }
}

impl Heap {
    // One pinned slab entry is either an occupied Details or a vacant usize link.
    pub(super) fn reserve_details(&mut self) -> Result<(), HeapError> {
        self.changes
            .reserve_details(&self.usage, &mut self.reserved)
    }

    pub(crate) fn metadata_mut(&mut self, key: ObjRef) -> Result<&mut ObjectExtras, HeapError> {
        let object = self.objects.get_mut(key).ok_or(HeapError::InvalidHandle)?;
        if !object.has_details() {
            self.changes
                .reserve_details(&self.usage, &mut self.reserved)?;
        }
        Ok(object.extras_mut(&mut self.changes))
    }

    // Reserve a spilled version before an operation publishes multiple changes.
    pub(super) fn prepare_write(&mut self, key: ObjRef, structural: bool) -> Result<(), HeapError> {
        let obj = self.objects.get(key).unwrap();
        if obj.spills_on_write(&self.changes, structural) {
            self.metadata_mut(key)?;
        }
        Ok(())
    }

    #[inline]
    pub(crate) fn begin_write(
        &mut self,
        key: ObjRef,
        structural: bool,
    ) -> Result<&mut Object, HeapError> {
        self.begin_slot_write(key, structural, None)
    }
    #[inline]
    pub(crate) fn begin_slot_write(
        &mut self,
        key: ObjRef,
        structural: bool,
        field: Option<u32>,
    ) -> Result<&mut Object, HeapError> {
        let object = self.objects.get_mut(key).ok_or(HeapError::InvalidHandle)?;
        if object.spills_on_write(&self.changes, structural) {
            self.changes
                .reserve_details(&self.usage, &mut self.reserved)?;
        }
        self.changes.record_write(key, object, structural, field);
        Ok(object)
    }
}

impl Changes {
    #[cold]
    fn reserve_details(
        &mut self,
        usage: &HeapBudgetUsage,
        reserved: &mut u64,
    ) -> Result<(), HeapError> {
        let pool = &mut self.details;
        if pool.len() == pool.capacity() {
            let added = pool.capacity().max(1);
            let bytes = added as u64 * size_of::<Result<Details, usize>>() as u64;
            usage.ensure(bytes)?;
            pool.reserve_exact(added);
            usage.charge(bytes);
            *reserved += bytes;
        }
        Ok(())
    }
}
