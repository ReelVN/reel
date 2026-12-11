//! Admission of a downloaded release. Only the verified ASB chooses sidecars.
use crate::preview::js_error;
use reel_engine::aside::source::{CompiledStory, types};
use reel_package::{CodePackage, archive::ArchiveKind, distribution::WEB_PACKAGE_BYTES};
use reel_player::{
    assets::Assets,
    distribution::{bind_text_archive, story_from_package},
    player::PlayerOptions,
};
use std::io::Cursor;
use wasm_bindgen::prelude::*;

/// A verified ASB and its pending sidecars. Transferred to the player at launch.
#[wasm_bindgen]
pub struct WebGame {
    package: CodePackage,
    volumes: Vec<(ArchiveKind, Vec<u8>)>,
    remaining: usize,
}

#[wasm_bindgen]
impl WebGame {
    /// Combined encoded game size allowed before any downloads are admitted.
    #[wasm_bindgen(js_name = byteLimit)]
    pub fn byte_limit() -> usize {
        WEB_PACKAGE_BYTES
    }

    /// Verify the linked program before following any package references.
    #[wasm_bindgen(constructor)]
    pub fn new(bytes: &[u8]) -> Result<WebGame, JsValue> {
        let limits = reel_package::Limits {
            max_file_bytes: WEB_PACKAGE_BYTES,
            ..Default::default()
        };
        let package = reel_package::decode(bytes, types(), limits).map_err(js_error)?;
        if !package
            .distribution()
            .is_some_and(|manifest| manifest.text.is_some() && manifest.loose.is_none())
        {
            return Err(js_error(
                "Expected a release from reel export --release -t web",
            ));
        }
        Ok(Self {
            package,
            volumes: Vec::new(),
            remaining: WEB_PACKAGE_BYTES - bytes.len(),
        })
    }

    /// Return the text archive followed by each resource volume in lookup order.
    #[wasm_bindgen(js_name = archiveNames)]
    pub fn archive_names(&self) -> Vec<String> {
        let manifest = self.package.distribution().unwrap();
        manifest
            .text
            .iter()
            .chain(&manifest.resources)
            .cloned()
            .collect()
    }

    /// Transfer one archive to the player in the order returned by archiveNames.
    #[wasm_bindgen(js_name = addArchive)]
    pub fn add_archive(&mut self, bytes: Vec<u8>) -> Result<(), JsValue> {
        let kind = if self.volumes.is_empty() {
            ArchiveKind::Text
        } else if self.volumes.len() <= self.package.distribution().unwrap().resources.len() {
            ArchiveKind::Resources
        } else {
            return Err(js_error("Unexpected extra game archive"));
        };
        self.remaining = self
            .remaining
            .checked_sub(bytes.len())
            .ok_or_else(|| js_error("Game download exceeds 256 MiB"))?;
        self.volumes.push((kind, bytes));
        Ok(())
    }
}

impl WebGame {
    pub(super) fn load(
        self,
        options: &mut PlayerOptions,
    ) -> Result<(CompiledStory, Assets), Box<dyn std::error::Error>> {
        let manifest = self.package.distribution().unwrap();
        if self.volumes.len() != manifest.resources.len() + 1 {
            return Err("Missing game archive".into());
        }
        options.catalogs = manifest.catalogs.clone().into();
        let package = bind_text_archive(self.package, &mut Cursor::new(&self.volumes[0].1))?;
        let compiled = story_from_package(package)?;
        let assets = Assets::packaged_bytes(options.assets.clone(), self.volumes)
            .map_err(|error| error.message)?;
        Ok((compiled, assets))
    }
}
