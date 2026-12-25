//! Relocatable build output embedded in ASB. Paths are relative to the ASB directory.
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, num::NonZeroU32};

/// Conventional code-package filename placed beside an exported platform player.
pub const MAIN_PACKAGE: &str = "game.asb";
/// Optional desktop identity next to [`MAIN_PACKAGE`].
pub const DESKTOP_IDENTITY_FILE: &str = "game.release.toml";
/// Location of the standalone executable inside a macOS application bundle.
pub const MACOS_EXECUTABLES: &str = "Contents/MacOS";
/// Location of the game data and identity inside a macOS application bundle.
pub const MACOS_RESOURCES: &str = "Contents/Resources";

/// Desktop release metadata shared by the exporter and standalone player.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopIdentity {
    /// Reverse-domain application identifier used to select the save directory.
    pub id: String,
    /// Display name used for the application and the game window.
    pub title: String,
}

impl DesktopIdentity {
    /// Validate both fields before writing the release or using the ID as a path component.
    pub fn validate(&self) -> std::io::Result<()> {
        let valid_id = self.id.contains('.')
            && self.id.split('.').all(|part| {
                part.starts_with(|ch: char| ch.is_ascii_lowercase())
                    && part.bytes().all(|byte| {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
                    })
                    && !part.ends_with('-')
            });
        if !valid_id {
            return Err(std::io::Error::other(
                "[desktop].id needs a lowercase reverse-domain name, such as com.example.mygame",
            ));
        }
        if self.title.trim().is_empty() || self.title.chars().any(char::is_control) {
            return Err(std::io::Error::other(
                "[desktop].title needs a display name",
            ));
        }
        Ok(())
    }
}

/// Maximum encoded size of code at startup on the Web.
pub const WEB_BOOT_FILE_BYTES: usize = 256 << 20;
/// Maximum encoded size of the browser's resource directory.
pub const WEB_MANIFEST_BYTES: usize = 32 << 20;
/// Name of the Web resource directory beside the code package.
pub const WEB_MANIFEST: &str = "game.web.json";

/// Browser index for HTTP range reads and direct media playback.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebManifest {
    /// Format revision, currently 4.
    pub version: u32,
    /// ASB length and startup prefix length, both in bytes.
    pub code: [u64; 2],
    /// [File length, trailing index length] in ASB volume order, including the text archive.
    pub ranges: Vec<[u64; 2]>,
    /// Content-addressed media files outside the RPK volumes.
    pub media: BTreeMap<String, WebAsset>,
}

/// One content-addressed media file in a Web export.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebAsset {
    /// Relative path under the Web media directory.
    pub file: String,
    /// Number of bytes belonging to this entry.
    pub length: u64,
    /// Lowercase hexadecimal BLAKE3 digest of the entry bytes.
    pub hash: String,
    /// Combined source and recipe digest for incremental Web export.
    pub input: String,
}

/// MIME type for a browser media filename with a lowercase extension.
pub fn web_media_type(extension: &str) -> Option<&'static str> {
    Some(match extension {
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "ogv" => "video/ogg",
        "ogg" | "opus" => "audio/ogg",
        _ => return None,
    })
}

/// Reserved text-archive entry containing the original bytecode text pool.
pub const TEXT_POOL_ENTRY: &str = "__reel/text.pool";

/// Byte width of the game identifier in an ASB header.
pub const GAME_ID_BYTES: usize = 128;

/// Check a project ID before using it in the ASB or a resource patch.
pub fn validate_game_id(id: &str) -> std::io::Result<()> {
    if id.trim().is_empty() || id.contains('\0') || id.len() > GAME_ID_BYTES {
        return Err(std::io::Error::other(
            "game_id must contain 1–128 UTF-8 bytes without NUL",
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Distribution {
    /// Stable identifier from the ASB header, shared with this game's patches.
    #[serde(skip)]
    pub game_id: String,
    /// Binary ASB records for the optional text archive followed by resource archives.
    #[serde(skip)]
    pub volumes: Vec<crate::archive::VolumeId>,
    pub text: Option<String>,
    pub resources: Vec<String>,
    /// Canonical language tags mapped to logical entries in the text archive.
    /// Catalog contents remain in the archive and are loaded on demand.
    pub catalogs: BTreeMap<String, String>,
    /// None means package-only resolution, without loose-file probing.
    pub loose: Option<LooseResources>,
    /// Requested Vita startup VM limit in MiB. The host allows space for code
    /// and VM startup and bounds increases by available device memory.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vita_script_memory_mib: Option<NonZeroU32>,
}

/// Loose assets selected by a project build or a relocatable export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LooseResources {
    /// Use the surrounding project's `resources`, or `resources` beside the ASB.
    Project,
    /// Resolve a directory relative to the ASB, such as an export's `resources`.
    Directory(String),
}

impl Distribution {
    pub fn validate(&self) -> std::io::Result<()> {
        validate_game_id(&self.game_id)?;
        for path in
            self.text
                .iter()
                .chain(self.resources.iter())
                .chain(self.loose.iter().filter_map(|loose| match loose {
                    LooseResources::Project => None,
                    LooseResources::Directory(path) => Some(path),
                }))
        {
            relative_path(path)?;
        }
        if !self.catalogs.is_empty() && self.text.is_none() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "language catalogs require a text archive",
            ));
        }
        for (locale, key) in &self.catalogs {
            let language: unic_langid::LanguageIdentifier = locale.parse().map_err(|error| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("invalid catalog language {locale:?}: {error}"),
                )
            })?;
            if language.to_string() != *locale {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("catalog language {locale:?} must use canonical form {language}"),
                ));
            }
            crate::archive::validate_path(key)?;
        }
        let kinds = self
            .text
            .iter()
            .map(|_| 2)
            .chain(self.resources.iter().map(|_| 1));
        if self.volumes.iter().map(|id| id[0]).ne(kinds) {
            return Err(std::io::Error::other(
                "ASB volume list does not match distribution",
            ));
        }
        Ok(())
    }
}

pub fn relative_path(path: &str) -> std::io::Result<()> {
    if path == "." {
        Ok(())
    } else {
        crate::archive::validate_path(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_index_requires_canonical_tags_and_an_archive_without_embedding_contents() {
        let mut manifest = Distribution {
            game_id: "example".into(),
            volumes: vec![[2; 41]],
            text: Some("catalogs.rtp".into()),
            resources: Vec::new(),
            catalogs: BTreeMap::from([("en-US".into(), "__reel/catalogs/en-US.ftl".into())]),
            loose: Some(LooseResources::Project),
            vita_script_memory_mib: None,
        };
        manifest.validate().unwrap();
        manifest.catalogs = BTreeMap::from([("en-us".into(), "__reel/catalogs/en-US.ftl".into())]);
        assert!(
            manifest
                .validate()
                .unwrap_err()
                .to_string()
                .contains("canonical form en-US")
        );
        manifest.catalogs = BTreeMap::from([("en-US".into(), "../outside.ftl".into())]);
        assert!(manifest.validate().is_err());
        manifest.catalogs = BTreeMap::from([("en-US".into(), "catalog.ftl".into())]);
        manifest.text = None;
        manifest.volumes.clear();
        assert!(manifest.validate().is_err());
        manifest.catalogs.clear();
        manifest.loose = Some(LooseResources::Directory("../resources".into()));
        assert!(manifest.validate().is_err());
    }
}
