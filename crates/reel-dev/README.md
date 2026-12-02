# Repository tools

[简体中文](README.zh.md)

Run these commands from the repository root with the workspace toolchain and lockfile.

| Command after `cargo run --locked -p reel-dev --` | Purpose |
| --- | --- |
| `check` | Quirrel-derived assertion and VM execution checks |
| `deps` | Shared UI types and platform dependency boundaries |
| `audio-regression [--release]` | Audio-library regression checks |
| `audio-probe` | PCM allocation and background release measurements |
| `root-negative` | Mutation checks for GC root accounting; requires Bash |
| `compiler-probe frontend/semantic/lowering [MODE]` | Compiler work and allocation measurements; requires GNU time |
| `measure BUILD_JSON contracts/r01_measurements [TEST_ARGS]` | UI measurements from Cargo JSON; requires GNU time |
| `debug PROJECT OUTPUT` | Run project source and record a manually reproduced issue |
| `perf prepare/run/collect/report/verify/runtime --help` | Build, measure and verify ordinary games through the distribution player |
| `frame-cost vita/emulator/host INPUT OUTPUT [LIMITS_JSON]` | Per-segment submission intervals and nested phase percentiles from a profiling log |
| `render-cost vita/emulator/host INPUT OUTPUT` | Fixed-frame repetitions, pass/target events, completion observations and trace integrity |
| `package-size INPUT.asb OUTPUT.json [--resources DATA_ROOT]` | Static bytecode accounting, optionally including exported archive indexes |
| `save-inspect --saves DIRECTORY [--slot ID]` | Read committed saves and report checkpoint structure without running a story |

Build compiler probes first, for example:

```sh
cargo build --locked -p aside-compiler --release --example lowering_probe
cargo run --locked -p reel-dev -- compiler-probe lowering
```

The compiler probe command currently resolves Unix executable paths. For UI
measurements, select ignored cases with `--ignored` or `--include-ignored`.
Logs and measurements are written under `target/reel-artifacts/`.

## Package and save inspection

`save-inspect` reads committed saves via `DirectorySaves::list/read` and the production checkpoint reader, writing JSON to stdout without starting a VM or loading thumbnails. Use `--slot` to select a single slot; `--max-snapshot-bytes` defaults to 16777216. Invalid records are reported individually and make the command exit nonzero.

Each slot report includes file size, metadata, read/decode time, host-side object/value counts, native resource kinds, and continuation frames with bindings (up to 32 bindings per frame). Timings and capacities reflect offline decode rather than runtime restore latency or device RAM; unexposed fields such as private `SavedReading` controls and executor wait tickets report `unavailable`.

Repeat `--native-kind KIND` (for example `--native-kind reel.activity.clock`) to include selected resource descriptions: named scalar fields, short strings (up to 256 UTF-8 bytes), object references, and incoming table/`State` fields (up to 32 per resource). Float values use the saved bit pattern.

`package-size` loads an ASB via the distribution loader and reports file size, retained bytecode capacities, execution-page cache size, and uncompressed per-module code counts. Choose an output JSON path separate from the input ASB and its archives.

Pass `--resources DATA_ROOT` when the input ASB sits directly inside an exported data directory to mount its text archive and resource volumes (skipping loose overlays) and include `resource_indexes`:

- `host_native`: metadata reservations measured while mounting on the host (128 MiB measurement ceiling).
- `vita32_projection`: ARM32 layout projection calibrated against the current Vita Release ELF (reported as unavailable if host layout shapes drift).

On Vita, archive metadata is capped at 32 MiB (including mount/parse peaks) and shares a 96 MiB budget group with decoded assets. Because `package-size` only inspects static bytecode and archive indexes—excluding the VM heap, assets, and device RAM—check the admission fields in the JSON output rather than relying on command exit status alone.

For ad-hoc inspection of exported bundles, two ignored integration probes live in `published_resources` (`REEL_EXPORTED_ASB` and `REEL_EXPORT_INSPECTION_DIR` required):

- `cargo test --release --locked -p reel-dev --test published_resources -- --ignored --exact inspect_published_resources`
  Optional: `REEL_INSPECT_NAMES` (JSON array of basenames), `REEL_INSPECT_EXTRACT` (logical-path-to-filename map, 32 MiB cap per entry), `REEL_INSPECT_EXPECTED_FILES` (byte-equality check against local files).
