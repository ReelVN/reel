# Aside bytecode v1

The compiler and VM share this binary format (rebuild artifacts on format changes). Models and codecs live in [model.rs](model.rs) and [codec.rs](codec.rs), operand specs in [spec.rs](spec.rs), and package verification in [verify.rs](verify.rs). Language semantics are in [aside-language.md](../../../../docs/aside-language.md).

## Envelope and records

All integers are little-endian. Vectors and UTF-8 strings use `u32` lengths; `bool` and `Option` tags use `u8` (`0`/`1`); enums use explicit `u8` tags; records pack without padding; registers are `u8` and other IDs are `u32`; wire and runtime PCs address `u32` execution words.

- **72-byte header**: `ASIDBC01` (8 bytes), format/language/host ABI versions (`3×u32`, all `1`), `content_version` (`u64`), total encoded bytes (`u32`), nine section counts (`9×u32`) and directory length including the header (`u32`).
- **Payload prefix**: optional `TextPoolDescriptor` (`u8` presence; when `1`, `u32` byte length + 32-byte BLAKE3 digest).
- **Sections** (each repeats its `u32` count, matching the header): symbols, types, constants, signatures, natives, modules, functions, capabilities, and sources.

Record layouts follow `model.rs`:
- **Module**: global count, then path, imports, exports, globals, and initializer.
- **Function**: counts for captures/bindings/descriptors/code/regions/source_map, `register_count`, then module, name, kind, signature, context, and the header tables (captures, bindings, classes, regions and source map), block record and cross-function references. Code count is logical instructions. Class definitions stay in the directory. Each function block contains the local descriptors and a `u32` word count followed by little-endian words in execution order. The directory records each block’s offset, stored size, decoded size, nested record count and BLAKE3 digest. A smaller stored size indicates LZ4. Offsets are relative to the end of the directory. The directory ends with member symbols, the first use of each opcode, the linked-global write flag and one parameter-sharing flag per function.
- **Source map**: `u32` run count, then (if nonempty) `u32` packed byte length and packed runs. Every 32 runs reset previous PC/file/start to `0`; each run encodes four shortest unsigned LEB128 zigzag deltas (PC, file, start from previous; end from current start). Runtime lookup binary-searches a sparse `(PC, byte offset)` index and decodes at most 32 runs.
- **Source file**: `SymbolId` path (`u32`), uncompressed UTF-8 length (`u32`), compressed length (`u32`), and one LZ4 block.

| Record | Tags |
| --- | --- |
| `Const` | `0 Null`, `1 Bool`, `2 Int64`, `3 Float64Bits`, `4 Utf8`, `5 Bytes`, `6 Tuple`, `7 Text(u32 offset, u32 length)` |
| `TypeDef` | `0 Builtin`, `1 Tuple`, `2 Union`, `3 Function`, `4 Named`, `5 StringLiteral`, `6 Record`, `7 Array`, `8 Record (optional fields)` |
| `BuiltinType` | `0 any`, `1 null`, `2 bool`, `3 int`, `4 float`, `5 string`, `6 bytes`, `7 array`, `8 dict`, `9 tuple`, `10 class`, `11 instance`, `12 closure`, `13 generator`, `14 thread`, `15 future`, `16 weakref`, `17 binding`, `18 text_buffer`, `19 byte_buffer`, `20 set`, `21 range`, `22 iterator` |
| `FunctionKind` | `0 Plain`, `1 Async` (reserved), `2 Generator`, `3 Native(u32 NativeId)` |
| `Context` | `0 Ordinary`, `1 NoWait`, `2 Derived`, `3 Init` |
| `CaptureKind` | `0 Value`, `1 Cell` |
| `Descriptor` | `0 Global`, `1 Closure`, `2 Call`, `3 Sequence`, `4 Dict`, `5 Class(ClassId)`, `6 Super`, `7 Property`, `8 Pattern`, `9 Spawn`, `10 DictSources`, `11 NumericProperty`, `12 Literal(Vec<ConstId> keys, Vec<ConstId> values, item)` |
| `BindingInitialization` | `0 Explicit`, `1 Parameter(u32)` |
| `ParameterDefault` | `0 Constant(u32 ConstId)`, `1 Inline` (inside `Option`) |
| `DictSources` entry | `0 Pair([Reg; 2])`, `1 Spread(Reg)` |

Tuple constants and structural tuple/union/function types reference earlier records (finite DAGs). Named types carry recursive nominal identity.

## Parameters and native contracts

