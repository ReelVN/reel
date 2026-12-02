# Reel ASB v1

ASB packages verified Aside bytecode, source metadata, and optional distribution configuration (format version `1.0`). Model and validation implementations live in [src/lib.rs](src/lib.rs), [distribution.rs](src/distribution.rs), and [codec.rs](src/codec.rs).

## Container layout

All integers are little-endian.
- **72-byte header**: `REELASB\0`, `major:u16`, `minor:u16`, `flags:u32` (`0`), `total_len:u64`, `index_offset:u64`, `index_len:u64`, and 32-byte BLAKE3 index digest.
- **56-byte index records**: `kind:u32`, `flags:u32`, `offset:u64` (file-relative), `length:u64`, and 32-byte BLAKE3 payload digest.

| Kind | Payload | Presence |
| --- | --- | --- |
| 1 | Verified Aside bytecode | Required |
| 2 | UTF-8 JSON code metadata, schema 1 | Required |
| 3 | UTF-8 JSON `Distribution` | Exported projects |
| 4 | Effect definitions and linked function bindings | Projects using compiled effects |
| 5 | UTF-8 JSON logical continuation and State table, version 1 | Projects declaring `State`, `Root`, or `flow` |
| 6 | Visual preparation plan | Projects with planned visual resources |

Kinds 1–5 set `flags=1`; kind 6 sets `flags=0`. Section kinds are unique and occupy disjoint ranges outside the header and index. Full decoding verifies all payload digests; the seekable distribution reader validates header, index, and `Distribution` only.

`Distribution` holds optional `text`, ordered `resources`, `catalogs` (mapping canonical language tags to text-archive entries; requires `text` when nonempty), optional `loose` (`Project` or `Directory(path)`), and optional positive `vita_script_memory_mib`. Paths resolve relative to the ASB directory.

## Effect products (Section 4)

Starts with `definition_count:u32, binding_count:u32`, followed by:
1. **Definitions**: `blake3:[u8;32], length:u64, bytes:[u8;length]` — canonical bytes start with `REELFXD1` followed by a postcard `(parameters, nodes, output)` tuple using stable UI effect declarations (excluding source spans, HIR IDs, and native handles).
2. **Bindings**: `module:u32, function:u32, definition:u32` — final bytecode IDs and a zero-based definition index. Bound functions must belong to the module, have kind `Plain`, and have no captures.

All definition digests and function bindings are unique, and every definition is referenced. The engine decodes and validates the typed `EffectProgram` within table/work budgets before runtime admission.

## Logical continuations and State (Section 5)

Stores `aside_vm::resume::ResumeTable`, mapping stable flow, site, `State`, and `Root` keys to current numeric function IDs, execution word PCs, and result slots:
- **Points**: `[key, prepare, call, after_call, result, layout]`
- **Returns**: `[key, callee, call, after_call, result, layout]` (`callee` is a declared flow's current function ID)

`layout` indexes the flow's `layouts` array. The VM verifies every site against the decoded program on load. An omitted section means an empty table.

## Visual preparation plan (Section 6)

Opaque payload capped at 1 MiB (and the configured metadata limit; omitted when empty):
- `record_count:u32`
- Sorted 12-byte records: `(function_id:u32, word_pc:u32, group:u32)` (`group` packs 4-bit count `0..=8` in bits `0..4` and zero-based tail start index in bits `4..32`; count `0` denotes an ordinary return)
- Tail array of `u32` string constant IDs verified against the bound text pool.

## Resource and text archives (`REELPAK\0` v1)

RPK (kind `1`) and RTP (kind `2`) share the seekable `REELPAK\0` format:
- **32-byte header**: `magic:[u8;8]`, `version:u32`, `kind:u32`, `index_offset:u64`, `entry_count:u64`.
- **Sorted main index** (ending at EOF): `path_len:u32`, `offset:u64` (file-relative), `logical_length:u64`, `blake3:[u8;32]`, `stored_length:u64`, `directory_offset:u64`, `storage:u32`, and UTF-8 path.

Storage modes:
- `0` (raw): contiguous bytes (`stored_length == logical_length`, `directory_offset == 0`).
- `1` (blocked): `64 KiB` independent logical blocks (shorter final block) followed by `ceil(logical_length / 65536)` 16-byte directory entries `(relative_offset:u64, stored_length:u32, codec:u32)` where `codec 0` is raw and `codec 1` is raw LZ4 (used when smaller than the logical block). Release RPK exports compress with LZ4HC level 9.

Mounting loads only the header and main index; range reads fetch addressed directory records and blocks into a reusable 128 KiB workspace while checking cancellation between chunks.
