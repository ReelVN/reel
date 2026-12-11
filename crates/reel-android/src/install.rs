//! Install packaged assets as seekable files, publishing only complete directories.
use std::{
    collections::BTreeSet,
    ffi::CString,
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Mutex,
};

const REQUIRED: [&str; 3] = ["game.asb", "game.rtp", "resources.rpk"];

fn version_id(bytes: &[u8]) -> bool {
    bytes.len() == 64 && bytes.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(super) fn install<R: Read>(
    cache: &Path,
    id: &[u8; 64],
    files: impl Iterator<Item = CString>,
    open: impl Fn(&str) -> io::Result<(u64, R)>,
) -> io::Result<PathBuf> {
    if !version_id(id) {
        return Err(io::Error::other("invalid reel.id"));
    }
    let root = cache.join(str::from_utf8(id).map_err(io::Error::other)?);
    let mut names = BTreeSet::new();
    for file in files {
        let name = file.into_string().map_err(io::Error::other)?;
        if !names.insert(name) {
            return Err(io::Error::other("duplicate game asset"));
        }
    }
    for required in REQUIRED {
        if !names.contains(required) {
            return Err(io::Error::other(format!("missing game asset {required}")));
        }
    }
    // The exporter writes only these three files and contiguous numbered
    // volumes starting at two. Validate the whole set before joining any path.
    for volume in 2..=names.len() - 2 {
        let expected = format!("resources-{volume:03}.rpk");
        if !names.contains(&expected) {
            return Err(io::Error::other(format!(
                "unexpected game asset or missing {expected}"
            )));
        }
    }

    // An activity can be recreated while its previous loader is still running.
    // Serialize only worker threads, never the Android event thread.
    static INSTALL: Mutex<()> = Mutex::new(());
    let _install = INSTALL.lock().unwrap_or_else(|poison| poison.into_inner());
    if root.is_dir() && names.iter().all(|name| root.join(name).is_file()) {
        return Ok(root);
    }

    fs::create_dir_all(cache)?;
    // A killed install can leave this directory, never the published version.
    let staging = cache.join(".installing");
    if staging.try_exists()? {
        fs::remove_dir_all(&staging)?;
    }
    fs::create_dir(&staging)?;
    let publish = || {
        for name in &names {
            let (length, input) = open(name)?;
            let mut output = File::create_new(staging.join(name))?;
            if io::copy(&mut input.take(length), &mut output)? != length {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("truncated {name}"),
                ));
            }
            output.sync_all()?;
        }
        if root.try_exists()? {
            fs::remove_dir_all(&root)?;
        }
        fs::rename(&staging, &root)
    };
    if let Err(error) = publish() {
        let _ = fs::remove_dir_all(staging);
        return Err(error);
    }
    // Only remove our own version directories. Save data is a sibling of the cache.
    for entry in fs::read_dir(cache)?.flatten() {
        if version_id(entry.file_name().as_encoded_bytes()) && entry.path() != root {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
    Ok(root)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files() -> impl Iterator<Item = CString> {
        REQUIRED
            .into_iter()
            .chain(["resources-002.rpk"])
            .map(|name| CString::new(name).unwrap())
    }

    #[test]
    fn install_reuses_complete_versions_and_retries_interrupted_updates_without_losing_saves() {
        let data = tempfile::tempdir().unwrap();
        let cache = data.path().join("reel");
        let saves = data.path().join("saves");
        fs::create_dir(&saves).unwrap();
        fs::write(saves.join("slot"), b"save").unwrap();
        let first = [b'a'; 64];
        let next = [b'b'; 64];
        let old = install(&cache, &first, files(), |_| Ok((3, b"old".as_slice()))).unwrap();
        assert_eq!(
            install::<&[u8]>(&cache, &first, files(), |_| panic!("cache miss")).unwrap(),
            old
        );

        let error = install(&cache, &next, files(), |_| Ok((5, b"new".as_slice()))).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(fs::read(old.join("game.asb")).unwrap(), b"old");
        let staging = cache.join(".installing");
        assert!(!staging.exists());
        fs::create_dir(&staging).unwrap();
        fs::write(staging.join("game.asb"), b"partial").unwrap();
        let new = install(&cache, &next, files(), |_| Ok((3, b"new".as_slice()))).unwrap();
        assert_eq!(fs::read(new.join("resources-002.rpk")).unwrap(), b"new");
        assert!(!old.exists());
        assert_eq!(fs::read(saves.join("slot")).unwrap(), b"save");
    }

    #[test]
    fn invalid_version_or_asset_set_is_rejected_before_opening_files() {
        let data = tempfile::tempdir().unwrap();
        let cache = data.path().join("reel");
        let id = [b'1'; 64];
        let unopened = |_: &str| -> io::Result<(u64, &[u8])> { panic!("opened unvalidated asset") };
        assert!(install(&cache, &[b'F'; 64], files(), unopened).is_err());
        assert!(install(&cache, &id, files().skip(1), unopened).is_err());
        for extra in [
            "../saves",
            "game.asb",
            "resources-004.rpk",
            "resources-03.rpk",
        ] {
            let names = files().chain([CString::new(extra).unwrap()]);
            assert!(install(&cache, &id, names, unopened).is_err());
        }
        assert!(!cache.exists());
    }
}
