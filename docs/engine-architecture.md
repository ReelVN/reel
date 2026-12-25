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
| **Engine** | `reel-engine` | Sessions, stage and UI scripting, dialogue history, activities, scopes, reactive bindings, and chapter replay. |
| **UI, text & render** | `reel-ui`, `reel-text`, `reel-render` | Stage tree, Taffy layout, widgets, Parley/HarfRust text shaping and editing, WGPU (desktop/Android/Web) and GXM (PS Vita) rendering. |
| **Audio & media** | `reel-audio`, `reel-media` | Real-time lock-free audio mixing (Kira-based), CPAL / Vita `AudioOut`, software and Vita hardware (`AvPlayer` NV12) video decoding. |
| **Player & tooling** | `reel-player`, `reel-cli`, `reel-editor`, `reel-web`, `reel-android`, `reel-dev` | Platform adapters, main loop, resource loading, packaging/export CLI, WebGPU & Android entry points, and benchmark/validation tools. |

- Compiler output and packaged programs use B02. The loader admits only this format. Execution, source spans, and exception handlers share instruction boundaries. Inline caches belong to the running VM. A different receiver layout, a structural edit or a restored VM must never reuse an invalid lookup.
- Reel resolves a native operation from one `NativeBinding` declaration. Its handler, ABI contract, editor signature, English documentation and replay policy travel together. Only the host interprets `Pure`, `Recorded`, `LiveOnly` and `Forbidden`.
- The editor and packager select the same target branches for audio and effect checks. Diagnostics refer to the original source span, including imported functions. The editor reads the current project snapshot with unsaved buffers.
- Platform adapters own native handles. `aside-vm` and `reel-ui` currently forbid unsafe Rust.
- Borrowed upstream bases (`reel-ui` from Masonry, `reel-text` from Parley, `reel-audio` from Kira, `aside-syntax` from Rowan) stay in dedicated crates with preserved licenses and provenance.

## 3. Runtime architecture

The v2 host boundary has one owner per layer. A live game uses the same path as the session diagnostic.

1. **Platform** owns native handles, surfaces, clocks, input devices, storage and device recovery.
2. **Player** routes input against the accepted view. It owns frame candidates, surface generations, mounted resources, presentation and the long-lived media service. Dropping a script scope retires its own playback and leaves transferred voices running.
3. **Session** owns one VM, tasks, scopes, the authoritative stage, reading, animation tracks, optional chapter replay and logical playback. `Session::step` consumes time, admitted events, results or a frame receipt and reports work, stage changes, asynchronous requests and termination. Synchronous host calls return within the session. Scope cleanup owns the VM root cursor and waits only for work that still belongs to its generation.

- **Main loop**: Driven by input, active animations/clocks, background I/O completions, and GC. Idle scenes reuse the last accepted frame; `game.configure(frame_rate: ...)` sets continuous animation cadence.
- **Presented-frame input**: Only the matching candidate and surface receipt updates hit geometry and publishes the candidate's accessibility update to the host. A refusal keeps the accepted view while the player rebuilds from the authoritative stage. A press belongs to its target, permissions and input scope. A release uses the latest accepted geometry. Animation preserves drag ownership, and a control activation cannot advance the dialogue. `GamepadConfirm` / `GamepadBack` map to Circle/Cross on Vita and South/East elsewhere.

## 4. Memory budgets and ownership

- **Accounting.** The VM owns its heap limit. Reel accounts for images, decode workspaces, PCM and video buffers, GPU textures, render targets and archive blocks in six physical domains. Each allocation owner pairs `BudgetPool::try_reserve(domain, bytes)` with `release(domain, bytes)`. Domains sharing a pool report their simultaneous peak. Frame candidates, registry entries and audio activity slots are bounded by count. Geometry, input paths, frame commands and queue metadata follow their owners without separate byte charges. Frame copies and archive references share the underlying allocation until its last owner releases it.
- **Desktop defaults**: 1 GiB GPU resources, 1 GiB offscreen targets, 512 MiB CPU decoded assets.
- **PS Vita**: Sized from measured MAIN/CDRAM free space and contiguous video memory; `[vita].script_memory_mib` sets the startup VM heap cap.
- **Explicit lifetimes**: Removing a node or closing a `scope` cancels its owned tasks, activities, and media. Real-time audio callbacks never allocate, perform I/O, wait for the main thread or release the last owner of a heavy resource.

