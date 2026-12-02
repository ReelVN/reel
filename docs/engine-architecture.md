# Reel engine architecture

[简体中文](engine-architecture.zh.md) · [Engine documentation](README.md) · [Aside language specification](aside-language.md) · [Creator guide](https://reelvn.com/en/docs/quickstart)

This document defines cross-module boundaries, ownership contracts, and architectural invariants across Reel. Author-facing interface parameters and defaults belong in English `///` documentation beside their Rust declarations.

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

Reel lets creators write visuals, dialogue, UI, stage direction, and embedded 2D games in code. Functions organize flow, nodes compose the scene, and activities express changes over time. Pages, story, and gameplay share one state, input, and lifetime model.

Builds start from `main` in `src/main.aside`. Development preview can select another module-level function that takes no required arguments. Modules group chapters, menus, character scenes, or minigames. Simple views return nodes, interactive flows return results, and stateful components expose explicit methods. Shared state flows in via arguments; components own local state. Views expose named nodes via structural types, menus return string-literal unions, and the VM checks dynamic values at function and binding boundaries.

Ordinary functions can `await` dialogue, activities, and interaction results. `spawn` creates concurrent tasks; `sequence`, `parallel`, and `repeat` compose actions that run via `action.run()` and yield activity handles. A `scope` owns temporary nodes and concurrent work. A `reading` block scopes dialogue, choices, history, and reading state.

All creator interfaces share one stage model for positioning, layout, images, text, styling, input, and effects. The player's stage background is black wherever nodes leave it uncovered.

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
| `reel-cli` | Project checking, running, building, exporting, and the Reel language service entry point |
| `reel-editor` | Reel API declarations and source checks shared by desktop and browser language services |
| `reel-web` | Browser source previews, the player bridge, and the editor language service |
| `reel-dev` | Repository checks, performance capture workflows, and report analysis |

Aside depends only on language and foundational Rust crates; window and GPU types stay in platform adapters. `reel-ui` supplies portable frames with owned data and resource leases to backends, and production crates enforce `unsafe_code = "forbid"`. Source and compiled ASB packages share the same host registration and admission checks.

The host UI thread owns the widget tree via a flat `tree_arena` and never crosses threads; frames and presented geometry own the data they carry across threads. `reel-player::hal` defines host lifecycle and display contracts, while `reel-render`, `reel-media`, and `reel-storage` own their respective device contracts. `reel-player::distribution` opens the ASB, text pool, language index, and resource root and hands them to the shared session.

`reel-web` provides browser previews from `src/main.aside` compiled with the `web` target, mounting generated WGSL shaders and page-supplied binary assets into the shared stage and rendering pipeline. Its Web Worker runs `aside-lsp` with `reel-editor` independently of WebGPU.

Borrowed implementations live in single workspace crates with preserved licenses and provenance: UI from Masonry, text from Parley, audio mixing from Kira, and syntax trees from Rowan. General-purpose algorithms favor pinned crates (`taffy`, `harfrust`, `icu`, `symphonia`, `lyon`, `wgpu`).

## 3. Execution, waits, and scheduling

The compiler and VM share one bytecode model. Module initialization completes before `main` starts; loading verifies code identity, native signatures, ABI, capabilities, and instructions, preserving creator source spans in faults. Read-only scalar leaf natives run inside VM slices and share calculation code with ordinary host entry points.

The VM advances within instruction, work, allocation, and clock limits. `BudgetYield` preserves execution state across slices. Long VM operations execute in resumable slices and commit atomically on success while preserving prior user-callback side effects. Generators execute on demand inside the caller's task, preserving frame state across `yield` and running entered cleanup on explicit close.

An explicit `await` acts as a scheduling boundary even on already-completed objects. Host waits settle at most once after matching session, owner, and generation. Waiters on a shared activity hold independent subscriptions; cancelling one waiter unsubscribes it without stopping the activity. Property activities claim write ownership at the final binding source, while system layout clamping yields to active scroll ownership.

The main loop advances on input, active clocks/activities, resource completions, GC, or retirement work. `game.configure(frame_rate: ...)` selects the target cadence for continuous animation (defaulting to host refresh rate or 60 Hz). Late samples advance to current time without replaying missed ticks; stable scenes reuse the accepted frame. Host advancement drains external media, localization, and asset completions at loop entry, processes VM and derived batches up to publication boundaries, and wakes on cross-thread completions or activity deadlines.

If a hard VM capacity limit blocks progress, the player runs a full GC and retries once; if progress remains impossible, it terminates cleanly with the source location and resource requirement. Session time freezes during host suspension, while stage animation, reading cadence, audio position, and `std::time` track their own clocks.

## 4. Ownership, cancellation, and resource budgets

Sessions, tasks, nodes, scopes, and external requests have explicit identities. Copying a VM `Value` copies a handle; retaining a value across execution slices requires registering a VM root. Child blocks construct subtree nodes during the call; concurrent work via `spawn` or `scope.spawn` attaches to an explicit `owner` or enclosing `scope`. Calling `finish(value)` from an input callback retires the scope body and delivers the result to `scope.wait()`.

Revoking an owner closes new requests and waits first, then cancels tasks, clears VM roots, and retires external resources; allowances return only after physical release succeeds. Owner slots remain reserved until all recorded obligations finish.

Containers and buffers account for actual capacity and reserve overlap before reallocation. Owned data travels with its budget ticket. Resource domains sharing physical memory join a `BudgetGroup`, requiring reservations and atomic domain transfers to satisfy both domain and group ceilings.

Reloadable images and textures separate resource identity and metadata from CPU pixel payloads. Uploaders and saves hold payload read leases; once the GPU backend owns the same version, unused reloadable payloads may be reclaimed and later reloaded asynchronously by exact version via `Assets` while keeping the last accepted frame visible. Background I/O, decode, and completion queues use fixed capacities that pre-reserve result slots and release stale results along their original ownership paths.

Separate ledgers govern the VM heap, CPU input/decode/output, metadata, GPU residency, and offscreen/transient targets. On desktop WGPU, defaults allow 1 GiB each for GPU resources and offscreen targets, 64 MiB for temporary render data, and 512 MiB for CPU decoded assets; on Vita, platform assembly sizes allowances from measured kernel MAIN/CDRAM free space and contiguous video memory. A Vita distribution may request a startup VM heap cap (`[vita].script_memory_mib`), bounded above the default by available MAIN memory (accounting for live and replacement VMs coexisting during restore and their shared code); this sets an accounting ceiling rather than pre-reserving MAIN. See [reel-core](../crates/reel-core/src/lib.rs) and [aside-vm](../crates/aside-vm/src/lib.rs).

## 5. Stage, layout, reactivity, and text

Each stage node has at most one logical parent. Constructors return unattached nodes. `add` attaches a child and `stage.replace` installs a new root, retiring the former tree. `remove` retires the removed subtree. `move` reorders a child under its current parent and `reparent` transfers an attached subtree while preserving node identity, callbacks, and node-owned activities and media. Input eligibility follows the new ancestry. Topology changes commit after validation and preparation. `layered_image` composes bound image layers by array slot while reusing unchanged positions.

Stage projection tracks weak dependencies on node properties, shared effects, and scoped overlays via a bounded VM write log. Object retirement disconnects all dependent subscriptions in one pass. Fixed layouts use `stack`; flex and grid containers use Taffy; the logical canvas maps to the physical display via contain fitting. `camera` and `camera_plane` project world layers onto viewports while allowing HUD layers outside the camera.

`list` keys and reuses row components; virtualized lists build rows around the nearest scroll owner's visible viewport plus bounded overscan. `bind` connects writable/readable property references and `derive` tracks observed reads lazily, flushing pending recomputations before reading upstream values and committing updates as a settled batch before stage projection. Temporary scoped `override` and `offset` layers unwind cleanly on scope exit.

`appearance` merges base and interaction-state visuals (`highlight`, `hover`, `focus_visible`, `pressed`, `disabled`) onto a stable node identity without rebuilding widgets. Native composite controls (`page_stack`, `tab_bar`, `slider`, `scrollbar`, `progress_bar`, `tooltip`) own internal UI wrappers, layout, input, and spring/scroll animations in Rust without per-frame script tasks; page factories execute synchronously inside ordinary Tasks.

Transient `feedback_alpha` and `feedback_paused` composite the prior completed output over the current subtree at 60 Hz without recursive scenes, snapshot serialization, or hit-test participation; read-only captures lease the exact tick's completed output until released.

`reel-text` handles font fallback, shaping, line breaking, vertical writing axes, rich text (styling, ruby, links, inline timing), paint-only typewriter `reveal` and `reveal_fades`, and transactional IME/text editing. See [Stage](../crates/reel-ui/src/stage), [authoring nodes](../crates/reel-engine/src/aside/stage.rs), and [reel-text](../crates/reel-text/src/lib.rs).

## 6. Input and presented frames

Layout and drawing emit an immutable frame candidate and frozen geometry. Input routing, hit testing, and modal eligibility always evaluate against the latest **accepted** frame's frozen geometry; failed preparation or submission keeps the previous accepted view live.

When resource preparation is incomplete or temporary pressure eases as in-flight GPU work completes, the presentation coordinator holds the candidate in `Preparing` while script and input continue, resuming on completion notifications or rejecting if unrecoverable. `SurfaceEpoch` and device generations invalidate stale candidates on resize, exposure, or device loss.

Glyph preparation splits CPU rasterization and deduplication from device atlas allocation and ordered GPU upload. Screenshots render into a dedicated offscreen target within the shared device budget and reject capture-excluded feedback subtrees whose live or historical output could leak excluded pixels.

Pointer capture belongs to the active gesture and node, terminating on hide, disable, retire, focus loss, or modal change. Keyboard and gamepad events map to named actions (`GamepadConfirm`/`GamepadBack` follow platform conventions: Circle/Cross on Vita, South/East elsewhere), and each input advances story state at most once.

## 7. Drawing, effects, transitions, and GPU backends

The UI records an ordered `VisualLayerPlan` that compiles into an immutable `RenderFrame` holding resource leases under bounded command, work, and byte allowances. Shared planning governs coordinate composition, clipping, index-buffer merging, sprite instancing, opaque occlusion culling, and offscreen target lifetimes across both WGPU and GXM backends.

Compositing runs in linear premultiplied color and encodes to sRGB at the output surface. Pure Aside `effect` and `mask` functions compile to portable definitions (`REELFXD1`) alongside resource packages and lower to WGSL on desktop or offline `psp2cgc` GXP shaders (`REELSHD2`) on Vita, reusing programs and parameter uniforms across nodes and frames.

`stage.transition` freezes the accepted old frame and builds the target subtree in an ordinary script callback; progression starts only once the target frame is ready and accepted by the backend. During fast-forward, transitions with `skip: "finish"` bypass duration and present the target directly upon acceptance.

Prepared textures separate logical author coordinates, visible texel dimensions, and padded storage dimensions. Offline resource preparation supports compressed (`BC1`/`BC3` linear and sRGB), palette (`P8`), `RGB888`/`RGBA8`/`RGBA16F`, `YUV422`, atlas pages (`REELATL2`), and tiled mip manifests. Video frames use planar YUV420 or NV12 storage (with optional `top_bottom` `alpha_layout` for images and videos) and convert color in GPU sampling.

Both backends share the offscreen planning contract while isolating native handles: WGPU runs on desktop and web; Vita GXM places source images and software video planes in CPU-uncached MAIN memory and glyph atlases, render targets, and scanout buffers in CDRAM, reclaiming resources individually via scene/transfer fences and display-queue sync objects. See [reel-ui](../crates/reel-ui/src/lib.rs) and [reel-render](../crates/reel-render/src/lib.rs).

## 8. Resource loading, prefetch, and media

Resources resolve through `AssetIo` and background workers with fixed logical paths throughout a run (`resources/@<target>/` overlays common `resources/`). Mounted archives read compact indexes into the `Metadata` ledger and stream content ranges in bounded chunks (decoding 64 KiB LZ4HC blocks with reusable scratch, or reading contiguous unfragmented MP4 ranges directly).

Source preview can supply prepared files over the loose resource directory. Prepared paths take precedence, and other requests use ordinary target resolution. Logical paths are case-sensitive in both loose and packaged resources. Platform overlay roots must be real directories. Explicit resource preparation and export inventory the complete selected resource tree.

Media streams publish soft deadlines from buffered playback duration so real-time audio and video block reads take priority over ordinary assets and prefetch. When speculative work becomes visible demand, queued reads and decodes promote to `Visible` priority without restarting work.

### Resource prefetch contract

The player gives visible demand priority over prefetch reads. Explicit hints fill the bounded prediction list ahead of build-time lookahead. Speculative images use a bounded share of the resident asset budget, and recently decoded images may be reused briefly across scene transitions. Fast-forward suspends the prediction list.

1. **Explicit hints (`assets.prefetch` / `scope.prefetch`)**: Non-blocking, best-effort hints from author scripts, data-driven dialogue engines, dynamic asset tables, or 2D minigames. Scope-bound hints withdraw automatically on scope exit; explicit hints carry no persistent checkpoint state and never fail gameplay on load failure.
2. **Structural UI prefetch**: Inactive `image_skin` interaction states, active `stage.transition` masks, approaching fixed-size images, and virtual list / tile viewport overscan.
3. **Lightweight build-time literal lookahead**: The build records image-like string literals near story wait sites and page factories in a compact package table. Project builds check the paths against the target's logical resources. The player looks up hints by function and wait location, leaving path resolution to the normal resource loader.

Audio mixing and playback run through `reel-audio` and `reel-media` (`AudioOut` on Vita, CPAL on desktop). The real-time audio callback must never allocate, perform file I/O, or wait on the main thread; retired sounds and renderers drop via bounded lock-free queues on background maintenance threads. Video decoding runs through bounded decoder factories (`AvPlayer` zero-copy NV12 on Vita; software decoding on desktop) synchronized to the audio or session clock. See [reel-media](../crates/reel-media/src/lib.rs) and [reel-audio](../crates/reel-audio/src/lib.rs).

## 9. Dialogue, history, and reading

Submitting dialogue constructs a complete line group, reserves its reading history entry, and exposes read-only models (`dialogue`, rich-text styling, `lines`) to author UI. Advancement completes the current reveal before ending the wait. Lines may carry bounded plain-data `portrait` metadata, ordered `voices` track paths, and `notes` (`speech.note_history`), all governed by `history_limit` and `history_bytes`.

`reading` contexts scope local dialogue, choices, history, auto-read, and pause state, nesting cleanly across UI switches. Typewriter reveal advances by graphemes and inline timing on the reading clock, pausing during image preparation until the prepared frame presents. Read identities follow declared `flow`/`point` call paths across language switches and code updates.

Fast-forward advances through skippable dialogue and finite activities configured with `skip: "finish"`, coalescing completed intervals when the main task can continue immediately while still honoring unread stops, choices, and protected presentations.

## 10. Saving, restoration, and system data

Production story saves use a single cross-version logical checkpoint format. Checkpoints capture declared `Root`/`State` graphs, persistent enum/typed-array contracts, `flow`/`point` call continuations, active `Reading` state and paged history, activities, clocks, and logical node/media descriptors—never VM bytecode offsets or native device handles.

Capture freezes session state at a safe point and steps within work/byte budgets while real-time audio continues, publishing the checkpoint and thumbnail atomically via `reel-storage` (generation-based atomic commit on Vita). Restoration builds an isolated candidate session against current code definitions, reconnects `Root` context services via `run_flow`, rebuilds views/validators/handles, and swaps the active session once the candidate frame can present.

`persistent` stores global settings and unlock data atomically and independently of story slots. Optional in-memory history tracking (`saves.track_history`) retains a bounded rollback window of logical positions for instant history-jump restoration.

## 11. Projects, packaging, localization, and editors

A Reel project roots at `src/mod.aside` (`src/main.aside` for `main`) with assets in `resources/`, platform overrides in `resources/@<target>/`, build caches in `build/`, and exports in `dist/<target>/<profile>/`. `resources.toml` selects per-target conversion rules (`texture`, `atlas`, `tiles`, `webp`, `qoi`, `raster`, `opus`, `video`, `font`, `copy`).

`reel check`, `dev`, `build`, and `export` share compiler metadata and resource resolution. Desktop exports package the host player with `distribution.toml` `[desktop]` metadata (`id`, icon, title); Vita exports produce a VPK via VitaSDK (`[vita]` `title_id`, `title`, `version`) alongside `data/<TITLE_ID>/` (`game.asb`, text package, and resource volumes) installed under `ux0:/data/reel/games/<TITLE_ID>/`. Release builds strip debug source maps and move dialogue text into external `.rtp` archives.

`tr` calls embed original text and translations together for compile-time message indexing and atomic runtime language switching. Desktop and browser editors share `aside-lsp` and `reel-editor` for diagnostics, completion, hover, formatting, and go-to-definition driven by a single source of Rust declarations.

## 12. Verification and maintenance

Contract tests live with their owning crates (unit tests in modules, integration scenarios in `crates/reel-cli/tests/project_scenarios.rs`), keeping `target/reel-artifacts/` ignored for logs and captures.

Performance comparisons alternate baseline and candidate runs on identical packages and canvas sizes against a 60 Hz (16.67 ms) active frame budget, measuring cold vs warm visits, fast-forward stops, peak residency, and actual Vita GXM behavior on hardware.

Repository checks, `package-size`, `save-inspect`, `debug`, and the `perf` capture/verification pipeline live in [reel-dev](../crates/reel-dev/README.md). Platform ports share the common session, stage, and resource contracts and are marked verified only after running on their target device.
