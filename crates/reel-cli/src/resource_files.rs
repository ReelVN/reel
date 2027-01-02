//! Author-side inventories for conversion and distribution.
use aside_compiler::{Diagnostic, editor::EditorModule, lowering::BranchSelection};
use reel_engine::aside::source::resource_literals;
use reel_package::{
    distribution::relative_path,
    resource_target::{ResourceDirectory, ResourceTarget, validate_logical_path},
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs, io,
    path::{Path, PathBuf},
};

pub(crate) fn literal_warnings(
    module: EditorModule<'_>,
    selected: &BranchSelection,
    target: &ResourceTarget,
    resources: &ResourceDirectory,
    checked: &mut HashMap<String, bool>,
) -> Vec<Diagnostic> {
    resource_literals(module, Some(selected))
        .filter_map(|literal| {
            if literal.path.is_empty() {
                return None;
            }
            let logical = literal
                .path
                .strip_prefix("resources/")
                .unwrap_or(&literal.path);
            let missing = if let Some(&missing) = checked.get(logical) {
                missing
            } else {
                let missing = match resources.find_file(logical) {
                    Ok(file) => file.is_none(),
                    Err(error) => matches!(
                        error.kind(),
                        io::ErrorKind::NotFound
                            | io::ErrorKind::NotADirectory
                            | io::ErrorKind::InvalidInput
                    ),
                };
                if checked.len() < 4096 {
                    checked.insert(logical.to_owned(), missing);
                }
                missing
            };
            missing.then(|| literal.missing(target.as_str()))
        })
        .collect()
}

/// Browse only the typed directory in the effective source roots. Completion
/// encodes the folder prefix as part of the logical resource path.
pub(crate) fn complete_path(root: &Path, target: &ResourceTarget, prefix: &str) -> Vec<String> {
    let (folder, name) = prefix.rsplit_once('/').unwrap_or(("", prefix));
    if prefix.starts_with('/') {
        return Vec::new();
    }
    let Ok(directories) = target.source_directories(root, folder) else {
        return Vec::new();
    };
    let mut matches = BTreeSet::new();
    for directory in directories {
        let Ok(entries) = fs::read_dir(directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(filename) = entry.file_name().into_string() else {
                continue;
            };
            if !filename.starts_with(name) {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if !(kind.is_file() || kind.is_dir())
                || (kind.is_dir() && folder.is_empty() && filename.starts_with('@'))
            {
                continue;
            }
            let path = if folder.is_empty() {
                filename
            } else {
                format!("{folder}/{filename}")
            };
            if validate_logical_path(&path).is_err() {
                continue;
            }
            matches.insert(if kind.is_dir() {
                format!("{path}/")
            } else {
                path
            });
            if matches.len() > 100 {
                matches.pop_last();
            }
        }
    }
    matches.into_iter().collect()
}

fn visit_files(
    root: &Path,
    skip_overlays: bool,
    include: impl Fn(&walkdir::DirEntry) -> bool,
    mut visit: impl FnMut(String, PathBuf) -> io::Result<()>,
) -> io::Result<()> {
    let entries = walkdir::WalkDir::new(root).min_depth(usize::from(!skip_overlays));
    for entry in entries.into_iter().filter_entry(|entry| {
        include(entry)
            && !(skip_overlays
                && entry.depth() == 1
                && entry.file_type().is_dir()
                && entry.file_name().as_encoded_bytes().starts_with(b"@"))
    }) {
        let entry = entry?;
        if entry.file_type().is_dir() {
            continue;
        }
        if entry.depth() == 0 {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                format!("resource scan requires a directory: {}", root.display()),
            ));
        }
        if !entry.file_type().is_file() {
            return Err(io::Error::other(format!(
                "resource scan requires regular files: {}",
                entry.path().display()
            )));
        }
        let file = entry.into_path();
        let key = logical_name(root, &file)
            .ok_or_else(|| io::Error::other("resource path must be UTF-8"))?;
        visit(key, file)?;
    }
    Ok(())
}

fn logical_name(root: &Path, file: &Path) -> Option<String> {
    Some(
        file.strip_prefix(root)
            .expect("walked file under the resource root")
            .to_str()?
            .replace('\\', "/"),
    )
}

/// Select common files and then replace exact matches with higher-priority
/// target variants. The inventory contains logical paths, never payload data.
pub(crate) fn selected(
    root: &Path,
    target: &ResourceTarget,
) -> io::Result<BTreeMap<String, PathBuf>> {
    let mut files = BTreeMap::new();
    let mut select = |key: String, file| {
        validate_logical_path(&key).map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => io::Error::new(io::ErrorKind::InvalidData, error),
            _ => error,
        })?;
        files.insert(key, file);
        Ok(())
    };
    visit_files(root, true, |_| true, &mut select)?;
    for overlay in target.overlay_directories(root)?.into_iter().rev() {
        visit_files(&overlay, false, |_| true, &mut select)?;
    }
    Ok(files)
}

/// Merge a raw or target-selected directory into an export mount. Files from
/// different mounts may never claim the same final logical key.
pub(crate) fn mount(
    root: &Path,
    prefix: &str,
    target: Option<&ResourceTarget>,
    files: &mut BTreeMap<String, PathBuf>,
) -> io::Result<()> {
    let mut add = |key: String, file| {
        let name = if prefix == "." {
            key
        } else {
            format!("{prefix}/{key}")
        };
        relative_path(&name)?;
        if files.insert(name.clone(), file).is_some() {
            return Err(io::Error::other(format!(
                "duplicate exported resource: {name}"
            )));
        }
        Ok(())
    };
    if let Some(target) = target {
        for (name, file) in selected(root, target)? {
            add(name, file)?;
        }
        Ok(())
    } else {
        visit_files(root, false, |_| true, add)
    }
}
