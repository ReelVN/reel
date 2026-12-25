//! Admit the linked ASB and its startup data. Resource payloads stay on the server.
use crate::{
    preview::js_error,
    remote::{RangeLoader, Resources},
};
use js_sys::Map;
use reel_engine::aside::source::CompiledStory;
use reel_package::{
    CodePackage,
    distribution::{WEB_BOOT_FILE_BYTES, WEB_MANIFEST_BYTES},
};
use reel_player::{
    assets::Assets,
    distribution::{bind_text_archive, story_from_package},
    player::PlayerOptions,
};
use std::io::Cursor;
use wasm_bindgen::prelude::*;

/// A verified ASB and the browser services that supply its assets.
#[wasm_bindgen]
pub struct WebGame {
    package: CodePackage,
    resources: Option<Resources>,
}

#[wasm_bindgen]
impl WebGame {
    /// Maximum size in bytes for each code or text download at startup.
    #[wasm_bindgen(js_name = bootFileLimit)]
    pub fn boot_file_limit() -> usize {
        WEB_BOOT_FILE_BYTES
    }

    /// Maximum size in bytes for the encoded Web resource index.
    #[wasm_bindgen(js_name = manifestLimit)]
    pub fn manifest_limit() -> usize {
        WEB_MANIFEST_BYTES
    }

    /// Verify the linked program before following any package references.
    #[wasm_bindgen(constructor)]
    pub fn new(bytes: &[u8]) -> Result<WebGame, JsValue> {
        let limits = reel_package::Limits {
            max_file_bytes: WEB_BOOT_FILE_BYTES,
            ..Default::default()
        };
        let package = reel_package::decode(bytes, limits).map_err(js_error)?;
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
            resources: None,
        })
    }

    /// Return the required text archive followed by the allowed resource volumes.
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

    /// Validate the downloaded RTP and Web index, then retain the page's range loader.
    #[wasm_bindgen(js_name = setResources)]
    pub fn set_resources(
        &mut self,
        text_rtp: Vec<u8>,
        manifest_json: &str,
        indexes: js_sys::Array,
        loader: RangeLoader,
    ) -> Result<(), JsValue> {
        let distribution = self.package.distribution().unwrap();
        let resources = Resources::new(text_rtp, manifest_json, indexes, distribution, loader)
            .map_err(js_error)?;
        self.resources = Some(resources);
        Ok(())
    }

    /// Map logical media keys to validated relative paths for browser playback.
    #[wasm_bindgen(js_name = mediaFiles)]
    pub fn media_files(&self) -> Map {
        let files = Map::new();
        if let Some(resources) = &self.resources {
            for (key, path) in resources.media_files() {
                files.set(&key.into(), &path.into());
            }
        }
        files
    }
}

impl WebGame {
    pub(super) fn load(
        self,
        options: &mut PlayerOptions,
    ) -> Result<(CompiledStory, Assets), Box<dyn std::error::Error>> {
        let resources = self.resources.ok_or("Missing Web game resources")?;
        options.catalogs = self.package.distribution().unwrap().catalogs.clone().into();
        let package = bind_text_archive(
            self.package,
            &resources.index,
            &mut Cursor::new(&resources.text),
        )?;
        let compiled = story_from_package(package)?;
        let assets = resources.mount(Default::default())?;
        Ok((compiled, assets))
    }
}
