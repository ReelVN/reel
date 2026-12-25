# Reel engine architecture

[简体中文](engine-architecture.zh.md) · [Documentation](README.md) · [Aside language](aside-language.md) · [Creator guide](https://reelvn.com/en/docs/quickstart)

Cross-module boundaries, ownership rules, and core invariants for Reel. Author API details and defaults live in English `///` doc comments beside Rust declarations.

## 1. Creator model

Reel lets creators build visual novels, custom UI, live shader effects, meta-VN interfaces (virtual desktops, hijacked UI, glitching screens), and embedded 2D games in one language (`Aside`).

- **One stage, one lifecycle**: Functions drive flow, stage nodes build visuals, activities animate properties over time, and `scope` / `reading` own temporary nodes, tasks, and dialogue state.
- **Unrestricted composition**: Dialogue, choices, menus, custom shaders, audio, and 2D gameplay interleave freely in ordinary functions.

## 2. Crate boundaries

| Layer | Crates | Responsibility |
| --- | --- | --- |
| **Language & VM** | `aside-syntax`, `aside-compiler`, `aside-vm`, `aside-host`, `aside-host-macros`, `aside-std`, `aside-lsp` | Lossless syntax trees, compilation, embedded bytecode VM, host ABI, stdlib, and LSP. Completely independent of windowing, GPU, and media. |
| **Core & packaging** | `reel-core`, `reel-package`, `reel-storage` | Shared identities, resource budgets, asset readers, ASB/RTP/RPK formats, and atomic storage. |
| **Engine** | `reel-engine` | Sessions, stage and UI scripting, dialogue history, activities, scopes, reactive bindings, and checkpoint capture and restoration. |
| **UI, text & render** | `reel-ui`, `reel-text`, `reel-render` | Stage tree, Taffy layout, widgets, Parley/HarfRust text shaping and editing, WGPU (desktop/Android/Web) and GXM (PS Vita) rendering. |
| **Audio & media** | `reel-audio`, `reel-media` | Real-time lock-free audio mixing (Kira-based), CPAL / Vita `AudioOut`, software and Vita hardware (`AvPlayer` NV12) video decoding. |
| **Player & tooling** | `reel-player`, `reel-cli`, `reel-editor`, `reel-web`, `reel-android`, `reel-dev` | Platform adapters, main loop, resource loading, packaging/export CLI, WebGPU & Android entry points, and benchmark/validation tools. |

- Compiler output and packaged programs use B02. The loader admits only this format. Execution, source spans, and exception handlers share instruction boundaries. Inline caches belong to the running VM. A different receiver layout, a structural edit or a restored VM must never reuse an invalid lookup.
- Platform adapters own native handles. `aside-vm` and `reel-ui` currently forbid unsafe Rust.
- Borrowed upstream bases (`reel-ui` from Masonry, `reel-text` from Parley, `reel-audio` from Kira, `aside-syntax` from Rowan) stay in dedicated crates with preserved licenses and provenance.

## 3. Runtime architecture

`StoryRuntime` drives `AsideSessionUi`, which coordinates the engine’s `SessionVm`. The target ownership split assigns each responsibility to one of three layers.

1. **Platform** owns the event loop, surface lifecycle, asset readers and atomic storage.
2. **Player** owns rendering, decoded resources, media backends and input routing against the accepted frame.
3. **Session** owns script state, the stage, activities, dialogue and story progress.

- **Main loop**: Driven by input, active animations/clocks, background I/O completions, and GC. Idle scenes reuse the last accepted frame; `game.configure(frame_rate: ...)` sets continuous animation cadence.
- **Presented-frame input**: Hit testing, focus, pointer capture, and modal scopes always match the latest accepted frame. `GamepadConfirm` / `GamepadBack` map to Circle/Cross on Vita and South/East elsewhere.

## 4. Memory budgets and ownership

- **Accounting.** `BudgetPool` and `BudgetGroup` currently use shared accounts and tickets. They cover temporary storage, metadata, snapshots and completions as well as large resources. The target is to limit coarse physical domains such as the VM heap, textures, render targets, decoded assets, media buffers and mounted archive indexes.
- **Desktop defaults**: 1 GiB GPU resources, 1 GiB offscreen targets, 512 MiB CPU decoded assets.
- **PS Vita**: Sized from measured MAIN/CDRAM free space and contiguous video memory; `[vita].script_memory_mib` sets the startup VM heap cap.
- **Explicit lifetimes**: Removing a node or closing a `scope` cancels its owned tasks, activities, and media. Real-time audio callbacks never allocate, perform I/O, or block on the main thread.

## 5. Stage, layout, text, and rendering

- **Stage and reactivity.** A node has at most one parent. `bind` and `derive` drive property updates. Synchronous and resumable batches use the same property graph. A batch validates the proposed values and bindings together before publishing any of them. The host roots a suspended batch until completion or cancellation. Only live batches can resume. The heap determines whether a derived output is current, including the interval from task dispatch to callback entry. Some updates still read an entire property table. Field-level stage updates are a v2 target. Layout supports fixed stacks and Taffy flex and grid layouts.
- **Text**: `reel-text` handles font fallback, shaping, vertical writing modes, rich text, ruby, paint-only `reveal`, paragraph shrink-to-fit, and IME text editing.
- **Rendering.** UI commands feed WGPU on desktop, Android and Web, and GXM on PS Vita. Both backends use linear premultiplied color and sRGB output. The compact frame command format is a v2 target. Aside `effect` and `mask` shaders compile to WGSL or offline GXP for Vita.
- **Textures & video**: Supports `BC1`/`BC3`, `P8`, `RGBA8`/`RGBA16F`, `REELATL2` atlases, tiled mip pyramids, and GPU-sampled planar YUV420 / NV12 video (with optional `top_bottom` alpha). On Vita, hardware `AvPlayer` enforces one active decoder at a time.

## 6. Assets, media, and packaging

- **Resource resolution** (case-sensitive): desktop checks `resources/@<target>/` → `resources/@desktop/` → `resources/`; Vita and other targets check `resources/@<target>/` → `resources/`.
- **Releases**: Code ships in `game.asb`, externalized UTF-8 text and locale catalogs in `game.rtp`, and packed assets in `resources*.rpk` (or raw range-served entries with `game.web.json` on Web).
- **Audio & video**: Native audio streams large tracks and keeps small clips static. Video clocks follow actual PCM playback (or session time for silent video) across 0.25×–4× speed.

## 7. Story saves, history jump, and rollback

The current checkpoint format and the planned replay model have different restoration contracts.

- **Current saves.** `REELCHK2` records story data and resume information. `CheckpointLoad` initializes a candidate session and restores against the current script. The `std.random` v2 resource encodes its position as eight little-endian bytes with no graph edges. Earlier random descriptors and incompatible script changes can prevent restoration. The separate exact VM snapshot API uses format 10 to record byte-sized register indices, execution state, task stacks, open captures, boxed integers, native stream state, fixed instance layouts and one weak subscription per observed source. The snapshot preserves the scheduling order of live observers without retaining abandoned ones. Unpublished property batches restart from their rooted inputs after a restore. Their temporary indexes contain heap-local identities.
- **V2 target.** `StoryRunner` will replay a chapter from its entry data and recorded decisions in the same session. It will skip transient effects while seeking and reconcile stage and audio at commit. `story.record` and this replay model are planned interfaces.
- **Persistent data.** `persistent` storage is independent of individual story slots and survives rollback.
