# Changelog

English · [简体中文](CHANGELOG.zh.md)

## Unreleased

- UI nodes support four-side `padding` tuples, `linear_gradient` fills on `background`, `box_shadow` drop shadows via `reel::box_shadow(...)`, and `pointer_events` (`"auto"` or `"none"`). Stage animations (`tween`, `motion`, `keyframes`) now also animate color properties and image filter adjustments (`saturation`, `brightness`, `color_offset`).
- Aside supports `while let`. Export the API as JSON with `reel api-schema`. Update scripts to use snake_case writing modes and popup placements, tuples for fixed-size properties, `fade_out` when stopping audio and trailing `owner` arguments. Rebuild compiled stories after migrating.
- Rust hosts receive the work consumed by derived property commits from `Vm::respond_derive`. Dictionary lookups, index rebuilds and reactive updates count toward VM slice budgets.
- Rust hosts now pass `Box::new(record)` for the `record` field of `StorageJob::Save`. The on-disk save format is unchanged.
- Use `reel render` to capture a PNG or inspect a stage layout as JSON without opening a window. The software renderer provides an approximate preview when GPU rendering is unavailable.
- Native players load inactive translations on demand and limit table sizes. Desktop playback validates MP4 headers and limits video to 3840×2160. Loose resource paths and translation directories reject symbolic links on supported platforms.
- Story jumps skip superseded media and intermediate animation work. Same-session rollback still verifies the target state. External saves retain full event verification.
- Video conversion checks the container header and accepts only recognized single-file formats. Playlists and manifests are rejected before FFmpeg runs.
- Desktop authors can use `reel run --watch` to rebuild on edits and resume at a compatible story interaction. Failed builds and startup faults leave the running game open.
- The Aside language server now supports symbol renaming, folding ranges, workspace symbol search, document links and quick fixes.
- The compiler and language server catch unsupported constructs, invalid UI properties and missing resources earlier. Use `reel check --fix` to apply structured fixes to unchanged project sources.
- Retired object and root slots no longer reduce the number of live objects and roots an Aside VM can hold.
- Story jumps apply large saved edits in slices. Cancelling a jump restores the auto-advance delay and releases newly frozen collections. Invalid save keys and conflicting edit mappings are rejected before applying edits.

## 0.5.3 — 2026-12-31

- Rebuild games and patches with the matching player. The window configuration signature has changed.
- Desktop games can control client cursor visibility and idle hiding, request an always-on-top level or minimization, and suspend session time and media on focus loss. Check the individual window capabilities before using these controls.
- Fixed false `chapter state changed` errors during history jumps and save loads when equal strings in chapter state were stored separately on replay.

## 0.5.2 — 2026-12-28

### Upgrade steps

- Re-export games and patches with the matching player. Pre-1.0 builds use version 1 for ASB, Aside bytecode (B01), RPK and RTP, shader payloads and the Web manifest. The CLI reports bytecode limits under `b01`. Existing story saves and persistent data keep their formats.
- Remove `[vita].script_memory_mib` from project settings. The player now manages the script heap.
- Native players now store slots as readable `.save` files and keep settings and unlocks in `saves/system/`. The new layout requires a separate move for existing hash-named saves.

### Chapters and save slots

- Dialogue history now drops only the lines over the configured limit. Loading a save keeps the same recent lines when the byte budget allows.
- Loads and history jumps reuse the chapter state digest until the state changes. Script tasks now grow their stacks with call depth. Load errors now distinguish a different game, a story version mismatch and an unavailable chapter entry.
- Loading a long chapter now reclaims temporary script objects during replay. Loads can pass movies that already ended without opening the decoder or requiring cover art.
- Loads and history jumps release stopped sounds between lines so rapid audio changes no longer fill playback slots.
- Chapter loading now preserves shared strings and bytes across edits made during dialogue, restores particle controls, and resumes looping video saved at the end of a clip.

### Images and playback

- Use `image_strip` to display long credits or panoramas from an ordered list of images. Move the strip with a stage animation or put it inside `scroll` for touch input.
- Native players decode static WebP artwork directly into the reserved RGBA buffer with libwebp. WebP rules in `resources.toml` accept an optional integer `quality` from 0 to 100 for lossy color with lossless alpha. Omit it for lossless artwork and masks. Vita export and playback now estimate scratch space from stored dimensions. The `check_vita_webp` helper no longer needs a header sample.
- Desktop players reduce memory use by streaming longer audio clips. Panoramic images can use the full texture dimensions supported by the graphics adapter.
- Vita exports now check the stored dimensions, encoded input and WebP working memory separately. Large scrolling backgrounds can retain their detail without a blanket size cap.

### Vita

- Vita renders new glyphs in batches and converts large texture uploads in parallel. Saves and persistent data now sync the complete file once before publication.
- Improve Vita frame pacing during video playback, scrolling scenes and image-mask transitions. Games keep their existing assets. The player now supplies packed RGBA rows on every platform, removing the Vita-only `reel_render::vita_artwork` allocation helpers.
- Vita now samples artwork in sRGB like the other players. This preserves more shadow detail when displaying dark scenes.
- Fix Vita startup when a game has no optional `patches/` directory.

## 0.5.1 — 2026-12-26

### Project migration

- Replace logical VM resumption and `REELCHK2` slots with chapter entry data and recorded decisions. Use ordinary functions with `story.play` and `story.record`. Rebuild game packages. Old saves and `root`, `state`, `flow`, `point` and `run_flow` declarations are unsupported.
- `story.configure(game_id, story_ver, context, resume)` sets story identity, live setup and the title-screen load continuation. `story.play` accepts module-qualified names such as `"app::chapter"`. Chapter saves preserve plain-data classes and reactive state, including edits made during dialogue. `persistent` reads class fields as dictionaries. Tables shared with chapters become read-only through all aliases. Loading rejects a setup that waits for a draft frame to be presented.
- Replace `reel dev` with `reel build --pack` followed by `reel run`. Script edits need only `reel build`. Select a different entry with `--entry` and repack after changes to assets or font subsets. Each build target and profile has its own output directory. Playback reads finished resources without conversion.
- Translate a project or release with `reel tl extract` and `tl/<language>.jsonl`. Native players also discover translations in patches. `tr` accepts an optional `id` and named `params`. Inline translation dictionaries, Fluent files and `localization::load` are removed.
- Local builds with `--pack` include `resources/tl` tables, including target overlays. JSONL `null` translations display an intentional blank. Empty strings still fall back.
- Use lowercase Aside type names in scripts and host declarations. Rename `Bytes`, `Future`, `Set`, `Range`, `Iterator` and `Binding` to `bytes`, `future`, `set`, `range`, `iterator` and `binding`. Use `text_buffer` and `byte_buffer` for buffers. Completion now lists only runtime types, dropping the unsupported `AsyncIterator` entry.
- Rebuild compiled Aside programs and ASB packages for B02. The interpreter accepts only the new 32-bit encoding. Each function has a 255-register limit. Rust bytecode producers now use `GetFieldIC` and `SetFieldIC` in place of `MemberGet` and `MemberSet`. The compiler replaces `Clear`, `Clear2` and `Clear3` with `LoadUninit` for loop bindings and `CloseUpvalues` for captured locals. Dead slots receive `null` before suspension at `await`. Array literals append elements in source order and stop on the first failed element check.

### Resources and distribution

- Releases group resources by kind in `image.rpk`, `audio.rpk`, `video.rpk` and `data.rpk`. Only platform size limits create numbered volumes. Set `game_id` in `distribution.toml` to keep the same identity when moving a project. The `--pack-bytes` option is removed.
- Packing and export reuse unchanged resource volumes and entries. Images, audio and font subsets convert concurrently within a shared workspace limit, including Web media. The audio budget includes ID3v2 cover art. `prepare-resources` and `clean --resources` are removed. `reel clean` clears `build/`.
- Re-export artwork for lossless WebP with optional resizing and transparent-edge trimming. Layout uses the original canvas. `ResourceRegistry::register_image` takes RGBA8 pixels and drops the format argument. Image byte sources, `stage.capture` and save thumbnails use plain WebP. Texture, atlas and tile recipes and the `prepare-image` and `prepare-texture` commands have been removed.
- Packing and export convert standalone audio to Ogg Opus. Re-export games for native players and use a browser with Ogg Opus support for Web playback.
- Native players load `patch*.rpk` from the game folder and `patches/` in ASCII filename order. Use the game’s `game_id` when exporting replacement resources. A mismatched patch stops loading. Re-export for REELPAK 3 and Web manifest 4. Native archives can compress ordinary data entries with LZ4. Media, translations and text remain directly seekable.
- Re-export effect and mask assets. REELSHD3 stores one fragment per shader and separates dynamic WGSL uniforms from reusable texture and sampler bindings.
- Re-export games for ASB 5 and B02 revision 4. The package uses postcard for entry indices and distribution settings. The CLI reports the entry function index and drops JSON parsing limits. Native and Web players load function bodies on first use. Class definitions remain available after eviction. Rust hosts load complete images with `VerifiedProgram::decode` and range-backed images with `VerifiedProgram::decode_directory`.
- Players read dialogue from `game.rtp` on demand through a 128 KiB page cache. Re-export packages with the raw text pool.
- Release dialogue references now use a pair of 32-bit byte counts. Each external UTF-8 pool is limited to 4 GiB minus one byte. Inline text, byte and tuple constants use boxed slices. Verified functions hold their instructions directly. Rust hosts can read instructions without a page cache.

### Chapters and playback

- `reel check` and the editor flag unknown literal chapters and invalid chapter signatures. Saves resolve local chapter names in their original module even when loaded from another module. Shared `story.record` callbacks also run outside chapters. Inside a chapter, recorded results are independent copies. Loading rejects changes to the live window or language during setup, and chapters reject mutable static fields. A `story.play` caller can catch errors from setup and the chapter. Shared instances with immutable fields can provide data and functions.
- Chapters can share immutable values such as text gradients from module tables. Assigning a shared table to chapter state keeps it read-only across loads. Errors for unsupported shared data name the module binding.
- Chapter replay lets local tasks finish and preserves the receiver of `Speech.revealed()`. Load errors identify the diverging event or a failing script location.
- Loading persistent data or a chapter restores string and byte keys before building dictionary indexes. Larger progress and settings tables remain searchable.
- Chapters can use `await stage.geometry(...)` to position text cursors and overlays. Loading preserves the measured bounds, transform and carets.
- Fatal script errors now include the source locations of underlying failures inside chapters and live setup.
- Loading a chapter restores the tick count and elapsed time of each recorded clock wait. Background timers no longer interrupt a load.
- `game.configure(text_speed: ...)` now works during chapter setup and replay. Failed loads preserve the current reading speed.
- Loading a long chapter releases stopped music as replay advances. Playbacks of the same source keep separate positions, and waiting again on an already completed media cue returns its recorded result.
- Loading a scene with a custom effect or shader mask now reuses its compiled definition and rebuilds the saved scene’s parameters.
- `audio.duck` can lower music and effects together for one voice. Updating a pair replaces only that pair’s gain. Chapter loads retain ducking for playbacks that continue.
- Story jumps now wait for the requested audio position and queued segments before switching music. Rust hosts can check a held voice with `AudioActivityService::prepared`. Pausing or changing speed during a stream read wakes the next eligible decoder.
- Fixed a story getting stuck when it awaited the last particle emission to finish, including after the window resumed.
- Fixed saves that could capture another task’s local variables or crash when a different task was active.

