//! Offline artwork conversion. The player sees only the geometry prefix and WebP.
use super::invalid;
use image::{DynamicImage, ImageDecoder, ImageReader, RgbaImage, imageops};
use reel_core::texture::ImageLayout;
use reel_player::assets::check_vita_webp;
use std::{
    io::{self, Write},
    path::Path,
};

pub(crate) fn matches(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ["png", "jpg", "jpeg", "webp"]
                .iter()
                .any(|name| ext.eq_ignore_ascii_case(name))
        })
}

#[derive(Clone, serde::Serialize)]
pub(super) struct Options {
    pub scale: f64,
    pub max_size: Option<[u32; 2]>,
    pub trim: bool,
    pub quality: Option<u8>,
}

impl Options {
    pub fn workspace(&self, source: &Path) -> io::Result<u64> {
        let size = ImageReader::open(source)?
            .with_guessed_format()?
            .into_dimensions()
            .map_err(invalid)?;
        Ok(self.plan(size.into())?.1)
    }

    fn plan(&self, logical_size: [u32; 2]) -> io::Result<([u32; 2], u64)> {
        let [width, height] = logical_size;
        let mut scale = self.scale;
        if let Some(bounds) = self.max_size {
            for (max, axis) in bounds.into_iter().zip(logical_size) {
                scale = scale.min(f64::from(max) / f64::from(axis));
            }
        }
        let scaled_size = logical_size.map(|n| (f64::from(n) * scale).round().max(1.) as u32);
        if scaled_size.iter().any(|&n| n > u32::from(u16::MAX)) {
            return Err(invalid("scaled canvas exceeds 65535 pixels per axis"));
        }
        let [w, h] = scaled_size;
        let src = u128::from(width) * u128::from(height);
        let dst = u128::from(w) * u128::from(h);
        // Decode and the vertical float filter release their storage before encoding.
        // Allow for libwebp ARGB, match tables, token buffers and compressed output.
        let workspace = (src * 12)
            .max(dst * 64 + (8 << 20))
            .max(if logical_size != scaled_size {
                // f32 RGBA input, vertical pass and horizontal output of the separable filter.
                (src * 20).max((src + u128::from(width) * u128::from(h) + dst) * 16)
            } else {
                0
            })
            + (1 << 20);
        Ok((scaled_size, u64::try_from(workspace).map_err(invalid)?))
    }

    pub fn prepare(
        &self,
        source: &Path,
        output: &mut dyn Write,
        memory_bytes: u64,
        vita: bool,
    ) -> io::Result<u64> {
        let mut reader = ImageReader::open(source)?.with_guessed_format()?;
        let mut limits = image::Limits::default();
        limits.max_alloc = Some(memory_bytes);
        reader.limits(limits);
        let decoder = reader.into_decoder().map_err(invalid)?;
        let (width, height) = decoder.dimensions();
        let logical_size = [width, height];
        let (scaled_size, workspace) = self.plan(logical_size)?;
        let [w, h] = scaled_size;
        if workspace > memory_bytes {
            return Err(invalid(format!(
                "WebP conversion needs {workspace} workspace bytes, limit is {memory_bytes}"
            )));
        }
        let mut pixels = DynamicImage::from_decoder(decoder)
            .map_err(invalid)?
            .into_rgba8();
        if logical_size != scaled_size {
            pixels = resize(pixels, w, h);
        }
        let mut layout = ImageLayout {
            logical_size,
            scaled_size,
            trim: [0; 2],
            storage_size: scaled_size,
        };
        if self.trim {
            let (x, y, w, h) = bounds(&pixels);
            layout.trim = [x, y];
            layout.storage_size = [w, h];
            if layout.storage_size != scaled_size {
                pixels = imageops::crop_imm(&pixels, x, y, w, h).to_image();
            }
        }
        output.write_all(
            &layout
                .prefix()
                .ok_or_else(|| invalid("invalid image size"))?,
        )?;
        let len = reel_webp::encode(pixels.as_raw(), layout.storage_size, self.quality, output)?;
        if vita {
            check_vita_webp(layout.storage_size, len)
                .map_err(|e| invalid(format!("{e}. Adjust scale or max_size in resources.toml")))?;
        }
        Ok(workspace)
    }
}

// Filter premultiplied linear light so RGB hidden under transparency cannot bleed.
fn resize(pixels: RgbaImage, w: u32, h: u32) -> RgbaImage {
    use reel_ui::peniko::color::{AlphaColor, LinearSrgb, PremulColor, Srgb};
    let linear = image::Rgba32FImage::from_fn(pixels.width(), pixels.height(), |x, y| {
        let rgba = pixels.get_pixel(x, y).0.map(|c| f32::from(c) / 255.);
        image::Rgba(
            AlphaColor::<Srgb>::new(rgba)
                .convert::<LinearSrgb>()
                .premultiply()
                .components,
        )
    });
    drop(pixels);
    let filtered = imageops::resize(&linear, w, h, imageops::FilterType::Lanczos3);
    drop(linear);
    RgbaImage::from_fn(w, h, |x, y| {
        let pixel = PremulColor::<LinearSrgb>::new(filtered.get_pixel(x, y).0);
        let srgb = pixel.un_premultiply().convert::<Srgb>();
        image::Rgba(srgb.components.map(|c| (c * 255.).round() as u8))
    })
}

fn bounds(pixels: &RgbaImage) -> (u32, u32, u32, u32) {
    let (mut left, mut top) = pixels.dimensions();
    let (mut right, mut bottom) = (0, 0);
    for (x, y, pixel) in pixels.enumerate_pixels() {
        if pixel[3] != 0 {
            left = left.min(x);
            top = top.min(y);
            right = right.max(x + 1);
            bottom = bottom.max(y + 1);
        }
    }
    if right == 0 {
        (0, 0, 1, 1)
    } else {
        (left, top, right - left, bottom - top)
    }
}
