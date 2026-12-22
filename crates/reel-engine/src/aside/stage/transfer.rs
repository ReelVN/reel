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
    context.host.scene.reparent_with::<AdapterError>(
        child_id,
        parent_id,
        index,
        |previous, from, to| {
            let destination = heap.host_payload(parent, node_payload::CHILDREN)?;
            if previous == parent_id {
                tree::move_edge(heap, destination, from as u32, to as u32)?;
            } else {
                let previous_parent = heap.host_payload(receiver, node_payload::PARENT)?;
                let source = heap.host_payload(previous_parent, node_payload::CHILDREN)?;
                // Admit the only growing edge before detaching the child.
                tree::insert_edge(heap, destination, to as u32, receiver)?;
                tree::remove_edge(heap, source, from as u32)?;
                heap.set_host_payload(receiver, node_payload::PARENT, parent)?;
            }
            Ok(())
        },
    )?;
    if matches!(context.host.scene.node(child_id).unwrap().kind, NodeKind::Popup(view) if view.hint.is_some())
    {
        context.host.sync_tooltips(heap, parent_id)?;
    }
    Ok(receiver)
}
