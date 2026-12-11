//! A self-contained static site with separate cache identities for the game and player.
use super::{Exported, copy, package_revision};
use reel_package::distribution::WEB_PACKAGE_BYTES;
use serde::Deserialize;
use std::{
    fs,
    io::{self, Read},
    path::Path,
};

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
    if &header != b"\0asm\x01\0\0\0"
        || !fs::read_to_string(&files[0])?.contains("mountGame")
        || !fs::read_to_string(&files[1])?.contains("WebGame")
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid or outdated Web runtime. Use the Web player from this Reel version",
        ));
    }

    // The clean staging directory still contains only the compiled game.
    let mut game = Vec::new();
    let mut bytes = 0;
    for entry in fs::read_dir(staging)? {
        let entry = entry?;
        bytes += entry.metadata()?.len();
        game.push(entry.path());
    }
    if bytes > WEB_PACKAGE_BYTES as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "Web game is {bytes} bytes. Reduce the compiled game to at most 256 MiB, for example with resources/@web overrides"
            ),
        ));
    }
    game.sort();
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
