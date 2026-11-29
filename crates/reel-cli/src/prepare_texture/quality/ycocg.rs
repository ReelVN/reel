//! Opaque sRGB YCoCg BC3 with an exact block-local chroma scale.
use super::{decoded_pixel, display, measure_samples};
use reel_core::texture::{TextureDescriptor, ycocg_to_srgb};

pub(crate) fn encode(
    linear: &image::Rgba32FImage,
    descriptor: TextureDescriptor,
) -> Result<(Vec<u8>, bool), String> {
    let [width, height] = descriptor.layout.storage_size;
    let mut transformed = image::RgbaImage::new(width, height);
    for by in (0..height).step_by(4) {
        for bx in (0..width).step_by(4) {
            let mut colors = [[0.; 3]; 16];
            let mut extent = 0f32;
            for (texel, color) in colors.iter_mut().enumerate() {
                let x = (bx + texel as u32 % 4).min(linear.width() - 1);
                let y = (by + texel as u32 / 4).min(linear.height() - 1);
                let rgb = linear.get_pixel(x, y).0.map(|v| display(v) as f32 / 255.);
                let co = (rgb[0] - rgb[2]) * 0.5;
                let cg = (-rgb[0] + 2. * rgb[1] - rgb[2]) * 0.25;
                *color = [co, cg, (rgb[0] + 2. * rgb[1] + rgb[2]) * 0.25];
                extent = extent.max(co.abs()).max(cg.abs());
            }
            let scale = if extent <= 0.125 {
                4.
            } else if extent <= 0.25 {
                2.
            } else {
                1.
            };
            for (texel, color) in colors.iter().enumerate() {
                transformed.put_pixel(
                    bx + texel as u32 % 4,
                    by + texel as u32 / 4,
                    image::Rgba([
                        ((color[0] * scale + 128. / 255.).clamp(0., 1.) * 255.).round() as u8,
                        ((color[1] * scale + 128. / 255.).clamp(0., 1.) * 255.).round() as u8,
                        ((scale - 1.) * 8.) as u8,
                        (color[2] * 255.).round() as u8,
                    ]),
                );
            }
        }
    }
    let mut blocks = rgbcx::encode_parallel(
        width,
        height,
        transformed.as_raw(),
        rgbcx::Format::Bc3,
        rgbcx::Quality::High,
    )
    .map_err(|e| e.to_string())?;
    // A scale is metadata, so endpoint fitting must never change it. RGB565's
    // blue field stores scale - 1 exactly; both endpoints use the same value.
    for (index, block) in blocks.as_chunks_mut::<16>().0.iter_mut().enumerate() {
        let bx = index as u32 % (width / 4) * 4;
        let by = index as u32 / (width / 4) * 4;
        let scale_code = u16::from(transformed.get_pixel(bx, by)[2] / 8);
        for offset in [8, 10] {
            let endpoint = u16::from_le_bytes(block[offset..offset + 2].try_into().unwrap());
            block[offset..offset + 2]
                .copy_from_slice(&((endpoint & !31) | scale_code).to_le_bytes());
        }
        fit_selectors(linear, [bx, by], block)?;
    }
    drop(transformed);
    let decoded =
        rgbcx::decode(width, height, &blocks, rgbcx::Format::Bc3).map_err(|e| e.to_string())?;
    let metrics = measure_samples(linear, |x, y| {
        let at = (y as usize * width as usize + x as usize) * 4;
        let sample = decoded[at..at + 4].try_into().unwrap();
        decoded_pixel(cache_pixel(sample), true)
    })
    .finish();
    Ok((blocks, !metrics.needs_refinement()))
}

/// Include the same UNORM8 write that the load-time GPU decoder performs.
pub(super) fn cache_pixel(sample: [u8; 4]) -> [u8; 4] {
    ycocg_to_srgb(sample.map(|v| f32::from(v) / 255.)).map(|v| (v * 255.).round() as u8)
}

fn fit_selectors(
    linear: &image::Rgba32FImage,
    origin: [u32; 2],
    block: &mut [u8; 16],
) -> Result<(), String> {
    let mut decoded = [0; 64];
    rgbcx::decode_into(4, 4, block, rgbcx::Format::Bc3, &mut decoded).map_err(|e| e.to_string())?;
    let mut palette_block = *block;
    palette_block[12..].fill(0xe4);
    let mut palette = [0; 64];
    rgbcx::decode_into(4, 4, &palette_block, rgbcx::Format::Bc3, &mut palette)
        .map_err(|e| e.to_string())?;
    let mut selectors = 0u32;
    for texel in 0..16 {
        let x = (origin[0] + texel as u32 % 4).min(linear.width() - 1);
        let y = (origin[1] + texel as u32 / 4).min(linear.height() - 1);
        let expected = linear.get_pixel(x, y).0.map(display);
        let mut best = (f64::INFINITY, 0);
        for selector in 0..4 {
            let pixel = cache_pixel([
                palette[selector * 4],
                palette[selector * 4 + 1],
                palette[selector * 4 + 2],
                decoded[texel * 4 + 3],
            ]);
            let error = (0..3)
                .map(|c| (f64::from(pixel[c]) - expected[c]).powi(2))
                .sum::<f64>();
            if error < best.0 {
                best = (error, selector);
            }
        }
        selectors |= (best.1 as u32) << (texel * 2);
    }
    block[12..].copy_from_slice(&selectors.to_le_bytes());
    Ok(())
}
