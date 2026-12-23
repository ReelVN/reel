# Repository tools

Run `cargo run --locked -p reel-dev -- --help` from the repository root to list commands. Add `--help` after any subcommand for its options. For example, `cargo run --locked -p reel-dev -- perf prepare --help` lists capture settings.

Repository checks write logs under `target/reel-artifacts/`. Commands that take an output path write to the location you specify.

| Command (`cargo run --locked -p reel-dev -- ...`) | Purpose |
| --- | --- |
| `check` | Run the Aside compiler test suite |
| `deps` | Verify shared UI types and platform dependency boundaries |
| `audio-regression [--release]` | Run audio-library regression checks |
| `audio-probe` | Measure PCM allocation and background release costs |
| `root-negative` | Run GC root accounting mutation checks (requires Bash) |
| `compiler-probe PROBE [MODE]` | Measure `frontend`, `semantic` or `lowering` work and allocations on Unix with GNU time |
| `measure BUILD_JSON TARGET [TEST_ARGS]` | Measure `contracts` or `r01_measurements` from Cargo JSON with GNU time |
| `debug PROJECT OUTPUT` | Run project source and record a manually reproduced capture |
| `perf --help` | Build, measure, and verify games via the distribution player |
| `frame-cost SCOPE INPUT OUTPUT [LIMITS_JSON]` | Compute per-segment submission intervals and phase percentiles from a profiling log |
| `render-cost SCOPE INPUT OUTPUT` | Analyze fixed-frame repetitions, pass/target events, and trace integrity |
| `package-size INPUT.asb OUTPUT.json [--resources DATA_ROOT]` | Report static bytecode sizes and optional exported archive index usage |
| `save-inspect --saves DIRECTORY [--slot ID]` | Inspect committed logical saves as JSON without starting a story |

For `frame-cost` and `render-cost`, set `SCOPE` to `host`, `vita` or `emulator`. Submission intervals measure the time between submissions. GPU service time and display cadence require separate measurements.

Build the selected compiler probe before running it.

```sh
cargo build --locked -p aside-compiler --release --example lowering_probe
cargo run --locked -p reel-dev -- compiler-probe lowering
```

## Package and save inspection

### `save-inspect`

Reads committed saves via `DirectorySaves::list/read` and prints JSON to stdout (file size, metadata, decode time, host object/value counts, native resource kinds, and continuation frames with up to 32 bindings per frame).

- `--slot ID`: inspect a single slot.
- `--max-snapshot-bytes N`: defaults to `16777216`.
- `--native-kind KIND` (repeatable, e.g. `reel.activity.clock`): include scalar fields, short strings (up to 256 UTF-8 bytes), object references, and incoming dict/`State` references (up to 32 per resource).
- Unexposed internal fields (`SavedReading` controls, wait tickets) report `unavailable`; invalid records exit nonzero.

### `package-size`

Loads an ASB and writes JSON reporting file size, bytecode capacities, execution-page cache size, and uncompressed per-module code counts to a separate output path.

Pass `--resources DATA_ROOT` when the ASB sits directly inside an exported data directory to include `resource_indexes`:
- `host_native`: metadata reservations measured on the host (128 MiB cap).
- `vita32_projection`: calibrated ARM32 layout projection (on Vita, archive metadata is capped at 32 MiB and shares a 96 MiB budget group with decoded assets).

Check the JSON admission fields directly, as `package-size` measures static bytecode and archive indexes only. Each archive uses compact positions up to `u32::MAX` file bytes and wide positions above that. Both retain 64-bit logical lengths.

To recalibrate the Vita projection after changing archive or mount storage, run this in a VitaSDK shell with the target C compiler and archiver configured. The report identifies the layout method under `calibration.method`.

```sh
cargo +nightly rustc '-Zbuild-std=std,panic_unwind' --target armv7-sony-vita-newlibeabihf --locked --release -p reel-player --lib --no-default-features --features vita -- -Zprint-type-sizes
```

### `frame-cost`

Reads the latest complete version-1 frame report, separating leading partial intervals and multi-submit loops and summarizing nested phase percentiles. Pass the **path** to a JSON file as `LIMITS_JSON` to check phase budgets in microseconds, for example `{"session_us":6000,"vm_slice_us":3000}`. Desktop captures also append `desktop_wake` and `desktop_completion` rows to `frames.tsv`, summarized under `desktop_pacing`.

## Performance capture

