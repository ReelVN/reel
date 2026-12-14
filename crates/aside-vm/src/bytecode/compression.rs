//! Shared zlib streaming and accounting for debug sources and execution pages.
use super::{Error, ErrorKind};
use miniz_oxide::deflate::core::{
    CompressorOxide, TDEFLFlush, TDEFLStatus, compress_to_output, create_comp_flags_from_zip_params,
};

// The pinned miniz compressor's Huffman, output, dictionary and hash buffers
// together fit 256 KiB beyond its inline state. wasm32 boxes one extra 64 KiB
// code buffer. The allocator regression checks this workspace bound.
pub(super) const COMPRESSION_SCRATCH: usize = size_of::<CompressorOxide>()
    + 256 * 1024
    + if cfg!(target_arch = "wasm32") {
        64 * 1024
    } else {
        0
    };

pub(super) fn compressor(level: i32) -> CompressorOxide {
    CompressorOxide::new(create_comp_flags_from_zip_params(level, 15, 0))
}

pub(super) fn compress(
    compressor: &mut CompressorOxide,
    source: &[u8],
    mut write: impl FnMut(&[u8]) -> Result<(), Error>,
) -> Result<usize, Error> {
    let mut error = None;
    let mut len = 0usize;
    let (status, consumed) = compress_to_output(compressor, source, TDEFLFlush::Finish, |part| {
        match write(part) {
            Ok(()) => {
                len += part.len();
                true
            }
            Err(e) => {
                error = Some(e);
                false
            }
        }
    });
    if let Some(error) = error {
        return Err(error);
    }
    if status != TDEFLStatus::Done || consumed != source.len() {
        return Err(Error::new(
            ErrorKind::Encoding,
            "bytecode compression failed",
        ));
    }
    Ok(len)
}
