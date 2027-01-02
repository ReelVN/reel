//! Fixed loose resources share open descriptors and source-path identities.
//! Content preparation and changes belong to the next game launch.
use super::{file::File, io_error};
use reel_core::{
    identity::{AssetSource, ContentVersion},
    io::{IoError, IoErrorCode},
};
use reel_package::resource_target::ResourceDirectory;
use std::{
    borrow::Cow,
    collections::BTreeMap,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

pub(super) struct OpenFile {
    pub file: Mutex<File>,
    pub length: u64,
    pub version: ContentVersion,
}

pub(super) struct Files {
    open: Mutex<lru::LruCache<String, Arc<OpenFile>>>,
    source: Source,
}
enum Source {
    Directory(ResourceDirectory),
    Selected(BTreeMap<String, PathBuf>),
}
impl Source {
    fn resolve(&self, logical: &str) -> Result<Cow<'_, Path>, IoError> {
        match self {
            Self::Directory(directory) => {
                directory.resolve(logical).map(Cow::Owned).map_err(io_error)
            }
            Self::Selected(files) => files
                .get(logical)
                .map(|path| Cow::Borrowed(path.as_path()))
                .ok_or_else(|| IoError {
                    code: IoErrorCode::NotFound,
                    message: format!("asset not found in selected resources: {logical}"),
                }),
        }
    }
}
impl Files {
    pub(super) fn new(directory: ResourceDirectory, capacity: usize) -> Self {
        Self::from_source(Source::Directory(directory), capacity)
    }
    pub(super) fn selected(files: BTreeMap<String, PathBuf>, capacity: usize) -> Self {
        Self::from_source(Source::Selected(files), capacity)
    }
    fn from_source(source: Source, capacity: usize) -> Self {
        Self {
            source,
            open: Mutex::new(lru::LruCache::new(
                NonZeroUsize::new(capacity.max(1)).unwrap(),
            )),
        }
    }
    pub(super) fn open(&self, source: &AssetSource) -> Result<Arc<OpenFile>, IoError> {
        if let Some(existing) = self.open.lock().unwrap().get(source.key.0.as_str()).cloned() {
            return Ok(existing);
        }
        let path = self.source.resolve(&source.key.0)?;
        let file = File::open(&path).map_err(io_error)?;
        let length = file.metadata().map_err(io_error)?.len();
        // Only the path is hashed. Opening a stream reads no payload bytes.
        let mut hash = blake3::Hasher::new();
        hash.update(b"reel/fixed-file/v1\0");
        hash.update(path.as_os_str().as_encoded_bytes());
        let file = Arc::new(OpenFile {
            file: Mutex::new(file),
            length,
            version: ContentVersion(*hash.finalize().as_bytes()),
        });
        let mut open = self.open.lock().unwrap();
        if let Some(existing) = open.get(source.key.0.as_str()) {
            return Ok(existing.clone());
        }
        open.put(source.key.0.clone(), file.clone());
        Ok(file)
    }
}
pub(super) fn changed() -> IoError {
    IoError {
        code: IoErrorCode::VersionUnavailable,
        message: "requested asset version unavailable".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reel_core::identity::AssetKey;
    use reel_package::resource_target::ResourceTarget;
    use std::{
        fs,
        io::{Read, Seek, SeekFrom},
    };

    #[test]
    fn fixed_target_selection_opens_without_reading_content_and_survives_eviction() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        fs::create_dir_all(root.join("bg")).unwrap();
        fs::create_dir_all(root.join("@vita/bg")).unwrap();
        fs::create_dir_all(root.join("@other")).unwrap();
        fs::write(root.join("bg/room.bin"), b"common").unwrap();
        fs::write(root.join("@vita/bg/room.bin"), b"target").unwrap();
        fs::write(root.join("@vita/only.bin"), b"target only").unwrap();
        fs::write(root.join("@other/secret.bin"), b"excluded").unwrap();
        fs::File::create(root.join("large.bin"))
            .unwrap()
            .set_len(8 << 20)
            .unwrap();
        let mount = |name| {
            let target = ResourceTarget::parse(name).unwrap();
            Files::new(target.directory(root.to_owned()), 1)
        };
        let files = mount("vita");
        let source = |key: &str| AssetSource {
            key: AssetKey(key.into()),
            version: None,
        };
        let large = files.open(&source("large.bin")).unwrap();
        assert_eq!(large.length, 8 << 20);
        assert_eq!(
            large.file.lock().unwrap().stream_position().unwrap(),
            0,
            "describe reads no payload"
        );
        let read = |files: &Files, key: &str| {
            let opened = files.open(&source(key))?;
            let mut file = opened.file.lock().unwrap();
            assert_eq!(file.stream_position().map_err(io_error)?, 0);
            file.seek(SeekFrom::Start(0)).map_err(io_error)?;
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).map_err(io_error)?;
            Ok::<_, IoError>((bytes, opened.version))
        };
        let (room, identity) = read(&files, "bg/room.bin").unwrap();
        assert_eq!(room, b"target");
        assert_eq!(read(&files, "only.bin").unwrap().0, b"target only");
        assert_eq!(read(&files, "bg/room.bin").unwrap(), (room, identity));
        assert_eq!(
            read(&files, "secret.bin").unwrap_err().code,
            IoErrorCode::NotFound
        );
        assert_eq!(
            read(&files, "@other/secret.bin").unwrap_err().code,
            IoErrorCode::NotFound
        );
        drop(files);
        let common = mount("windows");
        let (room, common_identity) = read(&common, "bg/room.bin").unwrap();
        assert_eq!(room, b"common");
        assert_ne!(identity, common_identity);
        fs::create_dir_all(root.join("@desktop/bg")).unwrap();
        fs::write(root.join("@desktop/bg/room.bin"), b"shared").unwrap();
        common.open(&source("large.bin")).unwrap(); // evict the room descriptor
        assert_eq!(read(&common, "bg/room.bin").unwrap().0, b"common");
        drop(common);
        let reopened = mount("windows");
        assert_eq!(read(&reopened, "bg/room.bin").unwrap().0, b"shared");
        drop(reopened);
        directory.close().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn directory_io_rejects_file_and_directory_symlinks() {
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("game");
        let outside = directory.path().join("outside");
        fs::create_dir_all(root.join("bg")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.bin"), b"secret").unwrap();
        symlink(outside.join("secret.bin"), root.join("bg/link.bin")).unwrap();
        symlink(&outside, root.join("ext")).unwrap();

        let target = ResourceTarget::parse("linux").unwrap();
        let files = Files::new(target.directory(root), 4);
        let source = |key: &str| AssetSource {
            key: AssetKey(key.into()),
            version: None,
        };
        assert_eq!(
            files.open(&source("bg/link.bin")).err().unwrap().code,
            IoErrorCode::StorageFailure
        );
        assert_eq!(
            files.open(&source("ext/secret.bin")).err().unwrap().code,
            IoErrorCode::StorageFailure
        );
    }
}
