//! Frozen, incremental VM checkpoints. Files and device resources belong to the host.
use crate::executor::{TaskId, VmLimits, WaitId};
use crate::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

// MAGIC identifies the standalone postcard envelope. Embedded snapshots
// share the same record version without carrying this prefix.
const MAGIC: &[u8; 8] = b"ASIDSN01";

#[derive(Debug)]
pub enum SnapshotError {
    Heap(HeapError),
    Vm(executor::VmError),
    Encoding(postcard::Error),
    Invalid(String),
    Busy(&'static str),
    Version {
        format: &'static str,
        expected: u32,
        actual: u32,
    },
    MissingAdapter {
        object: u64,
    },
    AdapterVersion {
        name: String,
        version: u32,
    },
    CodeMismatch,
    Limit,
}
impl std::fmt::Display for SnapshotError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Version {
                format,
                expected,
                actual,
            } => write!(
                f,
                "unsupported {format} snapshot version {actual} (expected {expected})"
            ),
            _ => write!(f, "{self:?}"),
        }
    }
}
impl std::error::Error for SnapshotError {}
impl From<HeapError> for SnapshotError {
    fn from(e: HeapError) -> Self {
        Self::Heap(e)
    }
}
impl From<executor::VmError> for SnapshotError {
    fn from(e: executor::VmError) -> Self {
        Self::Vm(e)
    }
}
impl From<postcard::Error> for SnapshotError {
    fn from(e: postcard::Error) -> Self {
        Self::Encoding(e)
    }
}

/// Registered static validation contracts. Snapshots identify descriptors only
/// by their declared name/version; callback addresses never establish identity.
#[derive(Default)]
pub struct SnapshotRegistry {
    validators: Vec<&'static HostPropertyValidator>,
}
impl SnapshotRegistry {
    /// Register one descriptor per stable name. Repeated names are rejected,
    /// including when their versions or callbacks differ.
    pub fn register_validator(
        &mut self,
        validator: &'static HostPropertyValidator,
    ) -> Result<(), SnapshotError> {
        if self.validators.iter().any(|v| v.name() == validator.name()) {
            return Err(SnapshotError::Invalid(format!(
                "duplicate snapshot adapter {}",
                validator.name()
            )));
        }
        self.validators.push(validator);
        Ok(())
    }
    pub(crate) fn identify(
        &self,
        key: u64,
        validator: &'static HostPropertyValidator,
    ) -> Result<(String, u32), SnapshotError> {
        self.validators
            .iter()
            .find(|v| v.name() == validator.name() && v.version() == validator.version())
            .map(|v| (v.name().into(), v.version()))
            .ok_or(SnapshotError::MissingAdapter { object: key })
    }
    pub(crate) fn resolve(
        &self,
        name: &str,
        version: u32,
    ) -> Result<&'static HostPropertyValidator, SnapshotError> {
        self.validators
            .iter()
            .find(|v| v.name() == name && v.version() == version)
            .copied()
            .ok_or_else(|| SnapshotError::AdapterVersion {
                name: name.into(),
                version,
            })
    }
}

/// A unit is one metadata record, root slot, or payload block (64 values / 1024 bytes).
/// No script executes while a capture borrows its VM.
#[derive(Clone, Copy, Debug)]
pub struct SnapshotBudget {
    pub units: u32,
}
impl Default for SnapshotBudget {
    fn default() -> Self {
        Self { units: 64 }
    }
}
#[derive(Clone, Copy, Debug, Default)]
pub struct SnapshotProgress {
    pub units: u32,
    pub bytes: u64,
    pub complete: bool,
}

// Only these two limits affect the positions of live native roots. Other
// capacities can change when restoring into a new heap or task pool.
#[derive(Serialize, Deserialize)]
struct SnapshotIdentity {
    code: [u8; 32],
    max_continuation_values: u32,
    max_arguments: u32,
    source_heap: u32,
    source_epoch: u64,
}

/// Detached records contain no process handles and may be encoded/written on a worker.
#[derive(Serialize)]
pub struct VmSnapshot {
    pub(crate) version: u32,
    identity: SnapshotIdentity,
    pub(crate) records: Vec<Record>,
    pub(crate) bytes: u64,
}
impl<'de> Deserialize<'de> for VmSnapshot {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Image {
            #[serde(deserialize_with = "VmSnapshot::read_version")]
            version: u32,
            identity: SnapshotIdentity,
            records: Vec<Record>,
            bytes: u64,
        }
        let image = Image::deserialize(d)?;
        let actual = image.records.iter().try_fold(0u64, |total, record| {
            total.checked_add(record.data.len() as u64)
        });
        if actual != Some(image.bytes) {
            return Err(serde::de::Error::custom("snapshot record length"));
        }
        Ok(Self {
            version: image.version,
            identity: image.identity,
            records: image.records,
            bytes: image.bytes,
        })
    }
}
impl VmSnapshot {
    /// Version of the VM records, also checked by embedding snapshot containers.
    pub const FORMAT_VERSION: u32 = 3;

