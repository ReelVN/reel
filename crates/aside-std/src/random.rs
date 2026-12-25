use crate::{NativeError, NativeWork, math::Number};
use aside_host::aside_vm::{Heap, HeapError, Value, bytecode::Effects};
use aside_host::source::named;
use aside_host::{CallContext, native};

pub(super) static READONLY: aside_host::aside_vm::HostPropertyValidator =
    aside_host::aside_vm::HostPropertyValidator::new(readonly);

pub(super) fn readonly(
    _: &aside_host::aside_vm::PropertyRead<'_>,
    _: Value,
    _: u32,
    _: Value,
) -> Result<(), HeapError> {
    Err(HeapError::ReadOnly)
}

/// Create an independent random stream. Supplying an integer seed makes its
/// sequence repeatable. Omitting the seed chooses a new sequence. A story
/// checkpoint preserves the stream's current position and shared identity.
///
/// ```aside
/// fn main() {
///     let first = random(42);
///     let second = random(42);
///     if first.int(0, 100) != second.int(0, 100) { throw "seed"; }
/// }
/// ```
#[native(symbol = "std::random", replay = aside_host::ReplayPolicy::Recorded, effects = Effects(Effects::ALLOCATE | Effects::HOST), doc_result = named(crate::source::RANDOM))]
pub(super) fn random(
    #[aside(context)] context: &mut CallContext<'_, NativeWork>,
    #[aside(default = null)] seed: Option<i64>,
) -> Result<Value, NativeError> {
    let state = seed.map_or_else(|| fastrand::Rng::new().get_seed(), |s| s as u64);
    Ok(allocate_random_resource(context.vm.heap_mut(), state)?)
}

/// Recreate a standard random stream at its saved native position.
pub fn allocate_random_resource(heap: &mut Heap, state: u64) -> Result<Value, HeapError> {
    let ty = heap.host_type(crate::source::RANDOM)?;
    let fields = heap.alloc_dict()?;
    let stream = heap.alloc_host(fields, &[], Some(&READONLY))?;
    heap.set_host_type(stream, ty)?;
    heap.set_host_state(stream, state)?;
    Ok(stream)
}

/// Read the native position without allocating an Aside integer.
pub fn random_resource_state(heap: &Heap, stream: Value) -> Result<u64, HeapError> {
    heap.host_state(stream, &READONLY)
}

fn generator(heap: &Heap, receiver: Value) -> Result<fastrand::Rng, NativeError> {
    let state = random_resource_state(heap, receiver).map_err(|error| match error {
        HeapError::TypeMismatch => NativeError::Input("expected a random stream"),
        error => error.into(),
    })?;
    Ok(fastrand::Rng::with_seed(state))
}

fn commit(heap: &mut Heap, receiver: Value, generator: fastrand::Rng) -> Result<(), NativeError> {
    heap.set_host_state(receiver, generator.get_seed())?;
    Ok(())
}

/// Draw an integer in `[min, max)`. Requires `min < max` and advances this stream.
#[native(symbol = "std::random::int", effects = Effects(Effects::WRITE))]
pub(super) fn int(
    #[aside(context)] context: &mut CallContext<'_, NativeWork>,
    #[aside(doc_type = named(crate::source::RANDOM))] receiver: Value,
    min: i64,
    max: i64,
) -> Result<i64, NativeError> {
    if min >= max {
        return Err(NativeError::Input("random.int requires min < max"));
    }
    let mut generator = generator(context.vm.heap(), receiver)?;
    let value = generator.i64(min..max);
    commit(context.vm.heap_mut(), receiver, generator)?;
    Ok(value)
}

/// Draw a floating-point number in `[0, 1)` and advance this stream.
#[native(symbol = "std::random::float", effects = Effects(Effects::WRITE))]
pub(super) fn float(
    #[aside(context)] context: &mut CallContext<'_, NativeWork>,
    #[aside(doc_type = named(crate::source::RANDOM))] receiver: Value,
) -> Result<f64, NativeError> {
    let mut generator = generator(context.vm.heap(), receiver)?;
    let value = generator.f64();
    commit(context.vm.heap_mut(), receiver, generator)?;
    Ok(value)
}

/// Draw a floating-point number in `[min, max)` and advance the stream once.
/// Bounds must be finite, increasing, and have a finite difference.
#[native(symbol = "std::random::float_range", effects = Effects(Effects::WRITE))]
pub(super) fn float_range(
    #[aside(context)] context: &mut CallContext<'_, NativeWork>,
    #[aside(doc_type = named(crate::source::RANDOM))] receiver: Value,
    #[aside(doc_type = aside_host::source::number())] min: Number,
    #[aside(doc_type = aside_host::source::number())] max: Number,
) -> Result<f64, NativeError> {
    let span = max.0 - min.0;
    if !span.is_finite() || span <= 0.0 {
        return Err(NativeError::Input(
            "random.float_range requires finite min < max and a finite range",
        ));
    }
    let value = float(context, receiver)? * span + min.0;
    Ok(value.min(max.0.next_down()))
}

/// Select one element from a nonempty array or tuple and advance this stream.
/// The returned value shares the selected element's identity.
#[native(symbol = "std::random::pick", effects = Effects(Effects::WRITE))]
pub(super) fn pick(
    #[aside(context)] context: &mut CallContext<'_, NativeWork>,
    #[aside(doc_type = named(crate::source::RANDOM))] receiver: Value,
    #[aside(doc_type = crate::source::sequence())] items: Value,
) -> Result<Value, NativeError> {
    let count = context.vm.heap().sequence_len(items)?;
    if count == 0 {
        return Err(NativeError::Input(
            "random.pick requires a nonempty array or tuple",
        ));
    }
    let mut generator = generator(context.vm.heap(), receiver)?;
    let value = context
        .vm
        .heap()
        .sequence_get(items, generator.u32(0..count))?;
    commit(context.vm.heap_mut(), receiver, generator)?;
    Ok(value)
}
