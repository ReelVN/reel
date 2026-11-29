//! Explicit ownership transfer; add and same-parent move keep their contracts.
use super::*;

/// Transfer this attached subtree to parent without restarting its node-owned
/// activities or media. Return this same node.
/// A null index appends; an explicit index is the final zero-based position.
/// Same-parent calls reorder. Detached nodes and the stage root are rejected.
/// Invalid targets, cycles and indices leave both trees unchanged. Explicit
/// scope ownership stays unchanged; input eligibility follows the new ancestry.
///
/// ```aside
/// fn main() {
///     let first = stack();
///     let second = stack();
///     let card = first.add(stack(width: 40, height: 40));
///     stage.replace(row { first; second; });
///     card.reparent(second);
///     first.remove();
///     card.x = 20;
/// }
/// ```
#[aside_host::native(symbol = "reel::node::reparent", effects = Effects(Effects::ALLOCATE | Effects::WRITE | Effects::HOST), capabilities = ["reel.stage"])]
pub(in crate::aside) fn reparent(
    #[aside(context)] context: &mut CallContext<'_, StageBinding>,
    receiver: Value,
    parent: Value,
    #[aside(default = null)] index: Option<i64>,
) -> Result<Value, AdapterError> {
    let heap = context.vm.heap_mut();
    let child_id = context.host.id(heap, receiver)?;
    let parent_id = context.host.id(heap, parent)?;
    let index = index
        .map(|index| {
            usize::try_from(index)
                .map_err(|_| AdapterError::Input("child index must be nonnegative"))
        })
        .transpose()?;
    let previous_parent = heap.host_payload(receiver, 2)?;
    let handles = &context.host.handles;
    context.host.scene.reparent_with::<AdapterError>(
        child_id,
        parent_id,
        index,
        |_, previous_children, children| {
            let references = |heap: &mut Heap, children: &[NodeId]| {
                let values = children
                    .iter()
                    .map(|id| heap.import_handle(handles[id].handle))
                    .collect::<Result<Vec<_>, _>>()?;
                heap.alloc_array(&values)
            };
            // Allocate both replacement edge lists before publishing either one.
            let next = references(heap, children)?;
            let previous = previous_children
                .map(|children| references(heap, children))
                .transpose()?;
            heap.set_host_payload(parent, 1, next)?;
            if let Some(previous) = previous {
                heap.set_host_payload(previous_parent, 1, previous)?;
            }
            heap.set_host_payload(receiver, 2, parent)?;
            Ok(())
        },
    )?;
    if matches!(context.host.scene.node(child_id).unwrap().kind, NodeKind::Popup(view) if view.hint.is_some())
    {
        context.host.sync_tooltips(heap, parent_id)?;
    }
    Ok(receiver)
}
