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
- [8. Resource loading and media](#8-resource-loading-and-media)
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
- **Source compilation** — By default, `reel-engine` and `reel-player` load compiled stories using shared declarations and bytecode verification. Story admission checks the initializer and entry independently of compiler diagnostics. The `reel-engine/authoring` feature enables the Aside frontend, syntax tree and `SourceError` on any target. The CLI, editor and Web source preview enable it explicitly. Exported Web games use `reel-web` with default features disabled.
- **Script dictionaries** — Aside uses `dict` for an ordered mutable mapping. Rust types and variants representing that script value use `Dict`. The VM charges keys, values and index storage to the same heap budget as before. Jump tables, symbol tables, `ResumeTable` and archive directories retain their own contracts.
- **UI thread ownership**: The host UI thread owns the widget tree via a flat `tree_arena`; frames and presented geometry own the data they carry across threads. `reel-player::hal` defines host lifecycle and display contracts, while `reel-render`, `reel-media`, and `reel-storage` own their device contracts. `reel-player::distribution` opens the ASB, text pool, language index, and resource root for the shared session.
- **File-backed launches** — Desktop and Vita consume a `FileStory` once. Its `FileAssets` binds the target to a directory or selects archives. Prepared files override a directory while preserving target-specific lookup for other paths. Archives may use a loose directory or a prepared file map as an overlay. Unmapped paths in that map resolve only from archives. Desktop derives the default save identity from the source directory or the ASB directory, independently of archive overlays. Android and Web mount their own readers. `AssetOptions` sets budgets for any reader.
- **Session resources** — The host mounts assets before constructing the session. The UI, asset reads and language catalogs share that service from the first initializer onward. New games and restore candidates reuse the mount and language index with fresh requests and leases. The VM shares its verified program, continuation table, effect definitions and source catalogs with the next session. Each session owns its active language selection, loaded catalogs and pending reads.
- **Web preview**: `reel-web` compiles `src/main.aside` for the `web` target, running generated WGSL shaders and page-supplied assets on the shared stage/render pipeline while a Web Worker runs `aside-lsp` + `reel-editor`.
- **Web releases** — The WebGPU player starts with the ASB and RTP (each at most 256 MiB) and `game.web.json` (version 1, at most 32 MiB). The manifest maps logical paths to byte ranges and BLAKE3 content hashes. Total game size has no loader cap. Ordinary entries are stored raw in RPK volumes. On-demand reads use cancellable range requests and a bounded, best-effort browser cache. Both static hosting and `reel serve` must support byte ranges without transforming the stored bytes.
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
- **Asset wakeups** — The VM schedules new reads and incremental copies. Each deferred read waits for a change in `AssetLoader::admission_revision` before retrying. The loader wakes the host when capacity returns or the loader closes. Once a read is in flight, the loader signals work through `AssetLoader::needs_poll` or an explicit host wake. A shared loader keeps unclaimed results visible to their consumer even if another consumer drains the worker events. Synchronizing the stage alone leaves blocked reads asleep.
- **Asset scheduling** — The host advances shared asset IO and decoding once per maintenance turn. New requests may be submitted during the turn. Taking a result consumes no additional worker budget. The VM calls `CatalogLoader::maintain` once before polling a batch of locale candidates. Independent media readers drive their own IO.
- **Queue admission** — A rejected request stays with its caller. A disabled queue reports `Unsupported`, and a request that exceeds the queue's byte limit on its own reports `InvalidRequest`. Only temporary contention for request slots or bytes reports `Busy`. The caller can retry when a worker or another consumer releases capacity. `Unavailable` requires a service-specific recovery path, such as reopening audio output.
- **Hard capacity limits** — The player completes a GC cycle and retries each blocked task step once. A yield without progress, another task's work and host maintenance preserve that retry. When the same step still fails, the player reports the source location and resource requirement. Failure while preparing a restore discards only the candidate. A later step gets its own retry, even in the same VM slice.
- **Host calls and deliveries** — A session exposes at most one outstanding native ticket or one unconsumed delivery across ordinary and derived tasks. Incremental argument decoding belongs to that ticket until the VM accepts a response or the owning task is cancelled. Reactive-only stepping can resume an outstanding derived call and waits behind an ordinary one. Retained return values have their own lifetime.
- **Suspension** — Session time freezes during host suspension, while stage animation, reading cadence, audio position, and `std::time` advance on their own clocks. When suspension interrupts a checkpoint capture, story time stays frozen from the start of capture until the host resumes.

## 4. Ownership, cancellation, and resource budgets

- **Handles and roots** — Sessions, tasks, nodes, scopes, and external requests have explicit identities. Copying a VM `Value` that refers to an object copies its handle. The host needs a VM root to retain that object across slices. Child blocks attach nodes during construction. `spawn` and `scope.spawn` bind work to an `owner` or enclosing scope.
- **Scope exit** — Calling `finish(value)` ends the scope and returns `value` from the enclosing `scope`, `reading`, or `stage.show` call. Cancelling the scope raises `ScopeCancelled` there. Both skip the remaining body, including any inner `finally` blocks. A body parked by `scope.wait()` never resumes. Put cleanup needed on both exits in a `finally` block around the enclosing call.
- **Revocation**: Revoking an owner closes new requests and waits first, then cancels tasks, clears VM roots, and retires external resources. Allowances return once physical release succeeds, and owner slots stay reserved until all recorded obligations finish.
- **Bounded accounting**: `BudgetPool` and `BudgetGroup` govern large physical resource domains (GPU residency, offscreen targets, decoded images, audio/video buffers, archive blocks, and VM heap caps). Shared physical memory domains join a `BudgetGroup`, enforcing both per-domain and group ceilings on reservations and atomic transfers. Small internal scratch containers and per-frame metadata avoid per-growth mutex accounting in favor of coarse pool or frame limits.
- **Immutable resources** — A standalone `ResourceLease` and a slot in a `ResourceRegistry` use the same validation and descriptor accounting. Only a registry deduplicates versions. Asset descriptors share the mounted metadata pool. Atlas views carry their existing layout reservation into the lease. Native and Web video charge frame descriptors to the same budget as the decoded frames. Native video also charges preallocated picture queue slots to that budget until both the player and the decoder release the queue. A weak reference keeps the resource allocation charged until the last reference is dropped. A device cache retaining that allocation in the same pool does not pay a second time.
- **Asset requests** — The mounted metadata budget covers the request table and retained source keys. Only admitted requests receive an ID. The service owns them until the consumer takes the result, cancels the request or closes the mount. Running workers keep their reservations through cancellation until their final event. Each consumer observes its own results. If submission must wait for capacity, the consumer retains the demand and retries when space returns. Pending script reads keep their paths in the VM.
- **Image preparation** — Platforms provide an `AssetIo` reader. The shared image worker probes unfamiliar formats, decodes the pixels and measures alpha coverage for the first publication of an image. Prepared textures can transfer their original allocation and its full charge without copying. Web advances the same jobs cooperatively. The asset service publishes only live results. Restoring pixels under an existing lease preserves that version's coverage and identity.
- **Reloadable payloads & queues**: Reloadable images/textures separate identity and metadata from CPU pixel payloads. Uploaders and saves hold read leases; once the GPU backend owns the matching version, unleased payloads may be reclaimed and later reloaded asynchronously by exact version via `Assets` while the last accepted frame stays visible. Background I/O, decode, and completion queues use fixed capacities that pre-reserve result slots and release stale results along their original ownership paths.
- **Host memory warnings** — When a native WGPU host reports low memory, the player pauses optional loading of nearby image tiles and releases idle CPU and GPU caches. Current and pending frames, submitted work, captures and restores keep their required resources until their owners release them. Hard limits and rendering settings stay in force. On platforms without these notifications, each pool still reclaims optional storage to meet demand within its budget. The player does not infer system memory pressure from device specifications.
- **Image upload batches** — The native desktop and Android players set a CPU time target from the display refresh period, independent of the game's animation rate. They use 60 Hz when the refresh rate is unknown. WGPU uses measured preparation time and bytes converted to size subsequent image and texture batches within the host's byte limit. A single complete row can exceed the batch limit to guarantee progress. Residency and staging still require memory admission. Hosts that supply no time target keep a fixed byte limit.
- **Memory ledgers**: Separate ledgers govern the VM heap, CPU input/decode/output, metadata, GPU residency, and offscreen/transient targets.
  - Desktop WGPU defaults: 1 GiB each for GPU resources and offscreen targets, 64 MiB for temporary render data, and 512 MiB for CPU decoded assets.
  - Vita: platform assembly sizes allowances from measured kernel MAIN/CDRAM free space and contiguous video memory. `[vita].script_memory_mib` requests a startup VM heap cap bounded by available MAIN memory (accounting for live and replacement VMs coexisting during restore plus shared code).
  - See [reel-core](../crates/reel-core/src/lib.rs) and [aside-vm](../crates/aside-vm/src/lib.rs).

## 5. Stage, layout, reactivity, and text

- **Property order** — Stage constructors and `with` follow the registered schema. Node-specific properties precede common layout properties. A layered image takes its layers first. Tweens take all animation endpoints before `from`. Compile scripts with the engine that will run them.
- **Tree topology**: Each node has at most one logical parent. Constructors return unattached nodes; `add` attaches children, `stage.replace` installs a new root (retiring the old tree), `remove` retires the removed subtree, `move` reorders within the same parent, and `reparent` transfers an attached subtree while keeping node identity, callbacks, activities, and media (updating input eligibility to the new ancestry). Topology changes commit after validation and preparation. `layered_image` composes bound layers by array slot and reuses unchanged positions.
- **Layered image color** — Each image slot inherits color adjustments from the container unless its descriptor supplies that individual adjustment. Removing an override restores inheritance. Adjustments use the ordinary image draw before layer blending and preserve slot identity.
- **Motion** — Named numeric fields on an observable `dict` model can drive several layers of a portrait. Motion and keyframe descriptions use the same property claims, clock, composition, cancellation and restoration as stage tweens. A removed field loses its animation and inserting the same name cannot transfer ownership. Logical saves refer to field names. Ordinary node ancestry provides joint transforms.
- **Keyframes** — Construction and logical restore apply the same bounds to the number of channels and the total number of field values in a clip. Each key also carries its time and incoming easing. Native dispatch charges for both alongside the fields and can yield before allocating the clip.
- **Pose evaluation** — A timed clip holds one set of property claims across all its keys. Each sample resolves the current segment directly. After timed actions settle, pose mixers interpolate or add live input channels, then damped springs follow the result. Within each pass, independent controls run in launch order. Drivers use the same ownership and pause rules as other actions. They sleep with an unchanged scene once springs settle. Logical saves keep the input references, current values and spring velocities.
- **Image deformation** — Each fitted image uses a single displacement grid or a bounded set of same-size grids mixed by named model fields. Projection samples the settled pose once per update. Recorded draws own the resulting immutable grid and an independent overall weight. The grid counts against the CPU output budget until its last owner releases it. UVs, layout and input retain the original box. Deformation excludes corner mapping, nine-slicing and repetition. Desktop and Vita share indexed triangles and sampling. Saves retain authored grids, pose references and weights, never renderer buffers.
- **Particles** — Emission batches share a node clock and source image. Each sprite samples immutable size and opacity curves at its own normalized age. Curve storage is budgeted at emission and shared with retained views. Sampling runs in the common sprite path without per-sprite script calls.
- **Temporary pages** — `stage.show` opens a scope owned by the parent. The builder receives that scope and returns one unattached node. Reel mounts the node and waits for the page to close, following the same rules as `scope.add` and `scope.wait()`. Input and modality follow the node’s usual rules. Builder or mount errors propagate after cleanup. Removing the parent cancels the page. Use an explicit `scope` to mount several nodes separately or start work between mounting and waiting.
- **Projection & layout**: Stage projection tracks weak dependencies on properties, shared effects, and scoped overlays through a bounded VM write log. Object retirement clears dependent subscriptions in one pass. Fixed layouts use `stack`. For flex and grid, `reel-ui` uses Taffy and the same mounted widgets for measurement, track placement and fractional alignment. The player arranges overlays such as cursors outside those tracks. The logical canvas maps to the display via contain fitting. `camera` and `camera_plane` project world layers while keeping sibling HUD layers outside the camera.
- **Lists & reactivity**: `list` keys and reuses rows; virtualized lists materialize rows around the nearest scroll owner's visible viewport plus bounded overscan. `bind` connects property references and `derive` tracks reads lazily, flushing upstream recomputations and committing settled batches before stage projection. Scoped `override` and `offset` layers unwind on scope exit.
- **Property batches** — Stage configuration and text editing keep a private plan in the native continuation. The VM derives the next work requirement from that plan and the current heap. The host supplies the original writes when preparing and committing the batch.
- **Numeric bindings** — One observable field can drive multiple properties with independent scales and offsets. The VM applies each mapping while propagating the same write, without running a script callback. Logical saves retain the source address and coefficients. When an observable field is itself bound, restoration reconnects the binding after its source becomes available, even when the destination was saved first.
- **Skins & native controls**: `appearance` merges base and interaction states (`highlight`, `hover`, `focus_visible`, `pressed`, `disabled`) onto a stable node identity. Composite controls (`page_stack`, `tab_bar`, `slider`, `scrollbar`, `progress_bar`, `tooltip`) run layout, input, and spring/scroll animations in Rust; page factories execute synchronously in ordinary Tasks.
- **Feedback & capture**: `feedback_alpha` and `feedback_paused` composite the prior completed output at 60 Hz over the subtree; read-only captures lease that tick's completed output until released.
- **Text**: `reel-text` handles font fallback, shaping, line breaking, vertical writing axes, rich text (styles, ruby, links, inline timing), paint-only `reveal` / `reveal_fades`, and transactional IME/text editing. See [Stage](../crates/reel-ui/src/stage), [authoring nodes](../crates/reel-engine/src/aside/stage.rs), and [reel-text](../crates/reel-text/src/lib.rs).
- **Text geometry**. A geometry request samples the candidate's existing full layout and publishes the answer only when that frame is accepted. `text_end` and `text_caret` describe the complete text. `reveal_caret` follows the UTF-8 boundary selected by `reveal`, independently of fade opacity. At a soft wrap it stays on the revealed line. After an explicit line break it moves to the next line. Empty prefixes and non-text nodes have no reveal caret.
- **Paragraph fitting** — The shared label lays out the full styled text before reveal. Wrap-first fitting preserves explicit breaks, follows the soft-wrap policy and measures the inline and block axes, including line spacing and ruby. An unconstrained block grows naturally. If the paragraph overflows, it reflows at the largest uniform scale that fits, down to the minimum. All content and the existing clip policy survive overflow at that minimum. Drawing, link hit testing and caret placement share the selected layout.

## 6. Input and presented frames

Input must match the latest accepted frame. Layout and drawing produce an immutable frame candidate with a frozen copy of its geometry.

1. **Prepare**. While assets load or in-flight GPU work drains, the coordinator keeps the candidate in `Preparing`. Scripts and input continue to run.
2. **Accept**. Once the frame is accepted, input routing, hit testing, and modal eligibility switch to its geometry together.
3. **Reject or invalidate**. If preparation or submission fails, the previous frame stays active. `SurfaceEpoch` and device generations identify stale candidates after resize, exposure, or device loss.

Each candidate owns the host's receipt for that frame throughout preparation and pixel recovery. The coordinator returns the receipt once, when it accepts the new geometry. Rejection or cancellation drops it. Repainting an accepted frame cannot confirm another script request.

The stage can sample the running session's accepted frame count and logical time without requesting a frame. Count each accepted, fully prepared projection once, independently of presentation waits. The sample measures submission progress and does not track display refreshes.

The player tracks both focus loss and focus gain while game settings and fonts load. Pointer capture belongs to a gesture and a node. It ends when the node is hidden, disabled, or retired, when focus is lost, or when the modal scope changes. Keyboard and gamepad inputs map to named actions. Each input advances the story at most once. `GamepadConfirm` and `GamepadBack` map to Circle and Cross on Vita and to South and East elsewhere.

Glyph preparation separates CPU deduplication and rasterization from atlas allocation and ordered GPU uploads. Screenshots use a dedicated offscreen target within the shared device budget. The host sets separate limits for capture storage, readback work per poll and encoded asset input. The player rejects a capture if a feedback subtree could reveal excluded pixels from its current or previous output.

Presentation and capture own their preparation independently. They can share an image upload in progress. Replacing or cancelling either request releases only its exclusive work. Submitted resources stay leased until device completion. Capture leaves the window’s transition cache intact. A candidate missing pixels waits for its own recovery. If the budget still falls short after idle reclamation and no pending device work can free capacity, the request fails.

## 7. Drawing, effects, transitions, and GPU backends

- **Shared render planning**: UI records a `VisualLayerPlan` compiled into an immutable `RenderFrame` holding resource leases under command, work, and byte limits. WGPU and GXM backends share coordinate composition, clipping, index-buffer merging, sprite instancing, opaque occlusion culling, and offscreen target lifetimes. For non-default group blends, both backends isolate the source and sample a snapshot of the backdrop in painter's order.
- **Device resource lifetime** — Backends prepare the resources leased by the immutable frame. Producers close new acquisitions through the registry or the standalone lease. Existing frames, captures and submissions keep their leases. Image and glyph caches observe the source through weak references. An image allocation can be reused for a new version once all source leases and device readers have released it. Upload, staging and residency limits belong to the device.
- **Drawing budgets** — The player builds live frames directly in the host frame pool and retains transition drawings in the session's resident pool. Both enforce coarse per-build byte limits without per-element mutex micro-accounting; failure or cancellation releases partial builds, and published drawings keep their storage charged until the last owner releases them.
- **Effect admission** — The ASB reader checks definition digests, module ownership and binding indices. The player preserves definition order when passing the bytes and indexed bindings to the engine. The engine derives content identities from those bytes and checks the expression graphs, function signatures, mask templates and storage limits. Each binding retains its shared definition. The session accounts for each definition once and charges binding storage separately.
- **Color & shaders**: Compositing runs in linear premultiplied color and encodes sRGB at output. Pure Aside `effect` and `mask` functions compile to portable definitions (`REELFXD1`) and lower to WGSL on desktop, Android and Web or offline `psp2cgc` GXP shaders (`REELSHD2`) on Vita, reusing programs and uniforms across nodes and frames. The shared shader descriptor owns the portable program layout and the rule for including an alpha coverage variant. Each backend enforces its own binding limits when using a variant.
- **Transitions**: `stage.transition` freezes the accepted old frame and builds the target subtree in a script callback. A candidate carries a transition receipt bound to its presentation request. On acceptance, the engine requests the old drawing once, starts playback at the accepted target frame, or finishes on the final frame. Rejected or stale receipts cannot advance the transition. The player keeps input gated on the accepted subtree until completion or a replacement frame. Only an active transition with a retained drawing needs its mask images. During fast-forward, `skip: "finish"` transitions present the target immediately upon acceptance.
- **Textures & video**: Prepared textures separate logical coordinates, visible texel dimensions, and padded storage dimensions, supporting `BC1`/`BC3` (linear and sRGB), `P8`, `RGB888`/`RGBA8`/`RGBA16F`, `YUV422`, `REELATL2` atlases, and tiled mip manifests. Native video frames use planar YUV420 or NV12 (with optional `top_bottom` `alpha_layout` on images and videos) and convert color in GPU sampling. The browser supplies decoded RGBA frames to the same stage.
- **Backends**: WGPU drives desktop, Android and Web. Device requests stay within adapter limits, and effects use the resulting device limits for admission. Vita GXM places source images and software video planes in CPU-uncached MAIN memory and glyph atlases, render targets, and scanout buffers in CDRAM, reclaiming resources via scene/transfer fences and display-queue sync objects. See [reel-ui](../crates/reel-ui/src/lib.rs) and [reel-render](../crates/reel-render/src/lib.rs).

## 8. Resource loading and media

Resource paths are case-sensitive in loose files and archives. Preview, editor, and export tools search the following roots in order and use the first match.

| Target | Search order |
| --- | --- |
| Windows, Linux, macOS | `resources/@<target>/` → `resources/@desktop/` → `resources/` |
| Vita and other targets | `resources/@<target>/` → `resources/` |

Overlay roots must be real directories. Source previews can layer prepared files over loose assets. When mounting an archive, `AssetIo` charges its compact index to the `Metadata` budget. Workers reuse scratch space to stream compressed entries in 64 KiB logical blocks. Contiguous, unfragmented MP4s support direct range reads.

Each I/O or decode request keeps its priority through all continuations. The host chooses `Normal`, `Visible`, or `Realtime` at submission. Media streams set soft deadlines from buffered playback time, giving real-time reads priority over ordinary assets.

### Stage image loading and reuse

Image requests follow the current layout and viewport, including the bounded windows of virtual lists and tiled images. The player may read neighboring tiles when visible tiles are ready and capacity permits. ASB packages carry no image prediction plan. Scripts and page navigation supply no image prefetch hints.

Hidden modal subtrees start requesting images and shaders when shown. Controls request only the selected `image_skin` state. A transition requests its mask once the old frame has been retained. The previous accepted frame keeps its leases while the candidate waits for required resources. After handoff, the player may reuse recently displayed images within the resident budget.

### Audio and video playback

[reel-audio](../crates/reel-audio/src/lib.rs) mixes native audio. [reel-media](../crates/reel-media/src/lib.rs) sends it to CPAL on desktop and Android or `AudioOut` on Vita. Native players select static or streaming playback based on decoded PCM size and memory limits. The real-time callback never allocates, performs file I/O or waits for the main thread. Maintenance threads reclaim retired sounds and renderers through bounded lock-free queues.

`reel-audio` reports the segment storage reserved by one static sound queue, including its transfer rings and renderer buffers. `reel-media` adds the playback bounds, stream controls, queue endpoints and voice caches to the host budget. PCM residency is charged separately.

A queued sound, its control handle and its renderer share one playback identity and one start gate. A mixer slot only locates a candidate queue. Starting playback, announcing a segment and handing off PCM all require the live queue for that handle. A stale handle cannot affect a replacement sound or a different mixer.

Once an audio fade-out begins, the player refuses new segments and can play previously submitted ones until the fade or the sound ends. Either way, playback reports `Stopped`. A script pause during fade-out stops the sound immediately. System suspension preserves the remaining fade.

`StoryRuntime` owns the configured storage queue and media factory across session changes. The initial story, each new game and each restore candidate get a separate media backend from that factory. A failed candidate leaves the live session and its media intact.

Revocation closes the media backend once. Cleanup turns poll that backend until its resources are released or it reports a failure. Scheduling queries only inspect ownership. Stopping audio prevents new mixer callbacks immediately, but the output retains its native port and buffers through physical release. On Vita, the port owner retries a failed release once for the same generation. A second failure reaches the host and keeps the port reserved.

An admitted native video playback owns a single source cancellation callback. The first stop, cancellation or drop consumes it. A decoder finishing after cancellation cannot publish a new picture or audio track to the retired playback.

The native player counts audio entries, their remaining queued segments, movies and detached decoders awaiting release against one session limit. A pending result still occupies its entry. Each playback also has a separate queue depth. A queued segment counts until the playback cursor reaches it, including while the mixer holds the initial batch.

The native player charges each audio entry once, each source path by its allocated capacity and each segment queue by its allocated slots. During growth both queues count until the transfer succeeds. The path reservation follows the segment when it becomes current. An empty queue releases its storage. Only the entry publishes a terminal result, including when a queued segment fails.

An audio entry reserves one mixer voice until it ends. A movie requests a voice only when it has audio to submit and keeps that reservation across seeks and loops. Silent movies and restored posters need no voice. If all voices are reserved the player rejects the audio request or fails the movie. If a released voice is still retiring in the mixer, playback waits for it.

`Playback.level()` samples the latest audio block’s absolute peak across channels, clamped to 0..1 after playback gain, ducking, fades and pan, before group and master gain. It returns zero before output, while paused or suspended, after termination, for video and on unsupported backends. Sampling is nonreactive. The peak neither schedules frames nor enters saves.

Video playback uses a bounded number of decoders. Desktop and Android decode in software. Vita reads NV12 frames from `AvPlayer` without an extra copy. Web uses browser media clocks and routes audio through Web Audio. Live and restoring sessions share a budget for retained RGBA frames.

Audio and video share a content speed range of 0.25× to 4×. Pitch follows speed. Video speed changes take effect immediately, including while paused, and survive seeks, loops and save restoration. Positions, cues and segment boundaries stay in source seconds. Native video follows actual PCM consumption, including stalls. Silent video and the remaining pictures after the soundtrack ends advance by active session time scaled by speed. Frame scheduling and stream deadlines convert buffered content time to real time at the current speed.

The media backend owns each active transport. Collecting its result or forcing retirement transfers the final position, outcome and any video request to the session exactly once. Physical release may finish later. Replacing playback first collects any existing result, otherwise it retires the previous transport as stopped. Losing an owner or abandoning an initial queue batch cancels playback. Until the next reactive sample publishes the outcome, a save can restore a silent poster only if that playback delivered a picture to a surviving video node and still owns the target. Published terminal handles retain their outcome and position without reopening a transport.

## 9. Dialogue, history, and reading

- **Dialogue & history**: Submitting dialogue constructs a line group, reserves its history row, and updates read-only models (`dialogue`, rich-text styling, `lines`). Advancing completes the current reveal before ending the wait. Lines may carry plain-data `portrait` metadata, ordered `voices` track paths, and `notes` (`speech.note_history`), bounded by `history_limit` and `history_bytes`.
- **Displayed page**. The latest visible group supplies the first line's text, speaker and reveal position. Its `read` flag covers the whole group and persists through completion, choices and restoration. Clearing the page hides these values, resets the advance request and leaves the active interaction in control of later input. Appending to the same speech shows its existing rows again. Restoration rebuilds this view in bounded steps without replaying the dialogue.
- **Reading contexts**: `reading` scopes local dialogue, choices, history, auto-read, and pause state across UI switches. Typewriter reveal steps by graphemes and inline timing on the reading clock, pausing while images prepare until presentation. Read progress keys on declared `flow`/`point` call paths across locale switches and code updates.
- **Fast-forward**: Advances through skippable dialogue and finite `skip: "finish"` activities, coalescing intervals when the main task can proceed immediately while stopping at unread lines, choices, and protected presentations.

## 10. Saving, restoration, and system data

Story saves record the `Root` and `State` graphs, enum and typed-array contracts, `flow` and `point` continuations, active `Reading` state, paged history, activities, clocks, and the descriptors needed to rebuild nodes and media. Bytecode offsets and device handles stay out of the save.

The reader checks the `REELCHK2` marker before decoding the checkpoint header. Each history line stores its own voices, portrait, and notes. Exactly one complete typed graph follows the header. Within this format, the loader resolves saved `Root`, `flow`, and `point` keys against the current game code. The checkpoint format is independent of ASB packages, the native ABI, and `persistent` storage.

The typed graph uses separate adapters for the two directions. `CaptureReferences` reads identities and named edges from the frozen session. `RestoreReferences` borrows candidate services exclusively to allocate identities, reconnect edges, and finish reconstruction in bounded steps. The graph passes the object's `LogicalReference` to each field and completion step, and roots each new value before yielding.

- **Save**. The session freezes at a safe point. Capture proceeds in slices with work and byte limits while audio continues. The storage queue's byte limit bounds capture and is reserved in full for reads of unknown size. Writes reserve the size of their retained data. A storage job takes ownership of the detached checkpoint and its memory reservations. They remain charged until the job releases the data, even if the source session ends first. `reel-storage` publishes the checkpoint and thumbnail atomically. On Vita, a commit record selects the current generation. Read-only inspection remains available during capture. Ordinary mutable access waits until capture finishes. Hosts must explicitly interrupt capture before delivering input that changes the frozen session.
- **Copy**. The storage worker checks the compressed stream and decompressed size as it stages the copy. A failed check or write leaves the destination intact. Compatibility with the current game code is checked on restore.
- **Restore**. The player builds an isolated candidate session against current code, reconnects `Root` services through `run_flow`, and rebuilds views, validators, and handles. It switches sessions only when the candidate frame can be presented.
  - Rust hosts drive `CheckpointLoad` against the same candidate throughout the load. It coordinates graph restoration, resource preparation, frame reconstruction at the current `run_flow` ticket, and adoption. A failed load requires discarding the candidate.
  - `CheckpointLoad` uses `SessionBudget::RetryMinimum` for all VM phases, including frame reconstruction. Each task or frame builder can retry its own minimum work and allocation. Instruction limits, deadlines and heap limits still apply. `NativeBudget::Exact` independently caps native work, and `required_work()` reports the next native minimum.
  - Before `run_flow`, the candidate's main task cannot wait for a frame that requires this switch. Directly awaiting a pending presentation, screen capture, or focus change raises a catchable error at the `await` site. For presentation only that wait fails. For capture and focus changes the request itself fails.
  - Creating a request, waiting in a background task, and awaiting an already settled result retain their usual behavior. This restriction ends at `run_flow` and does not apply to the restored continuation.

`persistent` saves global settings and unlocks atomically outside story slots.

With `saves.track_history` enabled, the session owns the checkpoints for history jumps. The host reports a fully presented dialogue. Capture budgets media encoding and story traversal separately under one deadline. A 2 MiB window bounds the retained checkpoints and a limit of 64 points bounds the work at a timeline switch. These limits are independent of the transcript settings.

The active transcript and the retained checkpoint together determine whether a jump is available. Suspending a reading context keeps its points private until it returns. Disabling tracking discards all points immediately. Only a successful jump transfers checkpoints to the replacement session, which keeps the newest points reachable in its restored transcript that fit its own memory budget. A failed restore leaves the original window intact.

## 11. Projects, packaging, localization, and editors

`reel init` creates a runnable story, a font, and its license in the requested directory. It never replaces existing files.

Project commands search the starting directory and its ancestors for `src/main.aside`. This file defines the `main` module and the default entry is `main::main`. An import of `game` resolves to `src/mod.aside`, while `game::story` resolves to `src/story.aside`. The project's `resources.toml` configures per-target texture, atlas, tile, image, audio, video, font, and copy rules.

Project discovery maps `story` and `game::story` to the same project module. `main` and `game::main` refer to the entry file. The CLI records alternative spellings for a shared source file directly against its chosen module. Editor discovery uses the configured source root, namespace prefix and open buffers. Both consume the compiler’s namespace and symbol candidates and retain the original import for diagnostics.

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

The CLI resolves a requested release runtime before loading source. The distribution module selects the layout from the compiled profile, resource target and runtime. Debug and data-only exports skip platform packaging. The exporter may replace a recognized previous export at the default destination. An explicit `--output` also requires `--overwrite` to replace one. Each layout is staged beside the destination before publication. If publication fails, the exporter restores the previous directory or reports its recovery path.

Desktop releases use `[desktop]` in `distribution.toml` for application identity, icon, and title. The CLI discovers author projects and prepares resources. The standalone `reel-game` binary in `reel-player` loads `game.asb` and the optional `game.release.toml` beside the executable or in the macOS bundle's `Contents/Resources`. It resolves loose resources within the distribution even when launched inside a project. Exporting for a different desktop OS requires `--runtime PATH` or `--data-only`.

The desktop game and diagnostic programs share player assembly, presentation and device recovery. The `diagnostics` feature enables a standalone renderer widget and a Rust session host without an Aside VM. The native GPU checks enable this feature. The `window` and `desktop-release` features alone leave both demonstrations out.

Vita VPKs require `title_id`, `title`, and `version` in `[vita]`. On the device, the player reads data from `ux0:/data/reel/games/<TITLE_ID>/`. See the [Reel package format](../crates/reel-package/FORMAT.md) for file layouts.

Web and Android use the selected target for `build.target`, resource overlays and conversion. The runtime comes from the tool bundle or `--runtime PATH`. Neither target falls back to a desktop executable. `--data-only` skips the platform wrapper and exports the same compiled game files.

The editor and `reel check` identify literal resource paths by the resolved host function and parameter. Missing files produce warnings at the individual paths, including each `image_skin` state and the source in `audio.queue`. Paths computed at runtime fall outside this check.

`tr` keeps source and translations together for compile-time indexing and atomic locale changes at runtime. Desktop and browser editors share `aside-lsp`, `reel-editor`, and the same Rust declarations.

After registering its natives and types, Reel projects the completed declarations into an immutable Aside host environment. Compilation reuses that environment across projects. A build target override affects only the current project's `build.target`. The editor adds documentation and navigable source references to the same semantics. Loading compiled stories requires only the runtime registrations.

## 12. Verification and maintenance

Unit tests live with their owning modules. The [CLI integration tests](../crates/reel-cli/tests) exercise source and packaged stories. [Project scenarios](../crates/reel-cli/tests/project_scenarios.rs) cover end-to-end workflows. Store logs and captures under the ignored `target/reel-artifacts/` directory.

For performance comparisons, alternate baseline and candidate runs using the same packages and canvas sizes. Use 60 Hz (16.67 ms per frame) as the reference budget. Record cold and warm visits separately, along with fast-forward stops and peak residency. Measure Vita GXM behavior on the device.

See [reel-dev](../crates/reel-dev/README.md) for repository checks, `package-size`, `save-inspect`, `debug`, and `perf`. Mark platform behavior as verified only after running it on the target device.
