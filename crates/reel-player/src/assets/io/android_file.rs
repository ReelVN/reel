//! APK entries and user-selected documents share the archive reader. Android
//! can duplicate an APK descriptor, so each entry keeps its own logical cursor.
use std::io::{self, Read, Seek, SeekFrom};

/// A seekable range of a file owned by the Android player.
pub struct File {
    inner: std::fs::File,
    start: u64,
    length: u64,
    position: u64,
}

impl File {
    /// Borrow no state from the asset manager after taking its descriptor.
    pub fn region(inner: std::fs::File, start: u64, length: u64) -> io::Result<Self> {
        start
            .checked_add(length)
            .ok_or(io::ErrorKind::InvalidInput)?;
        Ok(Self {
            inner,
            start,
            length,
            position: 0,
        })
    }

    /// Read a standalone local document from the beginning.
    pub fn document(inner: std::fs::File) -> io::Result<Self> {
        let length = inner.metadata()?.len();
        Self::region(inner, 0, length)
    }

    pub(crate) fn open(path: impl AsRef<std::path::Path>) -> io::Result<Self> {
        Self::document(std::fs::File::open(path)?)
    }

    pub(crate) fn metadata(&self) -> io::Result<std::fs::Metadata> {
        self.inner.metadata()
    }

    #[cfg(all(test, target_os = "android"))]
    pub(super) fn seek_calls(&self) -> usize {
        0
    }
}

impl Read for File {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let remaining = self.length - self.position;
        let size = remaining.min(output.len() as u64) as usize;
        if size == 0 {
            return Ok(0);
        }
        let offset = self.start + self.position;
        #[cfg(unix)]
        let count = std::os::unix::fs::FileExt::read_at(&self.inner, &mut output[..size], offset)?;
        #[cfg(windows)]
        let count =
            std::os::windows::fs::FileExt::seek_read(&self.inner, &mut output[..size], offset)?;
        self.position += count as u64;
        Ok(count)
    }
}

impl Seek for File {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let position = match from {
            SeekFrom::Start(pos) => Some(pos),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => self.length.checked_add_signed(delta),
        };
        self.position = position
            .filter(|&pos| pos <= self.length)
            .ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.position)
    }
}
