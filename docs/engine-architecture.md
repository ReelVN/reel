# Reel engine architecture

[简体中文](engine-architecture.zh.md) · [Engine documentation](README.md) · [Aside language specification](aside-language.md) · [Creator guide](https://reelvn.com/en/docs/quickstart)

This document defines cross-module boundaries, ownership contracts, and architectural invariants across Reel. Author-facing interface parameters and defaults live in English `///` comments beside their Rust declarations.

## Contents

- [1. Creator model](#1-creator-model)
- [2. Module responsibilities and boundaries](#2-module-responsibilities-and-boundaries)
- [3. Execution, waits, and scheduling](#3-execution-waits-and-scheduling)
- [4. Ownership, cancellation, and resource budgets](#4-ownership-cancellation-and-resource-budgets)
- [5. Stage, layout, reactivity, and text](#5-stage-layout-reactivity-and-text)
- [6. Input and presented frames](#6-input-and-presented-frames)
- [7. Drawing, effects, transitions, and GPU backends](#7-drawing-effects-transitions-and-gpu-backends)
- [8. Resource loading, prefetch, and media](#8-resource-loading-prefetch-and-media)
- [9. Dialogue, history, and reading](#9-dialogue-history-and-reading)
- [10. Saving, restoration, and system data](#10-saving-restoration-and-system-data)
- [11. Projects, packaging, localization, and editors](#11-projects-packaging-localization-and-editors)
- [12. Verification and maintenance](#12-verification-and-maintenance)

## 1. Creator model

Reel expresses visuals, dialogue, UI, stage direction, and embedded 2D games in Aside. Functions organize flow, stage nodes compose the scene, and activities express changes over time—all sharing one state, input, and lifetime model.

- **Entry points** — Builds start at `main` in `src/main.aside`. A preview entry must be an ordinary module-level function with no required arguments or captured variables.
- **Composition**: Simple views return nodes, interactive flows return values, and stateful components expose methods. Views expose named parts via structural types, menus return string-literal unions, and the VM checks dynamic values at function and binding boundaries.
- **Concurrency & scopes**: Ordinary functions `await` dialogue, activities, and interactions. `spawn` starts concurrent tasks; `sequence`, `parallel`, and `repeat` compose actions run via `action.run()`. A `scope` owns temporary nodes and tasks, while `reading` scopes dialogue, choices, history, and reading state.
- **Stage model**: All author APIs share one stage model for layout, images, text, styling, input, and effects over a black player background.

## 2. Module responsibilities and boundaries

| Module | Responsibility |
| --- | --- |
| `aside-syntax` | Immutable syntax trees, source ranges, and shared node ownership |
| `aside-compiler` | Lexing, parsing, semantic analysis, source types, formatting, and bytecode generation |
| `aside-vm` | Dynamic values, collection and text methods, execution stacks, GC, host calls, waits, faults, and snapshots |
| `aside-host`, `aside-host-macros` | Rust functions, properties, types, documentation, and ABI metadata |
| `aside-std` | Math, curves, random numbers, time, and fault queries |
| `aside-lsp` | Editor documents, project analysis, diagnostics, completion, hover, and navigation |
| `reel-core` | Identities, owned bytes, budgets, resource I/O, background work, and clock contracts |
| `reel-engine` | Sessions, creator-facing interfaces, dialogue, activities, scopes, save requests, and script adapters |
| `reel-ui` | Stage tree, layout, widgets, input, draw recording, and presented geometry |
| `reel-text` | Unicode analysis, shaping, line breaking, text layout, and editing |
| `reel-render` | Resource preparation for compiled frames, GPU compositing, presentation, and completion reclamation |
| `reel-player` | Distribution loading, session and UI assembly, resource loading, windows, platform input, and the main loop |
| `reel-audio` | Mixing, sounds, tracks, effects, and audio control queues |
| `reel-media` | Device output, audio and video decoding, streaming, and background reclamation |
| `reel-storage` | Atomic publication to file storage |
| `reel-package` | ASB, text packages, and resource archives |
| `reel-cli` | Project creation, checking, preview, builds, exports, and the Reel language service entry point |
| `reel-editor` | Reel API declarations and source checks shared by desktop and browser language services |
| `reel-web` | Compiled games, source previews and the browser language service |
| `reel-android` | Android NativeActivity entry point, APK and document access, and player startup |
| `reel-dev` | Repository checks, performance capture workflows, and report analysis |

- **Dependency isolation**: Aside depends only on Rust foundational crates; window and GPU types stay in platform adapters. `reel-ui` emits portable frames with owned data and resource leases, and production crates enforce `unsafe_code = "forbid"`. Source runs and compiled ASB packages share the same host registration and admission checks.
- **UI thread ownership**: The host UI thread owns the widget tree via a flat `tree_arena`; frames and presented geometry own the data they carry across threads. `reel-player::hal` defines host lifecycle and display contracts, while `reel-render`, `reel-media`, and `reel-storage` own their device contracts. `reel-player::distribution` opens the ASB, text pool, language index, and resource root for the shared session.
- **Web preview**: `reel-web` compiles `src/main.aside` for the `web` target, running generated WGSL shaders and page-supplied assets on the shared stage/render pipeline while a Web Worker runs `aside-lsp` + `reel-editor`.
- **Web releases** — The WebGPU player starts with the ASB and RTP (each at most 256 MiB) and `game.web.json` (version 1, at most 32 MiB). The manifest maps logical paths to byte ranges and BLAKE3 content hashes. Total game size has no loader cap. Ordinary entries are stored raw in RPK volumes. Demand reads and automatic prefetch share cancellable range requests and a bounded, best-effort browser cache. Both static hosting and `reel serve` must support byte ranges without transforming the stored bytes.
- **Browser media and saves** — Browser media elements stream content-addressed files from `media/` and feed Web Audio under browser activation rules. The player keeps media on the common stage and releases pending loads and media on close. The project save key isolates saves within an origin, independently of resource cache entries. Storage errors reach the script.
- **Android releases** — Each NativeActivity owns its Android event loop and drives the shared player and WGPU renderer. Destroying the activity ends its loop so a new activity can start in the same process. The platform adapter owns native handles, touches and surface suspension. The signed APK supplies the program and text. Resource volumes come from the same APK, installed Play asset packs or a user-selected data folder with read access. The player reads each file in place through its own seekable descriptor, bounded to the asset's byte range. Saves remain in app-private storage across updates. Reel enters the native player through the Android activity ABI.
- **Borrowed crates**: Maintained in single workspace crates with preserved licenses and provenance (UI from Masonry, text from Parley, audio mixing from Kira, syntax trees from Rowan); general-purpose algorithms use pinned crates (`taffy`, `harfrust`, `icu`, `symphonia`, `lyon`, `wgpu`).

## 3. Execution, waits, and scheduling

- **Animation wakeups** — Tweens and keyframes inside indefinitely running animations follow the presentation cadence. A loop boundary alone does not request an extra frame. The next sample processes each crossed boundary at its original logical time. Finite activities, explicit delays and clock ticks retain their deadlines.
- **Bytecode & loading**: Compiler and VM share one bytecode model. Module initialization finishes before `main` starts. Loading verifies code identity, native signatures, ABI, capabilities, and instructions, preserving source spans in faults. Read-only scalar leaf natives run directly inside VM slices using the same math/logic as ordinary host calls.
- **Slices & generators**: The VM runs within instruction, work, allocation, and clock limits, suspending cleanly via `BudgetYield`. Long operations execute in resumable slices and commit atomically on success (preserving prior user-callback side effects). Generators run on demand in the caller's task, keeping frame state across `yield` and running entered cleanup on `close()`.
- **Waits & ownership**: Every explicit `await` acts as a scheduling boundary, even on settled objects. Host waits settle at most once after matching session, owner, and generation. Waiters on a shared activity hold independent subscriptions; cancelling one waiter unsubscribes only itself. Property activities claim write ownership at the final binding source, while system layout clamping yields to active scroll ownership.
- **Host responses** — Once a claimed save or frame capture request accepts a response, the VM owns the result until it finishes rebuilding the script value or cancels the work. A second response for that request returns `false` even while the script is still waiting.
- **Main loop & clocks**: The loop ticks on input, active clocks/activities, resource completions, GC, or retirement work. `game.configure(frame_rate: ...)` sets the target cadence for continuous animation (defaulting to host refresh rate or 60 Hz); late samples advance straight to current time, and idle scenes reuse the accepted frame. Host advancement drains media, localization, and asset completions at loop entry, steps VM and derived batches up to publication boundaries, and sleeps until cross-thread wakeups or deadlines.
- **Asset wakeups** — The VM schedules unsubmitted reads and incremental copies. Once a read is in flight, the loader signals work through `AssetLoader::needs_poll` or an explicit host wake. A shared loader keeps unclaimed results visible to their consumer even if another consumer drains the worker events. Synchronizing the stage alone leaves blocked reads asleep.
- **OOM & suspension**: When a hard VM capacity limit blocks progress, the player runs a full GC and retries once; if still blocked, it exits cleanly with the source location and resource requirement. Session time freezes during host suspension, while stage animation, reading cadence, audio position, and `std::time` advance on their own clocks. When suspension interrupts a checkpoint capture, story time stays frozen from the start of capture until the host resumes.

## 4. Ownership, cancellation, and resource budgets

- **Handles and roots** — Sessions, tasks, nodes, scopes, and external requests have explicit identities. Copying a VM `Value` that refers to an object copies its handle. The host needs a VM root to retain that object across slices. Child blocks attach nodes during construction. `spawn` and `scope.spawn` bind work to an `owner` or enclosing scope.
- **Scope exit** — Calling `finish(value)` ends the scope and returns `value` from the enclosing `scope`, `reading`, or `stage.show` call. Cancelling the scope raises `ScopeCancelled` there. Both skip the remaining body, including any inner `finally` blocks. A body parked by `scope.wait()` never resumes. Put cleanup needed on both exits in a `finally` block around the enclosing call.
- **Revocation**: Revoking an owner closes new requests and waits first, then cancels tasks, clears VM roots, and retires external resources. Allowances return once physical release succeeds, and owner slots stay reserved until all recorded obligations finish.
- **Bounded accounting**: Containers and buffers account for capacity and reserve overlap before reallocation; owned data travels with its budget ticket. Domains sharing physical memory join a `BudgetGroup`, enforcing both per-domain and group ceilings on reservations and atomic transfers.
- **Reloadable payloads & queues**: Reloadable images/textures separate identity and metadata from CPU pixel payloads. Uploaders and saves hold read leases; once the GPU backend owns the matching version, unleased payloads may be reclaimed and later reloaded asynchronously by exact version via `Assets` while the last accepted frame stays visible. Background I/O, decode, and completion queues use fixed capacities that pre-reserve result slots and release stale results along their original ownership paths.
- **Memory ledgers**: Separate ledgers govern the VM heap, CPU input/decode/output, metadata, GPU residency, and offscreen/transient targets.
  - Desktop WGPU defaults: 1 GiB each for GPU resources and offscreen targets, 64 MiB for temporary render data, and 512 MiB for CPU decoded assets.
  - Vita: platform assembly sizes allowances from measured kernel MAIN/CDRAM free space and contiguous video memory. `[vita].script_memory_mib` requests a startup VM heap cap bounded by available MAIN memory (accounting for live and replacement VMs coexisting during restore plus shared code).
  - See [reel-core](../crates/reel-core/src/lib.rs) and [aside-vm](../crates/aside-vm/src/lib.rs).

## 5. Stage, layout, reactivity, and text

- **Property order** — Stage constructors and `with` follow the registered schema. Node-specific properties precede common layout properties. A layered image takes its layers first. Tweens take all animation endpoints before `from`. Compile scripts with the engine that will run them.
- **Tree topology**: Each node has at most one logical parent. Constructors return unattached nodes; `add` attaches children, `stage.replace` installs a new root (retiring the old tree), `remove` retires the removed subtree, `move` reorders within the same parent, and `reparent` transfers an attached subtree while keeping node identity, callbacks, activities, and media (updating input eligibility to the new ancestry). Topology changes commit after validation and preparation. `layered_image` composes bound layers by array slot and reuses unchanged positions.
- **Layered image color** — Each image slot inherits color adjustments from the container unless its descriptor supplies that individual adjustment. Removing an override restores inheritance. Adjustments use the ordinary image draw before layer blending and preserve slot identity.
- **Motion** — Named numeric fields on an observable model table can drive several layers of a portrait. Motion and keyframe descriptions use the same property claims, clock, composition, cancellation and restoration as stage tweens. A removed field loses its animation and inserting the same name cannot transfer ownership. Logical saves refer to field names. Ordinary node ancestry provides joint transforms.
- **Pose evaluation** — A timed clip holds one set of property claims across all its keys. Each sample resolves the current segment directly. After timed actions settle, pose mixers interpolate or add live input channels, then damped springs follow the result. Within each pass, independent controls run in launch order. Drivers use the same ownership and pause rules as other actions. They sleep with an unchanged scene once springs settle. Logical saves keep the input references, current values and spring velocities.
- **Image deformation** — Each fitted image uses a single displacement grid or a bounded set of same-size grids mixed by named model fields. Projection samples the settled pose once per update. Recorded draws own the resulting immutable grid and an independent overall weight. The grid counts against the CPU output budget until its last owner releases it. UVs, layout and input retain the original box. Deformation excludes corner mapping, nine-slicing and repetition. Desktop and Vita share indexed triangles and sampling. Saves retain authored grids, pose references and weights, never renderer buffers.
- **Particles** — Emission batches share a node clock and source image. Each sprite samples immutable size and opacity curves at its own normalized age. Curve storage is budgeted at emission and shared with retained views. Sampling runs in the common sprite path without per-sprite script calls.
- **Temporary pages** — `stage.show` opens a scope owned by the parent. The builder receives that scope and returns one unattached node. Reel mounts the node and waits for the page to close, following the same rules as `scope.add` and `scope.wait()`. Input and modality follow the node’s usual rules. Builder or mount errors propagate after cleanup. Removing the parent cancels the page. Use an explicit `scope` to mount several nodes separately or start work between mounting and waiting.
- **Projection & layout**: Stage projection tracks weak dependencies on properties, shared effects, and scoped overlays through a bounded VM write log; object retirement clears dependent subscriptions in one pass. Fixed layouts use `stack`, flex/grid containers use Taffy, and the logical canvas maps to the display via contain fitting. `camera` and `camera_plane` project world layers while keeping sibling HUD layers outside the camera.
- **Lists & reactivity**: `list` keys and reuses rows; virtualized lists materialize rows around the nearest scroll owner's visible viewport plus bounded overscan. `bind` connects property references and `derive` tracks reads lazily, flushing upstream recomputations and committing settled batches before stage projection. Scoped `override` and `offset` layers unwind on scope exit.
- **Property batches** — Stage configuration and text editing keep a private plan in the native continuation. The VM derives the next work requirement from that plan and the current heap. The host supplies the original writes when preparing and committing the batch.
- **Numeric bindings** — One observable field can drive multiple properties with independent scales and offsets. The VM applies each mapping while propagating the same write, without running a script callback. Logical saves retain the source address and coefficients. When an observable field is itself bound, restoration reconnects the binding after its source becomes available, even when the destination was saved first.
- **Skins & native controls**: `appearance` merges base and interaction states (`highlight`, `hover`, `focus_visible`, `pressed`, `disabled`) onto a stable node identity. Composite controls (`page_stack`, `tab_bar`, `slider`, `scrollbar`, `progress_bar`, `tooltip`) run layout, input, and spring/scroll animations in Rust; page factories execute synchronously in ordinary Tasks.
- **Feedback & capture**: `feedback_alpha` and `feedback_paused` composite the prior completed output at 60 Hz over the subtree; read-only captures lease that tick's completed output until released.
- **Text**: `reel-text` handles font fallback, shaping, line breaking, vertical writing axes, rich text (styles, ruby, links, inline timing), paint-only `reveal` / `reveal_fades`, and transactional IME/text editing. See [Stage](../crates/reel-ui/src/stage), [authoring nodes](../crates/reel-engine/src/aside/stage.rs), and [reel-text](../crates/reel-text/src/lib.rs).
- **Paragraph fitting** — The shared label lays out the full styled text before reveal. Wrap-first fitting preserves explicit breaks, follows the soft-wrap policy and measures the inline and block axes, including line spacing and ruby. An unconstrained block grows naturally. If the paragraph overflows, it reflows at the largest uniform scale that fits, down to the minimum. All content and the existing clip policy survive overflow at that minimum. Drawing, link hit testing and caret placement share the selected layout.

## 6. Input and presented frames

Input must match the latest accepted frame. Layout and drawing produce an immutable frame candidate with a frozen copy of its geometry.

1. **Prepare**. While assets load or in-flight GPU work drains, the coordinator keeps the candidate in `Preparing`. Scripts and input continue to run.
2. **Accept**. Once the frame is accepted, input routing, hit testing, and modal eligibility switch to its geometry together.
3. **Reject or invalidate**. If preparation or submission fails, the previous frame stays active. `SurfaceEpoch` and device generations identify stale candidates after resize, exposure, or device loss.

The stage can sample the running session's accepted frame count and logical time without requesting a frame. Count each accepted, fully prepared projection once, independently of presentation waits. The sample measures submission progress and does not track display refreshes.

The player tracks both focus loss and focus gain while game settings and fonts load. Pointer capture belongs to a gesture and a node. It ends when the node is hidden, disabled, or retired, when focus is lost, or when the modal scope changes. Keyboard and gamepad inputs map to named actions. Each input advances the story at most once. `GamepadConfirm` and `GamepadBack` map to Circle and Cross on Vita and to South and East elsewhere.

Glyph preparation separates CPU deduplication and rasterization from atlas allocation and ordered GPU uploads. Screenshots use a dedicated offscreen target within the shared device budget. The player rejects a capture if a feedback subtree could reveal excluded pixels from its current or previous output.

## 7. Drawing, effects, transitions, and GPU backends

- **Shared render planning**: UI records a `VisualLayerPlan` compiled into an immutable `RenderFrame` holding resource leases under command, work, and byte limits. WGPU and GXM backends share coordinate composition, clipping, index-buffer merging, sprite instancing, opaque occlusion culling, and offscreen target lifetimes. For non-default group blends, both backends isolate the source and sample a snapshot of the backdrop in painter's order.
- **Color & shaders**: Compositing runs in linear premultiplied color and encodes sRGB at output. Pure Aside `effect` and `mask` functions compile to portable definitions (`REELFXD1`) and lower to WGSL on desktop, Android and Web or offline `psp2cgc` GXP shaders (`REELSHD2`) on Vita, reusing programs and uniforms across nodes and frames. The shared shader descriptor owns the portable program layout and the rule for including an alpha coverage variant. Each backend enforces its own binding limits when using a variant.
- **Transitions**: `stage.transition` freezes the accepted old frame and builds the target subtree in a script callback, starting progression once the target frame is accepted. During fast-forward, `skip: "finish"` transitions present the target immediately upon acceptance.
- **Textures & video**: Prepared textures separate logical coordinates, visible texel dimensions, and padded storage dimensions, supporting `BC1`/`BC3` (linear and sRGB), `P8`, `RGB888`/`RGBA8`/`RGBA16F`, `YUV422`, `REELATL2` atlases, and tiled mip manifests. Native video frames use planar YUV420 or NV12 (with optional `top_bottom` `alpha_layout` on images and videos) and convert color in GPU sampling. The browser supplies decoded RGBA frames to the same stage.
- **Backends**: WGPU drives desktop, Android and Web. Device requests stay within adapter limits, and effects use the resulting device limits for admission. Vita GXM places source images and software video planes in CPU-uncached MAIN memory and glyph atlases, render targets, and scanout buffers in CDRAM, reclaiming resources via scene/transfer fences and display-queue sync objects. See [reel-ui](../crates/reel-ui/src/lib.rs) and [reel-render](../crates/reel-render/src/lib.rs).

## 8. Resource loading, prefetch, and media

Resource paths are case-sensitive in loose files and archives. Preview, editor, and export tools search the following roots in order and use the first match.

| Target | Search order |
| --- | --- |
| Windows, Linux, macOS | `resources/@<target>/` → `resources/@desktop/` → `resources/` |
| Vita and other targets | `resources/@<target>/` → `resources/` |

Overlay roots must be real directories. Source previews can layer prepared files over loose assets. When mounting an archive, `AssetIo` charges its compact index to the `Metadata` budget. Workers reuse scratch space to stream compressed entries in 64 KiB logical blocks. Contiguous, unfragmented MP4s support direct range reads.

Media streams set soft deadlines from buffered playback time, giving real-time reads priority over ordinary assets and prefetch. When a prefetched asset becomes visible, its queued reads and decodes move to `Visible` priority in place.

### Resource prefetch contract

Visible demand takes priority. Explicit hints enter the bounded prediction list ahead of build-time lookahead. Fast-forward suspends prefetch. Speculative images use a bounded share of the resident asset budget and can be reused briefly across transitions.

1. **Explicit hints (`assets.prefetch` / `scope.prefetch`)** — Scripts, data-driven engines, and minigames can give non-blocking hints. Hints tied to a `scope` expire on exit, carry no checkpoint state, and ignore load failures.
2. **Structural UI prefetch**: Inactive `image_skin` states, active `stage.transition` masks, approaching fixed-size images, and virtual list / tile viewport overscan.
3. **Build-time literal lookahead**: Builds record image-like string literals near story waits and page factories in a compact package table (validated against the target's logical resources) for lookup by function and wait site.

### Audio and video playback

[reel-audio](../crates/reel-audio/src/lib.rs) mixes native audio. [reel-media](../crates/reel-media/src/lib.rs) sends it to CPAL on desktop and Android or `AudioOut` on Vita. Native players select static or streaming playback based on decoded PCM size and memory limits. The real-time callback never allocates, performs file I/O or waits for the main thread. Maintenance threads reclaim retired sounds and renderers through bounded lock-free queues.

`reel-audio` reports the segment storage reserved by one static sound queue, including its transfer rings and renderer buffers. `reel-media` adds the playback bounds, stream controls, queue endpoints and voice caches to the host budget. PCM residency is charged separately.

`Playback.level()` samples the latest audio block’s absolute peak across channels, clamped to 0..1 after playback gain, ducking, fades and pan, before group and master gain. It returns zero before output, while paused or suspended, after termination, for video and on unsupported backends. Sampling is nonreactive. The peak neither schedules frames nor enters saves.

Video playback uses a bounded number of decoders. Desktop and Android decode in software. Vita reads NV12 frames from `AvPlayer` without an extra copy. Web uses browser media clocks and routes audio through Web Audio. Live and restoring sessions share a budget for retained RGBA frames.

## 9. Dialogue, history, and reading

- **Dialogue & history**: Submitting dialogue constructs a line group, reserves its history row, and updates read-only models (`dialogue`, rich-text styling, `lines`). Advancing completes the current reveal before ending the wait. Lines may carry plain-data `portrait` metadata, ordered `voices` track paths, and `notes` (`speech.note_history`), bounded by `history_limit` and `history_bytes`.
- **Reading contexts**: `reading` scopes local dialogue, choices, history, auto-read, and pause state across UI switches. Typewriter reveal steps by graphemes and inline timing on the reading clock, pausing while images prepare until presentation. Read progress keys on declared `flow`/`point` call paths across locale switches and code updates.
- **Fast-forward**: Advances through skippable dialogue and finite `skip: "finish"` activities, coalescing intervals when the main task can proceed immediately while stopping at unread lines, choices, and protected presentations.

## 10. Saving, restoration, and system data

Story saves record the `Root` and `State` graphs, enum and typed-array contracts, `flow` and `point` continuations, active `Reading` state, paged history, activities, clocks, and the descriptors needed to rebuild nodes and media. Bytecode offsets and device handles stay out of the save.

The typed graph uses separate adapters for the two directions. `CaptureReferences` reads identities and named edges from the frozen session. `RestoreReferences` borrows candidate services exclusively to allocate identities, reconnect edges, and finish reconstruction in bounded steps. The graph passes the object's `LogicalReference` to each field and completion step, and roots each new value before yielding.

- **Save**. The session freezes at a safe point. Capture proceeds in slices with work and byte limits while audio continues. `reel-storage` publishes the checkpoint and thumbnail atomically. On Vita, a commit record selects the current generation. Read-only inspection remains available during capture. Ordinary mutable access waits until capture finishes. Hosts must explicitly interrupt capture before delivering input that changes the frozen session.
- **Copy**. The storage worker checks the compressed stream and decompressed size as it stages the copy. A failed check or write leaves the destination intact. Compatibility with the current game code is checked on restore.
- **Restore**. The player builds an isolated candidate session against current code, reconnects `Root` services through `run_flow`, and rebuilds views, validators, and handles. It switches sessions only when the candidate frame can be presented.
  - Before `run_flow`, the candidate's main task cannot wait for a frame that requires this switch. Directly awaiting a pending presentation, screen capture, or focus change raises a catchable error at the `await` site. For presentation only that wait fails. For capture and focus changes the request itself fails.
  - Creating a request, waiting in a background task, and awaiting an already settled result retain their usual behavior. This restriction ends at `run_flow` and does not apply to the restored continuation.

`persistent` saves global settings and unlocks atomically outside story slots. `saves.track_history` keeps a bounded set of in-memory checkpoints for jumps from the backlog. History capture budgets media encoding and story traversal separately under one deadline.

## 11. Projects, packaging, localization, and editors

`reel init` creates a runnable story, a font, and its license in the requested directory. It never replaces existing files.

Project commands search the starting directory and its ancestors for `src/main.aside`. This file defines the `main` module and the default entry is `main::main`. An import of `game` resolves to `src/mod.aside`, while `game::story` resolves to `src/story.aside`. The project's `resources.toml` configures per-target texture, atlas, tile, image, audio, video, font, and copy rules.

`reel check` and `reel dev` accept the same starting directory and `--entry`. Both load the main module, the selected module, and their imports. `reel check` validates the entry, checks section names in `distribution.toml`, and detects resource paths that conflict with generated translation catalogs. It neither launches the player nor writes a build. Build and export always use `main::main`.

`reel check`, `reel dev`, `reel build`, and `reel export` share compiler metadata and resource lookup rules. The `build/` directory holds build products and caches. Both release commands strip source maps. They differ in how they store the original text.

| Command | Default output |
| --- | --- |
| `reel build --release` | `build/release/game.asb` holds the program and original text. Translation catalogs and shaders can live in separate archives. |
| `reel export --release` | The export includes `game.asb`, `game.rtp` with the original text, and packaged resources. Regular exports go under `dist/<target>/<profile>/`. |
| `reel export --release -t vita --runtime PATH` | The VPK and `data/<TITLE_ID>/` go under `dist/vita/<TITLE_ID>/`. Supply a compiled Vita SELF or a directory containing `eboot.bin`. |
| `reel export --release -t vita --data-only` | Game data goes to `dist/vita/release/`. This skips the player and VPK. |
| `reel export --release -t web` | A static site in `dist/web/release/` with the compiled game, JavaScript and WebAssembly. Serve over HTTPS or localhost. |
| `reel serve [DIRECTORY]` | Preview an exported website on the loopback address only. Defaults to `dist/web/release/`. |
| `reel export --release -t android` | For direct installation, an unsigned APK in `dist/android/release/` with an optional `data/` directory of RPK volumes. Play delivery produces an unsigned Android App Bundle with install-time asset packs. |

Desktop releases use `[desktop]` in `distribution.toml` for application identity, icon, and title. Exporting for a different desktop OS requires `--runtime PATH` or `--data-only`. Vita VPKs require `title_id`, `title`, and `version` in `[vita]`. On the device, the player reads data from `ux0:/data/reel/games/<TITLE_ID>/`. See the [Reel package format](../crates/reel-package/FORMAT.md) for file layouts.

Web and Android use the selected target for `build.target`, resource overlays and conversion. The runtime comes from the tool bundle or `--runtime PATH`. Neither target falls back to a desktop executable. `--data-only` skips the platform wrapper and exports the same compiled game files.

The editor and `reel check` identify literal resource paths by the resolved host function and parameter. Missing files produce warnings at the individual paths, including each `image_skin` state and the source in `audio.queue`. Paths computed at runtime fall outside this check.

`tr` keeps source and translations together for compile-time indexing and atomic locale changes at runtime. Desktop and browser editors share `aside-lsp`, `reel-editor`, and the same Rust declarations.

## 12. Verification and maintenance

Unit tests live with their owning modules. The [CLI integration tests](../crates/reel-cli/tests) exercise source and packaged stories. [Project scenarios](../crates/reel-cli/tests/project_scenarios.rs) cover end-to-end workflows. Store logs and captures under the ignored `target/reel-artifacts/` directory.

For performance comparisons, alternate baseline and candidate runs using the same packages and canvas sizes. Use 60 Hz (16.67 ms per frame) as the reference budget. Record cold and warm visits separately, along with fast-forward stops and peak residency. Measure Vita GXM behavior on the device.

See [reel-dev](../crates/reel-dev/README.md) for repository checks, `package-size`, `save-inspect`, `debug`, and `perf`. Mark platform behavior as verified only after running it on the target device.