- A `Signature` holds ordinary parameters, optional `rest`, result type, effects, and optional `PropertyBagTail`.
- Script defaults use `Inline`. Each missing parameter starts uninitialized. The entry code evaluates its expression in declaration order under `NoWait` and stores the result with `BindInit`. Native defaults use `Constant`.
- Parameter registers form a prefix (`0..n`). A declared parameter binding uses its parameter index for the binding and register. Explicit locals start after the prefix. A captured parameter and its defaults share the same lexical binding.
- Plain local reads consume the register or use `Move` to preserve evaluation order. Shared cells use `CellRead`.
- `CellNew` addresses an explicit binding or an omitted inline parameter. `BindInit` initializes once. Writes check initialization, type and mutability.
- `NativeDef` declares canonical symbol, signature, ABI, and capabilities; `Native` `FunctionDef`s reuse that signature with `Ordinary` context.
- `rest` packs surplus positional values into a fresh array; packed name entries hold `-1`, a static `SymbolId`, or a GC-traced immutable string. `ArgsSpread` captures sequences positionally and `ArgsNamedSpread` captures string-keyed own dictionary slots.

## Instructions

B01 uses little-endian 32-bit words. The low seven bits select the opcode. Bit 7 marks a following extension. Only `ExtraArg` has low byte `0xff`. It contributes 24 payload bits and has no standalone PC, source span or control-flow edge. At most one follows any head. Unused fields and unused extension bits must be zero.

| Form | Bits above the low byte | Use |
|---|---|---|
| ABC | A, B, C (8 bits each) | Registers or a final index. A comparison branch packs its two registers in A and B and the signed displacement in C. Only a final index or displacement can extend C. |
| ABx | A (8), Bx (16) | Register and index. BindInit and BindWrite put the register in A. CellNew and EndFinally omit the register. |
| AsBx | A (8), signed Bx (16) | Conditional jump. The other path falls through. |
| sAx | signed Ax (24) | Jump or Leave. |

Index extensions supply high bits of a u32. A short jump uses a signed two’s-complement displacement in words from its head. Extended jumps combine the low bits in the head with the high bits of an i32 in ExtraArg. Assembly reserves an extension if doubling the ordinal displacement could exceed the short range, so layout needs no relaxation loop. Each function uses at most 255 registers numbered 0 through 254. A zero-length window may start at the end of the function’s register range.

Integer immediates use two’s-complement field bits without extensions. A range window holds the next integer, the upper bound, an inclusive flag and the current body value. The final inclusive i64 maximum exhausts the cursor without adding one. General iterator expressions keep their normal close protocol.

Each function owns a flat descriptor vector. The compiler reuses matching positional call descriptors within that function. Field sites cache positions and method resolution. Named arguments use the same binding rules as packed arguments. A call site must check the identity of a dynamically resolved callable before reusing a target. Caches do not keep guest objects alive.

The one-byte call target tag selects a register (0), function (1), native (2), or direct member (3). The direct member payload is a receiver register followed by a symbol ID. The compiler emits it only when argument evaluation cannot change the receiver or fault before the member lookup.

Editable instructions use ordinal labels. Assembly rebases branches, exception ranges and source runs to word PCs together. A word tagged `ExtraArg` cannot start an instruction. Range ends may equal the function’s word count.

Notation: `d` write `Reg`, `x/y/z` read `Reg`, `k` `ConstId`, `s` `SymbolId`, `b` `BindingId`, `c` `CaptureId`, `q` typed descriptor, `p` `Pc`. Suspend column: `W` external wait, `Y` generator yield, `T` thread suspend.

