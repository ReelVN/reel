//! Package a NativeActivity release for direct installation or Google Play.
mod play;

use super::{
    ANDROID_APK, ANDROID_BUNDLE, ExportKind, Exported, MAIN_PACKAGE, read_manifest, is_volume_name,
};
use serde::Deserialize;
use std::{
    env,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    num::NonZeroU32,
    path::{Path, PathBuf},
    process::Command,
};

const LIBRARY: &str = "libreel_android.so";
// Reel's direct-install budget leaves space below 2 GiB for ZIP metadata,
// alignment and signing. Google Play applies separate download-size rules.
const APK_PAYLOAD_BYTES: u64 = 2_000_000_000;

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Delivery {
    #[default]
    Auto,
    Apk,
    External,
    Play,
}

impl Delivery {
    fn external(self, base: u64, volumes: u64) -> io::Result<bool> {
        if matches!(self, Self::Play) {
            play::check_size(base, volumes)?;
            return Ok(false);
        }
        if base > APK_PAYLOAD_BYTES {
            return Err(invalid(
                "Android runtime, ASB and RTP exceed Reel's 2 GB APK payload budget",
            ));
        }
        let fits = volumes <= APK_PAYLOAD_BYTES - base;
        if !fits && matches!(self, Self::Apk) {
            return Err(invalid(
                "game exceeds Reel's 2 GB APK payload budget. Set [android].delivery to \"external\" or \"auto\"",
            ));
        }
        Ok(!fits || matches!(self, Self::External))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Config {
    id: String,
    title: String,
    version: Option<String>,
    version_code: Option<NonZeroU32>,
    #[serde(default)]
    delivery: Delivery,
}

impl Config {
    fn manifest(&self, external: bool) -> io::Result<String> {
        let id = &self.id;
        let valid = id.contains('.')
            && id.split('.').all(|part| {
                part.starts_with(|c: char| c.is_ascii_alphabetic())
                    && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            });
        if !valid {
            return Err(invalid(
                "[android].id needs an application ID such as com.example.game",
            ));
        }
        let title = attribute("title", &self.title)?;
        let version = attribute("version", self.version.as_deref().unwrap_or("1.0"))?;
        let code = self.version_code.unwrap_or(NonZeroU32::MIN);
        if code.get() > i32::MAX as u32 {
            return Err(invalid(
                "[android].version_code must fit a positive 32-bit signed integer",
            ));
        }
        let launcher = r#"<intent-filter>
                <action android:name="android.intent.action.MAIN" />
                <category android:name="android.intent.category.LAUNCHER" />
            </intent-filter>"#;
        let (player, player_filter, picker) = if external {
            let activity = format!(
                r#"<activity android:name="org.reelvn.DataActivity" android:exported="true">
            {launcher}
        </activity>"#
            );
            ("org.reelvn.DataActivity$Player", "", activity)
        } else {
            ("android.app.NativeActivity", launcher, String::new())
        };
        let exported = !external;
        Ok(format!(
            r#"<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    package="{id}" android:versionCode="{code}" android:versionName="{version}">
    <uses-sdk android:minSdkVersion="28" android:targetSdkVersion="36" />
    <application android:label="{title}" android:hasCode="{external}" android:extractNativeLibs="false"
        android:theme="@android:style/Theme.Material.NoActionBar.Fullscreen">
        <activity android:name="{player}" android:exported="{exported}"
            android:launchMode="singleTask"
            android:configChanges="orientation|screenSize|keyboardHidden|keyboard|smallestScreenSize|screenLayout|uiMode|density">
            <meta-data android:name="android.app.lib_name" android:value="reel_android" />
            {player_filter}
        </activity>
        {picker}
    </application>
</manifest>
"#
        ))
    }
}

fn attribute(field: &str, value: &str) -> io::Result<String> {
    if value.trim().is_empty() || value.chars().any(char::is_control) {
        return Err(invalid(format!(
            "[android].{field} needs nonempty, single-line text"
        )));
    }
    let mut escaped = value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('"', "&quot;");
    // AAPT interprets leading @ and ? as resource references, even in attributes.
    if escaped.starts_with(['@', '?']) {
        escaped.insert(0, '\\');
    }
    Ok(escaped)
}

pub(super) fn package(
    config: &Config,
    runtime: &Path,
    output: &Path,
    stage: impl FnOnce(&Path, Option<u64>) -> io::Result<Exported>,
) -> io::Result<Exported> {
    let (tools, platform) = sdk()?;
    let bundletool = matches!(config.delivery, Delivery::Play)
        .then(play::bundletool)
        .transpose()?;
    let work = tempfile::Builder::new()
        .prefix(".reel-android-")
        .tempdir_in(output)?;
    let root = work.path();
    let libraries = stage_libraries(runtime, root)?;
    let data = root.join("game");
    let mut result = stage(&data, bundletool.as_ref().map(|_| play::PACK_BYTES))?;
    let resources = read_manifest(&data.join(MAIN_PACKAGE))?.resources;
    let external_bytes =
        stage_assets(config.delivery, &data, root, output, &libraries, &resources)?;
    let external_data = external_bytes.is_some();
    fs::write(
        root.join("AndroidManifest.xml"),
        config.manifest(external_data)?,
    )?;
    let name = if let Some(jar) = bundletool {
        play::build(root, &config.id, &resources, &tools, &platform, &jar)?;
        result.kind = ExportKind::AndroidBundle;
        ANDROID_BUNDLE
    } else {
        build_apk(root, &tools, &platform, &libraries, external_data)?;
        result.kind = ExportKind::AndroidApk { external_data };
        ANDROID_APK
    };
    let artifact = root.join(name);
    result.bytes = fs::metadata(&artifact)?.len() + external_bytes.unwrap_or_default();
    fs::rename(artifact, output.join(name))?;
    work.close()?;
    Ok(result)
}

fn build_apk(
    root: &Path,
    tools: &Path,
    platform: &Path,
    libraries: &[String],
    external: bool,
) -> io::Result<()> {
    if external {
        compile_picker(root, tools, platform)?;
    }
    run(Command::new(tools.join("aapt2"))
        .current_dir(root)
        .args(["link", "--manifest", "AndroidManifest.xml", "-I"])
        .arg(platform)
        .args(["-o", "unaligned.apk"]))?;

    // AAPT can compress native libraries and uses backslashes for nested assets
    // on Windows. Store both trees with ZIP paths so zipalign can map the .so.
    // Explicit library names avoid a separate lib/ directory entry that
    // Android's package inspector reports as an additional ABI.
    run(Command::new(jdk("jar"))
        .current_dir(root)
        .args([
            "--update",
            "--file",
            "unaligned.apk",
            "--no-compress",
            "assets",
        ])
        .args(libraries)
        .args(external.then_some("classes.dex")))?;
    fs::remove_dir_all(root.join("assets"))?;
    run(Command::new(tools.join("zipalign"))
        .current_dir(root)
        .args(["-P", "16", "4", "unaligned.apk", ANDROID_APK]))
}

// All directories are in the same export transaction. Moving volumes avoids
// hashing or copying their contents a second time for external delivery.
fn stage_assets(
    delivery: Delivery,
    data: &Path,
    root: &Path,
    output: &Path,
    libraries: &[String],
    resources: &[String],
) -> io::Result<Option<u64>> {
    let mut base = 0;
    for library in libraries {
        base += fs::metadata(root.join(library))?.len();
    }
    for name in ["game.asb", "game.rtp"] {
        base += fs::metadata(data.join(name))?.len();
    }
    let mut volumes = String::new();
    let mut bytes = 0;
    for name in resources {
        let size = fs::metadata(data.join(name))?.len();
        bytes += size;
        volumes.push_str(&format!("{name} {size}\n"));
    }
    let assets = root.join("assets/reel");
    fs::create_dir(root.join("assets"))?;
    if !delivery.external(base, bytes)? || resources.is_empty() {
        fs::rename(data, assets)?;
        return Ok(None);
    }
    fs::create_dir(&assets)?;
    for name in ["game.asb", "game.rtp"] {
        fs::rename(data.join(name), assets.join(name))?;
    }
    fs::write(root.join("assets/reel.volumes"), volumes)?;
    fs::rename(data, output.join("data"))?;
    Ok(Some(bytes))
}

fn jdk(tool: &str) -> PathBuf {
    env::var_os("JAVA_HOME").map_or_else(
        || PathBuf::from(tool),
        |home| PathBuf::from(home).join("bin").join(tool),
    )
}

fn compile_picker(root: &Path, tools: &Path, platform: &Path) -> io::Result<()> {
    fs::write(
        root.join("DataActivity.java"),
        include_str!("android/DataActivity.java"),
    )?;
    run(Command::new(jdk("javac"))
        .current_dir(root)
        .args(["-encoding", "UTF-8", "--release", "8", "-classpath"])
        .arg(platform)
        .args(["-d", "classes", "DataActivity.java"]))?;
    run(Command::new(jdk("jar")).current_dir(root).args([
        "--create",
        "--file",
        "picker.jar",
        "-C",
        "classes",
        ".",
    ]))?;
    run(Command::new(jdk("java"))
        .current_dir(root)
        .arg("-cp")
        .arg(tools.join("lib/d8.jar"))
        .args([
            "com.android.tools.r8.D8",
            "--release",
            "--min-api",
            "28",
            "--lib",
        ])
        .arg(platform)
        .args(["--output", ".", "picker.jar"]))
}

pub(super) fn validate_output(output: &Path) -> io::Result<()> {
    // The default output is replaced automatically. Never remove a signing
    // key, signed APK, user document or symlink placed beside the export.
    let unexpected = || {
        io::Error::other(
            "Android output must contain only game-unsigned.aab or game-unsigned.apk with optional data/ resource volumes. Keep signed builds and keys elsewhere",
        )
    };
    let mut apk = false;
    let mut bundle = false;
    let mut data = false;
    for entry in fs::read_dir(output)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if entry.file_name() == ANDROID_APK && kind.is_file() {
            apk = true;
        } else if entry.file_name() == ANDROID_BUNDLE && kind.is_file() {
            bundle = true;
        } else if entry.file_name() == "data" && kind.is_dir() {
            data = true;
            let mut volumes = fs::read_dir(entry.path())?.peekable();
            if volumes.peek().is_none() {
                return Err(unexpected());
            }
            for volume in volumes {
                let volume = volume?;
                if !volume.file_type()?.is_file()
                    || !volume.file_name().to_str().is_some_and(is_volume_name)
                {
                    return Err(unexpected());
                }
            }
        } else {
            return Err(unexpected());
        }
    }
    match (apk, bundle, data) {
        (true, false, _) | (false, true, false) => Ok(()),
        _ => Err(unexpected()),
    }
}

fn stage_libraries(runtime: &Path, root: &Path) -> io::Result<Vec<String>> {
    let single = runtime.is_file();
    let mut libraries = Vec::new();
    for (abi, machine) in [("arm64-v8a", 183), ("x86_64", 62)] {
        let source = if single {
            runtime.to_owned()
        } else {
            runtime.join(abi).join(LIBRARY)
        };
        if !source.try_exists()? {
            continue;
        }
        validate_library(&source, machine).map_err(|error| {
            invalid(format!(
                "Android {abi} runtime {}: {error}",
                source.display()
            ))
        })?;
        let dir = root.join("lib").join(abi);
        fs::create_dir_all(&dir)?;
        fs::copy(source, dir.join(LIBRARY))?;
        libraries.push(format!("lib/{abi}/{LIBRARY}"));
        if single {
            break;
        }
    }
    if libraries.is_empty() {
        return Err(invalid(format!(
            "Android runtime {} needs arm64-v8a/{LIBRARY} or x86_64/{LIBRARY}",
            runtime.display()
        )));
    }
    Ok(libraries)
}

fn validate_library(path: &Path, machine: u16) -> io::Result<()> {
    let mut file = File::open(path)?;
    let mut header = [0; 64];
    file.read_exact(&mut header)?;
    if &header[..7] != b"\x7fELF\x02\x01\x01"
        || header[16..18] != 3u16.to_le_bytes()
        || header[18..20] != machine.to_le_bytes()
        || header[54..56] != 56u16.to_le_bytes()
    {
        return Err(invalid(
            "expected a little-endian ELF64 shared object for this ABI",
        ));
    }
    // zipalign only fixes the container offset. The linker must also align each
    // ELF64 PT_LOAD segment for devices with 16 KiB pages.
    let offset = u64::from_le_bytes(header[32..40].try_into().unwrap());
    let count = u16::from_le_bytes(header[56..58].try_into().unwrap());
    file.seek(SeekFrom::Start(offset))?;
    let mut has_load = false;
    for _ in 0..count {
        let mut entry = [0; 56];
        file.read_exact(&mut entry)?;
        if entry[..4] == 1u32.to_le_bytes() {
            has_load = true;
            let alignment = u64::from_le_bytes(entry[48..].try_into().unwrap());
            if alignment < 16384 || !alignment.is_power_of_two() {
                return Err(invalid(
                    "relink the library with -Wl,-z,max-page-size=16384 for 16 KiB pages",
                ));
            }
        }
    }
    if !has_load {
        return Err(invalid("ELF has no loadable segments"));
    }
    Ok(())
}

fn sdk() -> io::Result<(PathBuf, PathBuf)> {
    let root = env::var_os("ANDROID_HOME")
        .or_else(|| env::var_os("ANDROID_SDK_ROOT"))
        .map(PathBuf::from)
        .or_else(|| {
            let paths = env::var_os("PATH")?;
            env::split_paths(&paths).find_map(|dir| {
                let parent = dir.parent()?;
                if parent.ends_with("build-tools") && dir.is_dir() {
                    Some(parent.parent()?.to_owned())
                } else {
                    None
                }
            })
        })
        .ok_or_else(|| invalid("set ANDROID_HOME to the Android SDK directory"))?;
    let root = std::path::absolute(root)?;
    let jar = root.join("platforms/android-36/android.jar");
    if !jar.is_file() {
        return Err(invalid(format!(
            "install Android SDK Platform 36, missing {}",
            jar.display()
        )));
    }
    let build_tools = root.join("build-tools");
    let (_, tools) = fs::read_dir(&build_tools)
        .map_err(|error| {
            io::Error::new(error.kind(), format!("{}: {error}", build_tools.display()))
        })?
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let version = entry
                .file_name()
                .to_str()?
                .split('.')
                .map(str::parse::<u32>)
                .collect::<Result<Vec<_>, _>>()
                .ok()?;
            let path = entry.path();
            if *version.first()? >= 35
                && ["aapt2", "zipalign"].iter().all(|name| {
                    path.join(format!("{name}{}", env::consts::EXE_SUFFIX))
                        .is_file()
                })
            {
                Some((version, path))
            } else {
                None
            }
        })
        .max()
        .ok_or_else(|| invalid("install Android SDK Build Tools 35 or later"))?;
    Ok((tools, jar))
}

