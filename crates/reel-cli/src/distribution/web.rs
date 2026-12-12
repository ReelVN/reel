//! A self-contained static site with separate cache identities for the game and player.
use super::{Exported, copy, package_revision};
use reel_package::{
    archive::{ArchiveIndex, validate_path},
    distribution::{
        MAIN_PACKAGE, WEB_BOOT_FILE_BYTES, WEB_MANIFEST, WEB_MANIFEST_BYTES, WebAsset, WebManifest,
        web_media_type,
    },
};
use serde::Deserialize;
use std::{
    fs,
    io::{self, BufWriter, Read, Write},
    path::Path,
};

// Prefer the prepared extension. A recipe can convert a logical WAV to Opus,
// while a copy recipe can store the original under a generic cache filename.
pub(super) fn stage_media(
    index: &mut WebManifest,
    staging: &Path,
    name: &str,
    path: &Path,
) -> io::Result<Option<u64>> {
    let extension = [path, Path::new(name)]
        .into_iter()
        .filter_map(|file| file.extension()?.to_str())
        .map(str::to_ascii_lowercase)
        .find(|extension| web_media_type(extension).is_some());
    let Some(extension) = extension else {
        return Ok(None);
    };
    validate_path(name)?;
    let hash = crate::input::hash_file(path)?.to_hex().to_string();
    let file = format!("media/{hash}.{extension}");
    let destination = staging.join(&file);
    let (length, added) = if destination.try_exists()? {
        (destination.metadata()?.len(), 0)
    } else {
        let length = copy(path, &destination)?;
        (length, length)
    };
    index.assets.insert(
        name.into(),
        WebAsset {
            file,
            offset: 0,
            length,
            total: length,
            hash,
        },
    );
    Ok(Some(added))
}

// Read each finished volume's existing directory once. This includes the exact
// final file size and all payload digests without rereading any payload bytes.
pub(super) fn write_index(
    mut index: WebManifest,
    staging: &Path,
    volumes: &[String],
) -> io::Result<u64> {
    for volume in volumes {
        let mut file = fs::File::open(staging.join(volume))?;
        let total = file.metadata()?.len();
        let archive = ArchiveIndex::read(&mut file)?;
        for entry in archive.entries() {
            index.assets.insert(
                entry.path.into(),
                WebAsset {
                    file: volume.clone(),
                    offset: entry.offset,
                    length: entry.length,
                    total,
                    hash: blake3::Hash::from_bytes(entry.version).to_hex().to_string(),
                },
            );
        }
    }
    let mut file = BufWriter::new(fs::File::create_new(staging.join(WEB_MANIFEST))?);
    serde_json::to_writer(&mut file, &index)?;
    file.flush()?;
    Ok(file.get_ref().metadata()?.len())
}

const STARTUP: [&str; 3] = [MAIN_PACKAGE, "game.rtp", WEB_MANIFEST];

pub(super) fn check_startup(staging: &Path) -> io::Result<()> {
    for name in STARTUP {
        let limit = if name == WEB_MANIFEST {
            WEB_MANIFEST_BYTES
        } else {
            WEB_BOOT_FILE_BYTES
        };
        if staging.join(name).metadata()?.len() > limit as u64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Web startup file {name} exceeds {} MiB", limit >> 20),
            ));
        }
    }
    Ok(())
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Config {
    id: Option<String>,
    title: Option<String>,
}

pub(super) fn package(
    config: &Config,
    runtime: &Path,
    staging: &Path,
    result: &mut Exported,
) -> io::Result<()> {
    let id = config.id.as_deref().unwrap_or_default();
    if config.id.is_some()
        && (id.is_empty()
            || id.len() > 128
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "distribution.toml [web] id must be 1–128 ASCII letters, digits, dots, underscores or hyphens",
        ));
    }
    let title = config.title.as_deref().unwrap_or("Reel");
    if title.trim().is_empty() || title.contains(char::is_control) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "distribution.toml [web] title must be nonempty text on a single line",
        ));
    }

    let files = ["preview.js", "reel_web.js", "reel_web_bg.wasm"].map(|name| runtime.join(name));
    for path in &files {
        if !path.is_file() || path.is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "expected a Web runtime directory with preview.js, reel_web.js and reel_web_bg.wasm, missing regular file {}",
                    path.display()
                ),
            ));
        }
    }
    let mut header = [0; 8];
    fs::File::open(&files[2])?.read_exact(&mut header)?;
    let preview = fs::read_to_string(&files[0])?;
    let bindings = fs::read_to_string(&files[1])?;
    if &header != b"\0asm\x01\0\0\0"
        || !preview.contains("mountGame")
        || !preview.contains("setResources")
        || !bindings.contains("WebGame")
        || !bindings.contains("setResources")
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid or outdated Web runtime. Use the Web player from this Reel version",
        ));
    }

    // The index already covers all selected asset contents and physical ranges.
    let game = STARTUP.map(|name| staging.join(name));
    let mut bytes = 0;
    for path in &game {
        bytes += path.metadata()?.len();
    }
    let player = format!("player-{}", package_revision(&files)?);
    let index = include_str!("web/index.html")
        .replace("@PLAYER@", &player)
        .replace("@REV@", &package_revision(&game)?)
        .replace("@SIZE@", &bytes.to_string())
        .replace("@SAVE_KEY@", id)
        .replace(
            "@TITLE@",
            &title
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;"),
        );
    for path in files {
        let target = staging.join(&player).join(path.file_name().unwrap());
        result.bytes += copy(&path, &target)?;
    }
    fs::write(staging.join("index.html"), &index)?;
    result.bytes += index.len() as u64;
    Ok(())
}
