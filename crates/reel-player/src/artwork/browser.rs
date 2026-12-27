//! The browser target has no native C runtime.
use image::{ImageDecoder, codecs::webp::WebPDecoder};
use reel_core::budget::OwnedBytes;
use std::io::Cursor;

pub(super) struct Decoder(WebPDecoder<Cursor<OwnedBytes>>);

impl Decoder {
    pub fn open(data: OwnedBytes) -> Result<Self, String> {
        let decoder = WebPDecoder::new(Cursor::new(data)).map_err(|e| format!("WebP: {e}"))?;
        if decoder.has_animation() {
            return Err("image sources must be static WebP".into());
        }
        Ok(Self(decoder))
    }

    pub fn dimensions(&self) -> [u32; 2] {
        self.0.dimensions().into()
    }

    pub fn workspace(&self, input: u64) -> u64 {
        let [w, h] = self.dimensions();
        (128 << 10)
            + input
            + u64::from(w.next_multiple_of(16)) * u64::from(h.next_multiple_of(16)) * 8
    }

    pub fn decode(self, pixels: &mut [u8]) -> Result<(), String> {
        let n = self.0.total_bytes() as usize;
        self.0
            .read_image(&mut pixels[..n])
            .map_err(|e| format!("WebP: {e}"))?;
        if n < pixels.len() {
            for i in (0..n / 3).rev() {
                pixels.copy_within(i * 3..i * 3 + 3, i * 4);
                pixels[i * 4 + 3] = 255;
            }
        }
        Ok(())
    }
}
