use super::{ReadFile, ReadHandle, directory, failure, file::File};
use reel_core::{
    budget::{Domain, BudgetPool},
    identity::{AssetSource, ContentVersion},
    io::{AssetInfo, IoError, IoErrorCode},
};
use reel_package::archive::{self, ArchiveIndex, EntryStorage, ReadScratch};
use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

/// An ordered set of open files with the indexes parsed from exactly those handles.
pub struct Archives {
    pub(crate) files: Vec<File>,
    pub(crate) volumes: Vec<ArchiveIndex>,
    bytes: u64,
}

impl std::fmt::Debug for Archives {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Archives")
            .field("volumes", &self.volumes.len())
            .field("bytes", &self.bytes)
            .finish()
    }
}

impl Archives {
    /// Open standalone archives once, checking aggregate index memory before allocation.
    pub fn open(paths: &[PathBuf], limit: u64) -> io::Result<Self> {
        Self::read(paths, limit, |path| File::open(path))
    }

    pub(crate) fn read(
        paths: &[PathBuf],
        limit: u64,
        mut open: impl FnMut(&Path) -> io::Result<File>,
    ) -> io::Result<Self> {
        let mut bytes = paths.len() as u64 * (size_of::<File>() + size_of::<ArchiveIndex>()) as u64;
        if bytes > limit {
            return Err(io::Error::other("archive mount exceeds index memory limit"));
        }
        let mut files = Vec::with_capacity(paths.len());
        let mut volumes = Vec::with_capacity(paths.len());
        for path in paths {
            let mut file = open(path)?;
            let index = ArchiveIndex::read_with_admission(&mut file, |needed| {
                if needed > limit - bytes {
                    return Err(io::Error::other("archive index exceeds memory limit"));
                }
                Ok(())
            })
            .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))?;
            bytes += index.capacity_bytes();
            files.push(file);
            volumes.push(index);
        }
        Ok(Self {
            files,
            volumes,
            bytes,
        })
    }
}

pub(super) struct MountedIndexes {
    volumes: Vec<ArchiveIndex>,
    pool: BudgetPool,
    bytes: u64,
}
struct Workspace {
    scratch: ReadScratch,
    source: Option<usize>,
}
pub(super) struct Files {
    files: Vec<File>,
    indexes: Arc<MountedIndexes>,
    overlay: Option<directory::Files>,
    workspace: Option<Box<Workspace>>,
    temporary: BudgetPool,
}
impl Drop for MountedIndexes {
    fn drop(&mut self) {
        drop(std::mem::take(&mut self.volumes));
        self.pool.release(Domain::Archive, self.bytes)
    }
}
impl Drop for Files {
    fn drop(&mut self) {
        if let Some(workspace) = self.workspace.take() {
            drop(workspace);
            self.temporary
                .release(Domain::Archive, archive::SCRATCH_BYTES as u64)
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Location {
    archive: usize,
    entry: usize,
}

impl Files {
    #[cfg(test)]
    pub(super) fn seek_calls(&self) -> usize {
        self.files.iter().map(File::seek_calls).sum()
    }
    pub(super) fn open(
        archives: Archives,
        overlay: Option<directory::Files>,
        temporary: &BudgetPool,
        metadata: &BudgetPool,
    ) -> Result<Self, IoError> {
        let Archives {
            files,
            volumes,
            bytes,
        } = archives;
        metadata
            .try_reserve(Domain::Archive, bytes)
            .map_err(|e| failure(e.message))?;
        let indexes = Arc::new(MountedIndexes {
            volumes,
            pool: metadata.clone(),
            bytes,
        });
        let workspace = if indexes.volumes.iter().any(ArchiveIndex::has_block_entries) {
            temporary
                .try_reserve(Domain::Archive, archive::SCRATCH_BYTES as u64)
                .map_err(|e| failure(format!("archive workspace: {}", e.message)))?;
            Some(Box::new(Workspace {
                scratch: ReadScratch::new(),
                source: None,
            }))
        } else {
            None
        };
        Ok(Self {
            files,
            indexes,
            temporary: temporary.clone(),
            overlay,
            workspace,
        })
    }
    pub(super) fn immutable_indexes(&self) -> Option<Arc<MountedIndexes>> {
        self.overlay.is_none().then(|| self.indexes.clone())
    }
    pub(super) fn entry(
        &mut self,
        source: &AssetSource,
        location: Option<Location>,
    ) -> Result<ReadFile<'_>, IoError> {
        let immutable = self.overlay.is_none();
        if let Some(overlay) = &mut self.overlay {
            match overlay.open(source) {
                Ok(file) => return Ok(ReadFile::directory(file)),
                Err(error) if error.code == IoErrorCode::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        let location = location
            .or_else(|| self.indexes.locate(source))
            .ok_or_else(|| IoError {
                code: IoErrorCode::NotFound,
                message: format!("asset not found in mounted archives: {}", source.key.0),
            })?;
        let descriptor = self.indexes.entry(location);
        let compressed = match descriptor.storage {
            EntryStorage::Raw => None,
            EntryStorage::Blocks { .. } => {
                let workspace = self.workspace.as_mut().unwrap();
                if workspace.source != Some(location.archive) {
                    workspace.scratch.clear_encoded();
                    workspace.source = Some(location.archive);
                }
                Some((descriptor, &mut workspace.scratch))
            }
        };
        Ok(ReadFile {
            file: ReadHandle::File(&mut self.files[location.archive]),
            offset: descriptor.offset,
            length: descriptor.length,
            version: ContentVersion(descriptor.version),
            location: immutable.then_some(location),
            compressed,
        })
    }
}

impl MountedIndexes {
    pub(super) fn indexed_info(&self, source: &AssetSource) -> Option<AssetInfo> {
        let location = self.locate(source)?;
        let entry = self.entry(location);
        let version = ContentVersion(entry.version);
        if source.version.is_some_and(|requested| requested != version) {
            return None;
        }
        Some(AssetInfo {
            length: Some(entry.length),
            range_read: true,
            seekable: true,
            version: Some(version),
            media_type: None,
        })
    }

    fn entry(&self, location: Location) -> archive::Entry<'_> {
        self.volumes[location.archive]
            .entry_at(location.entry)
            .expect("resolved archive entry")
    }

    fn locate(&self, source: &AssetSource) -> Option<Location> {
        self.volumes
            .iter()
            .enumerate()
            .rev()
            .find_map(|(archive, mount)| {
                mount
                    .index_of(&source.key.0)
                    .map(|entry| Location { archive, entry })
            })
    }
}
