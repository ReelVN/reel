# Aside language and VM reference

[中文](aside-language.zh.md) · [Documentation](README.md) · [Engine architecture](engine-architecture.md) · [Rust host interface](aside-host.md) · [Aside creator guide](https://reelvn.com/en/docs/aside-basics)

Aside is a dynamic embedded scripting language implemented in safe Rust (`#![forbid(unsafe_code)]`), independent of Reel's windowing, GPU, and media crates.

## 1. Syntax and evaluation

- **Functions & closures**: `fn` declares ordinary (awaitable) functions; `gen fn` declares generators; `|x| expr` and `|| { ... }` create closures. Blocks evaluate to their final expression (or `null` with a trailing `;`).
- **Bindings & imports**: `let` / `let mut` declare locals (`let` fixes the binding, and the object remains mutable unless the host marks the collection read-only); `use` imports module items, namespaces, globs, or aliases.
- **Trailing children**: `widget(props) { child1; ...list; }` supplies an eagerly evaluated `children` array argument, allowing UI trees and control flow to compose naturally.
- **Control flow**: `if`/`else`, `while`, `while let`, `for pattern in values`, `loop`, labeled `break`/`continue`, `match` / `if let` (exhaustive on known `enum`s), and lazy integer ranges `a..b` / `a..=b`. An `if` used as a value requires a final `else`. After a standalone `if` without a final `else`, a new line starting with `[` or `(` begins a separate expression.
- **Evaluation order**: Strictly left-to-right; assignments evaluate container and key before RHS. `&&`, `||`, `??`, and optional chaining (`?.`, `?[...]`, `?(...)`) short-circuit.
- **Strings & comments**: UTF-8 strings with escapes, raw `r"..."`, interpolated `f"...{expr}..."`, and multiline `"""..."""`. `//` and nestable `/* ... */` comments; `///` doc comments feed editor hover and doc-tests.

## 2. Values, types, and collections

- **Primitives**: `null`, `bool`, 64-bit signed `int` (overflow/div-by-zero errors; mixed `int`/`float` promotes to `float`), 64-bit IEEE `float`, immutable UTF-8 `string`, and `bytes`.
- **Type names** use lower case. Multiword names include `text_buffer` and `byte_buffer`. Use `future` for an asynchronous result, `binding` for an observable reference and `dict` for a dictionary.
- **Collections**:
  - `array` (`array<T>`): mutable O(1) indexed sequence with slice, search, `map`, `filter`, and stable `sort`. Array literals evaluate and append each element from left to right. A failed element check stops evaluation before the next element.
  - `dict`: mutable insertion-ordered hash map (`d.name` accesses `d["name"]`; own keys precede built-in methods). Scalars, strings, bytes and hashable tuples can be keys. Integer `1` and string `"1"` are distinct keys. A later assignment or spread replaces the value at the first insertion position. Large literal-key dictionaries can be built incrementally within the same register limit.
  - `tuple`: immutable value-compared sequence (`()`, `(a,)`, `(a, b)`).
- **Equality**: Scalars and tuples compare by value (`0 == -0.0 == 0.0`, `NaN != NaN`); mutable objects, instances, and closures compare by identity.
- **Optional types**: Gradual annotations (`any`, primitives, unions `T | null`, string-literal unions, tuples, records `{x: int, opt?: string}`, `fn(...) -> R`, `enum`, classes, and registered host types) with branch narrowing on `is` and `== null`.

## 3. Functions, classes, and modules

- **Calls** follow source order for argument expressions and spreads (`...items`, `...dict`). Positional arguments precede named arguments. Statically resolved named arguments go directly to their parameter slots. Missing script arguments evaluate their defaults in declaration order at function entry, before a generator returns to its caller. An explicit `null` is a supplied value.
- **Classes**: Single acyclic inheritance (`class Child: Parent`), `let` / `let mut` fields, `init(self, ...)`, `super`, and `static` members. Reading a method binds its receiver.
- **Modules**: Static imports resolved in topological SCC order during module initialization (`NoWait`).

## 4. Reactivity, tasks, generators, and exceptions

- **Reactivity**: Assigning a frozen collection to an observable field preserves the collection and its read-only status. Replacing the field remains observable. `bind(target.prop)` creates a live `PropertyRef` (optional read-only `scale`/`offset`); `derive(|| expr)` tracks observable reads lazily in a side-effect-free `NoWait` context. Reads belong to the current task’s innermost evaluation. Interleaved tasks can evaluate different outputs independently. A scheduled refresh owns its output from dispatch. Dependent reads can see that it is pending. Re-entering that output is a cycle. Detaching its last consumer discards pending results, even before the callback starts. Each successful evaluation replaces the previous set of source fields. A failed or cancelled evaluation leaves it intact. Writing the same value does not queue a refresh. A successful script write stops the tween that owns the property, even if the value stays the same. A rejected write leaves the tween running.
- **Tasks & `await`**: Ordinary functions run on resumable task stacks and `await` host `Awaitable`s. `NoWait` contexts (defaults, module init, constructors, `derive`, `finally`, trailing children) forbid waiting.
- **Generators**: `gen fn` yields `(false, value)` on `next()`, finishes with `(true, result)`, and runs entered `finally` blocks on `close()`.
- **Exceptions**: `try` / `catch err` / `finally`, `throw value;`, and `throw;` rethrow, producing structured `FaultInfo` with causal chains and source spans.

## 5. VM execution model

Aside executes verified register bytecode in an interpreter. It has no JIT. Version 1 bytecode (B01) uses a 32-bit instruction word with a single optional `ExtraArg`. Each function may use up to 255 registers. The compiler reports overflow at the source location. The VM is independent of Reel. Story persistence belongs to the embedding engine. Chapter entry points use ordinary functions. Integer immediates and direct range loops preserve normal arithmetic, overflow and endpoint rules. Field and call caches are local to a VM and may only reuse lookup results. Calls evaluate the target and arguments in source order.

- **Values & heap** use contiguous storage for arrays, ordered dictionary entries and owned byte buffers. Heap limits include allocated capacity and dictionary indices. Removing array elements returns quota when the allocation is released. A failed growth leaves the contents unchanged. Each NaN-boxed `Value` occupies 8 bytes. One canonical NaN is distinct from every tag. Signed 48-bit integers are immediate. Larger integers use a traced, fallible box and keep the same signed 64-bit arithmetic, comparison and dictionary semantics. A heap slot occupies at most 48 bytes including its generation. Metadata is allocated on demand. Arrays own a vector. A dictionary indexes ordered key–value pairs. An instance holds a reference to its class layout and a fixed field slice shared by inherited and local fields. Observable writes use the same field offsets.
- **Host boundary.** Raw values belong to their originating heap. Use `Heap::int` and `Heap::as_int` for arbitrary integers. A local reference pairs a 32-bit slot with a 16-bit generation. The last generation retires on release. Export object identities with `RootHandle`, checked on import against the heap and session. Retain live values with a root token. A random stream owns its native 64-bit state.
- **Stacks and captures.** Each task owns one `Vec<Value>` stack for script registers, native arguments and continuations. A closure stores a function index followed by its captures. The verified program owns the module and code version. Captures hold values or shared cells. A captured local stays in its owning task’s stack until its block closes, its slot is rebound or its frame exits. Generators keep captured cells on the heap throughout. `VmLimits::max_stack_values` limits the number of live stack slots per task. Stack capacity is separate from heap payload charges.
- **Bytecode and collection.** B01 groups the instruction words and local descriptors of each function in one block. The directory retains function signatures, class definitions and references across functions. `VerifiedProgram::decode` verifies complete B01 images. `VerifiedProgram::decode_directory` admits a directory and verifies each block on demand. Each VM keeps active frames pinned in a byte-bounded LRU (64 MiB on desktop, 6 MiB on Vita). Positional call sites share equal descriptors within the function. `VerifiedProgram::stats().owned_capacity_bytes` includes shared program storage, derived data and the bound text page cache once. The VM reports function cache usage separately. Release builds read UTF-8 dialogue from a raw external pool through a 128 KiB page cache. The VM owns each loaded string until collection. Native parameter defaults stay inline for signature matching. Both the offset and length of each text reference are unsigned 32-bit byte counts. Loop bindings start uninitialized on each iteration. Only blocks with captured cells need to close them. Before `await`, dead slots receive `null` so they cannot retain objects during a wait. Heap writes and incoming host values have barriers. Stack writes do not. The collector scans execution state, task stacks, open captures and pending results by stable task slot. During the final mark pass a slice spends its work budget on the remaining roots and edges before resuming script execution. Only a GC step can advance to weak processing.
- **Scheduling.** A task is `Running`, `HostCall`, `Waiting`, `Fault` or `Done`. `Vm::run_slice` meters instructions, work and allocation. Calls, loop backedges, allocations, long straight-line code and bulk operations all consume fuel. A budget or resource stop preserves the task’s state and any unfinished operation. The host can supply a monotonic deadline. Clock checks occur in batches, so the deadline is soft. A slice reports `Returned`, `BudgetYield`, `HostCall`, `Waiting`, `Fault` or `ResourceBlocked`. A denied operation can report the grant required for a retry. A rejected lookup leaves its instruction pending. When a committed step reveals extra traversal work, the same task accounts for any remainder before its next step. Each slice stays within its work grant.
- **Release.** Sweep releases a contiguous payload as a unit. It remains charged when `GcBudget.bytes` is insufficient. Hosts collecting to completion can call `Heap::gc_budget()` before each step to cover the next pending payload when it exceeds the default 16 KiB.

Only verified, read-only parameters can share the caller’s stack suffix. Arguments must be positional, in order and require no spread or conversion. An open cell addresses its task and stack offset. Returning, unwinding or cancelling closes it over the last value.

## 6. Host integration

Hosts register native functions, observable properties, nominal types, and `Awaitable`s via [aside-host](aside-host.md) (`#[native]`, `#[derive(Properties)]`). `HostCall` hands a `HostTicket` to the host, which responds with `Ready`, `Pending`, `CallScript`, `Continue`, or `Error`. Pure leaf natives execute inline inside VM slices. Scheduled and read-triggered observers resume through the same native callback and commit their result through `Vm::respond_derive` for the standard `derive` function.

`NativeBinding` carries the handler, ABI contract, source signature, documentation and host replay policy. `#[native]` defaults to `ReplayPolicy::Pure`. The host selects and applies the policy independently of bytecode and VM scheduling.

Window changes are live host operations. They cannot run as recorded chapter actions. Keep presentation-only timers that vary with skip mode out of the foreground event stream.

Compilation, semantic analysis, formatting, and `aside-lsp` share one lossless syntax tree (`aside-syntax`) and project model. Bytecode wire details live in [Aside bytecode format](../crates/aside-vm/src/bytecode/FORMAT.md).
