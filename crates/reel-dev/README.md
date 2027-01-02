# Repository tools

Run `cargo run --locked -p reel-dev -- --help` from the repository root to list commands. Add `--help` after any subcommand for its options. For example, `cargo run --locked -p reel-dev -- perf prepare --help` lists capture settings.

Repository checks write logs under `target/reel-artifacts/`. Commands that take an output path write to the location you specify.

| Command (`cargo run --locked -p reel-dev -- ...`) | Purpose |
| --- | --- |
| `debug PROJECT OUTPUT` | Pack and run a debug build to record a manually reproduced capture |
| `perf --help` | Build, measure and report captures through the distribution player |
| `package-size INPUT.asb OUTPUT.json [--resources DATA_ROOT]` | Report static bytecode sizes and optional exported archive index usage |
| `save-inspect --saves DIRECTORY [--slot ID]` | Inspect committed logical saves as JSON without starting a story |

Run the CI verification gate locally (mirroring `.github/workflows/ci.yml`; on Linux this requires `pkg-config`, `libasound2-dev`, and `libudev-dev`):

```sh
cargo clippy --locked --profile ci --workspace --all-targets -- -D warnings
cargo clippy --locked --profile ci -p reel-render --features wgpu --all-targets -- -D warnings
cargo test --locked --profile ci --workspace
cargo test --locked --profile ci -p reel-render --features wgpu
cargo run --locked --profile ci -p reel-dev --example source_size -- --check-limits
```

In Linux environments without `libasound2-dev`, run `cargo clippy --locked --profile ci --workspace --exclude reel-media --all-targets -- -D warnings` and `cargo clippy --locked --profile ci -p reel-media --no-default-features --all-targets -- -D warnings`.

Run the underlying checks directly with Cargo.

```sh
cargo test --locked --offline -p aside-compiler
cargo test --locked --offline -p reel-audio --lib
cargo test --locked --offline -p reel-media --test audio_callback
cargo run --locked --offline --profile ci -p reel-dev --example source_size -- 7762bd58 198410de HEAD worktree
```

Run compiler allocation and frame storage measurements from the repository root. The compiler example lowers 1,000 functions. The UI test measures simultaneous frames and reuse of command storage.

```sh
cargo run --locked --offline --release -p aside-compiler --example lowering_probe -- 1000 plain
cargo test --locked --offline --release -p reel-ui --test r01_measurements -- --nocapture --test-threads=1
```

## Package and save inspection

### `save-inspect`

Pass `--saves DIRECTORY` to read committed story slots and print JSON. Each decoded slot reports its game, chapter, story version, pending site, file size and read time. Inspection does not execute the story. Use `--slot ID` to inspect a single slot. The default `--max-slot-bytes` limit is 16,777,216 bytes.

### `package-size`

Loads the ASB startup directory and reports file size, resident bytecode capacities and counts. Paged function bodies stay on disk.

Pass `--resources DATA_ROOT` when the ASB sits directly inside an exported data directory. The `resource_indexes` section reports entry counts and actual index capacities for each opened volume on the host. It excludes file handles, decoder scratch buffers and device allocations.

## Performance capture

Each `perf` run uses a dedicated directory holding the request, exported game, logs, and reports. `prepare` builds the exporter and exports shaders and resources. Host runs build `reel-game` separately with `desktop-release,performance` and record the player build in `build-player.log`.

```sh
cargo run --locked -p reel-dev -- perf prepare path/to/game target/reel-artifacts/host-run
cargo run --locked -p reel-dev -- perf run target/reel-artifacts/host-run
```

- Exit workloads via `game.exit()` or close the window normally.
- `reports/summary.json` records the startup and total rows, per-segment activity and percentiles of complete submission intervals retained in `frames.tsv`. GPU execution and display timing require separate measurements.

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
- For **Vita3K**, prepare with `--target vita --environment emulator` and run with `--emulator PATH_TO_VITA3K --storage CONFIGURED_STORAGE_ROOT --runtime RUNTIME` while Vita3K is closed. Select the storage root containing `ux0` in Vita3K first. `perf run` copies the existing `config.yml` beside the executable or the file selected by `--emulator-config` without rewriting its storage path. `perf collect RUN --storage ROOT` recovers interrupted runs.

### Fixed-frame replay (Vita/GXM)

Pass `--frame "Exact game title" --accepted-frame 3 --repetitions 3` to `perf prepare` to retain an accepted frame and replay rendering into `frozen.tsv`:

- `--serial`: drain GPU completion after each pass (alters batching).
- `--save-frame`: write retained drawing data to `frame.postcard` for offline analysis with the same build.

## Tests & development captures

```sh
cargo run --locked -p reel-dev -- debug path/to/project path/to/capture
```

Reproduce the issue in the window and close it, then inspect `player.log`, `reports/status.json`, and `reports/summary.json`. Pass `--save-directory` to load a specific save.

Build the hardware checks separately from the host tools with the same VitaSDK and shader compiler used for the player.

```sh
cargo +nightly vita build eboot --locked --release -p reel-dev --bin reel-device-checks --features device-checks
```

Select a case in `ux0:/data/reel-device-checks/case.txt`, for example `--case blend_color`. Use these checks alongside `fixtures/media_contract`. Fixed Vita runtime assets live in `crates/reel-player/runtime/vita/` and `crates/reel-dev/runtime/vita/device-checks/`.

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
