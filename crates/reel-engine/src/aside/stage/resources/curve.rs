//! The standard scalar curve is immutable data, sampled by the current library.
use super::*;
pub(super) const KIND: &str = "std.math.curve";
const FIELDS: [&str; 3] = ["root", "first", "count"];

pub(super) fn recognizes(heap: &Heap, value: Value) -> bool {
    aside_std::curve_key_count(heap, value).is_ok()
}

pub(super) fn field(
    heap: &Heap,
    value: Value,
    index: u32,
) -> Result<(std::borrow::Cow<'static, str>, Value), TypedDataError> {
    let name = FIELDS
        .get(index as usize)
        .ok_or(TypedDataError::Contract("invalid curve field"))?;
    Ok((
        (*name).into(),
        aside_std::curve_resource_fields(heap, value)?[index as usize],
    ))
}
pub(super) fn connect(
    heap: &mut Heap,
    value: Value,
    name: &str,
    field: Value,
) -> Result<(), TypedDataError> {
    let index = FIELDS
        .iter()
        .position(|n| *n == name)
        .ok_or(TypedDataError::Contract("unknown curve field"))?;
    Ok(aside_std::connect_curve_resource(
        heap,
        value,
        index as u32,
        field,
    )?)
}
