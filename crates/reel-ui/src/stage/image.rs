// Copyright 2026 Reel contributors
// SPDX-License-Identifier: Apache-2.0

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

/// One geometric strip, independent of the number of pages currently loaded.
#[derive(Debug, PartialEq)]
pub struct ImageStrip {
    /// Paths in increasing canvas order.
    pub sources: Box<[String]>,
    /// Direction of increasing page index.
    pub axis: crate::kurbo::Axis,
    /// Fraction of the strip occupied by each full page. The last ends at one.
    pub step: f64,
    /// Author source location used for asset diagnostics.
    pub origin: Option<Arc<str>>,
}

/// An asset name, encoded data or immutable decoded resource. Clones share the input.
#[derive(Clone, Debug)]
pub struct ImageSource {
    key: Arc<str>,
    encoded: Option<Arc<[u8]>>,
    resource: Option<crate::resources::ResourceLease>,
}
impl ImageSource {
    /// No picture has been supplied yet. This never requests an asset.
    pub fn empty() -> Self {
        Self {
            key: Arc::from(""),
            encoded: None,
            resource: None,
        }
    }
    pub fn is_empty(&self) -> bool {
        self.key.is_empty()
    }
    pub fn encoded(bytes: impl Into<Arc<[u8]>>) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            key: format!("memory:image/{}", NEXT.fetch_add(1, Ordering::Relaxed)).into(),
            encoded: Some(bytes.into()),
            resource: None,
        }
    }
    /// A decoded frame or host image. Existing snapshots/accepted frames retain
    /// their own immutable lease when the producer publishes a replacement.
    pub fn resource(lease: crate::resources::ResourceLease) -> Self {
        let handle = lease.handle();
        Self {
            key: format!(
                "memory:resource/{}/{}/{}",
                handle.registry, handle.slot, handle.generation
            )
            .into(),
            encoded: None,
            resource: Some(lease),
        }
    }
    pub fn lease(&self) -> Option<&crate::resources::ResourceLease> {
        self.resource.as_ref()
    }
    pub fn key(&self) -> &str {
        &self.key
    }
    pub fn bytes(&self) -> Option<&Arc<[u8]>> {
        self.encoded.as_ref()
    }
}
impl PartialEq for ImageSource {
    fn eq(&self, other: &Self) -> bool {
        self.key == other.key
    }
}
impl From<String> for ImageSource {
    fn from(key: String) -> Self {
        Self {
            key: key.into(),
            encoded: None,
            resource: None,
        }
    }
}
impl From<&str> for ImageSource {
    fn from(key: &str) -> Self {
        Self {
            key: key.into(),
            encoded: None,
            resource: None,
        }
    }
}
