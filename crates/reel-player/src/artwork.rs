//! Open the WebP once and retain its charged input until the worker finishes.
use reel_core::{budget::OwnedBytes, texture::ImageLayout};
use reel_ui::{
    peniko::ImageAlphaType,
    resources::{ColorEncoding, ImageDescriptor},
};
#[cfg(target_arch = "wasm32")]
mod browser;
#[cfg(target_arch = "wasm32")]
use browser::Decoder;
#[cfg(not(target_arch = "wasm32"))]
type Decoder = reel_webp::Decoder<OwnedBytes>;

/// Temporary memory available to the Vita artwork decoder.
pub const VITA_DECODE_BYTES: u64 = 12 << 20;

// The native decoder writes to the separately charged RGBA output. Allow
// one 32-bit VP8L working plane, an alpha plane, row caches and code tables.
fn native_workspace([w, h]: [u32; 2]) -> u64 {
    let width = u64::from(w);
    (512 << 10) + width * (5 * u64::from(h) + 256)
}

fn check_vita_size([w, h]: [u32; 2]) -> Result<(), String> {
    if w > 4096 || h > 4096 {
        return Err(format!(
            "stored WebP size {w}x{h} exceeds the Vita texture limit of 4096 per axis"
        ));
    }
    Ok(())
}

/// Check the stored Vita raster and encoded length before publishing an image.
/// The encoded length excludes the layout prefix.
pub fn check_vita_webp(size: [u32; 2], len: u64) -> Result<(), String> {
    check_vita_size(size)?;
    let limits = crate::assets::AssetOptions::vita();
    let input = len.saturating_add(ImageLayout::PREFIX as u64);
    let available = limits.ordinary_input_bytes();
    if input > available {
        return Err(format!(
            "WebP needs {input} input bytes on Vita, limit is {available}"
        ));
    }
    let temporary = native_workspace(size);
    if temporary > limits.decode_bytes {
        return Err(format!(
            "WebP needs {temporary} temporary bytes on Vita, limit is {}",
            limits.decode_bytes
        ));
    }
    Ok(())
}

pub(crate) struct DecodedImage {
    pub descriptor: ImageDescriptor,
    pub pixels: OwnedBytes,
}

pub(crate) struct Artwork {
    decoder: Decoder,
    pub layout: ImageLayout,
    pub input: u64,
    pub output: u64,
    pub temporary: u64,
}

pub(crate) fn output_bytes(size: [u32; 2]) -> u64 {
    u64::from(size[0]) * u64::from(size[1]) * 4
}

impl Artwork {
    pub fn open(bytes: OwnedBytes, packaged: bool) -> Result<Box<Self>, String> {
        let input = bytes.capacity() as u64;
        let len = bytes.as_slice().len();
        let mut prefix = [0; ImageLayout::PREFIX];
        let data = if packaged {
            prefix.copy_from_slice(
                bytes
                    .as_slice()
                    .get(..ImageLayout::PREFIX)
                    .ok_or("truncated WebP prefix")?,
            );
            bytes
                .into_slice(ImageLayout::PREFIX..len)
                .map_err(|e| e.reason.message)?
        } else {
            bytes
        };
        let decoder = Decoder::open(data)?;
        let size = decoder.dimensions();
        #[cfg(target_os = "vita")]
        check_vita_size(size)?;
        let layout = if packaged {
            ImageLayout::from_prefix(&prefix, size).ok_or("invalid WebP image rectangle")?
        } else {
            ImageLayout::identity(size)
        };
        let output = output_bytes(size);
        #[cfg(not(target_arch = "wasm32"))]
        let temporary = native_workspace(size);
        #[cfg(target_arch = "wasm32")]
        let temporary = decoder.workspace(input);
        Ok(Box::new(Self {
            decoder,
            layout,
            input,
            output,
            temporary,
        }))
    }

    pub fn decode(self, mut output: OwnedBytes) -> Result<DecodedImage, String> {
        let pixels = output.append_zeroed(self.output as usize);
        self.decoder.decode(pixels)?;
        Ok(DecodedImage {
            descriptor: ImageDescriptor {
                layout: self.layout,
                alpha_type: ImageAlphaType::Alpha,
                encoding: ColorEncoding::Srgb,
            },
            pixels: output,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::AssetOptions;

    #[test]
    fn vita_limits_apply_to_stored_pixels_and_input_separately() {
        check_vita_webp([765, 3043], 1 << 20).unwrap();
        assert!(check_vita_webp([4097, 1], 24).unwrap_err().contains("4096"));
        assert!(
            check_vita_webp([2048, 1536], 24)
                .unwrap_err()
                .contains("temporary")
        );
        assert!(
            check_vita_webp([1, 1], AssetOptions::vita().ordinary_input_bytes())
                .unwrap_err()
                .contains("input")
        );
    }
}
