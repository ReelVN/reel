<p align="center">
  <img src="docs/reel.svg" alt="Reel logo" width="72" height="72">
</p>

# Reel

English · [简体中文](README.zh.md)

Reel is a cross-platform engine for visual novels and 2D narrative games. Author dialogue, stage direction, menus, and embedded 2D games in Aside, the engine’s scripting language.

[Creator guide](https://reelvn.com/en/docs/quickstart) · [API reference](https://reelvn.com/en/reference) · [Playground](https://reelvn.com/playground?lang=en) · [Downloads](https://reelvn.com/en/download)

- Compose custom dialogue, UI, animation, and effects on a single stage tree.
- Support vertical text, ruby annotations, and inline translations.
- Save chapter progress and choices, then rebuild the scene with the current UI on load.
- Develop on Windows, macOS, or Linux. Export to desktop, PS Vita, Android, and WebGPU browsers.

## Start a project

[Install the tool bundle](https://reelvn.com/en/docs/quickstart), then create, check, and play a short story with two endings.

```sh
reel init MyGame
cd MyGame
reel check
reel build --pack
reel run
```

Open `src/main.aside`. Edit the dialogue and choices in `main` and the layout in `setup`. The sample includes Atkinson Hyperlegible and its license. For scripts such as Chinese, put a font that covers the characters in `resources/fonts/` and update the font list in `game.configure`.

After editing a script, run `reel build` and then `reel run`. To start from another function, use `reel build --entry main::demo` after adding `fn demo()` to `src/main.aside`. Run `reel build --pack` again after editing media, translations or conversion rules, or when a font subset needs new characters.

Builds go to `build/<target>/<profile>/game.asb`. Use `reel check MyGame` from the parent directory to check a project. Use `reel export --release` to distribute the game and its assets with the `main::main` entry. The [release guide](https://reelvn.com/en/docs/resources-export) covers platform requirements.

## Web and Android

Run `reel export --release -t web` in the project directory, then `reel serve` to play locally. Upload the entire `dist/web/release/` directory to an HTTPS host that supports HTTP byte ranges. Serve RPK files without compression. The [Web player](crates/reel-web/README.md) loads and caches resources on demand and streams audio and video in formats the browser can decode.

Android exports require a JDK and the Android SDK. Set the application ID and title in `distribution.toml`. The optional Web settings below separate saves for games on the same site.

```toml
[web]
id = "org.example.lasttrain"
title = "The Last Train"

[android]
id = "org.example.lasttrain"
title = "The Last Train"
version = "1.0"
version_code = 1
delivery = "auto"
```

Run `reel export --release -t android` to produce `dist/android/release/game-unsigned.apk`. The tool bundle includes the ARM64 player. Sign the APK before installing. If the export includes a `data/` folder, ship it alongside the APK. Players select the folder on first launch. For Google Play, set `delivery = "play"` under `[android]` and point `BUNDLETOOL_JAR` to the bundletool JAR. This produces an Android App Bundle with install-time asset packs. All layouts read files in place. See [Android setup and signing](crates/reel-android/README.md) and [Web deployment](crates/reel-web/README.md).

## Build from source

Run the build from the repository root with the Rust toolchain pinned in [rust-toolchain.toml](rust-toolchain.toml).

```sh
cargo build --locked --release -p reel-cli --features window
cargo build --locked --release -p reel-player --bin reel-game --features desktop-release
```

The first command builds `reel` and `reel-lsp`. The second builds the standalone desktop player `reel-game` without enabling the Aside compiler frontend. Keep all three executables together for desktop exports.

## Work on the engine

- [Engine documentation](docs/README.md) — architecture, Aside, and the Rust host interface
- [Developer tools](crates/reel-dev/README.md) — repository checks, debugging, and performance capture
- [Web player](crates/reel-web/README.md) — building and embedding the WebGPU player
- [Contribution rules](AGENTS.md) and [Changelog](CHANGELOG.md)

Run all workspace test targets and the Rust documentation examples separately.

```sh
cargo test --locked --workspace --all-targets
cargo test --locked --workspace --doc
```

The following suites also need local hardware or tools.

| Suite | Command | Requires |
| --- | --- | --- |
| Graphics, desktop window and audio | `cargo test --locked --release --workspace --all-targets --features reel-cli/native-tests -- --test-threads=1` | WGPU adapter, interactive desktop, default audio output |
| Audio and video conversion | `cargo test --locked --release -p reel-cli --features ffmpeg-tests` | `ffmpeg` and `ffprobe` on `PATH` |
| Vita shader compilation | `cargo test --locked --release -p reel-cli -p reel-render --features reel-cli/vita-shader-tests` | Sony SDK shader compiler via `REEL_PSP2CGC`, `SCE_PSP2_SDK_DIR`, or `PATH` |

The workspace graphics suite builds the player used by the export test. When running `cargo test --locked --release -p reel-cli --features native-tests` separately, build `reel-game` first with the command above. Use the same Cargo profile and target directory for both.

Original Reel code is licensed under MIT or Apache-2.0; see [LICENSE](LICENSE). [Reel UI](crates/reel-ui/LICENSE) uses Apache-2.0.
