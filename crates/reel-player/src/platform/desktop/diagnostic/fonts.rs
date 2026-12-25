//! Explicit synchronous font preparation for Rust diagnostics and device tests.
//! Author fonts use the asynchronous shared service in `assets`.
use reel_core::{
    budget::{BudgetPool, OwnedBytes},
    identity::{AssetKey, ContentVersion, ResourceVersion},
};
use reel_ui::resources::{ResourceLease, ResourceRegistry};
use std::{io::Read, path::Path};

pub(super) fn load(
    path: &Path,
    pool: &BudgetPool,
) -> Result<ResourceLease, Box<dyn std::error::Error>> {
    let mut file = std::fs::File::open(path)?;
    let length = file.metadata()?.len();
    let len = usize::try_from(length)?;
    let mut bytes = OwnedBytes::with_capacity(len, pool, reel_core::budget::Domain::Image)
        .map_err(|e| format!("font quota: {e:?}"))?;
    file.read_exact(bytes.append_zeroed(len))?;
    if file.read(&mut [0])? != 0 {
        return Err("font changed size during preparation".into());
    }
    let version = ResourceVersion {
        key: AssetKey(path.to_string_lossy().into()),
        version: ContentVersion(*blake3::hash(bytes.as_slice()).as_bytes()),
    };
    let mut registry = ResourceRegistry::new(1).map_err(|e| format!("font registry: {e:?}"))?;
    let handle = registry
        .register_font(version, bytes)
        .map_err(|e| format!("font: {e:?}"))?;
    registry
        .acquire(handle)
        .map_err(|e| format!("font lease: {e:?}").into())
}