- `cargo test --release --locked -p reel-dev --test published_resources -- --ignored --exact inspect_published_font_coverage`
  Requires `REEL_INSPECT_FONT` and `REEL_FONT_REQUIRED_TEXT`; runs fontTools via `REEL_PYTHON` (default `python`) to report missing code points and optional `REEL_FONT_PROBE_CHARACTERS`.

Running either ignored probe without its required environment variables fails immediately.

`frame-cost` reads the latest complete version-1 frame report (failing if a newer report is still incomplete). Limits are an optional JSON map in microseconds, such as `{"session_us":6000,"vm_slice_us":3000}`. Leading partial intervals and loops with multiple submissions are separated; nested phase percentiles are reported individually, and GPU/display pacing require separate measurement.

Desktop captures append bounded `desktop_wake` and `desktop_completion` rows to `frames.tsv` using the `frame_sample` clock. Wake rows record the wake reason, planned deadline, Winit deadline, and callback time (plus timer lateness); completion rows record backend event retrieval and polling latency. `frame-cost` and `perf report` summarize these under `desktop_pacing`.

## Performance capture

Performance collection belongs to the distribution player's `performance`
feature. Each run uses a fresh directory containing the request, exported game,
logs and reports. `prepare` builds the current exporter and exports its shaders
and resources; host runs also build the ordinary `reel-game` executable.

```sh
cargo run --locked -p reel-dev -- perf prepare path/to/game target/reel-artifacts/host-run
cargo run --locked -p reel-dev -- perf run target/reel-artifacts/host-run
```

The workload exits through `game.exit()`. Interactive workloads can be closed
normally. `--vm-timing` enables sampled VM timing; integer VM work counts are
included by default. Reports retain observer cost, incomplete intervals and
capability availability. A player built without `performance`, or started
without a request, follows its ordinary playback path.

`summary.json` includes wall time and submission counts for retained playback
segments, even after their detailed frame samples expire. Segment rates include
idle time. The interval samples provide frame-time percentiles.

## Verify a release

After `perf prepare` and `perf run`, evaluate that run against a project policy.
Use distinct scene titles for the sections named in the policy.

```sh
cargo run --locked -p reel-dev -- perf run path/to/run --policy path/to/release-policy.json
cargo run --locked -p reel-dev -- perf verify path/to/run --policy path/to/release-policy.json
```

Use `verify` by itself to evaluate existing results against a changed policy.
With `run --policy`, the target, environment and ordinary playback mode must
match the policy before the player starts. Verification checks that the status
and frame report belong to the prepared request.

```json
{
  "version": 1,
  "target": "vita",
  "environment": "vita",
  "scenes": [
    {
      "label": "History scroll",
      "min_intervals": 120,
      "max_p95_submit_us": 16667,
      "max_submit_us": 33334
    }
  ]
}
```

The environment is `host`, `vita`, or `emulator` as selected at preparation.
Scene timing uses complete submission intervals, excluding the first presentation
in each scene. A scene with missing intervals fails verification. The optional
`max_vm_bytes` and `max_gpu_bytes` fields apply to the observed memory ledgers in
that scene. Run verification after a failed export or playback to produce the
same `verification.json` with the failed stage and available logs. Failed checks
return a nonzero exit status.

Build the Vita development runtime in a configured Linux/VitaSDK shell:

```sh
cargo run --locked -p reel-dev -- perf runtime --output target/reel-artifacts/vita-runtime
```

Install the resulting `reel-vita.vpk` once using the usual Vita or Vita3K
installation workflow. This profiling application uses the title ID `REELVITAP`.
Subsequent runs update its runtime files.
Additional cargo-vita options follow `--` on the `runtime` command.

```sh
cargo run --locked -p reel-dev -- perf prepare path/to/game target/reel-artifacts/vita-run --target vita
cargo run --locked -p reel-dev -- perf run target/reel-artifacts/vita-run --runtime target/reel-artifacts/vita-runtime --address DEVICE_IP
```