Each `perf` run uses a dedicated directory holding the request, exported game, logs, and reports. `prepare` builds the exporter and exports shaders and resources. Host runs build `reel-game` separately with `desktop-release,performance` and record the player build in `build-player.log`.

```sh
cargo run --locked -p reel-dev -- perf prepare path/to/game target/reel-artifacts/host-run
cargo run --locked -p reel-dev -- perf run target/reel-artifacts/host-run
```

- Exit workloads via `game.exit()` or close the window normally.
- Pass `--vm-timing` to sample VM execution time (integer VM work counts are always recorded).
- `summary.json` records wall time, submission counts (including idle time), and interval percentiles across playback segments.

## Verify a release

Evaluate a prepared and run capture against a release policy JSON (each policy scene requires a distinct title):

```sh
cargo run --locked -p reel-dev -- perf run path/to/run --policy path/to/release-policy.json
cargo run --locked -p reel-dev -- perf verify path/to/run --policy path/to/release-policy.json
```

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

- `environment` is `host`, `vita`, or `emulator`, matching `perf prepare`.
- Scene timing evaluates complete submission intervals after the first presentation in each scene; optional `max_vm_bytes` and `max_gpu_bytes` check observed memory ledgers.
- Missing scenes/intervals or failed exports produce `verification.json` with the failed stage and exit nonzero.

### Vita & Vita3K runs

Build the Vita profiling runtime (`REELVITAP`) in a configured Linux/VitaSDK shell and install `reel-vita.vpk` once (subsequent runs update its runtime files; pass extra `cargo-vita` args after `--`):

```sh
cargo run --locked -p reel-dev -- perf runtime --output target/reel-artifacts/vita-runtime
cargo run --locked -p reel-dev -- perf prepare path/to/game target/reel-artifacts/vita-run --target vita
cargo run --locked -p reel-dev -- perf run target/reel-artifacts/vita-run --runtime target/reel-artifacts/vita-runtime --address DEVICE_IP
```

- `--vdb PATH`: select `vdb`.
- `perf collect RUN --address DEVICE_IP`: recover reports after an interrupted transfer.
- `perf report RUN`: re-run local analysis.
- For **Vita3K**, prepare with `--target vita --environment emulator` and run with `--emulator PATH_TO_VITA3K --storage CONFIGURED_STORAGE_ROOT --runtime RUNTIME` while Vita3K is closed (storage root contains `ux0`; `--emulator-config` overrides the base `config.yml`; `perf collect RUN --storage ROOT` recovers interrupted runs).

### Fixed-frame replay (Vita/GXM)

Pass `--frame "Exact game title" --accepted-frame 3 --repetitions 3` to `perf prepare` to retain an accepted frame and replay rendering into `frozen.tsv`:

- `--cache replay`: clear effect results while keeping resource and target pools.
- `--cache reuse`: keep effect results.
- `--serial`: drain GPU completion after each pass (alters batching).
- `--save-frame`: write retained drawing data to `frame.postcard` for offline analysis with the same build.

## Tests & development captures

```sh
cargo run --locked -p reel-dev -- debug path/to/project path/to/capture
```

Reproduce the issue in the window and close it, then inspect `player.log`, `reports/status.json`, and `reports/summary.json`. Pass `--vm-timing` for interpreter timing or `--save-directory` to load a specific save.

Build the hardware checks separately from the host tools with the same VitaSDK and shader compiler used for the player.

```sh
cargo +nightly vita build eboot --locked --release -p reel-dev --bin reel-device-checks --features device-checks
```

Select a case in `ux0:/data/reel-device-checks/case.txt`, for example `--case effect_region`. Use these checks alongside `fixtures/media_contract`. Fixed Vita runtime assets live in `crates/reel-player/runtime/vita/` and `crates/reel-dev/runtime/vita/device-checks/`.

Portable crate checks:
- `cargo test --locked -p <crate>` (including [project scenarios](../reel-cli/tests/project_scenarios.rs))
- `cargo test --locked -p reel-media --features video`

Native display and audio diagnostics:

```sh
cargo run --locked -p reel-player --features diagnostics --bin reel-diagnostic
cargo run --locked -p reel-player --features diagnostics --bin reel-session-host
cargo run --locked -p reel-media --example device_probe
```

Set `REEL_DIAGNOSTIC_FONT` (and optionally `REEL_SESSION_FONT` for `reel-session-host`) to a TTF/OTF path. In the diagnostic window, `F5` recreates the graphics device, `F6` suspends the surface, and `REEL_DIAGNOSTIC_TRACE=1` logs frame, epoch, and pointer routing.
