//! Read Cargo's artifact paths without assuming a shared deps directory.
use std::{collections::BTreeSet, io, path::Path, process::Command};

pub(crate) fn cargo_artifacts(
    messages: &str,
) -> impl DoubleEndedIterator<Item = serde_json::Result<serde_json::Value>> + '_ {
    messages
        .lines()
        .map(serde_json::from_str::<serde_json::Value>)
        .filter(|message| match message {
            Ok(message) => message["reason"] == "compiler-artifact",
            Err(_) => true,
        })
}

/// Prepare rustc for an isolated allocator observer using the exact Cargo build.
pub(crate) fn probe_compiler(root: &Path, build: &[u8]) -> io::Result<Command> {
    let messages = std::str::from_utf8(build).map_err(io::Error::other)?;
    let mut directories = BTreeSet::new();
    let mut media = BTreeSet::new();
    let mut core = BTreeSet::new();
    let media_manifest = root.join("crates/reel-media/Cargo.toml");
    let core_manifest = root.join("crates/reel-core/Cargo.toml");
    for row in cargo_artifacts(messages) {
        let row = row?;
        let manifest = row["manifest_path"].as_str().map(Path::new);
        let Some(files) = row["filenames"].as_array() else {
            continue;
        };
        for file in files.iter().filter_map(|file| file.as_str()).map(Path::new) {
            let extension = file.extension().and_then(|ext| ext.to_str());
            if !matches!(extension, Some("rlib" | std::env::consts::DLL_EXTENSION)) {
                continue;
            }
            directories.insert(file.parent().unwrap().to_owned());
            if extension == Some("rlib") {
                if manifest == Some(&media_manifest) && row["target"]["name"] == "reel_media" {
                    media.insert(file.to_owned());
                } else if manifest == Some(&core_manifest) && row["target"]["name"] == "reel_core" {
                    core.insert(file.to_owned());
                }
            }
        }
    }
    let mut command = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()));
    command.current_dir(root).args(["--edition", "2024"]);
    for (name, paths) in [("reel_media", media), ("reel_core", core)] {
        if paths.len() != 1 {
            return Err(io::Error::other(format!(
                "expected one local {name} library in Cargo JSON"
            )));
        }
        command
            .arg("--extern")
            .arg(format!("{name}={}", paths.first().unwrap().display()));
    }
    for directory in directories {
        command
            .arg("-L")
            .arg(format!("dependency={}", directory.display()));
    }
    Ok(command)
}
