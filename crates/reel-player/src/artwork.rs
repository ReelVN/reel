//! Open the WebP once and retain its charged input until the worker finishes.
use image::{ImageDecoder, codecs::webp::WebPDecoder};
use reel_core::{budget::OwnedBytes, texture::ImageLayout};
use reel_ui::{
    peniko::ImageAlphaType,
    resources::{ColorEncoding, ImageDescriptor},
};
use std::io::Cursor;

/// Temporary memory available to the Vita artwork decoder.
pub const VITA_DECODE_BYTES: u64 = 12 << 20;

/// RIFF and VP8L headers followed by the encoder's transform description.
pub const WEBP_HEADER_BYTES: usize = 30;

// image-webp 0.2.5 writes these 40 bits before the first image code table:
// subtract green, 512px predictor with constant mode 2, end of transforms,
// no color cache and no meta-Huffman image. Alpha selects direct RGBA output.
fn direct_rgba(header: &[u8], len: u64) -> bool {
    let Some(h) = header.get(..WEBP_HEADER_BYTES) else {
        return false;
    };
    let word = |at| u64::from(u32::from_le_bytes(h[at..at + 4].try_into().unwrap()));
    h.starts_with(b"RIFF")
        && word(4) + 8 == len
        && &h[8..16] == b"WEBPVP8L"
        && word(16).next_multiple_of(2) + 20 == len
        && h[20] == 0x2f
        && h[24] >> 4 == 1
        && h[25..] == [0xcd, 0x55, 0x20, 0x22, 0x02]
}

fn webp_workspace([w, h]: [u32; 2], input: u64, direct: bool) -> u64 {
    // One group of five Huffman tables and the decoder's fixed scratch.
    const TABLES: u64 = 128 << 10;
    if direct {
        TABLES + 4 * u64::from(w.div_ceil(512)) * u64::from(h.div_ceil(512))
    } else {
        TABLES + input + u64::from(w.next_multiple_of(16)) * u64::from(h.next_multiple_of(16)) * 8
    }
}

fn check_vita_size([w, h]: [u32; 2]) -> Result<(), String> {
    if w > 4096 || h > 4096 {
        return Err(format!(
            "stored WebP size {w}x{h} exceeds the Vita texture limit of 4096 per axis"
        ));
    }
    Ok(())
}

/// Check a trimmed Vita texture using the first WebP bytes and encoded length,
/// both excluding the layout prefix. The encoded input includes that prefix at runtime.
pub fn check_vita_webp(size: [u32; 2], header: &[u8], len: u64) -> Result<(), String> {
    check_vita_size(size)?;
    let limits = crate::assets::AssetOptions::vita();
    let input = len.saturating_add(ImageLayout::PREFIX as u64);
    let available = limits.ordinary_input_bytes();
    if input > available {
        return Err(format!(
            "WebP needs {input} input bytes on Vita, limit is {available}"
        ));
    }
    let temporary = webp_workspace(size, input, direct_rgba(header, len));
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
    decoder: WebPDecoder<Cursor<OwnedBytes>>,
    pub layout: ImageLayout,
    pub input: u64,
    pub output: u64,
    pub temporary: u64,
}

pub(crate) fn output_bytes(size: [u32; 2]) -> u64 {
    #[cfg(all(feature = "vita", target_os = "vita"))]
    {
        reel_render::vita_artwork::artwork_capacity(size) as u64
    }
    #[cfg(not(all(feature = "vita", target_os = "vita")))]
    {
        u64::from(size[0]) * u64::from(size[1]) * 4
    }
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
        let direct = direct_rgba(data.as_slice(), data.as_slice().len() as u64);
        let decoder = WebPDecoder::new(Cursor::new(data)).map_err(|e| format!("WebP: {e}"))?;
        if decoder.has_animation() {
            return Err("image sources must be static WebP".into());
        }
        let (width, height) = decoder.dimensions();
        let size = [width, height];
        #[cfg(target_os = "vita")]
        check_vita_size(size)?;
        let layout = if packaged {
            ImageLayout::from_prefix(&prefix, size).ok_or("invalid WebP image rectangle")?
        } else {
            ImageLayout::identity(size)
        };
        let output = output_bytes(size);
        let temporary = webp_workspace(size, input, direct);
        Ok(Box::new(Self {
            decoder,
            layout,
            input,
            output,
            temporary,
        }))
    }

    pub fn decode(self, output: OwnedBytes) -> Result<DecodedImage, String> {
        #[cfg(all(feature = "vita", target_os = "vita"))]
        let mut output =
            reel_render::vita_artwork::artwork_output(output, self.layout.storage_size);
        #[cfg(not(all(feature = "vita", target_os = "vita")))]
        let mut output = {
            let mut output = output;
            output.append_zeroed(self.output as usize);
            output
        };
        let pixels = output.as_mut_slice();
        let n = self.decoder.total_bytes() as usize;
        self.decoder
            .read_image(&mut pixels[..n])
            .map_err(|e| format!("WebP: {e}"))?;
        if n < pixels.len() {
            for i in (0..n / 3).rev() {
                pixels.copy_within(i * 3..i * 3 + 3, i * 4);
                pixels[i * 4 + 3] = 255;
            }
        }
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
    use crate::assets::{AssetOptions, tests::webp};

    #[test]
    fn vita_distinguishes_direct_rgba_from_a_dense_predictor_grid() {
        let size = [1600, 1024];
        let mut bytes = webp(size, &vec![255; 1600 * 1024 * 4]);
        let len = bytes.len() as u64;
        let check = |bytes: &[u8]| check_vita_webp(size, &bytes[..WEBP_HEADER_BYTES], len);
        check(&bytes).unwrap();
        // The predictor uses a single-symbol code. Changing only the grid
        // from 512 to 4 preserves pixels and file length but grows scratch.
        bytes[25] &= 0x3f;
        bytes[26] &= !1;
        assert!(check(&bytes).unwrap_err().contains("temporary"));
        assert!(
            check_vita_webp([4097, 1], &bytes, len)
                .unwrap_err()
                .contains("4096")
        );
        assert!(
            check_vita_webp(size, &bytes, AssetOptions::vita().ordinary_input_bytes())
                .unwrap_err()
                .contains("input")
        );
    }
}
