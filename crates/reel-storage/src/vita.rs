//! Native Vita rename needs a vacant destination. A replacement temporarily
//! parks the old file next to its slot. The new name is the commit point.
use super::Published;
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicU32, Ordering},
    },
};

static COMMIT: Mutex<()> = Mutex::new(());

fn lock_commit() -> io::Result<MutexGuard<'static, ()>> {
    COMMIT
        .lock()
        .map_err(|_| io::Error::other("storage commit poisoned"))
}

#[cfg(target_os = "vita")]
use vita_native::app::fs::{File, rename_no_replace};
#[cfg(not(target_os = "vita"))]
use std::fs::File;

#[cfg(not(target_os = "vita"))]
fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    fs::hard_link(from, to)?;
    fs::remove_file(from)
}

// Called under COMMIT. After an interrupted replacement, the presence of the
// destination distinguishes a finished rename from one still to come.
fn settle(target: &Path) -> io::Result<()> {
    let old = target.with_added_extension("reel-swap");
    if old.try_exists()? {
        if target.try_exists()? {
            fs::remove_file(old)?;
        } else {
            rename_no_replace(&old, target)?;
        }
    }
    Ok(())
}

// The exclusive file and the destination live on the same volume. A failed
// write closes the file before cleanup and never enters the rename sequence.
fn create_candidate(parent: &Path) -> io::Result<(PathBuf, File)> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    loop {
        let serial = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!(".reel-stage-{}-{serial}", std::process::id()));
        match File::create_new(&path) {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
}

// A codec can flush before the gzip trailer. The native File maps flush to
// a device sync, so let BufWriter drain bytes and sync the complete file once.
struct Staging<'a>(&'a mut File);

impl Write for Staging<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn write_synced(
    mut file: File,
    fill: impl FnOnce(&mut dyn Write) -> io::Result<()>,
) -> io::Result<()> {
    let mut buffer = io::BufWriter::new(Staging(&mut file));
    fill(&mut buffer)?;
    buffer.flush()?;
    drop(buffer);
    #[cfg(target_os = "vita")]
    {
        file.sync()?;
        file.close()
    }
    #[cfg(not(target_os = "vita"))]
    file.sync_all()
}

pub(super) fn publish(
    target: &Path,
    overwrite: bool,
    fill: impl FnOnce(&mut dyn Write) -> io::Result<()>,
) -> io::Result<Published> {
    let parent = target.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "storage target needs a filename",
        )
    })?;
    let (candidate, file) = create_candidate(parent)?;
    let result = (|| {
        write_synced(file, fill)?;
        let _commit = lock_commit()?;
        settle(target)?;
        let cleanup = if overwrite && target.try_exists()? {
            let old = target.with_added_extension("reel-swap");
            rename_no_replace(target, &old)?;
            if let Err(error) = rename_no_replace(&candidate, target) {
                rename_no_replace(&old, target)?;
                return Err(error);
            }
            fs::remove_file(old).err()
        } else {
            rename_no_replace(&candidate, target)?;
            None
        };
        Ok(Published {
            cleanup_warning: cleanup.map(|e| format!("published file cleanup: {e}")),
        })
    })();
    if result.is_err() {
        let _ = fs::remove_file(candidate);
    }
    result
}

pub(super) fn open(target: &Path) -> io::Result<fs::File> {
    let _commit = lock_commit()?;
    settle(target)?;
    fs::File::open(target)
}

pub(super) fn remove(target: &Path) -> io::Result<Published> {
    let _commit = lock_commit()?;
    settle(target)?;
    fs::remove_file(target)?;
    Ok(Published {
        cleanup_warning: None,
    })
}

pub(super) fn entries<F>(
    directory: &Path,
    select: F,
) -> io::Result<impl Iterator<Item = io::Result<(PathBuf, fs::File)>> + use<F>>
where
    F: Fn(&Path) -> bool,
{
    // Missing directories otherwise surface as ENOTDIR in Vita newlib.
    fs::metadata(directory)?;
    let _commit = lock_commit()?;
    let mut files = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let path = entry.path();
        if path.extension().is_some_and(|x| x == "reel-swap") {
            let target = path.with_extension("");
            if !target.try_exists()? {
                files.push(target);
            }
        } else {
            files.push(path);
        }
    }
    Ok(files
        .into_iter()
        .filter(move |path| select(path))
        .map(|path| open(&path).map(|file| (path, file))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn replace_and_resume_expose_one_complete_slot() {
        let dir = tempfile::tempdir().unwrap();
        let slot = dir.path().join("auto.save");
        let old = slot.with_added_extension("reel-swap");
        publish(&slot, false, |out| out.write_all(b"first")).unwrap();
        let mut reader = open(&slot).unwrap();
        assert!(
            publish(&slot, true, |out| {
                out.write_all(b"incomplete")?;
                Err(io::Error::other("interrupted write"))
            })
            .is_err()
        );
        rename_no_replace(&slot, &old).unwrap();
        let list = entries(dir.path(), |p| p.extension().is_some_and(|s| s == "save"))
            .unwrap()
            .collect::<io::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].0, slot);
        assert_eq!(fs::read(&slot).unwrap(), b"first");
        publish(&slot, true, |out| out.write_all(b"second")).unwrap();
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"first");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        fs::write(&old, b"first").unwrap();
        remove(&slot).unwrap();
        assert_eq!(open(&slot).unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
