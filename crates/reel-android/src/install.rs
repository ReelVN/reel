//! Install packaged assets as seekable files, publishing only complete directories.
use std::{
    ffi::CString,
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
};

const REQUIRED: [&str; 3] = ["game.asb", "game.rtp", "resources.rpk"];

fn version_id(bytes: &[u8]) -> bool {
    bytes.len() == 64 && bytes.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn package_file(name: &str) -> bool {
    REQUIRED.contains(&name)
        || name
            .strip_prefix("resources-")
            .and_then(|tail| tail.strip_suffix(".rpk"))
            .is_some_and(|number| number.len() >= 3 && number.bytes().all(|b| b.is_ascii_digit()))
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
    let root = cache.join(str::from_utf8(id).unwrap());
    let mut names = Vec::new();
    for file in files {
        let name = file.into_string().map_err(io::Error::other)?;
        if !package_file(&name) {
            return Err(io::Error::other(format!("invalid game asset {name:?}")));
        }
        names.push(name);
    }
    for required in REQUIRED {
        if !names.iter().any(|name| name == required) {
            return Err(io::Error::other(format!("missing game asset {required}")));
        }
    }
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
