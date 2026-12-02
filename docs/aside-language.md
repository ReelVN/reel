# Aside language and VM reference

[中文](aside-language.zh.md) · [Documentation](README.md) · [Engine architecture](engine-architecture.md) · [Rust host interface](aside-host.md) · [Aside creator guide](https://reelvn.com/en/docs/aside-basics)

## Contents

- [1. Scope and implementation](#1-scope-and-implementation)
- [2. Syntax and evaluation order](#2-syntax-and-evaluation-order)
- [3. Values, bindings, equality, and numbers](#3-values-bindings-equality-and-numbers)
- [4. Objects, collections, and keys](#4-objects-collections-and-keys)
- [5. Tuple value semantics](#5-tuple-value-semantics)
- [6. Unicode text and mutable buffers](#6-unicode-text-and-mutable-buffers)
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

Aside is a dynamic embedded language implemented in Rust. Reel is its first host. The language, compiler, and VM are independent of windows, media, and stage implementations; source files use the `.aside` extension. See [aside-compiler](../crates/aside-compiler/src/lib.rs) and [aside-vm](../crates/aside-vm/src/lib.rs) for entry points, and [Quirrel fixtures](../crates/aside-compiler/tests/fixtures/quirrel/README.md) for retained language regression inputs.

Aside uses dynamic values with optional type annotations and provides functions, classes, modules, exceptions, collections, observable bindings, host waits, and execution snapshots. The script heap runs cooperatively on one thread; threads exchange owned data and stable identities.

Parsing, semantic analysis, IR, bytecode encoding/decoding, and the VM share one execution model. A host can inject ambient names through `AnalysisOptions.hosts` (defaulting to empty), with author declarations, locals, and explicit `use` imports taking precedence. Host modules may declare compile-time scalar constants; when a normal `if` condition resolves statically from constants, literals, equality checks, and boolean operators, the compiler emits only the selected branch after checking both sides.

File-backed project hosts can discover imports and prepare modules for analysis together. The compiler retains the source identity and projected module, releasing the syntax tree before the host proceeds to the next source file.

## 2. Syntax and evaluation order

With no ordinary arguments, `component { ... }` is equivalent to `component() { ... }` for named functions, local function values, and member/index lookups. Control-flow headers (`if`, `while`, `for`, `match`) and `class` base expressions reserve outer braces for control flow; parenthesize an expression there to include a trailing children block. A standalone trailing-children call statement may omit its semicolon, ending on newline unless chained; other calls, bindings, and assignments end with semicolons.

Ordinary functions use `fn` and generators use `gen fn`. Ordinary functions may `await`. Bindings use `let` and `let mut`, closures use `|x| expr` or `|| { stmts }`, and imports use `use`. A block evaluates to its tail expression if it has no trailing semicolon, or `null` otherwise. `return`, `break`, `continue`, and `throw` require semicolons.

```aside
use host::character;

fn add(a: int, b: int = 1) -> int { a + b }

fn main() {
    let mio = character("Mio");
    mio("Hello.");
}
```

Identifiers, source, comments, and text use UTF-8 following fixed Unicode XID rules plus `_`. Comments use `//` or nestable `/* ... */`. Strings support `\`, `\"`, `\n`, `\r`, `\t`, `\0`, `\u{hex}`, raw `r"..."`, interpolated `f"...{expr}..."` (with `{{`/`}}` escapes), and multiline `"""..."""`. Arrays use `[a, b]`, tables use `{name: "Mio", [key]: value}` (with `{width, height}` shorthand and `{...base, k: v}` spread), and tuples use `(a, b)`.

At statement position inside a block or immediately after closure parameters, `{name:`, `{name,`, `{"key":`, `{[expr]:`, and `{...` can introduce object literals. In a closure, a leading spread followed by a semicolon at the outer brace level belongs to a block. For example, `|| {name: "Mio"}` returns an object. Use `({})` to return an empty object, since `{}` is an empty block. `match` arms reserve their outer braces for blocks. Parenthesize union types inside closure parameters (`|x: (A|null)| body`).

Control flow includes `if/else` (`else` required when used as an expression), `while`, `for pattern in values`, `loop`, and labeled loops (`label: while ...`, `break label;`). Each `for` iteration creates fresh bindings. `a..b` (exclusive) and `a..=b` (inclusive) produce lazy integer `Range` iterators with step 1.

Expressions evaluate once left-to-right. Assignment saves the target container and key before evaluating the right-hand side. Chained assignment `a = b = value;` is a statement resolving targets left-to-right, evaluating `value` once, and writing inside-out; assignment cannot appear in value position. Effects already executed before an error persist unless a host declares transaction semantics.

Consecutive `///` lines above a declaration supply English Markdown documentation extracted losslessly for editor queries and executable `aside` doc-test validation. See [Host SDK](aside-host.md).

## 3. Values, bindings, equality, and numbers

Values include `null`, `bool`, 64-bit signed `int`, 64-bit IEEE `float`, immutable UTF-8 `string`, `Bytes`, tuples, arrays, tables, classes, instances, closures, weak references, and registered host values. `Bytes` provides `.len()` and zero-based byte indexing `bytes[i]` returning `0..=255` (`OutOfBounds` if invalid).

`let` fixes a binding while allowing mutation of the referenced object; `let mut` and `mut` parameters allow rebinding. Mutable captured bindings share a single cell across closures; immutable captures may store by value. Reading an uninitialized name is an error.

```aside
let state = {score: 0};
state.score = 1;
let mut count = 0;
let next = || { count += 1; count };
```

Scalars compare by value; mutable objects, instances, and closures compare by identity; tuples compare recursively. Booleans compare separately from numbers. Mixed `int`/`float` comparisons are exact without rounding large integers; `+0.0`, `-0.0`, and `0` compare equal; `NaN != NaN`.

Conditions, `!`, `&&`, and `||` accept only `bool`. `&&`, `||`, and `??` short-circuit. Optional chaining (`?.`, `?[...]`, `?(...)`) short-circuits on `null` and stops propagation at enclosing parentheses. `is`, `== null`, and `!= null` narrow un-rebindable locals and parameters across branches, `&&`/`||` operands, and closures created in that branch.

Integer `+`, `-`, `*`, negation, and `/` error on overflow (including `MIN / -1`), with `/` truncating toward zero; `%` gives the truncating remainder. Mixed arithmetic promotes to `float`. Division by zero errors. `+` accepts two numbers or two strings.

Bitwise operators (`<<`, `>>` arithmetic, `&`, `^`, `|`) operate on 64-bit two's complement integers; shift counts must lie in `0..=63`. Operator precedence from tightest to loosest: postfix members/index/calls, prefix `await ! ~ + -`, `* / %`, `+ -`, `<< >>`, `&`, `^`, `|`, comparisons & `is`, `== !=`, `&&`, `||`, `??`, `.. / ..=`, assignment (`??` and assignment associate right; chaining comparisons or ranges requires parentheses).

Tuple and union contracts check element lengths/types and alternatives within bounded stack/work budgets without publishing partial writes. Registered nominal host types participate in annotations and `is` (checking the type and declared bases). `Binding` (`bind`/`derive`) retains read/write permissions; `value_of(input)` reads a `Binding` or returns an ordinary value unchanged.

Hosts may install standard numeric, formatting, and curve utilities from `aside-std`; see [aside-std](../crates/aside-std/src/lib.rs) for module exports and contracts.

## 4. Objects, collections, and keys

Container literals (`[...]`, `(...)`, `{...}`) evaluate elements/keys/values once left-to-right before construction; duplicate table keys keep the first insertion position and overwrite with the last value.

An `array` is a mutable ordered sequence (`len`, `append`, `extend`, `insert`, `remove`, `pop`, `clear`, `slice`, `find`, `contains`, `first_where`, `index_where`, `any`, `all`, `count`, `map`, `filter`, `reverse`, `top`, `swap`, stable `sort`). `array<T>` enforces an element contract on construction and all writes (even through `array`/`any` aliases); `[...items]` and `slice`/`filter` propagate or copy element contracts as specified.

A `table` is an insertion-ordered associative map. Dot access and `has_own(key)` / `get(key, default: null)` / `get_or_insert_with(key, factory)` / `remove(key)` / `keys()` / `values()` / `entries()` / `clear()` inspect and edit own slots; own fields shadow builtin methods on lookup. Single-key lookups check structural version (surviving overwrites of other slots across slices), while bulk copies/spreads check full content version.

Hashable keys include `null`, `bool`, `int`, non-NaN `float`, `string`, `Bytes`, and recursively hashable tuples (equal numeric keys hash identically). Unhashable keys raise an error identifying the offending element path.

### Shared collection operation rules

- `slice(range)` on arrays and tuples uses nonnegative in-bounds indices and shares element references.
- Bulk edits (`insert`, `remove`, `resize`, `reverse`, `extend`, `clear`, `sort`) prepare a private work copy under the VM budget and commit atomically; exceptions, cancellation, or concurrent source mutations (`ConcurrentModification`) leave the source untouched.
- `map` and `filter` execute predicates/transforms in a `NoWait` context across budget slices and produce a new `array`, reporting `ConcurrentModification` if the source changes mid-iteration.
- Builtin collection and string method signatures and `///` documentation live in [builtin_methods.rs](../crates/aside-vm/src/builtin_methods.rs).

## 5. Tuple value semantics

`(a, b)` is a 2-tuple, `(a,)` is a 1-tuple, `()` is the empty tuple (distinct from `null`), and `(a)` is grouping. Tuples are shallowly immutable sequences sharing inner references, supporting `[i]`, `.len()`, `.slice(range)`, `find`/`contains`/`first_where`/`index_where`/`any`/`all`/`count`, iteration, destructuring (`let (a, b) = pair`), and positional spread (`f(...pair)`). Structural annotations like `(int, string)` enforce exact arity and element types.

## 6. Unicode text and mutable buffers

Strings store immutable valid UTF-8 and compare by exact byte sequence. Byte-indexed and scalar-indexed operations name their units explicitly (`byte_len`, `scalar_count`, `slice_bytes`, `slice_scalars`) without clipping invalid bounds (`OutOfBounds`). Search and transform methods (`starts_with`, `ends_with`, `join`, `to_ascii_lowercase`, `to_ascii_uppercase`, `trim`, `trim_start`, `trim_end`, `split`, `replace`, `contains`, `find`, `strip_prefix`, `strip_suffix`) run in bounded budget slices without mutating or prematurely copying large inputs. See [builtin_methods.rs](../crates/aside-vm/src/builtin_methods.rs) for exact signatures.

## 7. Patterns and branches

`match` evaluates its input once and tests arms in source order (`_`, literals, names, `(a, b)`, `{field, ..}`, `pattern is Type`, `left | right`, and `if guard` in `NoWait`). `if let pattern = value { ... } else { ... }` uses the same matcher.

Module-level `enum` (`pub enum`) declares finite variants with optional named/typed payloads (`Menu.Back`, `Menu.Load(slot: int)`). Matching a known enum requires exhaustiveness (unguarded coverage of all variants). Variant persistence keys use qualified module, enum, and variant names plus named payload fields.

Destructuring (`let (a, b) = ...`, `let {x, y} = ...`, and `for` loop bindings) validates shape and reads fields before establishing bindings.

## 8. Functions, calls, and classes

Positional arguments precede named arguments; trailing `{...}` object spreads without duplicate static keys compile directly to named arguments, while dynamic `f(...seq, ...table)` spreads capture outer entries shallowly at the spread site before signature binding. Named defaults run per call in parameter order after all arguments evaluate, may read earlier parameters, and cannot `await`, `yield`, or `return` out of the outer function. `fn f(a, ...rest)` packs extra positional arguments into a fresh outer array.

Block-local `fn` bindings support mutual recursion before body execution.

Classes (`class Child: Parent { ... }` or anonymous `class { ... }`) use single acyclic inheritance, `let` (read-only) and `let mut` fields, `fn init(self, ...)` constructors (`super.init(...)` at most once), `super.method`, `static` members, and string member indexing (`obj[name]`). Instances track `Constructing`, `Ready`, and `Failed` states so partially constructed instances after exceptions cannot be used as ready objects. Reading a method produces a bound closure retaining the receiver.

## 9. Modules, types, and reflection

Imports support groups (`use a::{b, c}`), namespaces (`use ui::dialogue`), globs (`use a::*`, never silently shadowing), aliases (`as`), and re-exports (`pub use`). Hosts resolve module paths and entry points; module initialization runs in topological SCC order without external waits, reporting `ModuleInitializationCycle` on uninitialized circular reads.

Type annotations support `any`, primitives, classes, registered host types, unions (`T | null`), tuples, function types (`fn(T, U) -> R`), structural records (`{x: int, opt?: string}`), `type` aliases, and string-literal unions (`"back" | "title"`). Direct lambdas infer parameter and return types from single expected callable contexts.

Static analysis checks closed member contracts on arrays, tuples, strings, classes, and closed host types; dynamic tables and `any` resolve at runtime. Effect analysis (`NoWait`, `Init`, `Derived`) and non-awaitable `await` checks report diagnostics at offending call sites.

## 10. Trailing children and observable bindings

A trailing children block `{ ... }` supplies an eagerly evaluated `children` array argument; standalone expression statements producing a host child value (skipping `null`) and `...items;` spreads append in lexical order inside control-flow blocks without leaking across called functions or assignments. Hosts may mark constructors `must_use_result` to warn on discarded results (`ASS016`).

```aside
fn panel(title, children = []) {
    column(gap: 12) {
        text(title);
        ...children;
    }
}
```

`bind(target.prop)` creates a readable/writable `PropertyRef` to an observable model or host property; `unbind(ref)` detaches and returns the current value. Observable tables preserve stable field identity in insertion order across edits and generations.

`derive(|| expr)` creates a read-only `DerivedBinding` that lazily tracks observable reads in a `NoWait`, side-effect-free context (`DerivedSafe` natives only), automatically recomputing when upstream versions change and resolving nested derivations consistently within the same batch before host projection. Cycles, invalid bindings, and retired sources produce explicit errors.

## 11. Tasks, Awaitables, and cancellation

Ordinary functions run on resumable `Task` stacks and may `await` any host `Awaitable` (non-awaitable values raise `NotAwaitable`). Even already-settled awaitables yield across a scheduling boundary; completions deliver in registration order, and producer faults wrap at `await` with an `AwaitedFault` link preserving both call stacks.

Hosts bind Awaitables to single-parameter `WAIT` natives; cancellation of a task or revocation of an owner hard-stops inner tasks without running script `finally` blocks, while hosts release owned subscriptions and native resources idempotently. A host may also define scoped cancellation barriers (cancelling an inner region and delivering `ScopeCancelled` at the outer boundary without killing the outer task).

## 12. Iteration and generators

`for` iterates arrays, tuples, integer ranges, and generators, optionally binding index (`for index, item in values`).

`gen fn` returns a generator whose body starts on the first `next()` call, returning `(false, yielded)` until completion `(true, final_value)` and `(true, null)` thereafter. `close()` runs entered `finally` blocks and closes the generator. Generators execute in `NoWait` under the caller's budget and trace state across GC and snapshots.

## 13. Exceptions, exits, and resources

`try { ... } catch err { ... } finally { ... }` executes `finally` on normal exit, `return`, `break`, `continue`, or exception. `finally` runs in `NoWait` and cannot `return` or branch out of its boundary; an exception in `finally` replaces the pending exit while recording the prior exit as its cause.

`throw;` rethrows the active catch envelope preserving original stack and identity; `throw value;` creates a new fault linking the active catch as cause. GC does not run script finalizers; external resources rely on explicit owners and idempotent close handles. Hosts may terminate an active callback region cleanly via `finish_host_callback`.

Synchronous host reentries (defaults, module init, constructors, `derive`, `finally`, `children`) run in `NoWait` under bounded `invoke_sync` limits.

## 14. VM and resumable host calls

`Value` is a 16-byte tagged representation keeping 64-bit `int`, `float`, and generational object handles inline without exposing internal memory layouts to bytecode or snapshots.

`Vm::run_slice` advances within instruction, work, allocation, and deadline budgets and returns `Returned`, `BudgetYield`, `HostCall`, `Waiting`, `Fault`, or `ResourceBlocked`. Host calls receive a borrowed ticket and may respond with:
- `Ready(value)` — publish return value immediately.
- `Pending(wait)` — suspend the task stack until external completion (never storing Rust stack frames).
- `CallScript` — push a script callback onto the same task with inherited effect/wait restrictions and resume the native continuation with `ScriptExit::Returned` or `ScriptExit::Fault`.
- `Continue` — yield a resumable native phase to the next budget slice without waiting externally.
- `Error` / `ForwardFault` — raise or propagate a fault.

Trusted pure natives may register as read-only leaf computations executing inside VM slices, and standard zero-argument derivations may commit synchronously at frame boundaries under the same budget accounting.

## 15. Host ABI, properties, and standard library

Hosts integrate through registered natives, observable properties, nominal types, and `Awaitable` contracts; see [Host SDK](aside-host.md) for Rust macros (`#[native]`, `#[aside(rest)]`, `#[aside(context)]`, `#[derive(Properties)]`), `bind_native`/`bind_callable`, and `HostPropertyValidator`.

Host objects support synchronous property validation (`HostPropertyValidator`) inspecting proposed updates before commit without executing script or allocating side effects; validation failures become catchable language errors leaving prior values intact. Accessing a retired host object raises `InvalidState`.

Host resource values declare restoration contracts (`Serializable`, `Rebuildable`, `InterruptedOnRestore`, or `Unsupported`) so logical or VM snapshots reconstruct or reject handles cleanly. Standard libraries live in [aside-std](../crates/aside-std/src/lib.rs).

## 16. Budgets, collection, and sliced algorithms

Execution budgets meter instructions, container work, hashing/comparisons, copied bytes, GC edges, and heap bytes. Long operations (string ops, sorting, table/array bulk edits, tuple equality/hashing, spreads) execute in resumable slices and validate concurrent modifications (`ConcurrentModification`) before atomic commit.

The heap uses an incremental tri-color mark-and-sweep collector over generational object handles with insertion write barriers, explicit root handles and contiguous `RootRange` scanning, and budgeted weak-reference and sweep queues. Hosts configure `VmLimits` (`HeapLimits`, `max_tasks`, frame slot capacities) to bound working sets.

## 17. Snapshots, restoration, and versions

Aside supports two complementary persistence boundaries:
1. **Logical cross-version resumption (`std::resume`)**: `std::resume::root`, `state`, `flow`, and `point` emit a version-1 `ResumeTable` mapping stable flow/point/state keys to current code. Compilation returns the verified table for that immutable program. Loading an encoded table verifies it against its program so hosts can reconnect live application state across code updates without replaying prior side effects.
2. **Exact VM execution snapshots (format v1)**: Captures strongly reachable heap objects, frames, cells, weak references (only if target is strongly reachable), pending waits, and code versions within work/byte budgets into isolated storage, validating matching code/ABI versions and updating `SessionEpoch` on restore.

Immutable string constants (`Utf8` or externalized `Text{offset, len}` bound via `VerifiedProgram::bind_text_pool`) and verified code share read-only memory across sessions while obeying per-VM capacity accounting.

## 18. Compilation packages, builds, and tools

`aside-compiler` lowers multi-file projects into versioned bytecode packages containing format/language/ABI versions, constants, symbols, modules, functions, source maps, and capabilities. Verification checks indices, jumps, registers, regions, signatures, defaults, and host capabilities before admission.

Flat expression and postfix chains use explicit worklists and bounded recursion limits so deep components do not overflow the host stack. The lossless CST (`aside-syntax`) drives both the idempotent 4-space/100-column formatter and `aside-lsp` (diagnostics, semantic tokens, hover, completion, signature help, outline, quick fixes, go-to-definition, and find-references over unsaved buffers). Diagnostics report stable codes, UTF-8 byte spans, display lines/columns, and call stacks without exposing internal addresses.

## 19. Bytecode and executor contracts

Wire encoding, instruction formats, and 32 KiB compressed execution pages are specified in [Aside bytecode format](../crates/aside-vm/src/bytecode/FORMAT.md). Key semantic contracts between compiler and executor include:
- **Parameter defaults & shared Cells**: Parameters read by later default expressions or mutable captures allocate shared `Cell` objects checked by `VerifiedProgram` prefixes; constant defaults load directly without extra frames.
- **Contiguous `FrameSlots` & `RootRange`**: Hot frame registers occupy reusable contiguous windows indexed by `base + Reg` with separate uninitialized bitmaps and generational `RootRangeToken` descriptors updated at safe points under write barriers.
- **Effective context accumulation**: Function contexts (`Ordinary`, `NoWait`, `Init`, `Derived`) narrow monotonically down call chains and across `CallScript` boundaries.
- **Spreads & evaluation order**: Arguments and table/array spreads capture shallow copies at source position before signature binding; `finally` regions prohibit jumps in/out and execute cleanup in `NoWait`.

## 20. Fault records and lifetimes

Runtime faults create traced `ErrorEnvelope` graphs (`FaultInfo` via `std::core::error_info()`, [core.rs](../crates/aside-std/src/core.rs)) preserving thrown value, stable error code, origin, chunked stack frames, and typed causes (`CaughtFault`, `ExplicitCause`, `AwaitedFault`, `ReplacedExit`).

Stack capture runs resumably (`FaultBuild`) under the task budget; if hard capacity prevents building a fault record, `run_slice` returns `ResourceBlocked` while preserving execution state so the host can reclaim memory or cancel. Native frames retain bounded fault slots across callbacks and continuations, and `Vm::respond_language_error` attaches structured details to `core.Error`. Fault graphs, deliveries, and active catch records are preserved across snapshots.

## 21. Host integration

Hosts integrate through registered functions, observable properties, and `Awaitable` handles under [Host SDK](aside-host.md), supplying platform-specific resources and runtime loops independently of Aside. For Reel's stage, dialogue, media, and checkpoint contracts, see [Engine architecture](engine-architecture.md).

## References

- [slotmap key contract](https://docs.rs/slotmap/1.1.1/slotmap/struct.KeyData.html)
- [Incremental collection reference](https://github.com/kyren/gc-arena)
