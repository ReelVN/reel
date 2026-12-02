//! Script bindings for stage child insertion, reordering, and retirement.
use super::*;

/// Insert an unmounted child at index, or append it when index is null.
/// Return the inserted node. The parent owns its child's lifetime.
///
/// ```aside
/// fn main() {
///     game.configure(fonts: ["fonts/body.ttf"]);
///     let panel = stack();
///     stage.replace(panel);
///     let child = panel.add(text("Added"));
///     child.remove();
/// }
/// ```
#[aside_host::native(symbol = "reel::node::add", effects = Effects(Effects::ALLOCATE | Effects::WRITE | Effects::HOST), capabilities = ["reel.stage"])]
pub(in crate::aside) fn add(
    #[aside(context)] context: &mut CallContext<'_, StageBinding>,
    receiver: Value,
    child: Value,
    #[aside(default = null)] index: Option<i64>,
) -> Result<Value, AdapterError> {
    context
        .host
        .add_node(context.vm.heap_mut(), receiver, child, index)
}

impl StageBinding {
    pub(in crate::aside) fn add_node(
        &mut self,
        heap: &mut Heap,
        receiver: Value,
        child: Value,
        index: Option<i64>,
    ) -> Result<Value, AdapterError> {
        let parent_id = self.id(heap, receiver)?;
        let child_id = self.id(heap, child)?;
        let child_count = self.scene.node(parent_id).unwrap().children.len();
        let index = match index {
            Some(i) => usize::try_from(i)
                .map_err(|_| AdapterError::Input("child index must be nonnegative"))?,
            None => child_count,
        };
        let children = heap.host_payload(receiver, 1)?;
        self.scene
            .add_with::<AdapterError>(parent_id, child_id, index, || {
                if index == child_count {
                    heap.array_push(children, child)?;
                } else {
                    let next = heap.alloc_array(&[])?;
                    for i in 0..heap.sequence_len(children)? {
                        if i as usize == index {
                            heap.array_push(next, child)?;
                        }
                        heap.array_push(next, heap.sequence_get(children, i)?)?;
                    }
                    heap.set_host_payload(receiver, 1, next)?;
                }
                Ok(())
            })?;
        heap.set_host_payload(child, 2, receiver)?;
        if matches!(self.scene.node(child_id).unwrap().kind, NodeKind::Popup(view) if view.hint.is_some())
        {
            self.sync_tooltips(heap, parent_id)?;
        }
        Ok(child)
    }
}

/// Move a direct child to a zero-based index within this container.
/// Return the same child, preserving its state and references.
#[aside_host::native(symbol = "reel::node::move", effects = Effects(Effects::ALLOCATE | Effects::WRITE | Effects::HOST), capabilities = ["reel.stage"])]
pub(in crate::aside) fn move_child(
    #[aside(context)] context: &mut CallContext<'_, StageBinding>,
    receiver: Value,
    child: Value,
    index: i64,
) -> Result<Value, AdapterError> {
    let heap = context.vm.heap_mut();
    let parent = context.host.id(heap, receiver)?;
    let id = context.host.id(heap, child)?;
    let node = context.host.scene.node(parent).unwrap();
    if context.host.scene.node(id).unwrap().parent != Some(parent) {
        return Err(AdapterError::Input(
            "move requires a direct child of this container",
        ));
    }
    let index = usize::try_from(index)
        .map_err(|_| AdapterError::Input("child index must be nonnegative"))?;
    if index >= node.children.len() {
        return Err(AdapterError::Input(
            "child index is outside the existing children",
        ));
    }
    let previous = node.children.iter().position(|&value| value == id).unwrap();
    if previous == index {
        return Ok(child);
    }
    let mut children = node.children.clone();
    children.remove(previous);
    children.insert(index, id);
    let references = heap.alloc_array(&[])?;
    for &id in &children {
        heap.array_push(references, context.host.value(heap, id)?)?;
    }
    let retired = context.host.scene.reconcile_children(parent, children)?;
    debug_assert!(retired.is_empty());
    heap.set_host_payload(receiver, 1, references)?;
    Ok(child)
}

/// Retire this node and its descendants, cancelling their owned activities.
/// Removing an already retired node completes immediately.
#[aside_host::native(symbol = "reel::node::remove", effects = Effects(Effects::ALLOCATE | Effects::WRITE | Effects::HOST), capabilities = ["reel.stage"])]
pub(in crate::aside) fn remove(
    #[aside(context)] context: &mut CallContext<'_, StageBinding>,
    receiver: Value,
) -> Result<(), AdapterError> {
    context.host.remove_node(context.vm.heap_mut(), receiver)
}

impl StageBinding {
    pub(in crate::aside) fn remove_node(
        &mut self,
        heap: &mut Heap,
        receiver: Value,
    ) -> Result<(), AdapterError> {
        if matches!(heap.host_fields(receiver), Err(HeapError::RetiredHost)) {
            return Ok(());
        }
        let id = self.id(heap, receiver)?;
        let parent = heap.host_payload(receiver, 2)?;
        if parent.tag() != ValueTag::Null {
            let edges = heap.host_payload(parent, 1)?;
            let len = heap.sequence_len(edges)?;
            let index = (0..len)
                .rev()
                .find(|&i| heap.sequence_get(edges, i).unwrap().same_bits(receiver))
                .expect("mounted child has a traced parent edge");
            // The parent edge array is private stage storage. Compact it in
            // place so retirement does not allocate a replacement child tree.
            for i in index..len - 1 {
                heap.set_field(edges, i, heap.sequence_get(edges, i + 1)?)?;
            }
            heap.array_pop(edges)?;
        }
        let was_root = self.scene.root() == Some(id);
        let retired = self.scene.remove(id)?;
        if was_root && let Some(root) = self.root.take() {
            heap.release_root(root)?;
        }
        self.retire(heap, retired)
    }
}

/// Retire all children while preserving this container and its properties.
#[aside_host::native(symbol = "reel::node::clear", effects = Effects(Effects::ALLOCATE | Effects::WRITE | Effects::HOST), capabilities = ["reel.stage"])]
pub(in crate::aside) fn clear(
    #[aside(context)] context: &mut CallContext<'_, StageBinding>,
    receiver: Value,
) -> Result<(), AdapterError> {
    let heap = context.vm.heap_mut();
    let id = context.host.id(heap, receiver)?;
    let edges = heap.alloc_array(&[])?;
    let retired = context.host.scene.clear_children(id)?;
    heap.set_host_payload(receiver, 1, edges)?;
    context.host.retire(heap, retired)
}
