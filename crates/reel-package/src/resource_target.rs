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
        const CHECK_COMMON: bool = cfg!(any(windows, target_os = "macos"));
        match self.find(logical, CHECK_COMMON)? {
            Some(path) => Ok(path),
            None if CHECK_COMMON => Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("resource not found: {logical}"),
            )),
            None => Ok(self.root.join(logical)),
        }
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
    let path = directory.join(logical);
    match fs::metadata(&path) {
        Ok(metadata) if accept(&metadata) => {}
        Ok(_) => return Ok(None),
        Err(error) if missing_path(&error) => return Ok(None),
        Err(error) => return Err(error),
    }
    // Windows can open case aliases and short file names. The normalized handle
    // path returns the file's stored names without walking its ancestor directories.
    #[cfg(windows)]
    if !path.canonicalize()?.ends_with(logical) {
        return Ok(None);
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
            if entry?.file_name() == name {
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
}
