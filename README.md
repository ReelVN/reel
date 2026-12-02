<p align="center">
  <img src="docs/reel.svg" alt="Reel logo" width="72" height="72">
</p>

# Reel

English · [简体中文](README.zh.md)

Reel is a cross-platform engine for visual novels and 2D narrative games. Author dialogue, stage direction, menus, and embedded 2D games in Aside, the engine’s scripting language.

[Creator guide](https://reelvn.com/en/docs/quickstart) · [API reference](https://reelvn.com/en/reference) · [Playground](https://reelvn.com/playground?lang=en) · [Downloads](https://reelvn.com/en/download)

- Compose custom dialogue, UI, animation, and effects on a single stage tree.
- Support vertical text, ruby annotations, and inline translations.
- Save story state at named checkpoints and rebuild UI on load.
- Develop on Windows, macOS, or Linux; export desktop releases, standalone PS Vita packages, or browser previews.

## Start a project

Follow the [quickstart](https://reelvn.com/en/docs/quickstart) to create a project and run it with `reel dev`. See the [release guide](https://reelvn.com/en/docs/resources-export) for assets and platform packaging.

## Build from source

From the repository root, using the Rust toolchain pinned in [rust-toolchain.toml](rust-toolchain.toml):

```sh
cargo build --locked --release -p reel-cli --features window
```

This builds `reel`, `reel-lsp`, and the desktop player `reel-game`.

## Work on the engine

- [Engine documentation](docs/README.md) — architecture, Aside, and the Rust host interface
- [Developer tools](crates/reel-dev/README.md) — repository checks, debugging, and performance capture
- [Browser preview](crates/reel-web/README.md) — building and embedding the WebGPU player
- [Contribution rules](AGENTS.md) and [Changelog](CHANGELOG.md)

Run portable tests with:

```sh
cargo test --locked --workspace --all-targets
```

Suites requiring local hardware or tools:

| Suite | Command | Requires |
| --- | --- | --- |
| Graphics, desktop window and audio | `cargo test --locked --release --workspace --all-targets --features reel-cli/native-tests,reel-render/profiling -- --test-threads=1` | WGPU adapter, interactive desktop, default audio output |
| Audio and video conversion | `cargo test --locked --release -p reel-cli --features ffmpeg-tests` | `ffmpeg` and `ffprobe` on `PATH` |
| Vita shader compilation | `cargo test --locked --release -p reel-cli -p reel-render --features reel-cli/vita-shader-tests` | Sony SDK shader compiler via `REEL_PSP2CGC`, `SCE_PSP2_SDK_DIR`, or `PATH` |

Original Reel code is licensed under MIT or Apache-2.0; see [LICENSE](LICENSE). [Reel UI](crates/reel-ui/LICENSE) uses Apache-2.0.