## 5. Stage, layout, text, and rendering

- **Stage and reactivity.** A node has at most one parent. `bind` and `derive` drive property updates. Synchronous and resumable batches use the same property graph. A batch validates the proposed values and bindings together before publishing any of them. The host roots a suspended batch until completion or cancellation. Only live batches can resume. The heap determines whether a derived output is current, including the interval from task dispatch to callback entry. The VM coalesces notifications by watched object and field until its host accepts them. Reel maps these changes and shared dependencies to each node’s property schema. A mounted tree decodes the affected fields together at synchronization. Rust animation tracks sample values into the same property graph. Layout supports fixed stacks and Taffy flex and grid layouts.
- **Text**: `reel-text` handles font fallback, shaping, vertical writing modes, rich text, ruby, paint-only `reveal`, paragraph shrink-to-fit, and IME text editing.
- **Rendering.** UI commands feed WGPU on desktop, Android and Web, and GXM on PS Vita. Both backends share the replay schedule and effect input selection. They use linear premultiplied color and sRGB output. Only successful presentation or an accepted headless submission advances feedback history. A rejected frame or capture leaves it intact. `RecordedSource::compile` consumes one live recording and its transition inputs in one call. A failed compile cancels the candidate and releases its resources. Retention and archive restoration can span frames. Each frame and mask stores ordered headers of at most 64 bytes and four flat arrays for clips, groups, contexts and draws. External producers occupy draw slots. A command range borrows its payloads from the same drawing. Archives carry the payloads in paint order and omit transient indices and recording identities. Aside `effect` and `mask` shaders compile to WGSL or offline GXP for Vita.
- **Textures & video**. Export and preview resize images, trim transparent margins by default and encode lossless WebP. A 20-byte little-endian prefix stores the original width and height and scaled trim offset (four u32) plus the untrimmed scaled dimensions (two u16). Layout, input, slices and source rectangles stay in original pixels. In-memory image bytes, stage captures and save thumbnails use plain WebP without the prefix. Disable trimming for masks with `trim = false`. WGPU and Vita GXM sample RGBA8 images and YUV420 / NV12 video including `top_bottom` alpha. Internal offscreen targets prefer RGBA16F where available. Vita AvPlayer permits one active decoder.

## 6. Assets, media, and packaging

