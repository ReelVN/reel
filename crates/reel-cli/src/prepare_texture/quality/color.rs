//! Choose and refine BC blocks using source-relative displayed color error.
use super::{Dither, decoded_pixel, display, quantize, quantize_srgb};
use rayon::prelude::*;

struct Reference {
    colors: [[f64; 9]; 16],
    active: [bool; 16],
    pixels: [u8; 64],
    count: usize,
    srgb: bool,
}

#[derive(Clone, Copy)]
struct Error {
    score: f64,
    peak: f64,
}

impl Error {
    fn improves(self, previous: Self) -> bool {
        self.score < previous.score && self.peak <= previous.peak
    }
}

fn displayed(pixel: [u8; 4], srgb: bool) -> [f64; 9] {
    let pixel = decoded_pixel(pixel, srgb);
    let alpha = pixel[3];
    std::array::from_fn(|index| {
        let background = [0., 0.18, 1.][index / 3];
        let channel = pixel[index % 3].min(alpha);
        display(channel + background * (1. - alpha))
    })
}

impl Reference {
    fn new(linear: &image::Rgba32FImage, x: u32, y: u32, srgb: bool) -> Self {
        let mut reference = Self {
            colors: [[0.; 9]; 16],
            active: [false; 16],
            pixels: [0; 64],
            count: 0,
            srgb,
        };
        for texel in 0..16 {
            let coordinates = [x + texel as u32 % 4, y + texel as u32 / 4];
            let pixel = linear
                .get_pixel(
                    coordinates[0].min(linear.width() - 1),
                    coordinates[1].min(linear.height() - 1),
                )
                .0;
            let encoded = if srgb {
                quantize_srgb(pixel)
            } else {
                quantize(pixel, Dither::None, coordinates)
            };
            reference.pixels[texel * 4..texel * 4 + 4].copy_from_slice(&encoded);
            reference.active[texel] =
                coordinates[0] < linear.width() && coordinates[1] < linear.height();
            reference.count += usize::from(reference.active[texel]);
            reference.colors[texel] = std::array::from_fn(|index| {
                let background = [0., 0.18, 1.][index / 3];
                display(pixel[index % 3] + background * (1. - pixel[3]))
            });
        }
        reference
    }

    fn error(&self, pixels: &[u8; 64]) -> Error {
        let mut squared = 0.;
        let mut peak = 0f64;
        let mut bias = [0.; 9];
        for (index, pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
            if !self.active[index] {
                continue;
            }
            let color = displayed(*pixel, self.srgb);
            for channel in 0..9 {
                let error = color[channel] - self.colors[index][channel];
                squared += error * error;
                bias[channel] += error;
                peak = peak.max(error.abs());
            }
        }
        // Penalize a whole block's tint as well as its individual texel errors.
        Error {
            score: squared
                + bias.iter().map(|value| value * value).sum::<f64>() / self.count as f64,
            peak,
        }
    }

    fn selectors(&self, block: &mut [u8], format: rgbcx::Format) -> Result<(), String> {
        let offset = if format == rgbcx::Format::Bc3 { 8 } else { 0 };
        let mut pixels = [0; 64];
        rgbcx::decode_into(4, 4, block, format, &mut pixels).map_err(|error| error.to_string())?;
        let mut palette_block = [0; 16];
        palette_block[..block.len()].copy_from_slice(block);
        palette_block[offset + 4..offset + 8].fill(0xe4);
        let mut palette = [0; 64];
        rgbcx::decode_into(4, 4, &palette_block[..block.len()], format, &mut palette)
            .map_err(|error| error.to_string())?;
        let first = u16::from_le_bytes(block[offset..offset + 2].try_into().unwrap());
        let second = u16::from_le_bytes(block[offset + 2..offset + 4].try_into().unwrap());
        let colors = if format == rgbcx::Format::Bc1 && first <= second {
            3
        } else {
            4
        };
        let mut indices = 0u32;
        for texel in 0..16 {
            let mut best = (f64::INFINITY, 0);
            for selector in 0..colors {
                let color = displayed(
                    [
                        palette[selector * 4],
                        palette[selector * 4 + 1],
                        palette[selector * 4 + 2],
                        pixels[texel * 4 + 3],
                    ],
                    self.srgb,
                );
                let error = color
                    .into_iter()
                    .zip(self.colors[texel])
                    .map(|(a, b)| (a - b).powi(2))
                    .sum::<f64>();
                if error < best.0 {
                    best = (error, selector);
                }
            }
            indices |= (best.1 as u32) << (texel * 2);
        }
        block[offset + 4..offset + 8].copy_from_slice(&indices.to_le_bytes());
        Ok(())
    }
}

pub(super) fn refine(
    linear: &image::Rgba32FImage,
    storage_width: u32,
    format: rgbcx::Format,
    srgb: bool,
    baseline: &[u8],
    high: &[u8],
) -> Result<Vec<u8>, String> {
    let block_bytes = if format == rgbcx::Format::Bc1 { 8 } else { 16 };
    let columns = storage_width / 4;
    let mut output = baseline.to_vec();
    output
        .par_chunks_exact_mut(block_bytes)
        .enumerate()
        .with_min_len(64)
        .try_for_each(|(index, block)| -> Result<(), String> {
            let x = index as u32 % columns * 4;
            let y = index as u32 / columns * 4;
            if x >= linear.width() || y >= linear.height() {
                return Ok(());
            }
            let reference = Reference::new(linear, x, y, srgb);
            let mut decoded = [0; 64];
            rgbcx::decode_into(4, 4, block, format, &mut decoded)
                .map_err(|error| error.to_string())?;
            let mut best = reference.error(&decoded);
            let start = index * block_bytes;
            let alternate = &high[start..start + block_bytes];
            rgbcx::decode_into(4, 4, alternate, format, &mut decoded)
                .map_err(|error| error.to_string())?;
            let error = reference.error(&decoded);
            if error.improves(best) {
                block.copy_from_slice(alternate);
                best = error;
            }
            if best.score <= reference.count as f64 * 9. && best.peak <= 4. {
                return Ok(());
            }
            let mut trial = [0; 16];
            trial[..block_bytes].copy_from_slice(block);
            reference.selectors(&mut trial[..block_bytes], format)?;
            rgbcx::decode_into(4, 4, &trial[..block_bytes], format, &mut decoded)
                .map_err(|error| error.to_string())?;
            let error = reference.error(&decoded);
            if error.improves(best) {
                block.copy_from_slice(&trial[..block_bytes]);
                best = error;
            }
            trial[..block_bytes].copy_from_slice(block);
            // Reuse rgbcx's bounded RGB565 endpoint search, then fit selectors to
            // the unquantized displayed source rather than rounded linear bytes.
            rgbcx::refine(4, 4, &reference.pixels, format, &mut trial[..block_bytes])
                .map_err(|error| error.to_string())?;
            reference.selectors(&mut trial[..block_bytes], format)?;
            rgbcx::decode_into(4, 4, &trial[..block_bytes], format, &mut decoded)
                .map_err(|error| error.to_string())?;
            if reference.error(&decoded).improves(best) {
                block.copy_from_slice(&trial[..block_bytes]);
            }
            Ok(())
        })?;
    Ok(output)
}
