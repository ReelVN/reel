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
| **Core & packaging** | `reel-core`, `reel-package`, `reel-storage` | Shared identities, coarse physical budgets, asset I/O traits, ASB/RTP/RPK archives, and atomic save writes. |
| **Engine** | `reel-engine` | Story sessions, stage/UI script APIs, dialogue/history, activities, scopes, reactive bindings, and Event-Sourced story save/rollback. |
| **UI, text & render** | `reel-ui`, `reel-text`, `reel-render` | Stage tree, Taffy layout, widgets, Parley/HarfRust text shaping and editing, WGPU (desktop/Android/Web) and GXM (PS Vita) rendering. |
| **Audio & media** | `reel-audio`, `reel-media` | Real-time lock-free audio mixing (Kira-based), CPAL / Vita `AudioOut`, software and Vita hardware (`AvPlayer` NV12) video decoding. |
| **Player & tooling** | `reel-player`, `reel-cli`, `reel-editor`, `reel-web`, `reel-android`, `reel-dev` | Platform adapters, main loop, resource loading, packaging/export CLI, WebGPU & Android entry points, and benchmark/validation tools. |

- Production crates enforce `#![forbid(unsafe_code)]`; native handles stay inside platform adapters (`wgpu`, `vita-native`, `cpal`, web/Android bindings).
- Borrowed upstream bases (`reel-ui` from Masonry, `reel-text` from Parley, `reel-audio` from Kira, `aside-syntax` from Rowan) stay in dedicated crates with preserved licenses and provenance.

## 3. Runtime architecture

The player separates cleanly into three layers:

1. **Platform**: OS event loop, window/surface lifecycle, filesystem/APK/HTTP asset readers, and atomic save storage.
2. **Player**: GPU renderer (`reel-render`), decoded asset/image caches, audio/video backends, and presented-frame input routing.
3. **Session**: Script VM, stage tree, activities, dialogue/reading state, and story save/rollback runner.

- **Main loop**: Driven by input, active animations/clocks, background I/O completions, and GC. Idle scenes reuse the last accepted frame; `game.configure(frame_rate: ...)` sets continuous animation cadence.
- **Presented-frame input**: Hit testing, focus, pointer capture, and modal scopes always match the latest accepted frame. `GamepadConfirm` / `GamepadBack` map to Circle/Cross on Vita and South/East elsewhere.

## 4. Memory budgets and ownership

- **Coarse physical domains only**: `BudgetPool` and `BudgetGroup` bound large physical memory pools—VM heap, GPU textures/render targets, CPU decoded images, audio/video buffers, and mounted archive indices. Small internal `Vec`s, per-frame scratch stacks, meshes, and metadata do not perform per-growth mutex accounting.
- **Desktop defaults**: 1 GiB GPU resources, 1 GiB offscreen targets, 512 MiB CPU decoded assets.
- **PS Vita**: Sized from measured MAIN/CDRAM free space and contiguous video memory; `[vita].script_memory_mib` sets the startup VM heap cap.
- **Explicit lifetimes**: Removing a node or closing a `scope` cancels its owned tasks, activities, and media. Real-time audio callbacks never allocate, perform I/O, or block on the main thread.

## 5. Stage, layout, text, and rendering

- **Stage & reactivity**: Nodes have at most one parent. `bind` and `derive` update properties reactively; stage sync applies dirty fields incrementally rather than re-parsing unchanged schemas. Layout uses fixed `stack` or Taffy flex/grid.
- **Text**: `reel-text` handles font fallback, shaping, vertical writing modes, rich text, ruby, paint-only `reveal`, paragraph shrink-to-fit, and IME text editing.
- **Rendering**: UI records compact draw commands rendered identically on WGPU (desktop/Android/Web) and GXM (PS Vita) in linear premultiplied color with sRGB output. Pure Aside `effect`/`mask` shaders lower to WGSL or offline Vita GXP (`psp2cgc`).
- **Textures & video**: Supports `BC1`/`BC3`, `P8`, `RGBA8`/`RGBA16F`, `REELATL2` atlases, tiled mip pyramids, and GPU-sampled planar YUV420 / NV12 video (with optional `top_bottom` alpha). On Vita, hardware `AvPlayer` enforces one active decoder at a time.

## 6. Assets, media, and packaging

- **Resource resolution** (case-sensitive): desktop checks `resources/@<target>/` → `resources/@desktop/` → `resources/`; Vita and other targets check `resources/@<target>/` → `resources/`.
- **Releases**: Code ships in `game.asb`, externalized UTF-8 text and locale catalogs in `game.rtp`, and packed assets in `resources*.rpk` (or raw range-served entries with `game.web.json` on Web).
- **Audio & video**: Native audio streams large tracks and keeps small clips static. Video clocks follow actual PCM playback (or session time for silent video) across 0.25×–4× speed.

## 7. Story saves, history jump, and rollback

Reel keeps persistence and rollback out of the VM core:

- **Story saves**: Capture serializable story state, chapter position/anchor, recorded choices/minigame outcomes (`story.record`), dialogue history, and thumbnail—never bytecode offsets or native handles. Saves remain stable across script edits and engine updates.
- **Rollback & history jump**: Re-enter the current chapter in fast-seek mode (suppressing transient animations/waits/SE and replaying recorded decisions) and reconcile the live stage and audio in place—preserving unchanged backgrounds, sprites, and BGM without restarting the VM.
- **Persistent meta-state**: `persistent` storage is stored independently of story slots and survives rollback, enabling unlocks, settings, and meta-VN features (such as remembering reloads/rollbacks).