Use `--vdb PATH` to select vdb. `perf collect RUN --address DEVICE_IP` retrieves
reports after a transport interruption. `perf report RUN` repeats local analysis.
Vita consumes `ux0:/data/reel/performance.json` once and retains it as
`performance.active.json`; reports go to the request's output directory.

For Vita3K, prepare with `--target vita --environment emulator`, then run with
`--emulator PATH_TO_VITA3K --storage CONFIGURED_STORAGE_ROOT --runtime RUNTIME`.
The storage root contains `ux0` and must match Vita3K's configured storage.
Start with Vita3K closed. A per-run configuration preserves the selected base
configuration and binds this storage path; `--emulator-config` selects a base
other than `config.yml` beside Vita3K. Emulator results carry their own label.
`perf collect RUN --storage ROOT` retrieves an emulator run after interruption.

Reports include `summary.json` and a short console view: the slowest sampled
sections, long intervals, main-thread phases, fixed-frame costs and sampling gaps.
Submission rates use accumulated complete intervals, including stalls. Fixed-frame
setup has its own scope; serial pass wall time retains its diagnostic label.

Add `--frame "Exact game title" --accepted-frame 3 --repetitions 3` during
preparation to retain an accepted frame and repeat its rendering. `--cache replay`
clears effect results while preserving resource and target pools; `--cache reuse`
retains effect results. `--serial` adds per-pass completion drains for attribution.
`--save-frame` writes dimensions and a self-contained retained drawing to
`frame.postcard` after measurement, for offline analysis with the same engine build.
This mode currently requires the Vita/GXM adapter. It closes playback after the
repetitions and writes `frozen.tsv`; ordinary session samples go to `frames.tsv`.
`status.json` records terminal state, request and backend capabilities.

Fixed-frame comparisons require matching command/resource identities and render
settings. Serial mode changes batching. Scissor bounds estimate potential work;
SDK-call wall time includes internal waits, and completion observations include
queue/poll delay. GPU hardware timestamps and actual fragment/fetch counts remain
unavailable. The report checks pairing, completion and dropped trace events.

Behavior checks live in the owning crate's Rust tests. The CLI's
[project scenarios](../reel-cli/tests/project_scenarios.rs) exercise source/ASB,
save restoration, accepted input and offline audio through the shared player.

Run crate checks with `cargo test --locked -p <crate>`; `--all-targets` includes
Rust examples in compile and lint commands. Compiler execution fixtures are
documented [beside their inputs](../aside-compiler/tests/fixtures/quirrel/README.md).
Video tests require `cargo test --locked -p reel-media --features video`.

## Inspect a development session

```sh
cargo run --locked -p reel-dev -- debug path/to/project path/to/capture
```

Reproduce the issue in the game window and close it. Open `player.log` for
compiler and runtime diagnostics, `reports/status.json` for the outcome and
`reports/summary.json` for scene timings and their main-thread phases. A script
fault also preserves the frames collected before it. Pass `--vm-timing` for
sampled interpreter detail or `--save-directory` to reproduce a particular save.
The default save directory is inside the capture.

Vita packages read fixed assets from `crates/reel-player/runtime/vita/` and
`crates/reel-dev/runtime/vita/device-checks/`. Each directory keeps its LiveArea
images and layout in `sce_sys/`.

Low-level device contracts use `reel-device-checks` with feature `device-checks`.
Its case file is `ux0:/data/reel-device-checks/case.txt`, for example
`--case effect_region`. Pixel assertions and completion/resource retirement
checks run independently of game performance collection. The media contract is
an ordinary project at `fixtures/media_contract`; its source lists the inputs
and export command. Cargo's configured target directory owns VPK outputs.

Native diagnostics use the target display and audio device:

```sh
cargo run --locked -p reel-player --features window --bin reel-diagnostic
cargo run --locked -p reel-player --features window --bin reel-session-host
cargo run --locked -p reel-media --example device_probe
```

Set `REEL_DIAGNOSTIC_FONT` to a TTF/OTF path. The session host first reads
`REEL_SESSION_FONT`, then falls back to that path. F5 recreates the graphics
device; F6 suspends the surface. `REEL_DIAGNOSTIC_TRACE=1` logs frame, epoch and
pointer routing.