### Aside and editor

- A standalone `if` without a final `else` can now be followed on the next line by an array or parenthesized expression.
- The editor and compiler flag a discarded `playback.at(...)` or `playback.started()` result and explain how to wait. Register limit errors report the occupied slots and suggest how to split large functions.
- Large dictionaries with literal keys no longer reserve two registers per entry. Integer and string keys keep their types in constant tables.
- Report audio and effect errors for the selected target in the editor, including unsaved changes to imported shader functions.
- Fixed Aside calls that bound named arguments by position when the argument order differed from the parameter order.

### Rendering and diagnostics

- The Windows release player writes fatal runtime errors to `last-error.log` beside the executable and keeps reporting them on stderr.
- Renderers now reuse offscreen targets by size and format. GXM uses linear target storage and sRGB output. The tiled experiment and legacy output switch are removed. `reel-dev perf prepare` drops `--cache` and `--source-atlas`. Fixed-frame reports retain completion, serial pass and memory timing without per-target traces.
- A clipped group at the end of a frame no longer crops the whole crossfade. WGPU includes the aligned readback buffer when selecting screenshot quality under a tight target budget.
- Effect feedback now advances only after a successful presentation or an accepted headless submission. A rejected frame no longer changes the next frame or reports a successful presentation.
- WGPU now uploads dynamic shader parameters by frame. The profiling field `EffectInputPlans::idle_target_bindings_released` was removed along with the per-effect buffers.
- Stage updates coalesce repeated field changes and keep shared dependencies in sync. Rust hosts collect `Heap::watched_changes()` into their pending updates and call `accept_changes()` before applying them. Property claims now end on successful script writes. The 512-entry cursor and per-field write versions have been removed.
- `reel-dev perf report` summarizes player captures directly. Removed the old `frame-cost`, `render-cost`, `perf verify` and Cargo wrapper commands. `package-size` reports admitted bytecode and archive sizes without traversing paged function bodies. Vita3K uses the storage root configured in its own settings.
- The compiler and `package-size` now include the shared program header in retained memory. VM admission charges it once.
- Run the compiler and UI measurements directly through Cargo. The `reel-dev compiler-probe` and `reel-dev measure` wrappers have been removed. [Repository tools](crates/reel-dev/README.md) lists the commands.
- Performance captures retain frame intervals, measured phase times and memory samples. The `--vm-timing` flag, Rust profiling switch, request field `vm_timing` and obsolete interpreter reports have been removed. Regenerate capture requests with `reel-dev`.
- `reel-dev package-size --resources` now reports capacities from the mounted indexes. The previous Vita layout projection was removed because it modeled the retired loader.

### Rust hosts

- Standalone Rust hosts using `Game::sync` now wake script work queued by virtual list layout. A pending row can finish in the same frame.
- Rust audio hosts pass `scope` directly in `AudioActivityRequest` and queue segments through `Playback`. The activity service no longer issues owner or retirement receipts. PCM usage follows the shared budget pool.
- Rust hosts now pass an allocated `OwnedBytes` destination to `ReadRequest`. `BudgetPool` uses `try_reserve(domain, bytes)` and `release(domain, bytes)` for physical storage. The usage report tracks live bytes and their simultaneous peak.
- `DecodedSound::new` takes ownership of a `Vec<Frame>` and accepts a shared pool. `AudioActivityService::new` takes a slot count. `VideoLimits::budget` covers decoder storage, frames and PCM. Video decoders supply shared YUV storage and return PCM through `AudioFrames::new`.
- `GpuLimits::resource_bytes` bounds resident textures and `target_bytes` bounds render targets and capture storage. Upload work is limited by `image_upload_bytes_per_prepare`. The `transient_bytes` and `Usage::transient` fields are removed. `PixelDemand::new(resources)` returns `None` for an empty list.
- `PresentationBridge::new` takes a candidate count and returns the bridge directly. Geometry export, pointer dispatch and input gates no longer need byte budgets. A key alone cannot keep a discarded frame eligible for presentation.
- `ReadDeadline::default()` creates a shared scheduling hint. Pause clears the deadline. Up to 4096 client asset requests can await collection or cancellation. `DescribeRequest`, `ReadRequest` and `IoEvent` no longer carry completion reservations. Each accepted operation retains its queue slot until the terminal event is drained.
- `ResourceRegistry::new(max_resources)` bounds resource identities. `register(version, data)` shares the producer's payload. `ResourceData` accepts `OwnedBytes` directly and replaces `OwnedResource` and `PixelReservation`. Image reload keeps the same identity after releasing CPU pixels.
- Rust hosts now call `source.compile(resources, info, transitions)` for live frames, `RetainBuild::new(frame, root)` for retained drawings, `restore_begin()` for archives, and `ResourceSnapshot::capture(leases)` for resources. Retained steps limit commands and work units. `RenderFrame::storage_bytes()` reports storage on demand. The `FrameBuild` stepping API and `PlayerOptions::frame_bytes` are gone. Frame context text uses `String`.
- Rust renderers read borrowed `Commands` from drawings and masks. Use `at`, `get`, `slice` or `iter` to resolve payloads. External draws are represented by `FrameDraw::External`.
- The player retains accepted input geometry across refused frames. Hosts can call `Player::set_accessibility_active` to receive accepted AccessKit updates via `RenderRootSignal::Accessibility` and submit requests with `Player::access_event`.
- Rust `AssetLoader::read` takes the path alone and `poll` delivers `OwnedBytes` directly. Asset reads and captures hand their buffers to the VM in one turn, and capture hosts deliver `OwnedBytes` to `Step::Captured`. The Web player mounts the same on-disk RPK indexes as native hosts.
- Drive scripts, reading and the stage from one Rust `Session`. The player owns input, presentation and media. The session diagnostic runs an ordinary Aside scene.
- Declare the host replay policy beside each native handler. Rust `NativeBinding<I>` takes the handler type and exports the policy with the signature and documentation. Existing `#[native]` functions default to `Pure`.

### VM and memory

- Rust hosts use a function-local `Vec<Descriptor>` for editable and verified bytecode. The `SharedDescriptors` and `DescriptorSequence` types have been removed.
- Replaced `Heap::try_write_host_properties` with `Heap::configure_host_properties`. Keep the returned batch rooted across budget yields and resume it with the same writes. `commit_property_batch` takes the batch and the work grant. It uses the values captured during preparation.
- Removed the unused `standard_derived_commit` field from `NativeContract` and `NativeSupport` and the two `compact_derived_*` counters. `derived_starts` and `derived_outputs` count actual work.
- `Heap::derived_is_current` takes only the output. A failed or cancelled `derive` refresh keeps its previous subscriptions. Reading multiple fields of the same object registers the observer once. Detaching the last consumer cancels publication even between dispatch and callback entry.
- `Heap::alloc_record` rejects `Dict` and `Instance`. Build dictionaries with `alloc_dict` or `alloc_ordered_dict`. An instance’s `ObjectInfo::len` counts its inherited and local fields. Use `instance_field_value` and `instance_field_write` for field access.
- The VM uses one value stack per task. Set `VmLimits::max_stack_values` to bound its size. The `FrameSlots` and root range APIs have been removed. Collect a VM through `Vm::gc_step`.
- Aside values now occupy 8 bytes. Hosts use `Heap::int` and `Heap::as_int` for the full signed 64-bit range and `RootHandle` to exchange object identities.
- Removed the exact VM snapshot API and `aside_std::register_snapshots`. `Value` and `RootHandle` no longer implement serde traits. Host validators now use `HostPropertyValidator::new(callback)`. Random streams now use the version 2 `std.random` descriptor with eight bytes of native state.
- Script defaults run at function entry. `ParameterDefault::Inline` replaces function IDs in B02. Native registrations use constant defaults. Recompile bytecode packages.
- VM slices now account for actual buffer growth and class instance layouts. The heap tracks storage for captured variables and faults. Exceeding the configured stack limit reports `WindowCapacity`. Explicit GC byte limits apply even to the first pending payload. Hosts can use `Heap::gc_budget()` to make progress on larger allocations.
- Heap limits now include spare array and buffer capacity and dictionary index storage. Empty arrays release their backing allocation.
- Fixed a task switch during garbage collection that could reclaim values still in use by another script.

## 0.5.0 — 2026-12-23

### Before upgrading

- **Re-export every 0.4.20 ASB package when upgrading the player.** These packages include all native declarations, even in games without video. The `reel::video::play` ABI is now version 2. Released games can continue using their bundled player.
- **Update scripts before exporting.** Replace the Aside type `table` with `dict` in annotations and host signatures. The old name has no alias. Remove `assets.prefetch(...)` and `scope.prefetch(...)`. Builds no longer predict image paths or embed a prediction plan.
- **Older story saves cannot be loaded.** `REELCHK2` stores voices, portraits and notes with each history line. Settings and unlocks in `persistent` are unaffected. The save format is independent of ASB packages and the native ABI.

### Aside scripts and stage

- `dict` keeps insertion order, mutation and key rules, dot access, structural records, spread syntax and memory budgets. A dictionary's own keys still take precedence over methods.
- To position a wait indicator in a partially revealed paragraph, read `reveal_caret` after `await stage.geometry(text_node)`. The caret follows the visible text in the accepted frame and is `null` before any text appears. `text_caret` still marks the end of the full text.
- Play video at 0.25× to 4× speed. Start at double speed with `movie.play(rate: 2)` or change speed immediately with `playback.rate(value)`. Audio pitch changes with speed.
- `keyframes` supports 256 keys for one animated field or 128 for two. Each clip can still contain up to 256 field values. Effect texture paths passed to `texture()` can span multiple VM read and write chunks.
- `Dialogue.clear`, `Choice.select`, page stack methods and result methods such as `Completion.resolve` are shared, read-only host methods. Dynamic writes raise `ReadOnly`. Keep the value from the first lookup if a callback needs the same function object later.
- Loading a save during a choice or after dialogue ends preserves the last displayed group's `read` flag. A cleared page stays blank while its active speech can still receive advance input.
- Disabling `saves.track_history` immediately releases retained jump points.

### Editor and build tools