| Hex | Opcode | Operands / descriptor | Flow | Throw | Suspend |
|---|---|---|---|---|---|
| 0001 | LoadConst | d,k | next | yes | - |
| 0002 | Move | d,x | next | yes | - |
| 0003 | LoadUninit | d | next (reset a loop binding) | no | - |
| 0004 | BindInit | b,x | next (one-time initialization) | yes | - |
| 0006 | BindWrite | b,x | next (runtime mutable check) | yes | - |
| 0007 | CellNew | b | next (allocate uninitialized cell with BindingDef contract) | yes | - |
| 0008 | CellRead | d,x | next | yes | - |
| 0009 | CellWrite | x,y | next | yes | - |
| 000a | CaptureRead | d,c | next (returns value/cell as declared) | yes | - |
| 000b | GlobalRead | d,q:Global(module,global) | next | yes | - |
| 000c | GlobalInit | x,q:Global | next | yes | - |
| 000d | GlobalWrite | x,q:Global | next | yes | - |
| 000e | CloseUpvalues | x | next (close open cells at or above x) | no | - |
| 0010–001e | Add,Sub,Mul,Div,Rem,BitAnd,BitOr,BitXor,Shl,Shr,Eq,Ne,Lt,Le,Gt | d,x,y (codes in order) | next | yes | - |
| 001f | Ge | d,x,y | next | yes | - |
| 0020–0023 | Neg,Pos,Not,BitNot | d,x | next | yes | - |
| 0024 | Is | d,x,TypeId | next | yes | - |
| 0025 | TextNew | d | next | yes | - |
| 0026 | TextPush | x,y | append scalar/string to builder | yes | - |
| 0027 | TextFinish | d,x | validate and seal UTF-8 builder | yes | - |
| 0028 | CheckType | x,TypeId | next (Type on mismatch) | yes | - |
| 0029 | EqNumber | d,x,k | numeric equality | yes | - |
| 002a | LoadInt16 | d,i16 | signed 16-bit integer | no | - |
| 002b | AddIntImm | d,x,i8 | add a signed byte with normal numeric rules | yes | - |
| 002c | LtIntImm | d,x,i8 | compare with a signed byte | yes | - |
| 002d | MulIntImm | d,x,i8 | multiply by a signed byte | yes | - |
| 002e | RemIntImm | d,x,i8 | remainder by a signed byte | yes | - |
| 002f | SubIntImm | d,x,i8 | subtract a signed byte | yes | - |
| 0030 | Jump | p | jump | no | - |
| 0031 | BranchBool | x,p | jump on false, strict bool | yes | - |
| 0032 | BranchNull | x,p | jump on null | yes | - |
| 0033 | ForRangeInit | base,end,inclusive | check the lower bound in base and set up a four-register window | yes | - |
| 0034 | ForRangeStep | base,p | write the current element and jump to the body, fall through when exhausted | yes | - |
| 0035 | BranchProvided | x,p | jump for a supplied parameter, including null | no | - |
| 0036 | GeneratorReady | — | return the generator and suspend before its body | yes | - |
| 0037 | BranchTrue | x,p | jump on true, strict bool | yes | - |
| 0038 | BranchLt | x,p,y | jump if x < y | yes | - |
| 0039 | BranchNotLt | x,p,y | jump if x < y is false, including unordered values | yes | - |
| 0040 | MakeClosure | d,q:Closure(function,capture sources) | next | yes | - |
| 0041 | Call | d,q:Call(target,window/packed args,names,optional positional contract) | next after return/resume | yes | W |
| 0042 | Return | x | return through cleanup | yes | - |
| 0043 | ArgsNew | d | next | yes | - |
| 0044 | ArgsPush | x,y | next | yes | - |
| 0045 | ArgsNamed | x,y,s | next (preserve ordered duplicate entries; final binding diagnoses) | yes | - |
| 0046 | ArgsSpread | x,y | next (capture elements now) | yes | - |
| 0047 | ArgsNamedSpread | x,y | next (capture string-keyed entries now) | yes | - |
| 0048 | CallNoWait | d,q:Call | next after synchronous return; callees inherit NoWait | yes | - |
| 0049 | CallFast | d,q:Call | invoke a positional window with no call-site type contract | yes | W |
| 004a | CallNamed | d,q:Call | bind a window with named arguments | yes | W |
| 004b | CallMethodIC | d,q:Call | invoke a resolved member (register or direct receiver+symbol target) from a positional window | yes | W |
| 0050 | MakeTuple | d,q:Sequence(window, no element type) | next | yes | - |
| 0051 | MakeArray | d,q:Sequence(window, optional element type) | next | yes | - |
| 0052 | MakeDict | d,q:Dict/DictSources(ordered entries) | next | yes | - |
| 0053 | IndexGet | d,x,y | next | yes | - |
| 0054 | IndexSet | x,y,z | next | yes | - |
| 0055 | GetFieldIC | d,x,s | next (bind class methods only; dictionary closures remain plain functions) | yes | - |
| 0056 | SetFieldIC | x,y,s | next | yes | - |
| 0057 | DictSpread | x,y | next (own slots snapshot) | yes | - |
| 0058 | ArraySpread | x,y | next (elements snapshot) | yes | - |
| 0059 | MakeClass | d,q:Class(nominal type,base,fields,methods,initializers) | next | yes | - |
| 005a | SuperGet | d,x,q:Super(lexical base,symbol) | next | yes | - |
| 005b | PropertyRef | d,x,q:Property(key,read/write) or NumericProperty(key,scale,offset) | next | yes | - |
| 005c | ChildrenPush | x,y | append composable host value to array; ignore null | yes | - |
| 005d | MakeRange | d,x,y | ascending exclusive int range | yes | - |
| 005e | MakeRangeInclusive | d,x,y | ascending inclusive int range | yes | - |
| 005f | ArrayPush | x,y | append one value to array | yes | - |
| 0060 | Match | d,x,q:Pattern(nodes,outputs) | next (bool; outputs committed on success) | yes | - |
| 0061 | PatternRequire | x | next (PatternMismatch on false) | yes | - |
| 0062 | IterInit | d,x | next | yes | - |
| 0063 | IterNext | d,x | next (internal tuple: done, value) | yes | - |
| 0064 | IterClose | x | next | yes | - |
| 0065 | AsyncIterInit | d,x | next | yes | - |
| 0066 | AsyncIterNext | d,x | next (Awaitable; explicit Await follows) | yes | - |
| 0067 | AsyncIterClose | d,x | next (Awaitable) | yes | - |
| 0068 | IterAdvance | d,x,y | writes done to d and value to y | yes | - |
| 0069 | MatchFail | - | throw MatchError | yes | - |
| 006a | SuperRef | d (captures current method's receiver and lexical base) | next | yes | - |
| 006b | ChildrenSpread | x,y | next (capture composable children and skip null) | yes | - |
| 006c | PatternField | k,x,d | next (read own key `k` of dictionary `x`, write presence to `k` and field/null to `d`; `d = k` checks presence) | yes | - |
| 006d | MakeConstTable | d,q:Literal | fresh dict from string or integer pool keys and scalar pool values | yes | - |
| 006e | MakeConstArray | d,q:Literal | fresh array from scalar pool values with an optional element type | yes | - |
| 0070 | Throw | x | throw/unwind | yes | - |
| 0071 | Rethrow | — | throw (catch only) | yes | - |
| 0072 | Leave | p | unwind cleanup then target | yes | - |
| 0073 | EndFinally | RegionId | resume saved unwind | yes | - |
| 0074 | Yield | d,x | yields x; resumes at next instruction with null in d; Generator only | yes | Y |
| 0075 | Await | d,x,top | next scheduling step | yes | W |
| 0076 | Spawn | d,q:Spawn(call,owner Reg) | next (task Future) | yes | - |
| 0077 | Cancel | x,y | next (cooperative request) | yes | - |
| 0078 | ThreadNew | d,x | next | yes | - |
| 0079 | ThreadResume | d,x,y | next (synchronous driver) | yes | - |
| 007a | ThreadSuspend | d,x | next on resume | yes | T |
| 007b | ThreadClose | x | next | yes | - |

## Control flow and source locations

- **Source maps**: Each entry starts a run until the next entry or function end (PCs before the first entry have no span). Adjacent identical spans may merge.
- **Exception regions**: Laminar or disjoint `(protected, catch, finally)` half-open ranges sharing a lexical parent per nested region. `Leave`/`Return` and faults unwind inner-to-outer `finally`; faults inside `catch` skip that `catch`, and faults inside `finally` skip that `finally` while chaining causes. `finally` inherits `NoWait` and rejects suspension, `return`, and escaping jumps.
- **Unwind cursor**: Consumes each entered `RegionId` and steps strictly up the original PC's ancestors; `EndFinally` requires its matching active record.
- **Await**: An unsigned nonzero `top` gives the first unused register. Reset the unused tail to null before suspending, including slots left by earlier iterations. Zero keeps the full window. Dispatches Host objects through a unary native adapter, sharing the scheduling and generation-checked cancellation protocol with pending waits.

- `MakeConstTable` and `MakeConstArray` read a flat vector of scalar pool entries incrementally. The table stores a constant ID for each string or integer key in source order. B01 retains typed constant IDs for keys. The array omits keys. Each execution owns its mutable container. Dictionary entries keep source order and normal overwrite semantics.
## Literals and collection capture

- **Text pools**. `Text{offset, len}` addresses raw UTF-8 bytes. Binding matches the index identity against the descriptor. Verification bounds the ranges and loading checks UTF-8 on the complete string, including across page boundaries. The VM heap owns the result. Native parameter defaults stay inline.
- **Spreads**: `ArraySpread` and `DictSpread` capture at source position across slices under content-version checks. `MakeDict` preserves first-seen key insertion order across overwrites; self-array spread duplicates its initial prefix once, and self-dictionary spread preserves its entries.
- **Generators**: Return `(false, value)` per `Yield` and `(true, final_value)` once on completion, then `(true, null)`. `IterClose` runs entered `finally` blocks (unstarted generators close immediately). Generators execute in `NoWait` under the caller's budget.

## Validation and execution admission

Decoding checks counts and structural limits before allocating each table. The decoder reads each function's words directly. Instruction lookup returns an optional instruction at a word PC and iteration yields instructions without per-read errors. Verification validates DAGs, storage, regions, and source maps before constructing `VerifiedProgram`. Execution additionally checks all opcodes (including unreachable code), native signatures/ABI, and capabilities against trusted `RuntimeSupport`. Format regression inputs live in [fixtures.rs](fixtures.rs).