    pub(crate) fn new(heap: &Heap, code: [u8; 32], limits: &VmLimits) -> Self {
        Self {
            version: Self::FORMAT_VERSION,
            identity: SnapshotIdentity {
                code,
                max_continuation_values: limits.max_continuation_values,
                max_arguments: limits.max_arguments,
                source_heap: heap.id().get(),
                source_epoch: heap.epoch().0,
            },
            records: Vec::new(),
            bytes: 0,
        }
    }

    fn check_version(actual: u32) -> Result<(), SnapshotError> {
        if actual != Self::FORMAT_VERSION {
            return Err(SnapshotError::Version {
                format: "VM",
                expected: Self::FORMAT_VERSION,
                actual,
            });
        }
        Ok(())
    }

    fn read_version<'de, D: serde::Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
        let version = u32::deserialize(d)?;
        Self::check_version(version).map_err(serde::de::Error::custom)?;
        Ok(version)
    }

    pub(crate) fn validate_restore(
        &self,
        code: [u8; 32],
        limits: &VmLimits,
        epoch: SessionEpoch,
    ) -> Result<(), SnapshotError> {
        Self::check_version(self.version)?;
        if self.identity.code != code {
            return Err(SnapshotError::CodeMismatch);
        }
        if self.identity.max_continuation_values != limits.max_continuation_values
            || self.identity.max_arguments != limits.max_arguments
        {
            return Err(SnapshotError::Invalid("native root layout changed".into()));
        }
        if self.identity.source_epoch == epoch.0 {
            return Err(SnapshotError::Invalid(
                "restore requires a fresh session epoch".into(),
            ));
        }
        Ok(())
    }

    /// Bytes of captured record data, excluding the snapshot header and framing.
    pub fn recorded_bytes(&self) -> u64 {
        self.bytes
    }
    pub fn record_count(&self) -> usize {
        self.records.len()
    }
    pub fn encode(&self) -> Result<Vec<u8>, SnapshotError> {
        Ok(postcard::to_extend(self, MAGIC.to_vec())?)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self, SnapshotError> {
        let bytes = bytes
            .strip_prefix(MAGIC)
            .ok_or_else(|| SnapshotError::Invalid("snapshot magic".into()))?;
        let (version, _): (u32, _) = postcard::take_from_bytes(bytes)?;
        Self::check_version(version)?;
        let (image, tail): (Self, _) = postcard::take_from_bytes(bytes)?;
        if !tail.is_empty() {
            return Err(SnapshotError::Invalid("snapshot format".into()));
        }
        Ok(image)
    }
    pub(crate) fn push(&mut self, record: Record) {
        self.bytes += record.data.len() as u64;
        self.records.push(record);
    }
}
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RecordKind {
    Vm,
    Task,
    Frame,
    Unwind,
    Caught,
    Equality,
    Root,
    Range,
    Slots,
    Object,
    Values,
    Bytes,
    ModelCopy,
    CopyObject,
}
#[derive(Serialize, Deserialize)]
pub(crate) struct Record {
    pub kind: RecordKind,
    pub key: u64,
    pub offset: u32,
    pub data: Vec<u8>,
}
impl Record {
    pub fn new<T: Serialize>(
        kind: RecordKind,
        key: u64,
        offset: u32,
        data: &T,
    ) -> Result<Self, SnapshotError> {
        Ok(Self {
            kind,
            key,
            offset,
            data: postcard::to_allocvec(data)?,
        })
    }
    pub fn read<T: for<'a> Deserialize<'a>>(&self) -> Result<T, SnapshotError> {
        let (value, tail) = postcard::take_from_bytes(&self.data)?;
        if !tail.is_empty() {
            return Err(SnapshotError::Invalid("trailing record data".into()));
        }
        Ok(value)
    }
}

