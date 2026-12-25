//! A self-contained static site with separate cache identities for the game and player.
use super::{Exported, copy, package_revision};
use reel_package::{
    archive::validate_path,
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

pub(super) fn previous_media(path: &Path) -> Option<WebManifest> {
    let file = fs::File::open(path.join(WEB_MANIFEST)).ok()?;
    serde_json::from_reader(file.take(WEB_MANIFEST_BYTES as u64)).ok()
}

pub(super) fn stage_media(
    volumes: &super::Volumes<'_>,
    index: &mut WebManifest,
    previous: Option<&WebManifest>,
    name: &str,
    asset: &super::Resource,
) -> io::Result<Option<(u64, bool)>> {
    let ext = asset
        .extension()
        .or_else(|| Path::new(name).extension()?.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if web_media_type(&ext).is_none() {
        return Ok(None);
    }
    validate_path(name)?;
    let input = blake3::hash(&asset.fingerprint(volumes.target)?)
        .to_hex()
        .to_string();
    let media = volumes.staging.join("media");
    fs::create_dir_all(&media)?;
    if let Some(old) = previous.and_then(|web| web.media.get(name))
        && old.input == input
        && blake3::Hash::from_hex(&old.hash).is_ok()
        && old.file == format!("media/{}.{ext}", old.hash)
        && volumes.previous.join(&old.file).is_file()
    {
        let output = volumes.staging.join(&old.file);
        let added = if output.exists() {
            0
        } else {
            copy(&volumes.previous.join(&old.file), &output)?
        };
        index.media.insert(name.into(), old.clone());
        return Ok(Some((added, true)));
    }
    let mut staging = tempfile::NamedTempFile::new_in(&media)?;
    asset.write(name, volumes.target, staging.as_file_mut())?;
    let hash = crate::input::hash_file(staging.path())?
        .to_hex()
        .to_string();
    let file = format!("media/{hash}.{ext}");
    let destination = volumes.staging.join(&file);
    let length = staging.as_file().metadata()?.len();
    let added = if destination.exists() {
        0
    } else {
        staging
            .persist_noclobber(destination)
            .map_err(|e| e.error)?;
        length
    };
    index.media.insert(
        name.into(),
        WebAsset {
            file,
            length,
            hash,
            input,
        },
    );
    Ok(Some((added, false)))
}

pub(super) fn write_index(index: WebManifest, staging: &Path) -> io::Result<u64> {
    if index.code[1] > WEB_BOOT_FILE_BYTES as u64
        || index
            .ranges
            .iter()
            .map(|range| range[1] + reel_package::archive::HEADER_LEN)
            .sum::<u64>()
            > WEB_MANIFEST_BYTES as u64
    {
        return Err(io::Error::other(
            "Web archive indexes exceed the startup limit",
        ));
    }
    let mut file = BufWriter::new(fs::File::create_new(staging.join(WEB_MANIFEST))?);
    serde_json::to_writer(&mut file, &index)?;
    file.flush()?;
    let size = file.get_ref().metadata()?.len();
    if size > WEB_MANIFEST_BYTES as u64 {
        return Err(io::Error::other("Web manifest exceeds the startup limit"));
    }
    Ok(size)
}

const STARTUP: [&str; 2] = [MAIN_PACKAGE, WEB_MANIFEST];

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
    let manifest = fs::read(&game[1])?;
    let bytes = serde_json::from_slice::<WebManifest>(&manifest)?.code[1] + manifest.len() as u64;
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