- Module aliases apply once per candidate. Grouped imports preserve the requested export name.
- Completion and signature help follow named and variadic arguments in incomplete nested calls. Spreading a tuple advances by its length. When a spread has unknown length, explicitly named arguments still get suggestions without guessing later positions.
- The editor suggests `alpha_layout` values for `image` and `video` and `content_align` values for `scroll`. Hover shows the correct overload's defaults and documentation through imported type aliases.
- Type inference tracks the objects a bound method may change when passed as an argument, captured by a closure or selected in a branch. Dot access and equivalent literal subscripts now refer to the same field, including escaped string keys. Writes through dynamic keys clear stale field types.
- When a compiled script requires a missing native function or a different ABI, the loader reports the symbol and requested version. If the host supplies another version, the error includes it.
- The desktop player locates data relative to the exported game, even inside an author project. Build `reel-game` separately with `cargo build --locked --release -p reel-player --bin reel-game --features desktop-release`.
- Desktop packages are available for Windows x64 and Linux x64. On macOS, [build the tools from source](README.md#build-from-source).

### Playback and resource use

- The player loads modal images when the page opens, control skins when selected and transition masks after retaining the old frame. A first switch may wait for an uncached image. The player still reuses recent images and loads the current virtual list and tile windows.
- Small transitions can start with less than 8 MiB free in the resident pool. The player reserves space as it copies the previous drawing and releases a partial copy on failure or cancellation.
- Desktop and Android players start image workers on demand. The concurrency limit is half the available CPU parallelism, rounded down and clamped to 1–32. Desktop PNG decompression helpers share this limit and the scratch memory budget.
- Desktop and Android adjust image and texture upload batches using measured CPU preparation time. The target is one quarter of a display refresh period, assuming 60 Hz if unknown. Batches start at 4 MiB and can grow to 64 MiB on desktop. Android keeps a 4 MiB ceiling. Each batch can process at least one complete row if memory permits.
- Native WGPU players reclaim idle CPU and GPU caches and pause optional image preparation on low-memory notifications. Platforms without these notifications continue to reclaim by budget.
- Native video finishes or loops at the actual end of the media even if the requested segment runs longer. Without duration metadata, playback uses the later of the final picture and the final audio sample.
- Native audio fade-out cancels pending decodes and lets submitted clips play through the fade. Late results no longer turn a normal stop into a failure.
- Web audio keeps fades running when a script changes the track volume. During fade-out it rejects new segments and reports `Stopped` if the sound ends first or a script pauses it. System suspension preserves the remaining fade.
- Web screenshots finish PNG encoding after GPU readback, allowing scripts waiting on `stage.capture(...)` to resume.
- Screenshots and window draws can prepare concurrently and share an image upload. Cancelling one preserves the other’s progress. A screenshot fails if the device still lacks space after reclaiming idle resources and no pending work can free capacity.

### Rust integration and migration

#### Export and launch

- Use `reel_cli::distribution::export` for every platform. Supplying a Vita runtime builds a VPK. Pass `runtime: None` for game data only. Set `ExportOptions.output` to `Some(path)` or use `None` for the platform default. `Runtime::resolve(target, None)` locates the installed runtime. The separate `export_vita` and `Runtime::default_for_target` entry points were removed.
- Replace `reel_cli::playback::standalone` with `reel_player::platform::desktop::run_release` using the same arguments. Enable `reel-player`'s `diagnostics` feature for `reel-diagnostic`, `reel-session-host` and their Rust launch functions. Native GPU tests enable it automatically. The synchronous `reel_player::fonts::load` helper is private to diagnostics. Games continue to load fonts asynchronously.
- Pass `reel_player::distribution::FileStory` to desktop and Vita `run_story` and to `reel_cli::playback::launch`. Load ASBs with `LoadedDistribution::into_file_story(target, prepared)` or `reel_cli::playback::load`. The ASB's directory still determines the default save location even with a loose file overlay.
- File selection and asset limits moved from `PlayerOptions` to `FileStory.files`. For source previews, `prepare_story_assets` returns `FileAssets`. Calling `FileAssets::open` consumes the selection.
- `AssetOptions` now contains only budgets. Pass `root` to `target.directory(root)` and use the resulting directory with `Assets::directory(options, directory)` or `DirectoryIo::new(directory, prepared, limits, wake)`. Use an empty map when no files are prepared.
- `Assets::packaged` and `PackIo::open` take a `reel_player::assets::ArchiveOverlay`. Choose `None`, `Loose(directory)` or `Prepared(files)`. The last replaces `PackIo::selected` and the archive form of `Assets::selected`. Use `Assets::selected(options, files)` for an exact file map without archives.

#### Sessions and storage

- Pass mounted `Assets` directly to `SessionUi::new(session, assets)` or `AsideSessionUi::from_compiled(session, story, locale, limits, assets, catalogs)`. The language index may be empty. This replaces asset setters and builders. To run source, enable `reel-engine/authoring` and call `source::compile_story` before `from_compiled`. `AsideSessionUi::from_source` was removed.
- `SessionVm::story_for_entry(initializer, entry)` shares the current compiled program, continuation table, effects and source catalogs. This replaces `effect_products()`, `SourceCatalogs` and its getter and setter. Supply external catalogs with `set_catalog_loader`.
- Install a `SaveService` with `StoryRuntime::new(driver, Some(service))` or pass `None` to omit storage. Pass the configured runtime to `Player::new`. The `with_saves` and `set_saves` methods and the `RuntimeSaves` type were removed.
- Before mounting, call `StoryRuntime::with_media_for_all_sessions(factory)` for the initial and replacement backends. It replaces `AsideSessionUi::with_media_for_all_sessions`, `StoryRuntime::set_media_factory` and `StoryRuntime::with_media_factory`. Use `AsideSessionUi::with_media` for a single session.
- `QueueLimits.max_bytes` limits checkpoint capture and reserves space for storage reads. Move the `CapturedCheckpoint` from `CheckpointCapture::finish` into `StorageJob::Save` and call `SaveService::submit(id, job)` without a byte estimate. `CapturedCheckpoint::shared_record` was removed.
- Drive `CheckpointLoad` on one candidate session. If loading fails or is abandoned, discard the cursor and candidate together. `CheckpointDataRestore`, `RestoredCheckpoint`, `CheckpointResumeCursor` and the individual data, resource and frame restoration methods on `SessionVm` are internal.
- When rebuilding saved frames, `CheckpointLoad` retries with the VM's minimum work and allocation so small VM slices can still make progress. `NativeBudget::Exact` still caps native work. `required_work()` reports the next minimum.
- Replace `SessionVm::set_history_points` and `SessionVm::capture_history_begin` with `SessionVm::remember_dialogue`. Replace `CheckpointRecord::history_jump` with `SessionVm::history_jump`. Pass its `HistoryJump` to `SessionVm::adopt_history_jump` only when committing the restored session.

#### Aside compiler, editor and VM

- Script mapping APIs use `Dict`, including `ObjectKind::Dict`. Type diagnostics use `dict`. The existing `MissingKey` and `UnhashableKey` faults report `missing dict key` and `unhashable dict key`. `Heap::host_fields` no longer includes shared host methods.
- Implement `ModuleResolver::resolve_canonical` with a `CanonicalImport`. For text imports call `canonical_request` first. Use `canonical_import` and `module_candidates()` for discovery. These replace `ModuleResolver::resolve`, `MemoryResolver::resolve_import` and `canonical_module_path`.
- Share `Arc<[ExternalSymbol]>` through `Api.globals`, `aside_std::prelude()` and `AnalysisOptions.hosts`. Convert a completed vector with `.into()`. Call `Api::environment()` once to query `member` and `is_subtype` or create a project resolver.
- Use `aside_lsp::HostContext.environment` for globals, modules and named types. Replace `aside_lsp::NamedType` and `aside_lsp::HostMember` with `ExternalType` and `ExternalMember` from `aside_compiler::semantic`.
- `aside_compiler::editor::analyze_project` takes `SourceModule<&Parse>` in place of `EditorSource`. Put the borrowed lossless parse in `source` alongside the module paths and version. Strict compilation still takes `SourceModule<Arc<str>>`.
- In the compiler HIR, match `Form::Arguments(ArgumentLayout)` for argument lists and use `ArgumentSlots` to track positional and named arguments. A dictionary spread that conflicts with a native signature now reaches runtime binding, so a script can catch the error after evaluating its arguments.
- Use `hir::ExternalTarget` and `ExternalBinding.target` in place of `lowering::ExternalTarget` and the separate `node` and `symbol` fields. When supplying native links directly, follow `AnalyzedModule::external_bindings()` order and provide each target at most once. The high-level `aside_host` compiler helpers do this automatically.
- When constructing `RuntimeSupport`, supply exactly one `natives` entry per program registration in `NativeId` order. `aside_host::runtime_support` accepts complete host declarations in any order and builds this table. Use `contract.reference()` in place of `aside_host::reference(&contract)`.
- Match `DeclarationError::Unavailable` for missing natives or ABI versions and `DeclarationError::Signature` for parameter or default mismatches. Custom dispatch tables can use `aside_std::StandardNative::resolve(symbol, abi_version)` at load time. Call `dispatch` only for a matching ticket from that program.
- `CompiledStory::validate` returns `source::InvalidStoryEntry` for invalid initializer or entry metadata. Match `AdapterError::StoryEntry(_)` in place of `AdapterError::Source(_)` when loading a story. Handle `source::SourceError` at compilation time.
- Each VM task gets one retry after garbage collection per step blocked by a hard capacity limit. A missed deadline or another task running cannot restart the retry loop. Use `ResourceBlocked::progressed` and `SessionVm::begin_collection_for_block` for the same policy. `SessionVm::step_reactive` returns `Some(SessionStep::Idle)` while an ordinary host call awaits a response.
- To use `aside_vm::bytecode::fixtures` in tests, enable the `test-support` feature on `aside-vm` under `[dev-dependencies]`.
- Recapture exact execution snapshots (`VmSnapshot`) in v3. Restore with the same `max_continuation_values` and `max_arguments` used during capture. The VM rejects v1 and v2 snapshots. ASB, `REELCHK2` story saves and the version-1 `ResumeTable` for logical resumption are unchanged.
- Read saved flow keys from `ResumeCaptureCursor::descriptor` or keep the descriptor passed to `verify_plan`. `VerifiedResumePlan::descriptor` was removed. The plan's `allocated_bytes()` reports only its own frame storage.

#### Assets and work queues

- Image, font, shader and atlas descriptors count toward the mounted asset metadata budget. Video frame descriptors and native picture queue slots count toward the video memory budget. Create standalone immutable resources with `ResourceLease::from_owned` and use `ResourceRegistry` for versioned slots.
- Handle `Result<LoadId, RejectReason>` from `Assets::{request, request_version, request_encoded}`. Retry `Busy` when capacity returns. Closing the mount rejects new requests with `Unavailable`. `Assets::needs_poll` reports work that can advance now. Keep each ID until you take its result or cancel it, even when the service is idle. Implement `AssetLoader::read` with `Result<Option<u64>, String>` and return `Ok(None)` to defer admission without accepting a request. Change `AssetLoader::admission_revision` when capacity returns or the loader closes. Loaders that always accept or fail can return zero.
- When driving `Assets` directly, call `maintain()` once per batch. Replace `poll(id)` with `take_ready(id)` for resource leases and `poll_bytes(id)` with `take_bytes(id)` for raw data. Each consumes one completed result without advancing other requests.
- When driving a `CatalogLoader` directly, call `maintain()` before polling each batch of locale candidates. Custom loaders can advance shared work here. The VM calls it automatically.
- Remove `visual_plan` from `CompiledStory` and `reel_package::Products`. The `visual_plan` module, `MAX_VISUAL_PLAN_BYTES`, `CodePackage::{visual_plan, take_visual_plan}`, `reel_cli::playback::select_story_image_hints`, `ImageSource::skin_paths`, `SessionVm::{visual_plan, predicted_images}` and `Vm::{wait_call_sites, plain_closure_function}` were removed.
- Mount a custom `AssetIo` reader with `Assets::with_io`, formerly `Assets::with_image_executor`. All platforms share the image decoder. `Assets::with_adapters`, the public `ImageExecutor` and `WorkExecutor` were removed. The cooperative test executor now exposes its own methods and uses `reel_core::test_support::work` with the `test-support` feature.
- Choose `Normal`, `Visible` or `Realtime` when submitting I/O requests. Use `Queue::requeue` for continuations. `Priority::Prefetch`, `Queue::requeue_visible` and the `promote_visible` methods on `AssetIo` and `Queue` were removed.
- Pass the request priority to `Queue::check_capacity(bytes, priority)`. Match `error.reason.code` in place of `error.reason.retryable()`. Retry `Busy` after capacity returns and `Unavailable` after service recovery. Disabled queues report `Unsupported` and oversized requests report `InvalidRequest`.
- Use `reel_core::budget::checked_bytes` to sum reservation sizes and `RejectReason::invalid` for invalid requests. These replace `queue::charge` and `queue::invalid`.
- `CompletionSlot` keeps `id` and `bytes` private. Read the request number with `id()`. Reserve I/O and image work completion space with `reel_core::budget::COMPLETION_BYTES`, replacing `IO_COMPLETION_BYTES` and `WORK_COMPLETION_BYTES` from `test_support`.

#### Presentation, layout and effects

- For `Presentation<R>::render`, return `Some((frame, receipt))` from the frame builder. `PresentationResult<R>::accepted` returns `Some(receipt)` once per newly accepted frame. Use `()` if you only need confirmation.
- Implement `CaptureBackend::cancel_capture_preparation(&mut self, frame: &RenderFrame)`. Call it when abandoning a screenshot before submission. Release only that frame’s capture preparation and keep submitted work alive through device completion.
- `RenderBackend` now prepares resources from `RenderFrame` leases. Remove `upload`, `retire`, `RenderCaps.upload_limits`, the `UploadBatch` types and the `UploadFinished` and `ResourcesRetired` events. Retire the source with `ResourceRegistry::retire` or `ResourceLease::prohibit_new_leases`. Keep submitted frames alive through completion. Use `ResourcesAvailable` to resume preparation and `RenderFinished` for completed frame submissions.
- With `test-support`, configure `RecordingBackend` through `ConsumerLimits` with `max_frames`, `max_events` and `max_fixed_bytes`. Use `complete_render` to release each submitted frame. `NullBackend` is a unit struct that skips presentation.
- `TransitionView` borrows its scene and mask. Record `TransitionView::receipt(presentation_request)` with each candidate and call `SessionVm::accept_transition(receipt, accepted_time)` on acceptance. `TransitionAcceptance::Retain(id)` replaces `take_transition_request` and `TransitionRequest`. Pass the ID to `complete_transition_request`. Use `view.phase()` for diagnostics, `view.progress()` for eased coverage and `view.mask` for the optional `TransitionMask` program and parameters.
- Use `RenderFrame::accounted_bytes()` in place of `reserved_bytes()`. Other native WGPU hosts can opt into adaptive uploads with `Renderer::set_image_upload_target(Some(duration))`.
- If a custom asset input limit also governed screenshots, set `PlayerOptions.capture_bytes` explicitly. Capture storage defaults to 64 MiB. The built-in Vita release profile keeps 24 MiB. `capture_readback_bytes_per_poll` still controls work per poll.
- For `reel_ui::layout::flow`, pass `MeasureCtx` to `measure_flow` and `LayoutCtx` to `layout_flow`. In `FlowChildren`, replace `measure` and `place` with the associated `Widget` type, `pod` and `layout_overlay`. When supplying `NodeGeometry`, set `reveal_caret` to `None` when there is no visible text prefix.
- Pass definition bytes in their original order and `EncodedEffectBinding` records to `EffectProducts::decode`. `EffectProducts::bindings()` returns references to `EffectBinding` records for both functions and mask templates. Filter on `mask.is_none()` for ordinary functions and read the content ID from `definition.id`. `binding_records()` was removed. The ASB container format is unchanged.
- When using `NativeBudget::Exact` for `keyframes`, allow `keys × (fields + 2)` work units for field values, times and easing.

#### Audio and video

- Set `MediaOptions::max_items` for the entire native media session, `MixerLimits::max_queued_segments` per playback and `MixerLimits::max_sounds` for concurrent voices. To retain a custom limit of `n`, set all three to `n`. Desktop, Android and Vita retain their previous capacities.
- `KiraMixer::start` returns `false` for a stopped playback or a handle from another mixer. Starting playback or queuing a segment with an old handle can no longer affect a new sound in the same slot.
- Initialize `VideoRequest::rate` and `VideoOptions::rate` with `Default::default()` for normal speed. Pass a checked `ContentRate` to `MediaCommand::Rate`. Use `ContentRate::try_from(speed)` to validate a number. `MIN` and `MAX` moved from `AudioRate` to `ContentRate`.
- The native player admits video soundtracks through `MediaBackend::play_video`. The separate `MediaPlayer::play_video_audio` entry point was removed. Hosts managing their own audio service can use `AudioActivityService::play_video_audio`.
- Native `VideoPlayback::start` and `start_with_decoder` accept a `FnOnce` source cancellation callback. The first stop, cancellation or drop consumes it. Late decoder output cannot restart playback.
- Implement `retire(id, reason)` in place of `cancel(id)`. Return the final position and the outcome specified by `MediaRetirement`. Both `retire` and `take_result` transfer the final video request in `MediaCompletion::video` and leave it empty for audio.
- Call `AudioOutput::poll_close` after `stop` and `MediaBackend::poll_cleanup` after `close`, replacing `close_complete` and `cleanup_pending` on those traits. Each poll advances cleanup and returns `Ok(true)` when complete, `Ok(false)` while pending or `Err` on failure. Vita retries a failed audio port release once and reports a persistent failure to the host.

## 0.4.20 — 2026-12-23

### Player and Aside scripts

- Loading a save no longer stalls if the main task directly awaits a pending presentation, screenshot, or focus change before `run_flow`. Scripts can catch the error at `await`. An uncaught error stops the load and keeps the current session active.
- Animations and timers no longer jump ahead when a save capture fails or input interrupts it. Suspending the player during capture no longer counts the pause twice.
- The player now redraws a changed scene even if reloading image pixels for an older frame fails.
- Idle scenes can sleep while a script waits for an asset read. The shared loader keeps the result available even if another part of the player processes the worker notification first.
- Fixed WGPU screenshots that could omit drawing between effects or crash when effects were batched with other layers.
- WGPU now applies planned crops to batched effects that use their own source textures. Allocating a full-size texture could exceed the offscreen memory budget and prevent the frame from rendering.
- `page_stack.with(...)` and `tab_bar.with(...)` can now update the selected value and layout together, just like other stage nodes.
- The compiler now checks the `owner` argument of `video.play(...)` and `scroll.reveal_child(...)` against the same types as their underlying functions. Pass a node, a scope, or `null`.

### Rust integration and migration

- `StoryRuntime::driver_mut()` now returns `Option`. During a save capture it returns `None` and leaves the save running. To deliver input immediately, call `driver_mut_interrupting_capture()`.
- Hosts can deliver each claimed save or screenshot response once. Duplicate deliveries return `false` even while the VM is rebuilding the result. `capture_pending` now indicates whether the host can still deliver a response.
- Call `AsideSessionUi::with_media_for_all_sessions(factory)` once to create a separate media backend for the first session and each new game or restored save. `StoryRuntime::set_media_factory` and `with_media_factory` still affect only future sessions.
- Custom asset loaders can use `AssetLoader::needs_poll` to signal pending local work or continue waking the host explicitly.
- Replace `LogicalReferences` with `CaptureReferences` for saving and `RestoreReferences` for loading. Pass a mutable adapter to `TypedRestore::step`. The `capture_field`, `connect` and `finish` methods also receive the object's `&LogicalReference`. The save format is unchanged.
- Text edits now respect `NativeBudget::Exact` when resuming undo or redo. If an edit cannot advance, `NativeDispatch::BudgetYield` reports the minimum work for its next step. Resume through `SessionVm::step` and use the ticket it returns, which may be the same one.
- Call `heap.property_batch_required_work(plan)` without a second argument. Preparation and commit still take the original writes. Each `PropertyRead::read` counts against the validation budget, and validators recheck values read from other host objects before committing a single-field batch.
- Rebinding or unbinding a property preserves the previous subscription if the binding revision counter is exhausted or there is insufficient memory to disconnect a derived value. Prepared batches restart if a new `require_writable_property` constraint conflicts with a read-only source.
- Use `DeliveryId::task()` to identify the task that returned a value or raised a fault. The VM still checks validity when the host reads or consumes the delivery.
- `VerifiedProgram::native_function` finds a native registration's first callable function without scanning the function table.
- `StandardLibrary::dispatch` now borrows the handler table immutably. VMs running the same linked program can share it.
- Editor integrations can select the build target with `source::api_for_target` and request suggestions from `BuiltinCatalog::completion_members` when semantic binding is incomplete.
- Replace the removed `OutputTail::supports_coverage` with `EffectShaderDescriptor::supports_coverage`. The descriptor also exposes `matches_program_layout` and `checked_payload_len`. Existing shader files keep the same format.
- Use `StaticSoundQueue::segment_storage_bytes` to budget for queued segment entries separately from PCM.
- Read `distribution::Exported.kind` to identify the output layout. Include `kind` when constructing or fully destructuring `Exported`. CLI JSON output is unchanged.

## 0.4.19 — 2026-12-15

- Add `text_fit: "wrap_shrink"`. Text wraps at the authored size first, then shrinks only if it still overflows. The whole paragraph, including ruby and rich text, keeps the same size and breaks throughout reveal. Existing `none` and `shrink` behavior is unchanged. Rust hosts matching `TextFit` exhaustively must handle `WrapShrink`.
- Remove the experimental `reel-render/gxm-tile-destination` Cargo feature and its `current_pixel_blending_for_profiling` query. Custom builds that enabled it should drop the flag. The standard Vita player keeps its existing blend modes and sRGB output.

## 0.4.18 — 2026-12-14

- Restore backlog jumps when several audio tracks or queued loops play together. Capturing each dialogue checkpoint also takes less work for large story states.
- Reduce memory used by resource indexes, especially in games with many small assets. Existing RPK volumes keep the same format.
- Reduce the cost of updating long lists, animating a few controls in a large scene and redrawing text. Empty widgets no longer retain unused drawing buffers.
- Prepare built-in backdrop blending with the other WGPU pipelines at startup to avoid a pause the first time a scene uses a blend mode.
- Preserve the value of a final nested Aside block unless it ends with a semicolon.
- Fix a type error when constructing local or imported classes inside an Aside `flow`.
- Report the compiler's memory limit correctly during bytecode verification. Rust embedders constructing `bytecode::Error` can use `Error::new(kind, detail)` or supply the new `allocation_limit_exceeded` field.

## 0.4.17 — 2026-12-13

- Android reads game files directly from the APK or a folder selected on first launch. Updating an existing installation removes previously extracted game files and preserves saves.
- Android exports use a single APK by default and split out a `data/` folder when the payload exceeds 2 GB. Set `[android].delivery` to `"external"` to reuse the same resource volumes across script updates, or `"apk"` to require one APK.
- Export an Android App Bundle with install-time Play Asset Delivery packs using `[android].delivery = "play"` and `BUNDLETOOL_JAR`.
- Fix startup on Android GPUs with smaller uniform buffers and surfaces that inherit the window's alpha mode.
- Fix a stall on the opening line when the window gains focus while fonts are loading.
- Shrink the Android release player by removing local symbols and packing relocations.
- Source builds now use Rust 1.100.1, WGPU 31, `vita-native` 0.1.0 and `wasm-bindgen-cli` 0.2.130. Update your nightly toolchain and `rust-src` before building for Vita.

## 0.4.16 — 2026-12-13

- Rebuild ASB files with the matching CLI and player. The ASB format remains at version 1, but several native signatures have changed. For positional calls, `image`, `video` and their `with` methods now take `warp` and `warp_weight` before layout. `layered_image` takes layers, color settings, then layout. `tween` takes `from` last. Named calls need no edits.
- Large scripts load faster and use less memory when starting a story. The desktop renderer prepares common transitions at startup and builds only the mask pipelines a scene uses.
- Continuous visual loops follow the configured frame rate without requesting extra frames when they switch segments.
- A script waiting for the next clock tick keeps its wake time even when the previous frame is still being drawn.
- Virtual lists wait for shared portrait poses to update even when many properties change in one frame.
- Completed dialogue pages retain the correct read status after appending unread text.
- Preparing a dialogue or choice no longer stops fast-forward if the submission fails.
- Returning to a repacked image or another view of the same atlas now reuses its uploaded texture while it remains cached. Repeated expression changes no longer upload duplicate copies of that page.
- Layered images now apply the scale and offset of bound layer properties. Logical saves reconnect bound model and State fields even when the destination appears before its source.
- Updating an image now rejects a combination of `warp` with corners, nine-slicing or repetition before it changes the image. Switch modes in one `.with()` call.
- Give each particle its own fade-in, hold and fade-out with the optional `opacity_curve` on `emit`.
- Mix poses with `blend_pose`, add secondary motion with `spring`, and scale or offset a shared numeric channel with read-only `bind(value, scale: ..., offset: ...)`. Saves preserve the mix, follower velocity and playback order.
- Read the current audio peak with `Playback.level()` for voice-driven animation. Silent, paused and unsupported playback returns zero.
- Long keyframe tracks now seek directly to the active segment. Partly visible portrait meshes reserve temporary space only for the rows that may be visible.
- Use `stage.frame_sample()` to measure accepted frames over logical time. Sampling leaves the draw schedule unchanged, even when no script is waiting for a frame.
- Drive multiple portrait layers from a shared model with `motion` and `keyframes`. Images can mix up to eight named displacement fields. Use `warp_field` to sample each field once. Added `spring_out` and `step_end` easing, plus logical save support for model field bindings and motion tracks.
- Animate a fitted image with a regular displacement grid (`warp`) and a signed `warp_weight` tween. Desktop and Vita use the same geometry and texture coordinates.
- Set `saturation`, `brightness` and `color_offset` on a `layered_image` or its `LayeredImageNode`. Each layer inherits the settings it omits.

## 0.4.15 — 2026-12-12

- Export a static game site with `reel export --release -t web` and preview it locally with `reel serve`. The WebGPU player supports split archives, translations, touch input and browser saves.
- Web games can exceed 256 MiB. The player fetches resources on demand, prefetches upcoming images and reuses cached data across visits. Audio and stage video stream through browser decoders. Re-export earlier Web builds and serve the complete directory with HTTP byte ranges enabled.
- Export an unsigned native APK with `reel export --release -t android`. The bundled ARM64 player supports touch input, suspension and app-private saves. Packaging requires a JDK and the Android SDK. Sign before installation.
- `reel init` creates a playable project with a branching story, a font, and its license. Existing files are never overwritten.
- `reel check` accepts the same project directory and `--entry` as `reel dev`. Check a chapter before launching the player. On success, `--format json` reports the selected `story_entry`.
- Build, export, and clean print paths relative to the current directory when possible. `reel clean` reports project and file errors under the correct command.
- Open a temporary page with `stage.show`. Return an unattached node from the builder and call `page.finish(value)` to close the page and return the result. Use `scope` when you need to control mounting and waiting separately.
- Diagnostics underline misspelled argument names. The editor offers a fix when one clear match remains available in the call. Argument type errors highlight the supplied value.
- In a multiline array, leave a comma after the last item to keep one item per line when formatting.
- `reel check` and the editor warn about missing resources in literal paths passed to `image_skin` states and `audio.queue`. The editor also completes these paths.
- `saves.copy` verifies compressed data before replacing a save. A truncated stream, checksum failure, or decompressed size above the configured limit leaves the previous backup intact.
- Fix typing and deletion after replacing an entire text buffer. Edits that invalidate an IME composition range or split a UTF-8 character at its endpoints now end composition safely.
- Handle key releases during IME composition in web previews. A secondary touch leaving the canvas or losing capture no longer interrupts the primary gesture.
- Match directory names exactly in resource path completions. The editor uses the same overlay lookup rules as previews and exports.
- Preserve `Bytes` parameters and return types in host function signatures during compilation and in the editor.
- Accept bare filenames in Rust's `reel_storage::publish` and return `InvalidInput` for paths without a filename.
- Silence incomplete trailing frames when a custom audio backend calls `Renderer::process`. Playback advances only for complete frames.

## 0.4.13 — 2026-12-02

- Preserve finished video playback handles when loading a save.
- Use case-sensitive file names in resource previews and rule explanations. Refresh editor warnings when watched resources change.
- Speed up cold project compilation by reusing each module's first parse.
- Start source previews faster when the project generates only shaders or lists the files to convert by exact path.
- Read the last requested bus gain with `audio.group_volume(group)` and draw from a numeric interval with `random().float_range(min, max)`.
- Add `wait(seconds)` for timed activities and expose audio controls such as `volume` and `stop(fade:)` directly on playback handles. Grouped dialogue accepts voice and portrait settings.
- Write nonempty object literals directly as closure bodies. Common math names `min`, `max`, `clamp`, and `PI` are available without imports. Join plain and styled text with `rich_concat`.
- Add script console logging and support a named entry in `reel dev`.
- Preview projects from another directory with `reel dev PROJECT_DIR`, format a single file with `reel fmt FILE`, and select resource variants with `-t` or `--target`.
- Use `reel prepare-resources --explain PATH` to see which source file and conversion rule apply to an asset.
- Report missing literal asset paths during `reel check` and flag unknown platform sections in `distribution.toml`.
- Restore voice tracks, portraits, and custom history notes when loading a saved game.
- Allow history views to read fields in portrait and note data without a type error.
- Reduce memory used by large game packages and report script memory exhaustion in native calls as a catchable resource error.
- Let Vita games request a script memory limit using `[vita].script_memory_mib` in `distribution.toml`.
- Restrict the F11 widget picker and F12 paint diagnostics to debug builds.

## 0.4.12 — 2026-12-02

- Add `assets.prefetch` and `scope.prefetch` so creators, data-driven engines, and 2D minigames can supply explicit image prefetch hints, automatically cleared on scope exit and suspended during fast-forward.
- Use compact image hints near story waits and page factories. Check hints against the project's target resources and retain decoded predictions across transitions.
- Keep dialogue portraits and all simultaneous voice paths in bounded history. Replay voice tracks through the active Reading.
- Append voiced speech and attach custom replay data to the existing history line with `Speech.note_history`.
- Reject oversized save-slot metadata before it can replace an existing save.

## 0.4.11 — 2026-12-01

- Reduce packaged game startup work by sharing instruction checks and reusing call targets during save restoration validation.

## 0.4.10 — 2026-11-30

- Use native YUV422 for opaque Vita textures that pass the visual checks. Improve automatic BC block fitting and P8 palette selection.
- Retire YCoCg BC3 and its upload decode. Re-export Vita game data and ship it alongside the matching player.
- Write release RPK resource volumes with LZ4HC level 9 by default using the existing archive format.
- Add opt-in lossless RGBA8 repacking for ordinary Vita stage images.

## 0.4.9 — 2026-11-29

- Add explicit `Node.reparent` to transfer an attached subtree without restarting its node-owned activities or media; existing `add` and same-parent `move` contracts remain unchanged.
- Replace stale activity deadlines when rescheduling restored clocks and preserve pause/resume commands issued by the current Root during restoration.
- Use the remaining host deadline for logical save capture instead of yielding after every work chunk.
- Add read-only `reel-dev save-inspect` accounting for committed logical saves and selected native resource references without executing a story.
- Compare automatic textures against the unquantized source, refine BC blocks by displayed error, and consider sRGB storage to preserve dark gradients at compact sizes. High-precision fallbacks reduce unnecessary RGB precision within the same quality limits. Opaque textures may use YCoCg BC3 with one GPU decode on upload when its archive savings justify the cache cost. Vita drawing-stream outputs preserve dark levels through sRGB writeback and half4 blending. Exports using the new formats require an updated player; explicit 8-bit rules retain their precision policy.
- Defer input-feedback stage projection until pending derived properties settle, so text and reveal ranges update in the same batch.
- Report per-module maximum register counts and the largest function frames in `reel-dev package-size`; these static counts do not measure runtime RAM use.

## 0.4.8 — 2026-11-29

- Update the native ABI of node constructors, `list`, `view`, and `layered_image` for the new node properties. Re-export game ASB files for this runtime. The ASB file format remains at version 1.
- Add optional exported-resource index accounting to `reel-dev package-size`, separating host admission from a calibrated Vita32 capacity projection.
- Add `Playback.started()` for an awaitable audio startup barrier, including paused preparation, terminal outcomes, and logical save restoration.
- Add `reel-dev package-size` for static ASB bytecode capacity and module accounting without starting a game.
- Add bounded subtree feedback with `feedback_alpha` and `feedback_paused`, a native 60 Hz clock, and transient history that starts fresh after logical restoration. Identity-aligned history composes before group coverage and blending.
- Preserve exact completed feedback samples for retained transitions and read-only captures, including resized thumbnails, with budgeted leases independent of live history.
- Add `reveal_fades` to text and control captions for up to 32 independently fading UTF-8 ranges on one shaped layout. Existing bindings, tween activities, hard reveal, ruby, and save restoration retain their usual contracts.

## 0.4.7 — 2026-11-29

- Share repeated immutable bytecode descriptors across functions to reduce large games' startup and runtime memory use.
- Reclaim deleted model-table field metadata so repeatedly adding and removing history attachments keeps bounded storage and deletion work.
- Configure history retention with `game.configure(history_limit: ..., history_bytes: ...)`, defaulting to 200 recent lines and 1 MiB per reading context. Release older observable entries and apply current settings when restoring saves.
- Advance the `game.configure` native ABI for its history options. Rebuild game ASB files for this runtime. File format versions remain at 1.
- Preserve rich text in story saves so dialogue with style spans can resume with its formatting.

## 0.4.6 — 2026-11-28

- Read file-backed ASB packages one section at a time to reduce startup memory use.
- Reuse continuation checks and skip unrelated instruction scans when loading large scripts.
- Give large games Vita VM working space in addition to their loaded code, within the process memory ledger.
- Let Vita automatic texture, tile and atlas conversion select a larger format when the compact candidate exceeds the visual error threshold.
- Use Circle to confirm and Cross to go back on Vita. Custom actions can use `GamepadConfirm` and `GamepadBack` to follow platform navigation.
- Record Vita runtime errors in `last-error.log` inside the game's data directory.
- Let active Vita assets use spare archive metadata capacity, and report logical and physical usage when resident admission fails.
- Report sampled Vita MAIN and CDRAM memory peaks and let release verification check them against a project's limits.
- Reclaim unused Vita textures during scene changes to leave MAIN memory available for new assets during long play sessions.
- Display saved timestamps in the Vita system time zone while keeping stored Unix timestamps in UTC.
- Update the Vita native dependency to the main branch revision that includes RGB8 and P8 texture support.

## 0.4.5 — 2026-11-22

- Prepare and load custom WGSL effects in browser previews.
- Reuse Reel's language service for completion, hover and diagnostics in browser editors.
- Subset TrueType and OpenType fonts with Skera in the CLI, including collections with shared outlines.
- Clear transient interaction states in surviving bindings when a stage node is removed.
- Scroll browser preview content in the direction of the mouse wheel.
- Embed an Aside source preview on WebGPU pages with `reel-web`. It compiles snippets with the Reel compiler, reports editor diagnostic ranges, and runs the shared player on a browser canvas.
- Start the browser preview's dialogue reveal when the page has focus, including while the editor owns the keyboard.
- Read the creator guides on the Reel website. The engine repository keeps implementation documentation and executable compiler fixtures.
- Use a player built from source with `reel export --release --runtime <player>`. Runtime directories remain supported for platforms that ship companion files.
- Export each Vita game as its own VPK and data directory. Choose the LiveArea title in `distribution.toml` and keep assets, saves, and game settings under `ux0:/data/reel/games/<TITLE_ID>/`. Start the game directly from LiveArea. Remove the shared Vita launcher.
- Set a desktop title, application ID, and optional PNG icon in `distribution.toml`. Embed Windows executable icons, produce macOS application bundles, and register Linux application menu entries. Branded releases store saves and settings in the user's application data directory.
- Show Markdown and readable signatures in the editor. Named-argument completion includes parameter help and supported option values.
- Describe `bind`, `value_of`, dialogue, rich text, video sources, and playback requests in the public API reference.
- Diagnose an extra `await` on a known ordinary result and offer an editor action to remove it.
- Compose actions with `sequence(...)` and `parallel(...)`. Replace `a.then(b)` with `sequence(a, b)` and `a.together(b)` with `parallel(a, b)`, then re-export affected games.
- Compose repetition with `repeat(action, times: ...)`, start actions with `action.run(...)`, and control running activities through their methods. Pass a scope as `owner` for scope-owned activities.
- Start a video with `node.play(...)`. Audio and video playback share the `seek`, `at`, and `position` methods on their playback handle.
- Use `table` for table annotations and import directly from `reel` or `std` when needed. Remove the `Map`, `reel::prelude`, and `std::prelude` source aliases.

## 0.4.4 — 2026-11-22

- Wake a parked story when its background storage job completes. Keep bounded main-thread work for capture, restore and publishing the result.
- Reuse the text projection when a new source contains the same plain text or markup.
- Prove restricted effects through imported and re-exported helpers and exhaustive matches. Show the originating source location in CLI and editor diagnostics.
- Add optional record fields with `field?: Type` and arrays with an element contract using `array<Type>`. Preserve typed arrays and their aliases in logical saves.
- Add `voice` and `voice_volume` to dialogue. Keep voice paths in history for replay and restore active dialogue voice with the scene.
- Add `audio.duck` for temporary gain held by a playback handle. Reject `skip: "omit"` for non-voice playback.
- Add four-corner geometry for ordinary fitted images. The quad uses the existing texture sampling and stage transforms.
- Re-export game packages for this player. ASB and logical saves keep format version 1.

## 0.4.3 — 2026-11-22

- Name types with module-level `type` aliases. Imports and editor navigation use the same declarations.
- Add literal substring `contains` and `find` on strings. `find` returns a zero-based Unicode scalar index that can be used with `slice_scalars`.
- Add `all`, `index_where`, `count`, `map`, and `filter` for arrays and tuples. Callbacks run in collection order under the VM work budget.
- Add `for index, item in items` to bind a zero-based index alongside each item without copying the sequence.
- Match selected record fields with `..` and bind the result of a successful pattern with `if let`.
- Diagnose forbidden effects proved through branches and named helpers. Report `await` on a call result inferred to be non-awaitable.
- Let voice playback use `skip: "omit"` to avoid reading or decoding audio during fast-forward. Re-export projects that use `audio.play` for its updated native signature.
- Accept dynamic shader `clamp` bounds with explicit min/max semantics on desktop and Vita.
- Shape ordinary label text from its existing storage. Ruby layouts keep their position mapping and release their temporary text buffer after shaping.
- Batch subscription and reference cleanup during stage retirement, skipping unbound properties and interaction updates to retired nodes.
- Separate geometry transfers from timed geometry passes in performance reports. Desktop traces identify the source of story wakes and time virtual-list preparation and node retirement.

## 0.4.2 — 2026-11-22

- Diagnose forbidden task starts and derived host calls through named helpers that forward those calls. Editors can display the helper call and the native operation together.
- Add enums with named variants and optional payloads, exhaustive matches and editor support. `match` also accepts fixed tuple and record patterns.
- Infer a persistent class and its default key from the declared Root, and preserve wait types when unpacking typed context records.
- Let story activities and transitions opt into finishing on fast-forward with `skip: "finish"`. Re-export projects for the updated native signatures.
- Complete skippable waiting dialogue before publishing its first projection, while keeping the accepted-frame requirement for advancing.
- Decode common JPEG artwork directly into its final RGBA8 buffer.
- Initialize desktop color conversion tables with fewer scalar conversions while preserving the same half-float values.
- Admit static lossless and extended WebP directly to the bounded decoder when their headers provide the required allocation sizes.
- Report the cost of capturing a jumpable history point in the performance tool.
- Add camera depth for parallel planes, with the same projected transform for drawing and input geometry.
- Add UTF-8 string `strip_prefix` and `strip_suffix` methods with chunked execution and editor signatures.
- Share `clamp`, `mix`, `smoothstep`, and `modulo` between Aside and drawing functions. Keep short value-producing conditionals compact when formatting.

## 0.4.1 — 2026-11-21

- Infer automatic dialogue checkpoints in declared flows without requiring an explicit `point` elsewhere in the project. Newly discovered waits can change generated point keys in affected flows. Explicit point keys retain their names.
- Check recognized MP4 containers and track metadata during Vita resource preparation, and constrain Vita video conversion to 960×544.
- Include selected wake deadlines, observed wake causes and polled render completions in desktop performance reports.
- Explain scope exit and camera composition in both creator guides.
- Continue saved-game restoration as soon as the next slice is ready to run.
- Skip repeated animation checks when targets are unchanged, and sample the active step of a sequence directly when it is the only scheduled step.
- Use parallel PNG decoding for more desktop images when each decode worker has enough workspace.
- Traverse shaped glyph runs once when splitting text into painting styles.
- Reuse one resource-handle lookup across frame validation, image planning, glyphs and effects.
- Route asset I/O and decoder completions directly to their owning requests.
- Compare numeric match patterns directly against bytecode constants without temporary registers.
- Prepare known images for focused tabs and pending page-stack selections through the existing asset queue, including images chosen by fixed indices in layout data.
- Reuse work already started for fixed-size images while intrinsic image sizes are being prepared for layout.
- Append stage children through the existing ownership array instead of rebuilding the whole child list on every addition.
- Skip calls that cannot suspend when building image predictions, and preserve continuation analysis after typed-parameter discovery runs out of work.
- Predict images through proven method dispatch and read-only catalog lookups, and give dialogue predictions priority over unrelated stage prefetch.
- Keep reusable image sources with their resident textures on desktop and Vita, using byte budgets for decoded images and source metadata.
- Reuse PNG row buffers and copy only the inflate lookback between packets.
- Batch cleanup of released asset records.
- Reuse recently decoded picture pixels across page and scene changes, with immediate reclamation when visible resources need the space.
- Avoid copying every reconstructed PNG row into a second filter buffer.
- Predict picture paths selected from read-only module catalogs during story waits.
- Prepare configured fonts together, and start fixed-size scene image requests without waiting for appearance resources.
- Overlap inflation and row reconstruction for large PNGs on desktop when a spare worker and workspace are available.
- Add a raster export rule that stores exact decoded RGBA8 pixels in the resource archive. The player can load those pixels without running an image codec.
- Reuse live textures across saved-game restoration by matching the original asset version.
- Scan leading opaque image rows in groups and record their coverage together.
- Keep the same atlas page across consecutive glyphs and retain glyph leases only for recorded geometry.
- Resolve the host once when the Aside VM reads a host property.

## 0.4.0-dev.3 — 2026-11-20

- Skip pixel scans when an indexed texture's palette is fully opaque, and test BC3 alpha selectors together when finding image coverage.
- Quantize each visible texture pixel once and copy its edge values into storage padding.
- Reuse font and glyph lookup state across cached text runs in both renderers.
- Resolve the source of an observed Aside property once per read.
- Choose native P8 or RGB888 for single-level Vita textures when they preserve the intended appearance and reduce resident bytes. Keep RGBA8 available for translucent artwork and mip chains.
- Select the release runtime by export target. Vita defaults to the shared launcher data bundle, and cross-OS desktop exports require a runtime directory or data-only output.
- Keep GXM texture layouts separate from desktop conversion cache entries and store MP4 resources as contiguous archive ranges for direct seeking.
- Refine difficult BC3 alpha blocks during export. Use `fallback = "rgba8"` to keep scaled, upload-ready pixels for textures, tiles and atlas pages that exceed the BC quality limit. Use `convert = "copy"` to ship original files.
- Remove BC-Crunch decoding. Re-export texture assets packed by pre-release builds that used it.
- Align only row width for single-level Vita RGBA8 textures unless power-of-two padding is requested.
- Prepare known upcoming images during finite animation and delay waits.
- Admit simple lossy WebP images directly to the bounded decode queue.
- Batch ordinary scalar defaults in the VM and construct stage property tables in one pass.
- Skip transparent outer rows for new desktop textures that already need split uploads.
- Add the `qoi` desktop resource conversion for faster lossless decoding of selected 8-bit images.
- Start preparing visible fixed-size images once headers supply the dimensions needed by layout.
- Use remaining space in mapped desktop upload buffers for raster and prepared texture rows before allocating the rest.
- Skip transparent outer rows when uploading a mostly empty image to a new desktop texture.
- Keep native argument preparation on the same VM frame until the work budget or deadline requires a yield.
- Claim the desktop frame submission slot before preparing glyphs and draw resources.
- Index long runs of short literal string tests in verified Aside bytecode.
- Account bounded PNG decoder workspace separately from its resident pixel buffer.
- Reuse mapped upload buffer space across raster row ranges within one submission and report staging allocations separately.
- Decode bounded noninterlaced RGB8 PNGs directly into the resident RGBA buffer one row at a time.
- Skip model and property observer bookkeeping for ordinary VM table writes.
- Use a depth counter for ordinary clips during glyph preparation and allocate work stacks only for scopes that need them.
- Count archive output positions during export and write each compressed block directory in one batch.
- Reuse desktop geometry buffers across small changes in vertex and index counts.
- Index recorded geometry by source and command when draw order changes.
- Borrow ordinary stage constructor arguments until a property binding changes a value.
- Release encoded input as soon as final image decoding ends.
- Reuse font scaling setup across each batch of uncached glyphs.
- Check detached stage components for collection when the VM invalidates unreachable handles.
- Admit up to 8-bit PNGs with bounded ancillary data, including palettes and transparent color keys, directly to image decoding.
- Reuse the verified bytecode size at encoding time and compress debug source once when writing it.
- Share target branch selection among translation, effect, and mask compilation.
- Place raster uploads from the same desktop batch in available spans of the same staging buffer.
- Keep archive metadata available to the player while its shared IO worker is reading payloads.
- Compile a visual preparation plan into ASB so dialogue and transitions can prepare known images without walking bytecode during playback.
- Expose measured scroll limits as `max_scroll_x` and `max_scroll_y` for custom navigation and scrollbar visibility.
- Reuse each admitted literal lookup when executing the instruction or assigning a default argument.
- Use the VM's direct string-literal check for short patterns in large string matches.
- Return desktop transition textures to scratch reuse after all prepared and submitted readers have released them.
- Use queued video timestamps to schedule media updates closer to when pictures are due.
- Skip desktop upload color conversion outside decoded images' nonzero-alpha bounds.
- Reuse spare desktop viewport textures for large cropped groups during multisampled rendering.
- Raise existing image and shared atlas requests to visible priority when a scene needs them, including reads that are already in progress.
- Reuse recently uploaded images across story restarts and save loads in the same game without keeping a second copy of the pixels on the CPU.
- Start loading packed resources from their mounted lengths and versions without waiting for a separate metadata request when the index is immediately available.
- Record desktop event loop waits separately from frame preparation and GPU submission.
- Reduce desktop offscreen allocations during animated bounds changes by sharing wider multisampled scratch capacity classes. Padding stays within the viewport on axes where the original target fits.
- Reuse desktop draw bindings for stable images, glyph atlas pages and solid fills across frames.
- Size the desktop player's initial texture upload buffers from the window's pixel dimensions. Larger image uploads continue to allocate on demand.
- Reuse desktop image staging buffers for video uploads once the GPU has finished reading them.
- Remove the node's `preload` property. The player uses spare loading capacity to prepare a retained modal page's visible layers while the page is hidden.
- During a dialogue wait, the player can prepare the next image or a literal group of image layers, including descriptors forwarded through helpers or selected by matching a known expression name. Scrolling, controls and dialogue share the same spare image budget. Masked transitions also start preparing their mask while the old scene is still on screen.
- `layered_image` accepts an array of image descriptors. Bind the whole composition, one layer, or individual properties with ordinary bindings. Existing scripts passing a callback can wrap it in `derive`.
- `image_skin` and `appearance` share pointer and navigation artwork through `highlight`. A skin state can use a crop tuple from its base image. The player uses spare loading capacity to prepare a visible skin's alternate files.
- Loose-file playback discovers the available platform resource directories once per session. Games that ship only common assets open each file directly. Performance reports separate resource lookup from payload reads and show how often the player opens a loose file or queries its metadata.
- Playing a project with asset conversion rules uses its in-memory resource index. It no longer rewrites the distribution index on launch or queries unchanged files twice for their size.

## 0.3.15 — 2026-11-18

### Changed

- On Windows, starting a new story or loading a save prepares its replacement audio stream off the game thread. The player releases the previous mixer before handing the endpoint to the new session.
- Desktop players decode up to three independent RGBA8 PNG layers in parallel within the game's existing memory budget. PNGs with metadata retain the full decoder allowance.
- Loading an upcoming image in a hidden subtree preserves the visible layout. Moving a node while its image is loading reuses its existing requests.
- Reuse the verified bytecode digest when writing and loading an ASB.
- Reuse existing translation archives before compressing their contents during a build.
- Desktop saves and builds publish the synced staging file directly, removing an extra file rename per write.
- Aside reuses the iterator and its source when advancing through arrays, tuples and integer ranges.
- UI frame preparation skips payload copying for fixed-size draw commands. Occlusion planning allocates clip and isolation stacks as the drawing enters those scopes.
- Audio decoding reuses existing buffer reservations across packets. Resizing a reservation to its current size no longer locks the resource budget.
- The Aside syntax cache reuses subtree hashes as it grows. The editor reuses parsed modules during linking, and the compiler indexes native declarations once per build.
- Single-node stage updates avoid a temporary heap buffer. Image requests reuse the stage index when deciding whether fixed-size images need viewport layout.
- Audio tracks mix and clear only the scratch samples consumed by each output block.

### Fixed

- Report diagnostics and navigate to definitions in the project root module at `src/mod.aside`.
- Concurrent requests for the same font or effect shader can share a single resident copy.
- Use the current viewport to decide whether a failed image tile blocks the frame.
- Load saves after a story edit removes a local value that was live at the saved line. Loading reports an incompatible point if the updated story replaces the saved dialogue with a different kind of wait.
- Release temporary VM roots when checkpoint restoration rejects malformed data.

## 0.3.14 — 2026-11-18

### Changed

- Assemble the final ASB directly from the compiled program and prepared resource manifest during builds and exports.

### Fixed

- Wake desktop playback for gamepad input and background work without redrawing an unchanged scene.
- Exit desktop playback as soon as session cleanup finishes, even with a pending wake deadline.
- Complete public exports after a module separator inside a grouped Aside import.
- Identify the native function and missing parameter when a compiled game uses an older host signature.

## 0.3.13 — 2026-11-17

### Added

- Capture frame timings and source diagnostics while reproducing an issue in a desktop development session.
- Verify a target export and its completed playback against required scenes, submission intervals and memory limits.

### Changed

- Reuse one desktop brush texture for solid and gradient drawing across frames.

### Fixed

- Reject unsupported desktop MP4 audio tracks during export instead of discovering them at playback.
- Keep native widget animations on the presentation cadence while script clocks use their own deadlines.
- Retry save restoration after collecting unused VM objects and report capacity errors without replacing the running session.
- Return the shared desktop brush texture to the render budget when GPU work releases it and another resource needs space.
- Check performance policies before launching playback and associate frame measurements with their original request.
- Flush queued Windows audio at session changes while reusing the negotiated device format.
- Resolve imports from unsaved editor documents when Windows path spelling differs from the filesystem.

## 0.3.12 — 2026-11-17

### Changed

- Mark leaf VM objects without queueing them, and scan adjacent references during one heap lookup.
- Reuse wrapped text measurements at the same width even when the text overflows.
- Convert identical source pixels once per block when uploading transparent desktop textures.
- Report text shaping, wrapping and paint-bound indexing separately in performance captures.
- Scan image transparency and opacity four pixels at a time during resource registration.
- Reuse scaled outline bounds when rasterizing filled glyphs.
- Keep native widget animation on a fixed sampling cadence through late redraws.

## 0.3.11 — 2026-11-17

### Changed

- Scan VM frame roots in contiguous blocks, looking up each register window once per GC slice.
- Release unreachable VM value blocks directly during garbage collection.
- Allocate audio segment queues on demand. Sounds played without queued segments use no queue storage.
- Reuse the initial desktop audio device probe on first configuration, avoiding a second format enumeration during restore.
- Reuse the desktop audio device and native stream when starting a story or loading a save.
- Keep isolated effect results reusable across transitions and masks on other subtrees.
- Reuse the WGPU shader module and layouts across effect variants that differ only in vertex input or blending.
- Generate smaller desktop shaders by sharing work across uniform branches and keeping large weighted sampling sums in ordered loops.
- Upload fully opaque desktop sRGB artwork directly as 8-bit textures. Images with transparency retain linear premultiplied storage.
- Copy aligned opaque images in one block and avoid clearing desktop upload buffers a second time.
- Skip upload admission for resident desktop images and publish only completed new uploads to the cache.
- Use 64 MiB Vulkan allocation blocks to reduce large allocation pauses during desktop image creation.
- Reuse recently uploaded images for prefetch instead of reading and decoding the same source again.
- Reserve desktop RGBA8 PNG output directly from its header and decode it in one background request.
- Keep pending preloads when returning foreground images can be reused from the GPU.
- Prefetch fixed-size images approaching the viewport so animated entrances can reuse decoded art.
- Compute glyph ink bounds only for render groups that need them.
- Reclaim idle image storage by demand, starting with retired storage and then the least recently used textures.
- Reuse image dependency indices for mounted virtual list rows.
- Reuse the resolved archive entry across read blocks on immutable mounts.
- Cull draws hidden by a fully opaque, in-bounds image crop.

### Fixed

- Continue in-flight image preloads when the image becomes visible, including shared atlas pages.

## 0.3.10 — 2026-11-11

### Changed

- Set the Vita player version to `00.40` and change its Title ID to `REELVITAP`. Vita installs it as a separate LiveArea bubble and reads the existing library and game saves from `ux0:/data/reel/`.

## 0.3.9 — 2026-11-10

### Added

- Add vertical row stops to scroll viewports and their native scrollbars.

### Changed

- Refresh the Vita launcher with a two-column library, clearer selection and contextual controller hints. Circle confirms and Cross goes back.
- Keep desktop client sizes in physical pixels at every display scale, independently of the logical canvas.
- Export distributable projects to `dist/<target>/<profile>/`. Move any existing `build/export/` packages to `dist/` before running `reel clean`.
- Reuse desktop shader modules across mesh, sprite instance, coverage and mask blend pipelines.
- Build independent desktop render pipelines in parallel during startup and when a mask is first used.

### Fixed

- Reject desktop masks that exceed the device's texture binding limit before creating their pipelines.

## 0.3.8 — 2026-11-10

### Added

- Allow uncapped animation sampling while preserving event-driven redraw for idle scenes.
- Share desktop resource overlays and conversion rules across Windows, Linux and macOS, with exact target overrides.
- Include whole-segment submission counts and memory peaks in playback summaries.

### Changed

- Use the latest transcript line as the default save-slot title.

### Fixed

- Reuse prepared atlas pages without opening source image decoders.
- Wake the desktop event loop on background resource, save and media completions independently of window redraw.
- Share WGSL shader modules across desktop paint and composition pipeline variants.
- Warm the preferred desktop rendering tier at surface setup and prepare fallback pipelines on demand.
- Run ready save restoration steps within one host time slice.
- Preserve virtual-list geometry revisions when the committed row window is unchanged.

## 0.3.7 — 2026-11-10

### Added

- Expose gamepad button display labels through `stage.input().buttons`.
- Add budgeted literal string splitting and replacement with Unicode-aware empty patterns.
- Check MP4 video profiles during desktop resource preparation and point incompatible files to the video conversion rule.

### Fixed

- Generate save continuations after completed `for` loops.
- Explain how to annotate a checkpoint method receiver when its nominal type cannot be proved.
- Report task launches in node blocks, unsafe host calls in derived expressions, and attempts to await known non-awaitable transition results at their source locations.

## 0.3.6 — 2026-11-10

### Added

- Generate save continuation positions for verified waits and calls inside a story flow.
- Let games enable recent dialogue jumps from their history menu.
- Add `std::math::min` and `max` for scripts and shaders. Scripts preserve the selected operand's numeric type.
- Load static WebP artwork on desktop and use it as input for texture, tile and atlas preparation.
- Convert 8-bit artwork to lossless WebP with a resource target rule.
- Let texture rules preserve the source image when BC encoding exceeds the display-error threshold.

### Fixed

- Share transcript pages with a save capture to reduce its main-thread work.
- Keep a frame capture pending while the renderer waits for submission capacity.

## 0.3.5 — 2026-11-09

### Added

- Show module declarations and class members in the editor outline, and offer a quick fix for missing semicolons.
- Add `progress_bar` for bindable progress displays with custom colors and overlay children.
- Find references to Aside bindings and exports across the active and entry import graphs.
- Import project modules from `src/` with paths such as `use ui::dialogue;`.
- Handle tab selection before committing it with `tab_bar(on_select: ...)`.
- Add `tooltip` for passive content anchored to a control's hover or visible focus.
- Splice arrays and tuples into component children with `...items;`.
- Use shorthand fields such as `{width, height}` in table literals.
- Add `input(on_back: ...)` for default back controls and `Scope.wait()` for pages ended by callbacks.
- Add `PageStackNode.select` to commit the latest page selection after construction.
- Destructure object fields in `let` and `for` bindings.
- Complete valid image fit, sampling and scroll overscroll values in the editor.
- Read plain or bound values through `value_of` in component wrappers.
- Add `first_where` and `any` for short-circuit collection predicates.
- Complete item and row members inside inline keyed list callbacks using the item source.
- Compose sliders with custom track and thumb nodes that share the control's input geometry.
- Select image assets and atlas regions from a control's interaction state with `image_skin`.
- Reveal mounted nodes in their scroll viewport using presented bounds, optional margins and animation.
- Initialize missing table entries lazily with `get_or_insert_with`.
- Annotate named return parts with structural table types such as `{node: Node, caption: TextNode}`.
- Constrain menu results and other values with string literal types, and complete finite choices in the editor.

### Fixed

- Resolve prelude types such as `Node` in signatures imported from project modules.
- Preserve known types through null comparisons and `??` fallback expressions.
- Preserve guard refinements after an early exit from an `if` branch.
- Pass final static record spreads directly as named arguments.

## 0.3.3 — 2026-11-09

### Changed

- Bind native calls from the same host registration used to validate the package, avoiding a second registry search at startup.
- Bind and validate external text once for both code execution and continuation recovery.
- Transfer transition data directly to the frame compiler and reuse localization fallback templates without allocating a cache key on hits.
- Share inline shader operand lists across generation, branch analysis, and footprint analysis.
- Build performance summaries from the current capture without rereading the generated reports.
- Reuse generation paths during save cleanup and give staging directories a single owner.
- Reuse compression buffers within each archive and report export sizes from the bytes written.
- Skip the extra device-buffer clear when audio conversion fills the entire callback.
- Use a bounded LRU for editor disk sources and index native declarations during host binding.

### Removed

- Remove the environment switches for earlier Aside execution experiments and retire three ad hoc VM benchmark tests.
- Use `host_resume_value` for both callback and wait results, replacing the old `host_callback_value` alias.
- Remove support for deriving performance counters from older traces missing session diagnostics, interval boundaries, or VM phase buckets.

## 0.3.2 — 2026-11-09

### Added

- Add `std::math::clamp` for inclusive numeric ranges with exact mixed integer and float comparisons.

### Changed

- Fill growing Aside arrays directly in bounded storage blocks and validate each repeated value once per block before publishing the new length.
- Reuse validated table positions for repeated integer-key lookups.
- Scan arrays by storage block when attaching them to reactive models, skipping scalar entries and repeated references.
- Batch garbage collection scans and clearing within storage blocks while honoring edge and work budgets.
- Reuse virtual list row measurements during scrolling and send scroll feedback when input or layout changes the requested state.
- Keep periodic script trace writes out of desktop performance captures unless diagnostic tracing is enabled.

## 0.3.1 — 2026-11-09

### Added

- Use one `point` declaration for recoverable interaction and ordinary flow calls, with compiler-generated continuation layouts.
- Infer a Root's State from its ordinary defaulted parameter, which new games evaluate and loading supplies directly.
- Load player saves through current Root code and stable story keys, preserving typed state, dialogue reveal, choices and history across code updates.
- Pass current Root services through `run_flow`'s optional context, reconnecting live aliases to rebuilt views and callbacks on loading.
- Preserve shared image/stack references, direct property bindings and leaf tween, delay and clock progress in logical state graphs.
- Add composable native scrollbars with custom track/thumb content, bounded scrolling, pointer capture, keyboard/controller input and accessibility range actions.
- Retain verified stable continuation metadata through source compilation, ASB release builds, external text binding and distribution re-encoding.
- Allow stable continuation points at calls to statically resolved script methods, restoring their receiver from the current story context.
- Expose `saves.can_capture()` so menus can enable saving at supported story positions.
- Add budgeted typed-state graph and business-continuation capture/restoration APIs for embedding hosts, preserving current class behavior, shared references and defaulted new fields.
- Add native `page_stack` and `tab_bar` compositions with retained lazy pages, shared construction tasks, customizable tab content, and keyboard/controller navigation.
- Add opt-in touch overscroll with native rebound animation while preserving bounded logical scroll positions.
- Include the selected desktop render-quality tier in per-frame performance counts.
- Add a shared `preload` node property to prepare hidden mounted image and effect sources with low-priority IO and bounded spare residency.
- Record shader creation, image upload preparation and surface acquisition timing in performance captures.
- Record audio device checks, format queries and native stream control timing in performance captures.
- Record font outline, stroke expansion and alpha coverage timing separately in performance captures.

### Fixed

- Share continuation analysis across the points in each flow to reduce build time for long chapters.
- Share identical continuation layouts within each flow to reduce ASB size and retained metadata.
- Encode checkpoint sites as compact records and reference current callees by function ID. Rebuild ASBs containing earlier development checkpoint tables.
- Reject window changes during isolated save restoration so a Root can continue preparing its view.
- Keep active tweens running when a view attaches to their source through a batched property binding.
- Continue scrollbar drags from the corrected offset when virtual rows refine the measured range.
- Infer direct lambda parameters and results from expected callable types in calls, typed bindings, assignments and returns, including native page and tab factories.
- Preserve authored scroll animations through virtual-list anchor feedback and layout clamping while retaining explicit input takeover.
- Keep recent frame samples separate from historical slow frames across performance-label changes.
- Preserve identity-key ordering when restoring VM snapshots so retained lists, page caches and in-progress keyed sorts continue correctly.
- Preserve virtual-list viewports through nested containers, clipping and transforms, with indexed scroll ownership and consistent positioning and image-readiness checks.
- Keep large reusable desktop image-upload buffers when smaller completed uploads fill the staging cache.
- Raise desktop defaults to 1 GiB each for GPU resources and offscreen targets, 64 MiB for transient rendering data and 512 MiB for decoded CPU resources, allocating within these limits as needed.
- Prepare admitted viewport-sized desktop scratch targets and mapped upload buffers during surface setup for reuse by the first transitions and image-heavy pages.
- Account hidden prefetch residency separately from fonts and visible resources while retaining the total source-memory limit.
- Reduce virtual-list row construction outside the viewport while preserving refill hysteresis, measured-height anchoring and pinned navigation.
- Preserve desktop scratch targets across render-quality switches, reclaiming idle allocations across tiers within the shared target budget.
- Reuse materialized effects whose source is a stable ordered composition of multiple images, sharing dependency and lifetime rules across desktop and Vita.
- Record cold page preparation in the performance timeline, coalescing equal readiness states while preserving publication and presentation boundaries, callback gaps, and eviction counts.
- Wait for image and font readiness before requesting another redraw, avoiding repeated UI work while resources load.
- Reuse glyphs uploaded during retained-scene preparation in the following WGPU draw.
- Convert desktop RGBA8 uploads with exact channel/alpha lookup tables and copy pixels to mapped GPU buffers in batches.
- Divide large desktop image conversions into disjoint rows on Rayon workers, preserving pixel values and upload memory limits.
- Reuse the desktop audio device's query client when resuming an existing stream, avoiding repeated capability enumeration on UI sounds.
- Prepare WGPU coverage pipelines during startup so the first clipped page reuses an existing pipeline.
- Expand glyph stroke outlines once for both bounds and rasterization in the shared desktop/Vita text path.
- Preserve reusable intermediate targets when preparing a retained transition, excluding the frozen output from scratch reuse.
- Keep scratch render targets within their existing memory budget until allocation pressure or lifecycle cleanup reclaims them, avoiding repeated allocation after brief gaps in use.
- Use WGPU's performance allocation policy for desktop GPU buffers and textures.
- Preserve the presentation surface and accepted input geometry on repeated window-size notifications.
- Prepare the stopped desktop audio stream during output configuration so the first sound reuses it.
- Size glyph atlas entries for the physical display scale using half-octave cache tiers, including scaled-down canvases.
- Consume submitted WGPU transition snapshots through queue ordering while retaining producer resources until GPU completion.
- Skip glyph recording for paragraphs outside the viewport's inline range, retaining font overhangs, decorations and ruby bounds.
- Omit image draws outside their paint viewport so hidden pages do not request GPU image uploads.
- Preserve rendering caches when a WGPU image upload yields at its preparation quota; reclaim them only for allocation pressure.
- Use smaller parallel conversion batches to distribute desktop image uploads across available workers.
- Allow 64 MiB per desktop image preparation to reduce completion-wake round trips when opening image-heavy pages, within the existing GPU resource budget.
- Separate CPU glyph preparation from desktop/Vita atlas uploads, resolving the font lease once per run. Desktop batches distinct missing glyphs on bounded Rayon lanes and keeps raster scratch storage owned by the renderer.
- Keep desktop screenshot targets separate from the displayed viewport, preserving target and geometry caches through thumbnail capture and reclaiming idle caches on actual budget pressure.

## 0.3.0 — 2026-11-03

This release establishes the current development baseline for the engine, Aside tooling and players.

### Added

- Performance capture through the ordinary player, with `reel-dev perf` commands to prepare runs, collect frame and VM timings, and summarize results on desktop and Vita.

### Changed

- Reduced VM call-frame movement and repeated method lookup; added compact execution paths for derived values and direct native calls.
- Reused retained scene data and intermediate effect targets, and cropped effect work to the required region.
- Replaced recursive UI tree lookup with flat `tree_arena` storage.
- Adopted maintained libraries for LRU caching, atlas packing, source line indexing, command parsing, directory traversal and desktop temporary files.
- Stored launcher preferences in `launcher.json`. Existing TSV preferences must be set again in the launcher.
- Updated the Vita backend dependency with target views, write regions and explicit tracking of GPU users of retained resources.
- Unified workspace package versions at 0.3.0 and Vita package metadata at 00.03.

### Fixed

- Large session ownership transfers that could overflow the Windows stack during save capture and restoration.
- Dialogue reveal and automatic-advance timing when reading is suspended and resumed.
- Resource descriptor accounting for index storage and resource reservations.
- Uncovered stage regions now use a black background.
