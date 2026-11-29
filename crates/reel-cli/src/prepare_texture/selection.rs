//! Require a useful archive saving before paying for a decoded image cache.
use super::*;
use reel_package::archive::{ArchiveKind, ArchiveWriter};
use std::io::{self, Read, Seek, SeekFrom, Write};

pub(crate) fn select_cached_codec(
    linear: &image::Rgba32FImage,
    descriptor: TextureDescriptor,
    payload: Vec<u8>,
    options: Options,
    allow_lossy_palette: bool,
) -> Result<(TextureDescriptor, Vec<u8>), String> {
    debug_assert_eq!(descriptor.format, TextureFormat::YCoCgBc3Rgb);
    let fallback = encode_fallback(linear, descriptor.layout, options, allow_lossy_palette)?;
    if validate_target_extent(descriptor, options.gxm_layout).is_err() {
        return Ok(fallback);
    }
    let cached_bytes = archive_bytes(descriptor, &payload)?;
    let fallback_bytes = archive_bytes(fallback.0, &fallback.1)?;
    // YCoCg needs an upload decode and four resident bytes per texel. Small
    // file savings do not justify those costs over ordinary GPU-ready storage.
    let saving = fallback_bytes.saturating_sub(cached_bytes);
    if saving >= 16 << 10 && u128::from(cached_bytes) * 100 <= u128::from(fallback_bytes) * 85 {
        Ok((descriptor, payload))
    } else {
        Ok(fallback)
    }
}

fn archive_bytes(descriptor: TextureDescriptor, payload: &[u8]) -> Result<u64, String> {
    let header = TextureHeader::new(descriptor, payload.len() as u64)
        .map_err(|error| error.to_string())?
        .encode();
    let mut input = header.as_slice().chain(payload);
    let mut archive = ArchiveWriter::new(CountingOutput::default(), ArchiveKind::Resources)
        .map_err(|error| error.to_string())?;
    archive
        .add("image.reel-texture", &mut input)
        .map_err(|error| error.to_string())?;
    archive
        .finish()
        .map(|output| output.length)
        .map_err(|error| error.to_string())
}

// The release writer seeks back to patch its envelope. Retain the furthest
// written extent without allocating a second archive-sized buffer.
#[derive(Default)]
struct CountingOutput {
    position: u64,
    length: u64,
}

impl Write for CountingOutput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.position = self
            .position
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| io::Error::other("archive size overflow"))?;
        self.length = self.length.max(self.position);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for CountingOutput {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let position = match from {
            SeekFrom::Start(position) => Some(position),
            SeekFrom::Current(offset) => self.position.checked_add_signed(offset),
            SeekFrom::End(offset) => self.length.checked_add_signed(offset),
        };
        self.position = position.ok_or_else(|| io::Error::other("invalid archive seek"))?;
        Ok(self.position)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn archive_measurement_includes_blocks_and_seek_backpatching() {
        let descriptor = TextureDescriptor {
            format: TextureFormat::SrgbRgb8,
            storage_layout: Default::default(),
            mip_count: 1,
            source_encoding: ColorEncoding::Srgb,
            layout: TextureLayout::identity([256, 128]),
        };
        for random in [false, true] {
            let mut state = 12345u32;
            let payload: Vec<u8> = (0..descriptor.byte_len().unwrap())
                .map(|_| {
                    state ^= state << 13;
                    state ^= state >> 17;
                    state ^= state << 5;
                    if random { state as u8 } else { 13 }
                })
                .collect();
            let header = TextureHeader::new(descriptor, payload.len() as u64)
                .unwrap()
                .encode();
            let mut input = header.as_slice().chain(payload.as_slice());
            let mut archive =
                ArchiveWriter::new(Cursor::new(Vec::new()), ArchiveKind::Resources).unwrap();
            archive.add("image.reel-texture", &mut input).unwrap();
            assert_eq!(
                archive_bytes(descriptor, &payload).unwrap(),
                archive.finish().unwrap().into_inner().len() as u64
            );
        }
    }
}