- **Resource resolution** (case-sensitive): desktop checks `resources/@<target>/` → `resources/@desktop/` → `resources/`; Vita and other targets check `resources/@<target>/` → `resources/`.
- **Distribution files.** ASB 4 places executable B02 blocks after the startup directory. Each block carries its own content digest in the directory and may use LZ4. The native player retains the admitted file and the Web player requests ranges from it. Release exports write code to `game.asb`, externalized UTF-8 text and locale catalogs to `game.rtp`, and assets by kind to `image.rpk`, `audio.rpk`, `video.rpk` and `data.rpk`. Empty kinds are omitted. Only a platform file limit can split a kind into `_02`, `_03` and subsequent volumes. Web serves browser media as separate files. The text index identifies an uncompressed pool. Players read only the pages needed for the current strings. Native mounts resolve the relative volume paths in the ASB. The Web player uses `game.web.json` revision 4 and byte ranges for all archives in ASB order, starting with text.
- **Game identity.** The root `game_id` in `distribution.toml` is a stable 1–128 byte UTF-8 identifier. `reel init` writes it. An unconfigured project uses its directory name. ASB 4 and REELPAK 2 headers share the ID across releases. A resource volume exported with the same ID can be renamed to `patch_zh.rpk`. Android uses its app data directory for local patches. Web mounts the published manifest. Native directory launches mount matching `patch*.rpk` after the base volumes in ascending ASCII filename order across the game directory and `patches/`. The subdirectory wins a filename tie. A wrong ID fails the mount. Later volumes override earlier paths. The original text pool stays bound to its ASB text volume.
- **Resource export.** The CLI selects target variants once. Images and audio use automatic recipes, with optional overrides in `resources.toml`. A release streams converted entries into staged volumes. For each unchanged logical path, source BLAKE3 and recipe digest it copies stored bytes from the previous distribution. Web keeps separately addressable browser media. A failed export leaves the published game intact. Source preview owns temporary conversions for its lifetime. It keeps no persistent object cache.
- **Volume identity.** ASB 4 lists the text volume, if present, followed by resource volumes in manifest order. Each record contains the kind, byte length and BLAKE3 digest of the volume game ID and encoded index. Mounting checks those records before publishing any assets. Native playback reuses the mounted files and indexes for text and subsequent reads.
- **Byte ownership.** Asset loaders return a single owned buffer. The VM admits its capacity as immutable bytes, then the loader's input reservation is released. Capture responses use the same heap transfer. Failure or cancellation drops the buffer.
- **Audio & video**. The authoring build imports WAV, FLAC, Ogg Vorbis, MP3, M4A and AAC. Export and preview keep logical paths and produce mono or stereo Ogg Opus. A `voice` or `voices` directory selects 64 kbps, other tracks default to 96 kbps and an explicit bitrate takes priority. Compatible Opus passes through unchanged unless a different bitrate is requested. Resampling preserves loop positions on the 48 kHz timeline. Script playback ranges and loops use audible time. Native releases decode only Opus for standalone audio, streaming long tracks and keeping short clips resident. MP4 video can retain AAC. Video clocks follow PCM playback or session time for silent video at 0.25×–4×.
- **Web audio**. Web exports serve Ogg Opus as `audio/ogg` through browser media elements. [Safari 18.4](https://webkit.org/blog/16574/webkit-features-in-safari-18-4/) added this container and codec combination on macOS 15.4, iOS/iPadOS 18.4 and visionOS 2.4. Earlier systems need a browser with Ogg Opus playback.

## 7. Story saves, history jump, and rollback

**V2 cutover contract.** A plain script can run without story services. `story.play` consumes its ticket and parks the caller before starting an ordinary chapter function with a deep copy of the entry data. The caller's stack stays out of saves. Replayable code may change its own state, with writes through mutable globals and external captures rejected at the boundary.

- **Story saves.** Each slot contains game, format, story and chapter identities, entry data, ordered completed events, a pending interaction, reading presentation, bounded history and a thumbnail. Events identify the site, occurrence, kind and stable key or guard and carry either a value or an error. Changing text, translation, display order or purely visual effects preserves compatibility. A calculation change requires a new story version. An unsupported version or a missing, extra or mismatched event rejects the jump and keeps the live scene.
- **Effects.** The host replays deterministic operations on draft state, consumes recorded outcomes once, suppresses transient effects and rejects forbidden calls. `story.record` runs gameplay in a temporary scope and records its serializable result. Authors control saving and rollback. History is bounded by both count and retained bytes. Only an accepted new choice truncates the abandoned future.
- **Handoff.** One session can prepare one jump at a time. Keep the previous scene and audio alive until the bridge accepts the matching target frame on the current surface. Preserve a continuing music source only when the resource revision, slot, playback interval, loop, queue and time policy agree. On a single-decoder device, accepting the prepared video cover commits the jump. A later decoder failure leaves the cover visible and reports a playback error.
- **Persistent data.** `persistent` storage is independent of individual story slots and survives rollback.
