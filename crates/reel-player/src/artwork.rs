//! Open the WebP once and retain its charged input until the worker finishes.
use image::{ImageDecoder, codecs::webp::WebPDecoder};
use reel_core::{budget::OwnedBytes, texture::ImageLayout};
use reel_ui::{
    peniko::ImageAlphaType,
    resources::{ColorEncoding, ImageDescriptor, ResourceData},
};
use std::io::Cursor;

#[cfg(target_os = "vita")]
pub const VITA_INPUT_BYTES: u64 = 24 << 20;
/// Temporary memory available to the Vita artwork decoder.
pub const VITA_DECODE_BYTES: u64 = 12 << 20;

/// Temporary WebP partitions, padded planes and transform buffers, excluding output pixels.
pub fn webp_workspace([width, height]: [u32; 2], input: u64) -> u64 {
    u64::from(width.next_multiple_of(16)) * u64::from(height.next_multiple_of(16)) * 8
        + input
        + (128 << 10)
}

pub(crate) struct Artwork {
    decoder: WebPDecoder<Cursor<OwnedBytes>>,
    pub layout: ImageLayout,
    pub input: u64,
    pub output: u64,
    pub temporary: u64,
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
        let decoder = WebPDecoder::new(Cursor::new(data)).map_err(|e| format!("WebP: {e}"))?;
        if decoder.has_animation() {
            return Err("image sources must be static WebP".into());
        }
        let (width, height) = decoder.dimensions();
        let size = [width, height];
        let layout = if packaged {
            ImageLayout::from_prefix(&prefix, size).ok_or("invalid WebP image rectangle")?
        } else {
            ImageLayout::identity(size)
        };
        let output = u64::from(width) * u64::from(height) * 4;
        let temporary = webp_workspace(size, input);
        Ok(Box::new(Self {
            decoder,
            layout,
            input,
            output,
            temporary,
        }))
    }

    // A Vita libwebp NEON implementation can replace this decode operation
    // without changing admission, pixel ownership or the resource format.
    pub fn decode(self, mut output: OwnedBytes) -> Result<ResourceData, String> {
        let pixels = output.append_zeroed(self.output as usize);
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
        Ok(ResourceData::image(
            ImageDescriptor {
                layout: self.layout,
                alpha_type: ImageAlphaType::Alpha,
                encoding: ColorEncoding::Srgb,
            },
            output,
        ))
    }
}
