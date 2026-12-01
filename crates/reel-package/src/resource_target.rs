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
pub struct ResourceDirectory {
    root: PathBuf,
    target: ResourceTarget,
    overlays: OnceLock<Vec<PathBuf>>,
}

impl ResourceDirectory {
    /// Select a logical asset using this session's exact, shared and common roots.
    pub fn resolve(&self, logical: &str) -> io::Result<PathBuf> {
        let overlays = self.overlays.get_or_init(|| {
            self.target
                .overlay_paths(&self.root)
                .filter(|path| {
                    match fs::metadata(path) {
                        Ok(metadata) => metadata.is_dir(),
                        // Keep other failures so resolution reports the underlying IO error.
                        Err(error) => !missing_path(&error),
                    }
                })
                .collect()
        });
        validate_logical_path(logical)?;
        for overlay in overlays {
            let variant = overlay.join(logical);
            match fs::metadata(&variant) {
                Ok(metadata) if metadata.is_file() => return Ok(variant),
                Ok(_) => {}
                Err(error) if missing_path(&error) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(self.root.join(logical))
    }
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
        self.as_str() != "vita"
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

    fn overlay_paths<'a>(&'a self, root: &'a Path) -> impl Iterator<Item = PathBuf> + 'a {
        self.overlays().map(|name| root.join(format!("@{name}")))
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