/// Explicit old-to-new identity map, also used by versioned host adapters.
/// It is valid only for the candidate restored VM, never an active session switch.
pub struct SnapshotMap {
    pub(crate) remaining_bytes: u64,
    pub(crate) heap: HeapId,
    pub(crate) epoch: SessionEpoch,
    pub(crate) source_heap: u32,
    pub(crate) source_epoch: u64,
    pub(crate) objects: HashMap<u64, Value>,
    pub(crate) roots: HashMap<u64, RootToken>,
    pub(crate) ranges: HashMap<u64, RootRangeToken>,
}
impl SnapshotMap {
    pub(crate) fn new(heap: &Heap, image: &VmSnapshot) -> Self {
        Self {
            remaining_bytes: image.bytes,
            heap: heap.id(),
            epoch: heap.epoch(),
            source_heap: image.identity.source_heap,
            source_epoch: image.identity.source_epoch,
            objects: HashMap::new(),
            roots: HashMap::new(),
            ranges: HashMap::new(),
        }
    }
    pub(crate) fn check(
        &self,
        heap: HeapId,
        epoch: Option<SessionEpoch>,
    ) -> Result<(), SnapshotError> {
        if heap.get() != 0
            && (heap.get() != self.source_heap || epoch.is_some_and(|e| e.0 != self.source_epoch))
        {
            return Err(SnapshotError::Invalid(
                "identity from another snapshot".into(),
            ));
        }
        Ok(())
    }
    pub fn value(&self, value: Value) -> Result<Value, SnapshotError> {
        let Some((heap, key)) = value.object_parts() else {
            return Ok(value);
        };
        self.check(heap, None)?;
        self.objects
            .get(&key)
            .copied()
            .ok_or_else(|| SnapshotError::Invalid(format!("missing object {key}")))
    }
    pub fn handle(&self, handle: HeapHandle) -> Result<HeapHandle, SnapshotError> {
        self.check(handle.heap, Some(handle.epoch))?;
        let value = self.value(Value::object(handle.heap, handle.key))?;
        Ok(HeapHandle {
            heap: self.heap,
            epoch: self.epoch,
            key: value.object_parts().unwrap().1,
            _thread: std::marker::PhantomData,
        })
    }
    pub fn root(&self, root: RootToken) -> Result<RootToken, SnapshotError> {
        self.rebase_root(root)
    }
    pub fn range(&self, range: RootRangeToken) -> Result<RootRangeToken, SnapshotError> {
        self.rebase_range(range)
    }
    pub fn task(&self, task: TaskId) -> Result<TaskId, SnapshotError> {
        self.rebase_task(task)
    }
    pub fn wait(&self, wait: WaitId) -> Result<WaitId, SnapshotError> {
        self.rebase_wait(wait)
    }
}

pub use crate::executor::snapshot::{VmCapture, VmRestore};

#[cfg(test)]
mod registry_tests {
    use super::*;

    static ORIGINAL: HostPropertyValidator =
        HostPropertyValidator::new("test.identity", 1, |_, _, _, _| Err(HeapError::ReadOnly));
    static COPY: HostPropertyValidator =
        HostPropertyValidator::new("test.identity", 1, |_, _, _, _| {
            Err(HeapError::TypeMismatch)
        });
    static OTHER: HostPropertyValidator =
        HostPropertyValidator::new("test.other", 1, |_, _, _, _| Err(HeapError::ReadOnly));
    static NEXT: HostPropertyValidator =
        HostPropertyValidator::new("test.identity", 2, |_, _, _, _| Err(HeapError::ReadOnly));

    #[test]
    fn stable_identity_survives_distinct_descriptors_and_preserves_registration_contract() {
        let mut registry = SnapshotRegistry::default();
        registry.register_validator(&ORIGINAL).unwrap();
        assert_eq!(
            registry.identify(41, &COPY).unwrap(),
            ("test.identity".into(), 1)
        );
        assert!(std::ptr::eq(
            registry.resolve("test.identity", 1).unwrap(),
            &ORIGINAL
        ));
        for validator in [&OTHER, &NEXT] {
            assert!(matches!(
                registry.identify(41, validator),
                Err(SnapshotError::MissingAdapter { object: 41 })
            ));
        }
        for validator in [&COPY, &NEXT] {
            assert!(matches!(
                registry.register_validator(validator),
                Err(SnapshotError::Invalid(_))
            ));
        }
        assert!(matches!(
            registry.resolve("test.identity", 2),
            Err(SnapshotError::AdapterVersion { version: 2, .. })
        ));
        assert_eq!(
            std::mem::size_of::<Option<&'static HostPropertyValidator>>(),
            std::mem::size_of::<usize>()
        );
    }
}
