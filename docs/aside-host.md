# Extending Aside from Rust

[Documentation](README.md) · [Aside language reference](aside-language.md)

`aside-host` provides native declarations, Rust value conversions, and property schemas for embedding Aside. Disable default features (`default-features = false`) when loading pre-verified bytecode without the compiler. The `native` and `Properties` macros re-export [Moxy](https://github.com/aacebo/moxy) (pinned to `0.5.4`).

## Export a Rust function

```rust
use aside_host::native;

#[native(symbol = "sample::add")]
fn add(left: i64, #[aside(default = 2)] right: i64) -> i64 {
    left + right
}

let binding = add::binding();
```

`#[native]` generates a same-named module exposing `SYMBOL`, `DOCUMENTATION`, `binding()`, and `invoke()`.
- `NativeBinding<I>` pairs a handler of type `I` with its contract, source signature, Markdown and `ReplayPolicy`. For `#[native]`, `I` is `NativeHandler<H, E>`. The default policy is `Pure`. Use `replay = aside_host::ReplayPolicy::Recorded` for nondeterministic results, `LiveOnly` for transient effects and `Forbidden` when the operation cannot run in a replayable segment. Policy enforcement belongs to the embedding host.
- `NativeBinding::into_documentation()` pairs the registered signature with the function's English `///` Markdown (handwritten resumable bindings use `native_documentation!`). Runnable `aside` code fences are extracted by `aside_compiler::documentation::examples` for validation.
- `NativeContract::external()` feeds source analysis (`aside-compiler` / `aside-lsp`).
- `aside_host::lower()` emits bytecode native linkage and constant defaults.
- `aside_host::runtime_support()` resolves the host's admitted natives for `Vm::load`.

Pass the complete set of trusted `NativeContract` values to `runtime_support()` in any order. Extra host declarations are allowed. Every native in the program must resolve by symbol and ABI version, even if the script never calls it directly. Rebuild scripts against the installed host when the ABI changes.

Embedders constructing `RuntimeSupport` directly must supply exactly one `NativeSupport` per entry in `program.package().natives`, in `NativeId` order. Resolve parameter names, types and literal defaults from independent host declarations into the program's tables. Copying signatures from the program would bypass the host's trust boundary. The VM checks each slot against the program before execution.

The high-level compiler helpers derive native links from the verified seed. Hosts using `aside_compiler::lowering` directly should iterate `AnalyzedModule::external_bindings()` for each module, keep the executable references they supply and copy each binding's `target` into its `NativeLink`. Preserve that order and supply each target at most once. The compiler rejects duplicate or out-of-order targets at the offending source location. The target is a single `hir::ExternalTarget`, either a node or a symbol. Multiple distinct targets can refer to the same native.

### Editor integration and named types

- Parameters preserve registered names, literal defaults, and optional source type refinements (including read/write property types and constant-argument result refinements).
- `NamedType` registers nominal types (name, version, base types, callable/awaitable contracts) shared across analysis, bytecode lowering, and snapshot restoration fingerprints.
- Assemble extra globals in a local vector before publishing the API. For example, start with `let mut globals = aside_std::prelude().to_vec();`, append the extension's symbols and assign `api.globals = globals.into();`. Subsequent analysis shares that array.
- After building the declarations, call `Api::environment()` once. Use `environment.resolver(&aliases)` for project analysis and share its globals through `AnalysisOptions.hosts`. The environment indexes the complete visible members supplied by each `NamedType`. `ModuleResolver::has_closed_members` enables missing-member diagnostics on these types. Runtime registration and bytecode verification remain separate.
- `NamedType::registration()` derives a shared per-type method table (`HostTypeSupport::methods`) from bound member declarations. Property reads check own host fields first, then the shared method table; reading a method yields a GC/snapshot-traced `BoundNative`.

### Argument access in handlers

`Vm::host_provided_arguments` and `with_host_provided_arguments` borrow only explicitly supplied arguments in source order with their resolved parameter indices (omitting defaults and bound receivers, keeping explicit `null`), which native frames retain across continuations, GC, and snapshots.

Run the complete host integration example in [extension tests](../crates/aside-host/tests/extension/main.rs):

```sh
cargo test --locked -p aside-host --test extension
```

## State, values, and errors

Free functions annotated with `#[native]` must be synchronous, safe, and monomorphic, with identifier parameter patterns.
- `#[aside(name = "script_name")]` overrides the script-visible parameter name.
- `#[aside(default = ...)]` accepts literal `int`, `float`, `bool`, `string`, or `null`.
- `abi = N` defaults to `1`.
- Optional `#[aside(context)] context: &mut CallContext<'_, Host>` passes mutable host state, the VM, and the active `HostTicket` (excluded from the script signature).

```rust
use aside_host::{native, CallContext, Error};
use aside_host::aside_vm::bytecode::Effects;

struct Host { calls: usize }

#[native(symbol = "sample::decorate", effects = Effects::ALL,
         capabilities = ["sample.text"])]
fn decorate(
    #[aside(context)] context: &mut CallContext<'_, Host>,
    value: String,
    #[aside(default = "!")] suffix: String,
) -> Result<String, Error> {
    context.host.calls += 1;
    Ok(format!("{value}{suffix}"))
}
```

- Declare `effects` and `capabilities` whenever a function touches external state (default `Effects::ALLOCATE`).
- Returning `Result<T, E>` (where `E` converts from conversion/heap/VM errors via `From`) delegates fault wrapping or internal host failure handling to the host dispatcher.
- Built-in conversions cover `i64`, `f64`, `bool`, `String`, `Value`, `Option<T>` (exposed as `T | null`), `()` (returns `null`), and `&str` return values. Implement `FromValue` and `IntoValue` for custom owned Rust types.
- `String` copies UTF-8 into Rust-owned memory; `Value` copies a VM handle (register an explicit VM root to retain it past the call or across manual GC). Async or chunked operations use resumable natives over `NativeContract`, `HostTicket`, and `NativeFrame`.

### Variadic native declarations

`#[aside(rest)] values: Value` must be the final script parameter (no default, cannot be passed by name) and receives a fresh outer array of surplus positional arguments:

```rust
use aside_host::{native, aside_vm::Value};

#[native(symbol = "sample::collect")]
fn collect(#[aside(rest)] items: Value) -> Value {
    items
}
```

Read array elements via `Heap::sequence_len` and `Heap::sequence_get`. A `#[aside(context)]` parameter may follow `#[aside(rest)]`.

## Bind a receiver

- `VerifiedProgram::native_function(native)` returns the first callable `FunctionId` for that registration in the current program. It returns `None` for a missing or direct-call-only registration. Resolve IDs again when loading a different program.
- `Vm::bind_native(receiver, function)` creates an immutable callable bound to `receiver` as its required first parameter (resolved once from the admitted program's `FunctionId`). Supplying the receiver again at a call site raises a duplicate-argument error.
- `Vm::bind_callable(object, function)` makes an existing host object with properties directly callable via the same bound-method path.

Both paths run inside `NativeFrame`, preserving declared effects, wait permissions, GC roots, and snapshots. Reel exposes node methods (`add`, `remove`, `clear`) this way.

## Describe host properties

```rust
use aside_host::{Properties, PropertySchema};

#[derive(Properties)]
enum Field {
    #[aside(ty = Float, default = 0.0, animatable)]
    X,
    #[aside(ty = Bool, default = true)]
    Visible,
    #[aside(name = "id", ty = String, default = "stable", readonly)]
    Identity,
}
```

Declaration order defines `Field::index()` and `Field::PROPERTIES`. Defaults: `name` is lowercase variant name (use explicit `name` for multi-word names), `ty` is `Any`, and `default` is `null`.
- `Property::parameter()` exposes each field as a node constructor parameter.
- `Field::validate` checks an individual field; `validate = fn_name` supplies a custom `fn(&Heap, Value) -> Result<(), HeapError>`.
- `Field::validate_host` plugs into `HostPropertyValidator::new("sample.gauge", 1, Field::validate_host)`, passed to `Heap::alloc_host` (and `registry.register_validator(&VALIDATOR)` for snapshots) to enforce cross-field invariants before updates publish. Readonly writes are rejected prior to validation.
- `PropertySchema::documentation(index)` reads each variant's English `///` comment for editor hover.

### Observable properties

- `Heap::observe_host_properties(host, writable_count, readonly_count)` registers a writable observable prefix followed by read-only observable service outputs.
- Constructors resolve property references with `property_argument` and connect them with `bind_host_property`.
- Script/control writes use `write_host_property` (with `require_writable_property` for write-back controls); authoritative read-only service updates use `publish_host_property` or `publish_host_properties` (atomic batch validation preserving old values on rejection).
- For budgeted publication, retain the plan from `begin_host_publication()` in the native continuation. Call `heap.property_batch_required_work(plan)` to size the next slice. Supply the original `PropertyWrites` to `step_property_batch` and `commit_property_batch`.
- `retire_host` disconnects subscriptions and freezes surviving targets.

## Runnable host checks

```sh
cargo test --locked -p aside-host -p aside-host-macros
```
