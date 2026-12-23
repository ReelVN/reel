//! Owned raw resource data supplied through the host's ordinary asset service.
use reel_core::{budget::OwnedBytes, identity::ContentVersion};
use std::sync::Arc;

/// An immutable input buffer keeps its resource budget ticket until VM copying
/// finishes or its owner cancels the request.
pub struct AssetData {
    pub version: ContentVersion,
    pub bytes: Arc<OwnedBytes>,
}

/// Nonblocking access to the same logical assets used by images and media.
/// Restored requests may pin a content version already read before capture.
pub trait AssetLoader {
    /// Whether a submitted request needs a host turn for local work or delivery.
    /// Keep this check nonblocking. Loaders driven entirely by explicit host
    /// wakes can leave it false while requests are in flight.
    fn needs_poll(&self) -> bool {
        false
    }

    /// Pump the shared service once before polling this producer round.
    fn maintain(&mut self) {}
    /// Change this value when a deferred read may be retried, including at
    /// shutdown. Loaders that never defer a read may always return zero.
    fn admission_revision(&self) -> u64;

    /// Submit one read. `Ok(None)` means temporary pressure, with no ownership
    /// transfer. The loader must arrange a wake or report `needs_poll` when
    /// admission can resume. Each accepted ID ends in one result or cancellation.
    fn read(&mut self, path: &str, version: Option<ContentVersion>) -> Result<Option<u64>, String>;
    fn poll(&mut self, id: u64) -> Option<Result<AssetData, String>>;
    fn cancel(&mut self, id: u64);
}
