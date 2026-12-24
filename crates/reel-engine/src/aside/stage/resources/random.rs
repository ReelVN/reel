//! Random streams save their native word without allocating a graph edge.
use super::*;

pub(super) const KIND: &str = "std.random";

pub(super) fn capture(state: u64) -> LogicalReference {
    LogicalReference {
        kind: KIND.into(),
        version: 2,
        fields: 0,
        payload: state.to_le_bytes().to_vec(),
    }
}

pub(super) fn allocate(
    heap: &mut Heap,
    reference: &LogicalReference,
) -> Result<Value, TypedDataError> {
    let (0, Ok(bytes)) = (reference.fields, reference.payload.as_slice().try_into()) else {
        return Err(TypedDataError::Contract("invalid random stream descriptor"));
    };
    Ok(aside_std::allocate_random_resource(
        heap,
        u64::from_le_bytes(bytes),
    )?)
}
