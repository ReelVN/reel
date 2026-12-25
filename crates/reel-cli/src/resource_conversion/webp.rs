//! Offline artwork conversion. The player sees only the geometry prefix and WebP.
use super::invalid;
use image::{DynamicImage, ImageDecoder, ImageReader, RgbaImage, codecs::webp::WebPEncoder, imageops};
use reel_core::texture::ImageLayout;
use std::{
    io::{self, BufWriter, Write},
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

pub(super) fn prepare(
    source: &Path,
    output: &mut dyn Write,
    memory_bytes: u64,
    mut scale: f64,
    max_size: Option<[u32; 2]>,
    trim: bool,
    vita: bool,
) -> io::Result<u64> {
    let mut reader = ImageReader::open(source)?.with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(memory_bytes);
    reader.limits(limits);
    let decoder = reader.into_decoder().map_err(invalid)?;
    let (width, height) = decoder.dimensions();
    let logical_size = [width, height];
    if let Some(bounds) = max_size {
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
    // Decode, vertical float filter, crop and lossless encoding have distinct peaks.
    let workspace = (src * 12)
        .max(dst * 24)
        .max(if logical_size != scaled_size {
            // f32 RGBA input, vertical pass and horizontal output of the separable filter.
            (src * 20).max((src + u128::from(width) * u128::from(h) + dst) * 16)
        } else {
            0
        })
        + (1 << 20);
    if workspace > u128::from(memory_bytes) {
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
    if trim {
        let (x, y, w, h) = bounds(&pixels);
        layout.trim = [x, y];
        layout.storage_size = [w, h];
        if layout.storage_size != scaled_size {
            pixels = imageops::crop_imm(&pixels, x, y, w, h).to_image();
        }
    }
    let mut out = BufWriter::new(Count(output, 0));
    out.write_all(
        &layout
            .prefix()
            .ok_or_else(|| invalid("invalid image size"))?,
    )?;
    WebPEncoder::new_lossless(&mut out)
        .encode(
            pixels.as_raw(),
            pixels.width(),
            pixels.height(),
            image::ExtendedColorType::Rgba8,
        )
        .map_err(invalid)?;
    out.flush()?;
    if vita {
        let bytes = out.get_ref().1;
        let temporary = reel_player::assets::webp_workspace(layout.storage_size, bytes);
        if temporary > reel_player::assets::VITA_DECODE_BYTES {
            return Err(invalid(format!(
                "WebP needs {temporary} temporary bytes on Vita. Reduce scale or max_size in resources.toml"
            )));
        }
    }
    Ok(workspace as u64)
}

struct Count<'a>(&'a mut dyn Write, u64);
impl Write for Count<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = self.0.write(bytes)?;
        self.1 += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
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
