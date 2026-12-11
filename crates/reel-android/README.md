# Android player

The desktop Reel tool bundle includes an ARM64 NativeActivity player for Android 9 (API 28) and later. It runs the compiled game on WGPU, with touch input, native audio output and software video decoding. Test on the devices you plan to support.

## Export and sign

Install a JDK (tested with JDK 21), Android SDK Platform 36 and Android SDK Build Tools 35 or later. Set `ANDROID_HOME` to the SDK directory. Set `JAVA_HOME` to the JDK or put its `jar` tool on `PATH`. You only need the NDK when building a player from source.

In the game's `distribution.toml`, set a unique application ID and a title. The last two fields are optional and show their defaults.

```toml
[android]
id = "org.example.lasttrain"
title = "The Last Train"
version = "1.0"
version_code = 1
```

Run these commands in the game directory. The final two commands assume your SDK Build Tools are on `PATH` and you have a [signing key](https://developer.android.com/studio/publish/app-signing).

```sh
reel check -t android
reel export --release -t android
apksigner sign --ks /path/to/release.jks --out lasttrain.apk dist/android/release/game-unsigned.apk
apksigner verify --verbose lasttrain.apk
```

Keep the signing key and signed APK outside the export directory. For an update, keep the same application ID and signing key and increase `version_code`. Install the signed APK directly. Reel does not generate Android App Bundles.

The APK includes uncompressed game files and 16 KiB-aligned native libraries. Use `resources/@android/` for device-specific assets. To inspect just the compiled ASB, RTP and RPK files, specify a separate output directory with `reel export --release -t android --data-only --output dist/android/data`.

## Build the runtime

From the engine repository, install NDK 27.0.12077973, CMake 3.22.1 and Ninja. Set `ANDROID_NDK_HOME` to that NDK directory, add the CMake and Ninja binaries to `PATH`, and set `CMAKE_GENERATOR=Ninja`. Use the pinned Rust toolchain.

```sh
rustup target add aarch64-linux-android
cargo install cargo-ndk --version 4.1.2 --locked
cargo ndk -t arm64-v8a -P 28 build --locked --release -p reel-android
```

Pass `--runtime /path/to/target/aarch64-linux-android/release/libreel_android.so` to the export command. A single file selects ARM64. A directory can contain either or both `arm64-v8a/libreel_android.so` and `x86_64/libreel_android.so`. For an x86-64 emulator, install the `x86_64-linux-android` Rust target and replace the ABI after `-t` with `x86_64` when building the library.

## Device behavior

- On first launch and when the game content changes, a worker copies the package files to app-private storage. Allow space for the APK and extracted files. During updates the new and old copies briefly coexist. Saves live separately and survive package updates.
- Pausing or losing the window suspends the session. The player reattaches to the surface when the activity resumes. After the activity is destroyed or the OS kills the process, the next launch starts a fresh session. Use story saves for durable progress.
- Design for touch and system-selected window sizes. Android handles system keys, including Back. This version does not forward physical keyboard input, IME composition, gamepads or scroll wheels. The initial game locale is English. Games can select a different catalog with `localization.set_locale`.
