//! Author-side inventories for conversion and distribution.
use reel_package::{
    distribution::relative_path,
    resource_target::{ResourceTarget, validate_logical_path},
};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

fn visit_files(
    root: &Path,
    skip_overlays: bool,
    mut visit: impl FnMut(String, PathBuf) -> io::Result<()>,
) -> io::Result<()> {
    let entries = walkdir::WalkDir::new(root).min_depth(usize::from(!skip_overlays));
    for entry in entries.into_iter().filter_entry(|entry| {
        !(skip_overlays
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
        let key = file
            .strip_prefix(root)
            .expect("walked file under the resource root")
            .to_str()
            .ok_or_else(|| io::Error::other("resource path must be UTF-8"))?
            .replace('\\', "/");
        visit(key, file)?;
    }
    Ok(())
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
    visit_files(root, true, &mut select)?;
    for name in target.overlays().rev() {
        let overlay = root.join(format!("@{name}"));
        match fs::metadata(&overlay) {
            Ok(metadata) if metadata.is_dir() => visit_files(&overlay, false, &mut select)?,
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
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
        visit_files(root, false, add)
    }
}
