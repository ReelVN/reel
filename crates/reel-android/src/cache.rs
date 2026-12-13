//! Reclaim the extracted package copies left by pre-direct-read players.
use std::{fs, path::Path};

pub(super) fn retire(private: &Path) {
    let cache = private.join("reel");
    let Ok(entries) = fs::read_dir(&cache) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let bytes = name.as_encoded_bytes();
        let revision =
            bytes.len() == 64 && bytes.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        if revision || name == ".installing" {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
    let _ = fs::remove_dir(cache);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upgrade_reclaims_only_extracted_games() {
        let dir = tempfile::tempdir().unwrap();
        let private = dir.path();
        let cache = private.join("reel");
        let previous = cache.join("a".repeat(64));
        for path in [
            &previous,
            &cache.join(".installing"),
            &cache.join("other"),
            &private.join("saves"),
        ] {
            fs::create_dir_all(path).unwrap();
            fs::write(path.join("data"), b"keep").unwrap();
        }
        retire(private);
        assert!(!previous.exists());
        assert!(!cache.join(".installing").exists());
        assert_eq!(fs::read(cache.join("other/data")).unwrap(), b"keep");
        assert_eq!(fs::read(private.join("saves/data")).unwrap(), b"keep");
    }
}
