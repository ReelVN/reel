//! Assemble an unsigned NativeActivity APK around an ordinary release export.
use super::ANDROID_APK;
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Config {
    id: String,
    title: String,
    version: Option<String>,
    version_code: Option<NonZeroU32>,
}

impl Config {
    fn manifest(&self) -> io::Result<String> {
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
        Ok(format!(
            r#"<manifest xmlns:android="http://schemas.android.com/apk/res/android"
    package="{id}" android:versionCode="{code}" android:versionName="{version}">
    <uses-sdk android:minSdkVersion="28" android:targetSdkVersion="36" />
    <application android:label="{title}" android:hasCode="false" android:extractNativeLibs="false"
        android:theme="@android:style/Theme.Material.NoActionBar.Fullscreen">
        <activity android:name="android.app.NativeActivity" android:exported="true"
            android:launchMode="singleTask"
            android:configChanges="orientation|screenSize|keyboardHidden|keyboard|smallestScreenSize|screenLayout|uiMode|density">
            <meta-data android:name="android.app.lib_name" android:value="reel_android" />
            <intent-filter>
                <action android:name="android.intent.action.MAIN" />
                <category android:name="android.intent.category.LAUNCHER" />
            </intent-filter>
        </activity>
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
    data: &Path,
    output: &Path,
) -> io::Result<u64> {
    let manifest = config.manifest()?;
    let work = tempfile::Builder::new()
        .prefix(".reel-apk-")
        .tempdir_in(output)?;
    let root = work.path();
    fs::write(root.join("AndroidManifest.xml"), manifest)?;
    let libraries = stage_libraries(runtime, root)?;
    let (tools, platform) = sdk()?;
    run(Command::new(tools.join("aapt2"))
        .current_dir(root)
        .args(["link", "--manifest", "AndroidManifest.xml", "-I"])
        .arg(platform)
        .args(["-o", "unaligned.apk"]))?;
    stage_assets(data, root)?;

    // AAPT can compress native libraries and uses backslashes for nested assets
    // on Windows. Store both trees with ZIP paths so zipalign can map the .so.
    let jar = env::var_os("JAVA_HOME").map_or_else(
        || PathBuf::from("jar"),
        |home| PathBuf::from(home).join("bin/jar"),
    );
    // Explicit library names avoid a separate lib/ directory entry that
    // Android's package inspector reports as an additional ABI.
    run(Command::new(jar)
        .current_dir(root)
        .args([
            "--update",
            "--file",
            "unaligned.apk",
            "--no-compress",
            "assets",
        ])
        .args(libraries))?;
    run(Command::new(tools.join("zipalign"))
        .current_dir(root)
        .args(["-P", "16", "4", "unaligned.apk", ANDROID_APK]))?;
    let apk = root.join(ANDROID_APK);
    let bytes = fs::metadata(&apk)?.len();
    fs::rename(apk, output.join(ANDROID_APK))?;
    work.close()?;
    Ok(bytes)
}

fn stage_assets(data: &Path, root: &Path) -> io::Result<()> {
    let assets = root.join("assets/reel");
    fs::create_dir_all(&assets)?;
    let mut paths = fs::read_dir(data)?
        .map(|entry| entry.map(|file| file.path()))
        .collect::<io::Result<Vec<_>>>()?;
    paths.sort();
    let id = super::package_revision(&paths)?;
    for source in paths {
        // Both directories are in the export staging area. Filesystems without
        // hard links can still build an APK with a temporary copy.
        let target = assets.join(source.file_name().unwrap());
        if fs::hard_link(&source, &target).is_err() {
            fs::copy(source, target)?;
        }
    }
    fs::write(root.join("assets/reel.id"), id)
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
        let hint = if name.ends_with("jar") {
            ". Set JAVA_HOME or add a JDK's bin directory to PATH"
        } else {
            ""
        };
        io::Error::new(error.kind(), format!("could not run {name}: {error}{hint}"))
    })?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr);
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
        let xml = config.manifest().unwrap();
        assert!(xml.contains(r#"android:label="\?Time &amp; &quot;Rain&quot; &lt;雪>""#));
        assert!(xml.contains(r#"android:versionCode="1" android:versionName="1.0""#));
        for id in ["game", "game..id", "game.3d", "game.un-safe", "game.id\""] {
            config.id = id.into();
            assert!(config.manifest().is_err(), "{id}");
        }
    }

    #[test]
    fn installation_identity_changes_when_only_a_resource_volume_changes() {
        let data = tempfile::tempdir().unwrap();
        let volume = data.path().join("resources-002.rpk");
        fs::write(data.path().join("game.asb"), b"story").unwrap();
        let fingerprint = |contents| {
            fs::write(&volume, contents).unwrap();
            let staging = tempfile::tempdir().unwrap();
            stage_assets(data.path(), staging.path()).unwrap();
            fs::read_to_string(staging.path().join("assets/reel.id")).unwrap()
        };
        let id = fingerprint(b"before");
        assert_eq!(id.len(), 64);
        assert_eq!(id, fingerprint(b"before"));
        assert_ne!(id, fingerprint(b"edited"));
    }
}
