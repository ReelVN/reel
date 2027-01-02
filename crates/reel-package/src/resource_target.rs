//! Select source resources by logical path before development reads or export.
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::OnceLock,
};

/// A source-resource variant name, independent of the executable's build target.
/// Names start with a lowercase ASCII letter and continue with lowercase ASCII
/// letters, digits, underscores or hyphens. The default is the host OS name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceTarget(String);

/// A fixed source directory for one playback session. The first resolution
/// discovers which target overlays exist without enumerating their contents.
#[derive(Debug)]
pub struct ResourceDirectory {
    root: PathBuf,
    target: ResourceTarget,
    overlays: OnceLock<Vec<PathBuf>>,
}

impl ResourceDirectory {
    /// Base directory shared by the target-specific overlays.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Select a logical asset using this session's exact, shared and common roots.
    pub fn resolve(&self, logical: &str) -> io::Result<PathBuf> {
        self.find(logical, true)?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("resource not found: {logical}"),
            )
        })
    }

    /// Find an existing regular file with the exact logical spelling.
    pub fn find_file(&self, logical: &str) -> io::Result<Option<PathBuf>> {
        self.find(logical, true)
    }

    fn find(&self, logical: &str, include_common: bool) -> io::Result<Option<PathBuf>> {
        validate_logical_path(logical)?;
        let overlays = if let Some(overlays) = self.overlays.get() {
            overlays
        } else {
            let overlays = self.target.overlay_directories(&self.root)?;
            self.overlays.get_or_init(|| overlays)
        };
        for directory in overlays.iter().chain(include_common.then_some(&self.root)) {
            if let Some(path) = exact_entry(directory, logical, fs::Metadata::is_file)? {
                return Ok(Some(path));
            }
        }
        Ok(None)
    }
}

fn exact_entry(
    directory: &Path,
    logical: &str,
    accept: impl FnOnce(&fs::Metadata) -> bool,
) -> io::Result<Option<PathBuf>> {
    let mut path = directory.to_path_buf();
    let mut final_metadata = None;
    for component in logical.split('/') {
        path.push(component);
        #[cfg(target_os = "vita")]
        let metadata = fs::metadata(&path);
        #[cfg(not(target_os = "vita"))]
        let metadata = fs::symlink_metadata(&path);
        match metadata {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("resource path must not contain symlinks: {}", path.display()),
                ));
            }
            Ok(metadata) => final_metadata = Some(metadata),
            Err(error) if missing_path(&error) => return Ok(None),
            Err(error) => return Err(error),
        }
    }
    let Some(metadata) = final_metadata else {
        return Ok(None);
    };
    if !accept(&metadata) {
        return Ok(None);
    }
    // Windows can open case aliases and short file names. The normalized handle
    // path returns the file's stored names without walking its ancestor directories.
    #[cfg(windows)]
    {
        let canonical_root = directory.canonicalize()?;
        let canonical_path = path.canonicalize()?;
        if !canonical_path.starts_with(&canonical_root) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("resource path escapes root: {}", path.display()),
            ));
        }
        if !canonical_path.ends_with(logical) {
            return Ok(None);
        }
    }
    #[cfg(target_os = "macos")]
    if !exact_components(directory, logical)? {
        return Ok(None);
    }
    Ok(Some(path))
}

#[cfg(target_os = "macos")]
fn exact_components(directory: &Path, logical: &str) -> io::Result<bool> {
    let mut parent = directory.to_path_buf();
    for name in logical.split('/') {
        let mut found = false;
        for entry in fs::read_dir(&parent)? {
            let entry = entry?;
            if entry.file_name() == name {
                if entry.file_type()?.is_symlink() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "resource path must not contain symlinks: {}",
                            entry.path().display()
                        ),
                    ));
                }
                found = true;
                break;
            }
        }
        if !found {
            return Ok(false);
        }
        parent.push(name);
    }
    Ok(true)
}

