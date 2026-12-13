# Android player

The desktop Reel tool bundle includes an ARM64 NativeActivity player for Android 9 (API 28) and later. It runs the compiled game on WGPU, with touch input, native audio output and software video decoding. Test on the devices you plan to support.

## Export and sign

Install a JDK (tested with JDK 21), Android SDK Platform 36 and Android SDK Build Tools 35 or later. Set `ANDROID_HOME` to the SDK directory. Set `JAVA_HOME` to the JDK or put its `java`, `javac` and `jar` tools on `PATH`. You only need the NDK when building a player from source.

In the game's `distribution.toml`, set a unique application ID and a title. The last three fields are optional and show their defaults.

```toml
[android]
id = "org.example.lasttrain"
title = "The Last Train"
version = "1.0"
version_code = 1
delivery = "auto"
```

Run these commands in the game directory. The final two commands assume your SDK Build Tools are on `PATH` and you have a [signing key](https://developer.android.com/studio/publish/app-signing).

```sh
reel check -t android
reel export --release -t android
apksigner sign --ks /path/to/release.jks --out lasttrain.apk dist/android/release/game-unsigned.apk
apksigner verify --verbose lasttrain.apk
```

Keep the signing key and signed APK outside the export directory. For an update, keep the same application ID and signing key and increase `version_code`. Install the signed APK directly. Reel does not generate Android App Bundles.

## Choose a layout

The APK contains the native player, program (`game.asb`) and text (`game.rtp`). The player reads uncompressed APK entries directly, including resources when bundled. Native libraries are aligned to 16 KiB.

| `delivery` | Output in `dist/android/release/` |
| --- | --- |
| `"auto"` | One APK if the libraries and game files total at most 2,000,000,000 bytes. Larger games use external resources. |
| `"apk"` | One APK. Export reports an error if its payload exceeds the same budget. |
| `"external"` | An APK and a `data/` folder containing all `resources*.rpk` volumes. |

The payload budget leaves room for ZIP metadata, alignment and signing. It applies to Reel's direct-install exports. Google Play has its own [compressed download limits](https://support.google.com/googleplay/android-developer/answer/9859372) and [asset delivery](https://developer.android.com/guide/playcore/asset-delivery).

For external delivery, distribute the signed APK and the entire `data/` folder. Put the folder in local storage, for example `Documents/LastTrain/data/`. Open the game, select that folder in the system picker and grant read access. Keep it in place. Android remembers the grant across launches. If files move or a volume is missing, choose the complete folder again. Use a dedicated folder for each game.

Use `delivery = "external"` for a stable layout across updates. If only scripts or text change, distribute just the new signed APK. Replace changed RPK volumes with the game closed and keep the other volumes. Game saves remain private to the app.

Use `resources/@android/` for device-specific assets. To inspect the ASB, RTP and RPK files without building an APK, run `reel export --release -t android --data-only --output dist/android/data`.

## Build the runtime

From the engine repository, install NDK 27.0.12077973, CMake 3.22.1 and Ninja. Set `ANDROID_NDK_HOME` to that NDK directory, add the CMake and Ninja binaries to `PATH`, and set `CMAKE_GENERATOR=Ninja`. Use the pinned Rust toolchain.

```sh
rustup target add aarch64-linux-android
cargo install cargo-ndk --version 4.1.2 --locked
cargo ndk -t arm64-v8a -P 28 build --locked --release -p reel-android
```

Pass `--runtime /path/to/target/aarch64-linux-android/release/libreel_android.so` to the export command. A single file selects ARM64. A directory can contain either or both `arm64-v8a/libreel_android.so` and `x86_64/libreel_android.so`. For an x86-64 emulator, install the `x86_64-linux-android` Rust target and replace the ABI after `-t` with `x86_64` when building the library.

## Device behavior

- A loader thread opens the game files in place. After an upgrade it removes obsolete extracted game copies from the previous player. Uninstalling the app clears private saves and folder access. The folder you supplied remains on disk.
- Pausing or losing the window suspends the session. The player reattaches to the surface when the activity resumes. After the activity is destroyed or the OS kills the process, the next launch starts a fresh session. Use story saves for durable progress.
- Design for touch and system-selected window sizes. Android handles system keys, including Back. This version does not forward physical keyboard input, IME composition, gamepads or scroll wheels. The initial game locale is English. Games can select a different catalog with `localization.set_locale`.
