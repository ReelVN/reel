# Reel ASB v5

ASB packages verified Aside bytecode, entry indices, and optional distribution configuration (format version `5.0`). Model and validation implementations live in [src/lib.rs](src/lib.rs), [distribution.rs](src/distribution.rs), and [codec.rs](src/codec.rs).

## Container layout

The fixed header, index and effect records use little-endian integers. Kinds 2 and 3 use postcard in declaration order.
- The 200-byte header contains `REELASB\0`, `major:u16` (5), `minor:u16` (0), `volume_count:u32`, `total_len:u64`, `index_offset:u64` (200), `index_len:u64`, a 32-byte BLAKE3 digest and `game_id` in 128 zero-padded UTF-8 bytes. The digest covers `game_id` and both tables that follow. An ASB without a distribution uses an empty ID.
- The index begins with `volume_count` records of 41 bytes each. Each stores `kind:u8` (2 for RTP, 1 for RPK), `byte_len:u64` and the 32-byte BLAKE3 digest of the archive’s padded game ID and on-disk index. The optional text volume comes first, then the resource volumes in manifest order. Mounting rejects mismatches before playback.
- **56-byte index records**: `kind:u32`, `flags:u32`, `offset:u64` (file-relative), `length:u64`, and 32-byte BLAKE3 payload digest.

| Kind | Payload | Presence |
| --- | --- | --- |
| 1 | B02 directory including per-function digests | Required |
| 2 | postcard `(initializer: u32, game_entry: Option<u32>)` | Required |
| 3 | postcard `Distribution` | Exported projects |
| 4 | Effect definitions and linked function bindings | Projects using compiled effects |

Kinds 1–4 set `flags=1` when present. Readers reject unknown required sections and unknown flag bits. Section kinds are unique and occupy disjoint ranges outside the header and index. Full decoding verifies all payload digests, then ignores unknown optional sections (`flags=0`). The seekable distribution reader validates the header, index, and `Distribution` only.

Kind 1 is the last indexed section. Its digest covers the [B02 directory](../aside-vm/src/bytecode/FORMAT.md). The remaining bytes of the ASB contain the contiguous function bodies belonging to that directory. The B02 total length includes these bodies. A player retains the original file and validates each body when it first needs to execute it.

Kind 2 identifies the synthetic `aside::project` initializer and optional ordinary, capture-free story function with no required arguments. Both indices refer to B02. The directory digest covers the linked program. The metadata omits source, binding and declaration tables.

`Distribution` holds optional `text`, ordered `resources`, optional `loose` (`Project` or `Directory(path)`), and optional positive `vita_script_memory_mib`. Paths resolve relative to the ASB directory.

## Effect products (Section 4)

The section begins with `definition_count:u32` and `binding_count:u32`. All definitions precede the bindings. The [codec](src/effects.rs) checks every variable-length field before allocating either table.

| Record | Fields in wire order |
| --- | --- |
| Definition | `blake3:[u8;32], length:u64, bytes:[u8;length]` |
| Binding | `kind:u8, module:u32, function:u32, definition:u32, key_len:u32, key:[u8;key_len]` |

The [engine codec](../reel-engine/src/aside/source/effect_products.rs) writes `REELFXD1` followed by a postcard `(parameters, textures, nodes, output)` tuple. Source spans, HIR IDs, and native handles are excluded. The container treats the bytes as opaque. Digests are unique and every definition must be referenced.

Each binding names a function in the specified bytecode module and a zero-based definition index. Indices refer to the definition order in the section. Readers must resolve them before sorting by digest.

- Kind `0` binds a `Plain` function without captures. The key is empty and each function can have only one such binding.
- Kind `1` identifies a mask template by a nonempty key. The function identifies its source owner.

The engine validates mask keys and the typed `EffectProgram` before runtime admission.

## Resource and text archives (`REELPAK\0` v2)

RPK (kind `1`) and RTP (kind `2`) share the seekable `REELPAK\0` format:
- The 160-byte header contains `magic:[u8;8]`, `version:u32` (2), `kind:u32`, `index_offset:u64`, `entry_count:u64` and the same 128-byte game ID field as ASB. Patches are ordinary RPKs with a matching game ID.
- The main index ends at EOF. Each record contains `path_len:u32`, `offset:u64` (file-relative), `logical_length:u64`, `blake3:[u8;32]`, `stored_length:u64`, `directory_offset:u64`, `storage:u32`, and a UTF-8 path. Writers sort records by path. Readers also accept unsorted records and reject duplicate paths.
- Release RPK payloads have a 64-byte authoring prefix immediately before each entry offset, containing the source BLAKE3 and recipe BLAKE3. The prefix is outside the logical entry. Players skip it. The exporter uses the path and both digests to copy the previous encoded range. Browser media carry the combined input digest in the Web manifest.

Storage modes:
- `0` (raw): contiguous bytes (`stored_length == logical_length`, `directory_offset == 0`).
- `1` (blocked): `64 KiB` independent logical blocks (shorter final block) followed by `ceil(logical_length / 65536)` 16-byte directory entries `(relative_offset:u64, stored_length:u32, codec:u32)` where `codec 0` is raw and `codec 1` is raw LZ4 (used when smaller than the logical block). Native release RPK exports compress eligible entries with LZ4HC level 9.

Mounting loads only the header and main index; range reads fetch addressed directory records and blocks into a reusable 128 KiB workspace while checking cancellation between chunks.

## Web resources (`game.web.json` v4)

The UTF-8 JSON object contains `version` (4), `code` (ASB length and startup prefix length), ordered `ranges` and `media`. Each range gives the file length and index length of the corresponding ASB volume, starting with the text archive. The browser fetches the ASB prefix and each archive's 160-byte header and exact index range. It requests function bodies and raw UTF-8 pages as needed.

Media entries map logical names to a relative `file` (`media/<hash>.<extension>`), `length` and lowercase BLAKE3 `hash`. Equal media contents with the same extension share a file. The RTP stores the original text pool. Translation tables use raw `tl/<language>.*` entries in a data volume. All lengths must be nonnegative safe JavaScript integers. Logical names must be unique across volumes, media and text.
