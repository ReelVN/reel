//! Owned resource names and fixed-width identities. No native handles or pointers.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

macro_rules! id {
    ($($name:ident),+ $(,)?) => {$ (
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize)]
        pub struct $name(pub u64);
    )+ };
}

id!(
    SessionId,
    Epoch,
    OwnerId,
    IoId,
    WorkId,
    ProcessId,
    RequestId,
    FrameId,
    SurfaceEpoch
);

/// Exact identity in the process service's request ledger, independent of IO IDs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ProcessRequestId {
    pub process_id: ProcessId,
    pub request_id: RequestId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Scope {
    Session {
        session_id: SessionId,
        epoch: Epoch,
        owner_id: OwnerId,
    },
    Process,
}

/// Stable name in an application's asset namespace, not a filesystem path.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AssetKey(pub String);

/// Opaque identity supplied by a fixed resource source. Release archives use their
/// packaged content digest; loose resources identify their source path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ContentVersion(pub [u8; 32]);

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ResourceVersion {
    pub key: AssetKey,
    pub version: ContentVersion,
}

impl Serialize for ResourceVersion {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        // Retained drawings store the asset key and digest as a pair.
        (&self.key.0, self.version.0).serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ResourceVersion {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let (key, version) = Deserialize::deserialize(deserializer)?;
        Ok(Self {
            key: AssetKey(key),
            version: ContentVersion(version),
        })
    }
}

/// Resolve a named asset, optionally selecting its retained source identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetSource {
    pub key: AssetKey,
    pub version: Option<ContentVersion>,
}
impl From<ResourceVersion> for AssetSource {
    fn from(resource: ResourceVersion) -> Self {
        Self {
            key: resource.key,
            version: Some(resource.version),
        }
    }
}

/// Service priority selected at admission and retained across continuations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Priority {
    /// Ordinary background work.
    #[default]
    Normal,
    /// Work required for presentation.
    Visible,
    /// Time-sensitive streaming IO; adapters may reserve bounded admission and
    /// alternate short urgent bursts with ordinary work.
    Realtime,
}