fn run(command: &mut Command) -> io::Result<()> {
    let output = command.output();
    let name = command.get_program().to_string_lossy();
    let output = output.map_err(|error| {
        let hint = if name.ends_with("jar") || name.ends_with("javac") || name.ends_with("java") {
            ". Set JAVA_HOME or add a JDK's bin directory to PATH"
        } else {
            ""
        };
        io::Error::new(error.kind(), format!("could not run {name}: {error}{hint}"))
    })?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(if output.stderr.is_empty() {
            &output.stdout
        } else {
            &output.stderr
        });
        return Err(io::Error::other(format!(
            "{name} exited with {}: {}",
            output.status,
            message.trim()
        )));
    }
    Ok(())
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn android_manifest_protects_literal_titles_and_validates_application_ids() {
        let mut config: Config = toml::from_str(
            r#"id = "org.example.game_2"
title = '?Time & "Rain" <雪>'"#,
        )
        .unwrap();
        let xml = config.manifest(false).unwrap();
        assert!(xml.contains(r#"android:label="\?Time &amp; &quot;Rain&quot; &lt;雪>""#));
        assert!(xml.contains(r#"android:versionCode="1" android:versionName="1.0""#));
        assert!(xml.contains(r#"android:hasCode="false""#));
        let picker = config.manifest(true).unwrap();
        assert!(
            picker.contains(
                r#"android:name="org.reelvn.DataActivity$Player" android:exported="false""#
            )
        );
        assert!(
            picker.contains(r#"android:name="org.reelvn.DataActivity" android:exported="true""#)
        );
        for id in ["game", "game..id", "game.3d", "game.un-safe", "game.id\""] {
            config.id = id.into();
            assert!(config.manifest(false).is_err(), "{id}");
        }
    }

    #[test]
    fn delivery_budget_includes_the_runtime_and_all_volumes() {
        let base = 40_000_000;
        let room = APK_PAYLOAD_BYTES - base;
        assert!(!Delivery::Auto.external(base, room).unwrap());
        assert!(Delivery::Auto.external(base, room + 1).unwrap());
        assert!(Delivery::Apk.external(base, room + 1).is_err());
        assert!(!Delivery::Play.external(base, 2_200_000_000).unwrap());
        assert!(Delivery::Play.external(base, 4_000_000_000).is_err());
        assert!(Delivery::Play.external(500_000_000, 0).is_err());
        assert!(
            Delivery::External
                .external(APK_PAYLOAD_BYTES + 1, 0)
                .is_err()
        );
    }

    #[test]
    fn no_external_picker_without_resource_volumes() {
        let work = tempfile::tempdir().unwrap();
        let data = work.path().join("game");
        fs::create_dir(&data).unwrap();
        for name in ["game.asb", "game.rtp"] {
            fs::write(data.join(name), b"file").unwrap();
        }
        assert_eq!(
            stage_assets(
                Delivery::External,
                &data,
                work.path(),
                work.path(),
                &[],
                &[]
            )
            .unwrap(),
            None
        );
        assert!(work.path().join("assets/reel/game.asb").exists());
    }

    #[test]
    fn external_data_contains_only_resource_volumes_and_is_safe_to_replace() {
        for external in [false, true] {
            let work = tempfile::tempdir().unwrap();
            let root = work.path();
            let data = root.join("work");
            let output = root.join("release");
            fs::create_dir(&data).unwrap();
            fs::create_dir(&output).unwrap();
            for name in ["game.asb", "game.rtp", "audio.rpk", "audio_02.rpk"] {
                fs::write(data.join(name), b"bytes").unwrap();
            }
            let delivery = if external {
                Delivery::External
            } else {
                Delivery::Auto
            };
            let names = ["audio.rpk".to_owned(), "audio_02.rpk".to_owned()];
            let payload = stage_assets(delivery, &data, root, &output, &[], &names).unwrap();
            let assets = root.join("assets/reel");
            assert!(assets.join("game.asb").is_file() && assets.join("game.rtp").is_file());
            assert_eq!(payload, external.then_some(10));
            for name in ["audio.rpk", "audio_02.rpk"] {
                assert_eq!(assets.join(name).exists(), !external);
                assert_eq!(output.join("data").join(name).is_file(), external);
            }
            fs::write(output.join(ANDROID_APK), b"apk").unwrap();
            validate_output(&output).unwrap();
            fs::write(output.join(ANDROID_BUNDLE), b"aab").unwrap();
            assert!(validate_output(&output).is_err());
            fs::remove_file(output.join(ANDROID_APK)).unwrap();
            assert_eq!(validate_output(&output).is_ok(), !external);
            fs::rename(output.join(ANDROID_BUNDLE), output.join(ANDROID_APK)).unwrap();
            if external {
                let volumes = fs::read_to_string(root.join("assets/reel.volumes")).unwrap();
                assert_eq!(volumes, "audio.rpk 5\naudio_02.rpk 5\n");
                fs::write(output.join("data/key.jks"), b"private").unwrap();
            } else {
                fs::write(output.join("signed.apk"), b"signed").unwrap();
            }
            assert!(validate_output(&output).is_err());
        }
    }
}
