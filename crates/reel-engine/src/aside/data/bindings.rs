//! Direct property connections use the same graph identities as their owners.
use super::*;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) enum Address {
    /// Index in the saved owner's stable State schema, mapped to its current field.
    State(u32),
    Native(String),
    // Preserve the original wire tags for ordinary references. Older readers
    // must reject a mapped edge instead of restoring an unscaled value.
    MappedState(u32, f64, f64),
    MappedNative(String, f64, f64),
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Property {
    pub address: Address,
    pub writable: bool,
}
impl Property {
    pub fn bytes(&self) -> usize {
        match &self.address {
            Address::Native(name) | Address::MappedNative(name, ..) => name.capacity(),
            _ => 0,
        }
    }
}
impl Capture {
    /// Serialize the current value normally so State type checks and node construction
    /// can run before bindings. Store each direct connection on its shared reference.
    pub(super) fn capture_model_binding(
        &mut self,
        heap: &Heap,
        context: &typed::Context<'_>,
        host: Value,
        owner: usize,
        position: usize,
    ) -> Result<(), AdapterError> {
        if !heap.data_is_observable(host)? {
            return Ok(());
        }
        let field = if heap.is_model_table(host)? {
            heap.model_field(host, position as u32)?
        } else {
            0 // State cells each own a single property.
        };
        let binding = heap.property_binding(aside_vm::PropertyId { host, field })?;
        if binding.same_bits(Value::NULL) {
            return Ok(());
        }
        let Atom::Object(id) = self.atom(heap, binding, Some(context))? else {
            unreachable!("a stored binding is a property reference")
        };
        let Object::Table(entries) = &mut self.document.objects[id as usize] else {
            unreachable!()
        };
        let before = entries.capacity();
        typed::reserve_slot(entries, &mut self.charge).map_err(|error| {
            context.error.replace(Some(error));
            AdapterError::Input("logical binding target allocation failed")
        })?;
        self.document.payload_bytes += (entries.capacity() - before) * size_of::<(Atom, Atom)>();
        // Use the serialized table position, never a runtime field ID that may have
        // gaps after remove(). State positions are remapped by schema on restore.
        entries.push((Atom::Int(position as i64), Atom::Object(owner as u32)));
        self.typed.as_mut().unwrap().add_binding_target(id)?;
        Ok(())
    }

    pub(super) fn capture_binding(
        &mut self,
        heap: &Heap,
        context: &typed::Context<'_>,
    ) -> Result<(), AdapterError> {
        let index = self.bindings[self.binding_cursor];
        let source = &self.sources[index];
        let object = source.object;
        let value = source.value;
        let (owner, property) = self
            .typed
            .as_ref()
            .unwrap()
            .binding_source(heap, context, value)
            .map_err(|e| {
                context.error.replace(Some(e));
                AdapterError::Input("logical property capture failed")
            })?;
        let owner = self.atom(heap, owner, Some(context))?;
        let key = self.resource_name("source")?;
        let Object::Table(entries) = &mut self.document.objects[object as usize] else {
            unreachable!()
        };
        entries[0] = (key, owner);
        self.typed
            .as_mut()
            .unwrap()
            .record_property(object, property, &mut self.charge)
            .map_err(|e| {
                context.error.replace(Some(e));
                AdapterError::Input("logical property capture failed")
            })?;
        self.binding_cursor += 1;
        Ok(())
    }
}
