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
use reel_player::{assets::Assets, distribution::story_from_package, player::PlayerOptions};
use wasm_bindgen::prelude::*;

/// A verified ASB and the browser services that supply its assets.
#[wasm_bindgen]
pub struct WebGame {
    package: CodePackage,
    translations: reel_engine::localization::Tables,
    resources: Option<Resources>,
}

#[wasm_bindgen]
impl WebGame {
    /// Maximum size in bytes for the code download at startup.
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
    pub fn new(bytes: &[u8], total: usize, loader: RangeLoader) -> Result<WebGame, JsValue> {
        if bytes.len() > WEB_BOOT_FILE_BYTES {
            return Err(js_error("ASB directory exceeds Web startup limit"));
        }
        let read = crate::remote::code_reader(bytes, total, loader);
        let package = reel_package::decode_directory(bytes, total, Default::default(), read)
            .map_err(js_error)?;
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
            translations: Default::default(),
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

    /// Validate all archive indexes, then retain the page's range loader.
    #[wasm_bindgen(js_name = setResources)]
    pub async fn set_resources(
        &mut self,
        manifest_json: &str,
        indexes: js_sys::Array,
        loader: RangeLoader,
        locale: Option<String>,
    ) -> Result<(), JsValue> {
        let distribution = self.package.distribution().unwrap();
        let resources =
            Resources::new(manifest_json, indexes, distribution, loader).map_err(js_error)?;
        let active_locale = locale.as_deref().unwrap_or("en");
        self.translations = resources.translations(active_locale).await?;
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
        let mut resources = self.resources.ok_or("Missing Web game resources")?;
        options.translations = self.translations.into();
        let package = resources.bind_text(self.package)?;
        let compiled = story_from_package(package)?;
        let assets = resources.mount(Default::default())?;
        Ok((compiled, assets))
    }
}
