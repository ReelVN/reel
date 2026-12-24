# Aside language and VM reference

[中文](aside-language.zh.md) · [Documentation](README.md) · [Engine architecture](engine-architecture.md) · [Rust host interface](aside-host.md) · [Aside creator guide](https://reelvn.com/en/docs/aside-basics)

## Contents

- [1. Scope and implementation](#1-scope-and-implementation)
- [2. Syntax and evaluation order](#2-syntax-and-evaluation-order)
- [3. Values, bindings, equality, and numbers](#3-values-bindings-equality-and-numbers)
- [4. Objects, collections, and keys](#4-objects-collections-and-keys)
- [5. Tuple value semantics](#5-tuple-value-semantics)
- [6. Unicode text and byte sequences](#6-unicode-text-and-byte-sequences)
- [7. Patterns and branches](#7-patterns-and-branches)
- [8. Functions, calls, and classes](#8-functions-calls-and-classes)
- [9. Modules, types, and reflection](#9-modules-types-and-reflection)
- [10. Trailing children and observable bindings](#10-trailing-children-and-observable-bindings)
- [11. Tasks, Awaitables, and cancellation](#11-tasks-awaitables-and-cancellation)
- [12. Iteration and generators](#12-iteration-and-generators)
- [13. Exceptions, exits, and resources](#13-exceptions-exits-and-resources)
- [14. VM and resumable host calls](#14-vm-and-resumable-host-calls)
- [15. Host ABI, properties, and standard library](#15-host-abi-properties-and-standard-library)
- [16. Budgets, collection, and sliced algorithms](#16-budgets-collection-and-sliced-algorithms)
- [17. Snapshots, restoration, and versions](#17-snapshots-restoration-and-versions)
- [18. Compilation packages, builds, and tools](#18-compilation-packages-builds-and-tools)
- [19. Bytecode and executor contracts](#19-bytecode-and-executor-contracts)
- [20. Fault records and lifetimes](#20-fault-records-and-lifetimes)
- [21. Host integration](#21-host-integration)

## 1. Scope and implementation

Aside is a dynamic embedded language implemented in Rust (`.aside` source files), independent of Reel's window, media, and stage crates. See [aside-compiler](../crates/aside-compiler/src/lib.rs) and [aside-vm](../crates/aside-vm/src/lib.rs).

Aside combines dynamic values and optional type annotations with functions, classes, modules, exceptions, collections, observable bindings, host waits, and snapshots. The script heap runs cooperatively on a single thread; threads exchange owned data and stable identities.

Parsing, semantic analysis, IR, bytecode, and the VM share one execution model:
- Hosts inject ambient names via the shared `AnalysisOptions.hosts` array (default empty), shadowed by author declarations, locals, and `use` imports.
- A `HostEnvironment` exposes the host's declared modules and complete visible members, call signatures and await results for registered types. The compiler and language server use the same queries. A missing member is an error for a closed type. A nominal comparison can reject unrelated types only when both are known to the host. Otherwise the runtime check remains authoritative.
- Host modules may declare compile-time scalar constants; when a normal `if` condition resolves statically from constants, literals, equality checks, and boolean operators, the compiler checks both branches and emits only the selected branch.
- File-backed project hosts resolve imports and prepare modules together, releasing each syntax tree once its projected module is retained.

## 2. Syntax and evaluation order

- **Functions & closures**: Ordinary functions use `fn` (may `await`); generators use `gen fn`. Closures use `|x| expr` or `|| { stmts }`. Bindings use `let` / `let mut`; imports use `use`.
- **Blocks & statements**: A block evaluates to its tail expression when it has no trailing semicolon, or `null` otherwise. `return`, `break`, `continue`, and `throw` require semicolons.
- **Trailing children**: With no ordinary arguments, `component { ... }` is equivalent to `component() { ... }` for named functions, local values, and member/index lookups. Control-flow headers (`if`, `while`, `for`, `match`) and `class` base expressions reserve outer braces for control flow (parenthesize an expression there to pass trailing children). Standalone trailing-children statements end on newline unless chained; other calls, bindings, and assignments end with semicolons.

A function can return its final expression. Here `add(2)` uses the default second argument and returns `3`.

```aside
fn add(a: int, b: int = 1) -> int { a + b }

fn main() -> int {
    let start = 2;
    add(start)
}
```

- **Lexical rules**: Source, identifiers, comments, and strings use UTF-8 (identifiers follow fixed Unicode XID plus `_`). Comments use `//` and nestable `/* ... */`. Strings support `\\`, `\"`, `\n`, `\r`, `\t`, `\0`, `\u{hex}`, raw `r"..."`, interpolated `f"...{expr}..."` (`{{`/`}}` escapes), and multiline `"""..."""`.
- **Containers & ambiguity**: Arrays use `[a, b]`, dictionaries use `{name: "Mio", [key]: value}` (with `{width, height}` shorthand and `{...base, k: v}` spread), and tuples use `(a, b)`. At statement position or right after closure parameters, `{name:`, `{name,`, `{"key":`, `{[expr]:`, and `{...` introduce object literals; in a closure, a leading spread followed by a semicolon at the outer brace level parses as a block. `|| {name: "Mio"}` returns an object; use `({})` for an empty object (`{}` is an empty block). `match` arms reserve outer braces for blocks; parenthesize union types in closure parameters (`|x: (A|null)| body`).
- **Control flow**: `if/else` (`else` required as expression), `while`, `for pattern in values`, `loop`, and labeled loops (`label: while ...`, `break label;`). Each `for` iteration creates fresh bindings. `a..b` (exclusive) and `a..=b` (inclusive) produce lazy integer `Range` iterators with step `1`.
- **Evaluation order**: Expressions evaluate once left-to-right. Assignments evaluate target container and key before the right-hand side. Chained assignment `a = b = value;` is a statement resolving targets left-to-right, evaluating `value` once, and writing inside-out. Effects executed before an error persist unless the host declares transaction semantics.
- **Doc comments**: Consecutive `///` lines above a declaration supply English Markdown documentation extracted for editor queries and executable `aside` doc-test checks; see [Host SDK](aside-host.md).

## 3. Values, bindings, equality, and numbers

- **Types**: `null`, `bool`, 64-bit signed `int`, 64-bit IEEE `float`, immutable UTF-8 `string`, `Bytes` (`.len()`, zero-based `bytes[i]` in `0..=255`), tuples, arrays, `dict` values, classes, instances, closures, weak references, and registered host values.
- **Mutability**: `let` fixes a binding while allowing mutation of the referenced object; `let mut` and `mut` parameters allow rebinding. Mutable captured bindings share one cell across closures; immutable captures may store by value. Reading an uninitialized name errors.

```aside
let state = {score: 0};
state.score = 1;
let mut count = 0;
let next = || { count += 1; count };
```

- **Equality**: Scalars compare by value; mutable objects, instances, and closures compare by identity; tuples compare recursively. Booleans are distinct from numbers. Mixed `int`/`float` comparisons are exact; `+0.0`, `-0.0`, and `0` compare equal; `NaN != NaN`.
- **Logic & narrowing**: Conditions, `!`, `&&`, and `||` require `bool`. `&&`, `||`, and `??` short-circuit; optional chaining (`?.`, `?[...]`, `?(...)`) short-circuits on `null` up to enclosing parentheses. `is`, `== null`, and `!= null` narrow un-rebindable locals and parameters across branches, `&&`/`||` operands, and closures inside that branch.
- **Arithmetic & bitwise**: Integer `+`, `-`, `*`, negation, and `/` error on overflow (including `MIN / -1`); `/` truncates toward zero and `%` gives the truncating remainder. Mixed arithmetic promotes to `float`; division by zero errors. `+` accepts two numbers or two strings. Bitwise ops (`<<`, arithmetic `>>`, `&`, `^`, `|`) operate on 64-bit two's complement integers with shift counts in `0..=63`.
- **Precedence** (tightest to loosest): postfix (`.`, `[]`, `()`), prefix (`await`, `!`, `~`, `+`, `-`), `* / %`, `+ -`, `<< >>`, `&`, `^`, `|`, comparisons & `is`, `== !=`, `&&`, `||`, `??`, `.. / ..=`, assignment (`??` and assignment associate right; chained comparisons/ranges require parentheses).
- **Contracts & host types**: Tuple and union contracts validate element lengths/types and alternatives within bounded stack/work budgets atomically. Nominal host types participate in annotations and `is` (checking the type and declared bases). `Binding` (`bind`/`derive`) retains read/write permissions; `value_of(input)` reads a `Binding` or returns ordinary values unchanged.
- **Standard library**: Hosts may install math, formatting, random, time, and curve utilities from [aside-std](../crates/aside-std/src/lib.rs).

## 4. Objects, collections, and keys

Container literals (`[...]`, `(...)`, `{...}`) evaluate elements, keys and values once from left to right. A repeated dictionary key keeps its first position and takes the last value.

- **`array`**: Mutable ordered sequence (`len`, `append`, `extend`, `insert`, `remove`, `pop`, `clear`, `slice`, `find`, `contains`, `first_where`, `index_where`, `any`, `all`, `count`, `map`, `filter`, `reverse`, `top`, `swap`, stable `sort`). `array<T>` enforces its element contract on construction and all writes (including through `array`/`any` aliases); `[...items]`, `slice`, and `filter` propagate or copy contracts as specified.
- **`dict`** is a mutable, insertion-ordered mapping. A field such as `d.name` reads the string key `d["name"]`. Own keys take precedence over built-in methods. Structural records such as `{x: int, opt?: string}` describe fields on a `dict`. Methods include `has_own`, `get(key, default: null)`, `get_or_insert_with(key, factory)`, `remove`, `keys`, `values`, `entries`, and `clear`. Single-key lookups check the structural version across slices. Bulk copies and spreads check the full content version.
- **Hashable keys**: `null`, `bool`, `int`, non-NaN `float`, `string`, `Bytes`, and recursively hashable tuples (equal numeric keys hash identically); unhashable keys raise an error naming the offending path.
- **Shared rules**:
  - `slice(range)` on arrays and tuples uses nonnegative in-bounds indices and shares element references.
  - Bulk edits (`insert`, `remove`, `resize`, `reverse`, `extend`, `clear`, `sort`) prepare a private copy under VM budget and commit atomically (`ConcurrentModification` on concurrent source writes).
  - `map` and `filter` run callbacks in `NoWait` across budget slices into a new `array`, reporting `ConcurrentModification` if the source changes mid-iteration.
  - Exact signatures and `///` docs live in [builtin_methods.rs](../crates/aside-vm/src/builtin_methods.rs).

## 5. Tuple value semantics

`(a, b)` is a 2-tuple, `(a,)` is a 1-tuple, `()` is the empty tuple (distinct from `null`), and `(a)` is grouping. Tuples are shallowly immutable sequences sharing inner references, supporting `[i]`, `.len()`, `.slice(range)`, `find`/`contains`/`first_where`/`index_where`/`any`/`all`/`count`, iteration, destructuring (`let (a, b) = pair`), and positional spread (`f(...pair)`). Structural annotations like `(int, string)` check exact arity and element types.

## 6. Unicode text and byte sequences

A `string` holds immutable UTF-8 text. Comparison and search use the original sequence without Unicode normalization. `Bytes` holds arbitrary binary data. The compiler and editor preserve `Bytes` in host parameter and return types.

| Operation | Unit and boundaries |
| --- | --- |
| `byte_len`, `slice_bytes` | Count UTF-8 bytes. Both slice endpoints must fall on Unicode scalar boundaries. |
| `scalar_count`, `slice_scalars` | Count Unicode scalars. A single visible character can contain several scalars. |
| String `find` | Return the zero-based scalar index of the first match, or `null` if there is no match. |
| `bytes.len()`, `bytes[i]` | Count bytes. Indexing starts at zero and returns an integer in `0..=255`. |

A string slice outside the input or through a UTF-8 scalar raises `OutOfBounds`. `split` preserves empty fields and splits at scalar boundaries when the separator is empty. Search, split, replace, and join run in bounded VM slices. See [builtin_methods.rs](../crates/aside-vm/src/builtin_methods.rs) for the full method reference.

## 7. Patterns and branches

- `match` evaluates its input once and tests arms in source order (`_`, literals, names, `(a, b)`, `{field, ..}`, `pattern is Type`, `left | right`, and `if guard` in `NoWait`); `if let` uses the same matcher.
- Module-level `enum` (`pub enum`) declares finite variants with optional named/typed payloads (`Menu.Back`, `Menu.Load(slot: int)`). Matching a known enum requires unguarded exhaustiveness. Variant persistence keys use qualified module, enum, and variant names plus named payload fields.
- Destructuring (`let (a, b) = ...`, `let {x, y} = ...`, and `for` bindings) validates shape and reads fields before binding.

## 8. Functions, calls, and classes

- **Arguments and spreads** use positional arguments before named arguments. A single trailing dictionary spread can supply named arguments directly when its identifier keys are unique, do not collide with other arguments or a children block, and fit any known signature. Other spreads capture entries shallowly at their source position. Values are evaluated in order before binding, and binding failures caused by a spread remain catchable. Defaults run per call in parameter order in `NoWait`, can read earlier parameters and cannot return from the caller. `fn f(a, ...rest)` packs extra positional arguments into a fresh array.
- **Local functions**: Block-local `fn` bindings support mutual recursion before body execution.
- **Classes**: `class Child: Parent { ... }` or anonymous `class { ... }` support single acyclic inheritance, `let` / `let mut` fields, `fn init(self, ...)` constructors (`super.init(...)` at most once), `super.method`, `static` members, and string member indexing (`obj[name]`). Instances track `Constructing`, `Ready`, and `Failed` states. Reading a method produces a bound closure retaining the receiver.

## 9. Modules, types, and reflection

- **Imports**: Support groups (`use a::{b, c}`), namespaces (`use ui::dialogue`), globs (`use a::*`, shadowing disallowed), aliases (`as`), and re-exports (`pub use`). Module initialization runs in topological SCC order in `NoWait`, reporting `ModuleInitializationCycle` on uninitialized circular reads.
- A host resolves each module candidate by replacing the longest matching path prefix once. `use a::{b}` requests only the export `b` of `a`. `use a::b::*` requests only the module `a::b`. An ungrouped `use a::b` checks both candidates and reports an ambiguity if both exist. The local binding keeps its source name unless renamed with `as`. Re-exports and namespace member access preserve the resolved identity.
- **Annotations**: Support `any`, primitives, classes, registered host types, unions (`T | null`), tuples, function types (`fn(T, U) -> R`), structural records (`{x: int, opt?: string}`), `type` aliases, and string-literal unions (`"back" | "title"`). Direct lambdas infer parameter and return types from single expected callable contexts.
- **Static checks**: Closed member contracts are checked on arrays, tuples, strings, classes, and closed host types (`dict` and `any` resolve at runtime). Effect restrictions (`NoWait`, `Init`, `Derived`) and invalid `await` sites are diagnosed at call sites.

## 10. Trailing children and observable bindings

A trailing `{ ... }` block supplies an eagerly evaluated `children` array argument. Standalone expression statements yielding a host child value (skipping `null`) and `...items;` spreads append in lexical order inside control-flow blocks within the local collector scope. Constructors marked `must_use_result` warn on discarded values (`ASS016`).

```aside
fn panel(title, children = []) {
    column(gap: 12) {
        text(title);
        ...children;
    }
}
```

- `bind(target.prop)` creates a readable/writable `PropertyRef` to an observable model or host property; `unbind(ref)` detaches and returns its current value. Observable dictionaries keep stable field identity in insertion order across edits.
- Supplying `scale` or `offset` to `bind` creates a read-only numeric reference. The coefficients are evaluated once. Each read yields the source multiplied by the scale plus the offset as a finite float. The VM validates all connected results before publishing a write.
- `derive(|| expr)` creates a read-only `DerivedBinding` that lazily tracks observable reads in a `NoWait`, side-effect-free context (`DerivedSafe` natives only), recomputing when upstream versions change and settling nested derivations within the same batch before host projection. Cycles, invalid bindings, and retired sources raise errors.

## 11. Tasks, Awaitables, and cancellation

- Ordinary functions run on resumable `Task` stacks and may `await` any host `Awaitable` (`NotAwaitable` otherwise). Even when the result is ready, `await` yields across a scheduling boundary. Completions arrive in registration order. A producer fault at `await` links both call stacks through `AwaitedFault`.
- Hosts bind Awaitables to single-parameter `WAIT` natives. Hard cancellation skips script `finally` blocks in the cancelled frames. The host releases owned resources and must tolerate repeated cleanup requests.
- A host can end just the inner frames of a callback. `Vm::finish_host_callback` resumes the native continuation with the supplied value. `Vm::cancel_host_callback` reports cancellation to the native continuation. The host decides how the enclosing call handles that cancellation.

## 12. Iteration and generators

`for` iterates arrays, tuples, integer ranges, and generators, optionally binding indices (`for index, item in values`).

`gen fn` returns a generator whose body starts on the first `next()` call, returning `(false, yielded)` until completion `(true, final_value)` and `(true, null)` thereafter. `close()` runs entered `finally` blocks and closes the generator. Generators execute in `NoWait` under the caller's budget and trace state across GC and snapshots.

## 13. Exceptions, exits, and resources

- `try { ... } catch err { ... } finally { ... }` runs `finally` on normal exit, `return`, `break`, `continue`, or exception. `finally` runs in `NoWait` and cannot `return` or branch out; a fault in `finally` replaces the pending exit while chaining the prior exit as its cause.
- `throw;` rethrows the active catch envelope preserving original stack and identity; `throw value;` creates a new fault linked to the active catch. GC runs no script finalizers; external resources use explicit owners and idempotent close handles. Hosts may end an active callback region cleanly via `finish_host_callback`.
- Parameter defaults, module initialization, constructors, `derive`, `finally`, and trailing `children` blocks prohibit waiting. These `NoWait` restrictions still allow the VM to yield at a slice budget limit.

## 14. VM and resumable host calls

`Value` is a 16-byte tagged representation keeping 64-bit `int`, `float`, and generational object handles inline.

`Vm::run_slice` advances within slice work, allocation, and deadline budgets and returns `Returned`, `BudgetYield`, `HostCall`, `Waiting`, `Fault`, or `ResourceBlocked`. Metering checks slice limits at control-flow back-edges, calls, allocations, and large bulk operations rather than micro-slicing individual scalar steps or call setup. `ResourceBlocked::progressed` records whether the task completed an earlier step in this slice. The host decides whether to reclaim memory or cancel the task.

A `HostCall` gives the host a `HostTicket` to pass to `Vm::respond` with one of the following responses.

- `Ready(value)` — publish return value immediately.
- `Pending(wait)` — suspend the task stack until external completion.
- `CallScript` — run a script callback on the same task with inherited effect and wait restrictions. The native continuation receives `NativeInput::CallbackReturned`, `NativeInput::CallbackFault`, or `NativeInput::CallbackCancelled`.
- `Continue` — save the native continuation and resume it with `NativeInput::Continue`.
- `Error` / `ForwardFault` — raise or propagate a fault.

An issued ticket lets a host borrow the frame's rooted arguments while using the heap. Bound arguments include defaults. The supplied-argument view preserves explicit nulls and omits defaults and the bound receiver. Both borrows end before the host responds or resumes execution.

Trusted pure natives may register as read-only leaf computations executing inside VM slices, and standard zero-argument derivations may commit synchronously at frame boundaries under the same budget accounting.

## 15. Host ABI, properties, and standard library

Native parameter order is part of the host ABI. When it changes, the host updates the native's ABI version and authors recompile their scripts with the matching host. Named arguments bind to the current declaration.

Hosts integrate through registered natives, observable properties, nominal types, and `Awaitable` contracts; see [Host SDK](aside-host.md) for Rust macros (`#[native]`, `#[aside(rest)]`, `#[aside(context)]`, `#[derive(Properties)]`), `bind_native`/`bind_callable`, and `HostPropertyValidator`.

- `HostPropertyValidator` validates proposed updates synchronously before commit; validation failures become catchable language errors while keeping prior values intact. Accessing a retired host object raises `InvalidState`.
- Hosts can query the cost of a property batch's next step using the rooted plan alone. Preparation can span multiple slices. A commit publishes all validated changes together.
- For VM snapshots, register host property validators with `SnapshotRegistry`. The snapshot identifies each validator by its declared name and version. Restoration requires a matching registration. Standard libraries live in [aside-std](../crates/aside-std/src/lib.rs).

## 16. Budgets, collection, and sliced algorithms

The compiler shares its remaining memory budget with the bytecode verifier. If this tighter ceiling stops verification, lowering reports `Limit`. A quota set explicitly on the bytecode package still reports `Bytecode`.

Execution budgets enforce coarse slice limits (fuel on back-edges and calls, allocation caps, and deadlines) while long operations (string ops, sorting, container bulk edits, spreads) execute in bounded slices and check `ConcurrentModification` before atomic commit.

The heap uses an incremental tri-color mark-and-sweep collector over compact typed objects (with flat instance fields, hash-table insertion-ordered dictionaries, and cold side-tables for host/reactive metadata), explicit root handles, and per-task call stacks. Hosts configure `VmLimits` (`HeapLimits`, `max_tasks`, stack capacities).

## 17. Snapshots, restoration, and versions

Aside supports two persistence boundaries:
1. **Logical cross-version resumption (`std::resume`)**: `std::resume::root`, `state`, `flow`, and `point` emit a version-1 `ResumeTable` mapping stable flow/point/state keys to current code, verified against the immutable program so hosts can reconnect live state across code updates. The capture cursor transfers the stable keys to the saved `ContinuationDescriptor`. Resolving that descriptor produces a `VerifiedResumePlan` whose frame indices are valid only for the verified program.
2. **Exact VM execution snapshots (format v3)** capture each task slot once, including task identity, ownership, pending waits and cancellation progress. Capture preserves frames, cells, strongly reachable objects and weak references to those objects within work and byte budgets. Restore requires matching code, ABI, `VmLimits::max_continuation_values` and `VmLimits::max_arguments`. These two limits determine the positions of callback arguments and fault roots. Other limits apply independently to the restored VM. Restore validates callback boundaries and assigns a fresh `SessionEpoch`. The VM rejects v1 and v2 snapshots. This format change leaves ASB, `REELCHK2` story saves and the logical `ResumeTable` unchanged.

Immutable string constants (`Utf8` or externalized `Text{offset, len}` via `VerifiedProgram::bind_text_pool`) and verified code share read-only memory across sessions under per-VM capacity accounting.

## 18. Compilation packages, builds, and tools

`aside-compiler` lowers multi-file projects into versioned bytecode packages containing format/language/ABI versions, constants, symbols, modules, functions, source maps, and capabilities, verifying all indices, jumps, registers, regions, signatures, defaults, and capabilities before admission.

Flat expression and postfix chains use explicit worklists and bounded recursion limits. The lossless syntax tree (`aside-syntax`) drives the formatter and `aside-lsp`.

- The compiler and editor share semantic analysis. Only strict analysis that finishes within budget and without diagnostics can supply modules for lowering. The editor can still query partial facts after an error. Its project input borrows the lossless parse of each buffer, which also determines the source byte count.
- The formatter uses four-space indentation and a target width of 100 columns. A trailing comma in a multiline array keeps one item per line.
- `aside-lsp` provides diagnostics, semantic tokens, hover, completion, signature help, outline, quick fixes, go-to-definition, and find-references over unsaved buffers.
- Compiler diagnostics use stable codes and UTF-8 byte ranges. An unknown named argument points to its name. A type mismatch points to the supplied value. The editor can suggest a spelling correction when a single unused parameter matches unambiguously.

## 19. Bytecode and executor contracts

Native registrations and callable functions have distinct, program-local IDs. A registration can be called directly without a function entry. The verified program indexes the first function referring to each registration in function-table order.

The host may register more natives than a program declares. For each program, `aside_host::runtime_support` resolves every declared symbol and ABI version against those trusted contracts, including entries used only by implicit methods. The resulting `RuntimeSupport.natives` has exactly one entry per program registration in `NativeId` order. The VM independently checks each entry's identity, signature and required capabilities before execution.

Wire encoding and instruction formats are specified in [Aside bytecode format](../crates/aside-vm/src/bytecode/FORMAT.md). Key compiler/executor contracts:
- **Parameter defaults & captures**: Parameters read by later defaults or mutable captures share cells/upvalues; ordinary locals and constant defaults stay directly in stack registers without per-slot heap allocation.
- **Contiguous per-task call stacks**: Active frames share contiguous register storage per task without multi-window free-span allocation or per-register stack write barriers; GC traces active task stacks directly.
- **Effective context accumulation**: Function contexts (`Ordinary`, `NoWait`, `Init`, `Derived`) narrow monotonically down call chains and across `CallScript` boundaries.
- **Spreads & evaluation order**: Arguments and container spreads shallow-capture at source position before signature binding; `finally` regions prohibit jumps in/out and run in `NoWait`.

## 20. Fault records and lifetimes

Runtime faults create traced `ErrorEnvelope` graphs (`FaultInfo` via `std::core::error_info()`, [core.rs](../crates/aside-std/src/core.rs)) preserving thrown value, stable error code, origin, chunked stack frames, and typed causes (`CaughtFault`, `ExplicitCause`, `AwaitedFault`, `ReplacedExit`).

Stack capture runs resumably (`FaultBuild`) under the task budget; if hard capacity blocks fault construction, `run_slice` returns `ResourceBlocked` while keeping execution state intact so the host can reclaim memory or cancel. Native frames keep bounded fault slots across callbacks, and `Vm::respond_language_error` attaches structured details to `core.Error`. Fault graphs, deliveries, and active catch records persist across snapshots.

## 21. Host integration

Hosts integrate through registered functions, observable properties, and `Awaitable` handles under [Host SDK](aside-host.md), supplying platform resources and main loops independently of Aside. For Reel's stage, dialogue, media, and checkpoint contracts, see [Engine architecture](engine-architecture.md).

Both `object.method` and `object["method"]` check the object's own fields before looking up a shared, read-only host method. Reading a method as a value binds its receiver. Keep that value when a callback needs the same identity. The VM caches bindings weakly, so a later lookup can return a different callable after eviction or snapshot restore. A retained binding keeps its receiver reachable, but the host can still retire the underlying resource.

## References

- [slotmap key contract](https://docs.rs/slotmap/1.1.1/slotmap/struct.KeyData.html)
- [Incremental collection reference](https://github.com/kyren/gc-arena)