impl ResourceTarget {
    /// Validate a target name used by a top-level `@NAME` resource directory.
    pub fn parse(name: &str) -> io::Result<Self> {
        if !name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
            || !name.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
            })
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "resource target must start with a lowercase ASCII letter and contain only lowercase ASCII letters, digits, '_' or '-'",
            ));
        }
        Ok(Self(name.into()))
    }

    /// Return the validated variant name without the directory's `@` prefix.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether this resource variant uses the desktop runtime's export contracts.
    pub fn is_desktop(&self) -> bool {
        !matches!(self.as_str(), "vita" | "web" | "android")
    }

    /// Source overlays and conversion rule names in descending precedence.
    pub fn overlays(&self) -> impl DoubleEndedIterator<Item = &str> {
        let shared = match self.as_str() {
            "windows" | "linux" | "macos" => Some("desktop"),
            _ => None,
        };
        std::iter::once(self.as_str()).chain(shared)
    }

    /// Bind a resource root for repeated lookups. File IO starts on first use.
    pub fn directory(self, root: PathBuf) -> ResourceDirectory {
        ResourceDirectory {
            root,
            target: self,
            overlays: OnceLock::new(),
        }
    }

    /// Find directories to browse for a case-sensitive logical folder, in
    /// overlay precedence order. An empty folder selects the resource roots.
    pub fn source_directories(&self, root: &Path, folder: &str) -> io::Result<Vec<PathBuf>> {
        if !folder.is_empty() {
            validate_logical_path(folder)?;
            if folder.starts_with('@') {
                return Ok(Vec::new());
            }
        }
        let mut directories = self.overlay_directories(root)?;
        directories.push(root.to_owned());
        if folder.is_empty() {
            return Ok(directories);
        }
        let mut matches = Vec::new();
        for directory in directories {
            if let Some(path) = exact_entry(&directory, folder, fs::Metadata::is_dir)? {
                matches.push(path);
            }
        }
        Ok(matches)
    }

    /// Existing real overlay directories in descending precedence.
    pub fn overlay_directories(&self, root: &Path) -> io::Result<Vec<PathBuf>> {
        let mut directories = Vec::new();
        for name in self.overlays() {
            let path = root.join(format!("@{name}"));
            #[cfg(target_os = "vita")]
            let metadata = fs::metadata(&path);
            #[cfg(not(target_os = "vita"))]
            let metadata = fs::symlink_metadata(&path);
            match metadata {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "resource overlay must be a real directory: {}",
                            path.display()
                        ),
                    ));
                }
                Ok(metadata) if metadata.is_dir() => directories.push(path),
                Ok(_) => {}
                Err(error) if missing_path(&error) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(directories)
    }
}

impl Default for ResourceTarget {
    fn default() -> Self {
        Self(std::env::consts::OS.into())
    }
}

fn missing_path(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

/// Validate a logical source key before resolving or packaging selected resources.
/// Top-level `@NAME/` directories are outside the logical namespace and return
/// `NotFound`.
pub fn validate_logical_path(logical: &str) -> io::Result<()> {
    crate::archive::validate_path(logical)?;
    if logical
        .split_once('/')
        .is_some_and(|(first, _)| first.starts_with('@'))
    {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "resource target directories are outside the logical resource namespace: {logical:?}"
            ),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_names_are_portable_and_default_to_the_host_os() {
        assert_eq!(ResourceTarget::default().as_str(), std::env::consts::OS);
        for target in ["vita", "windows", "linux", "macos", "device_2-arm"] {
            assert_eq!(ResourceTarget::parse(target).unwrap().as_str(), target);
        }
        for target in [
            "",
            "Vita",
            "@vita",
            "../vita",
            "vita/foo",
            "vita\\foo",
            "vita.1",
            "设备",
            "1vita",
        ] {
            assert!(ResourceTarget::parse(target).is_err(), "{target}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn resolve_and_source_directories_reject_file_directory_and_overlay_symlinks() {
        use std::os::unix::fs::symlink;
        use std::sync::atomic::{AtomicU64, Ordering};

        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let base = std::env::temp_dir().join(format!(
            "reel-resource-target-symlink-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("game");
        let outside = base.join("outside");
        fs::create_dir_all(root.join("bg")).unwrap();
        fs::create_dir_all(root.join("@linux/bg")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.bin"), b"secret").unwrap();
        fs::write(root.join("bg/common.bin"), b"common").unwrap();

        // File symlink in common root.
        symlink(outside.join("secret.bin"), root.join("bg/linked.bin")).unwrap();
        // Directory symlink in common root.
        symlink(&outside, root.join("linked_dir")).unwrap();
        // File symlink in overlay shadowing a valid common-root file must return InvalidData.
        symlink(outside.join("secret.bin"), root.join("@linux/bg/common.bin")).unwrap();

        let dir = ResourceTarget::parse("linux").unwrap().directory(root.clone());
        assert_eq!(
            dir.resolve("bg/linked.bin").unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            dir.resolve("linked_dir/secret.bin").unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            dir.resolve("bg/common.bin").unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            dir.resolve("bg/missing.bin").unwrap_err().kind(),
            io::ErrorKind::NotFound
        );

        let target = ResourceTarget::parse("linux").unwrap();
        assert_eq!(
            target
                .source_directories(&root, "linked_dir")
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );

        let _ = fs::remove_dir_all(&base);
    }
}
