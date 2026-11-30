//! Generate stored mip levels before quantization, preserving one base UV mapping.
use super::*;
use std::borrow::Cow;

pub(crate) fn encode(
    linear: &image::Rgba32FImage,
    descriptor: TextureDescriptor,
    dither: Dither,
    repair_peaks: bool,
) -> Result<(Vec<u8>, bool), String> {
    let capacity = descriptor.byte_len().map_err(|e| e.to_string())? as usize;
    let direct = descriptor.mip_count == 1
        && descriptor.storage_layout == reel_core::texture::TextureStorageLayout::Linear;
    let mut bytes = Vec::with_capacity(if direct { 0 } else { capacity });
    let mut meets_quality = true;
    let mut linear = if descriptor.mip_count > 1 {
        let size = descriptor.layout.storage_size;
        Cow::Owned(image::Rgba32FImage::from_fn(size[0], size[1], |x, y| {
            *linear.get_pixel(x.min(linear.width() - 1), y.min(linear.height() - 1))
        }))
    } else {
        Cow::Borrowed(linear)
    };
    for level in 0..descriptor.mip_count {
        let size = descriptor.mip_size(level);
        if level > 0 {
            linear = Cow::Owned(imageops::resize(
                linear.as_ref(),
                size[0],
                size[1],
                imageops::FilterType::Triangle,
            ));
        }
        // BC encoders accept whole blocks, including the repeated edge of tiny mip levels.
        let padded = size.map(|n| n.next_multiple_of(descriptor.format.block_size()));
        let layer = TextureDescriptor {
            mip_count: 1,
            storage_layout: Default::default(),
            layout: TextureLayout {
                logical_size: size,
                content_size: if descriptor.mip_count == 1 {
                    descriptor.layout.content_size
                } else {
                    size
                },
                storage_size: padded,
            },
            ..descriptor
        };
        let (blocks, level_meets_quality) = match descriptor.format {
            TextureFormat::Rgba8 | TextureFormat::SrgbRgba8 => (
                quantized_pixels(&linear, layer, dither).into_raw(),
                quality::rgba8_acceptable(&linear, descriptor.format.is_srgb()),
            ),
            TextureFormat::LinearRgba16Float => {
                let precision = quality::precision::choose(&linear);
                let mut pixels =
                    Vec::with_capacity(layer.byte_len().map_err(|e| e.to_string())? as usize);
                for y in 0..padded[1] {
                    for x in 0..padded[0] {
                        let pixel =
                            linear.get_pixel(x.min(linear.width() - 1), y.min(linear.height() - 1));
                        for value in quality::precision::pixel(pixel.0, precision) {
                            pixels.extend_from_slice(&half::f16::from_f32(value).to_le_bytes());
                        }
                    }
                }
                (pixels, true)
            }
            TextureFormat::Bc1Rgb
            | TextureFormat::Bc3Rgba
            | TextureFormat::SrgbBc1Rgb
            | TextureFormat::SrgbBc3Rgba => quality::encode(&linear, layer, repair_peaks)?,
            _ => unreachable!("offline format"),
        };
        meets_quality &= level_meets_quality;
        if direct {
            return Ok((blocks, meets_quality));
        }
        if descriptor.storage_layout == reel_core::texture::TextureStorageLayout::GxmBcMorton {
            let start = bytes.len();
            bytes.resize(start + blocks.len(), 0);
            let n = descriptor.format.block_bytes() as usize;
            for y in 0..size[1].div_ceil(4) {
                for x in 0..size[0].div_ceil(4) {
                    let src = (y as usize * size[0].div_ceil(4) as usize + x as usize) * n;
                    let dst = start + descriptor.storage_layout.block_offset(size, n, x, y);
                    bytes[dst..dst + n].copy_from_slice(&blocks[src..src + n]);
                }
            }
        } else {
            bytes.extend_from_slice(&blocks);
        }
    }
    debug_assert_eq!(bytes.len(), capacity);
    Ok((bytes, meets_quality))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fallback_checks_dark_averages_created_by_lower_mips() {
        let linear = image::Rgba32FImage::from_fn(16, 8, |x, _| {
            let value = (x % 2) as f32 / 255.;
            image::Rgba([value, value, value, 1.])
        });
        assert!(quality::rgba8_acceptable(&linear, false));
        let options = Options {
            gxm_layout: true,
            mipmaps: true,
            fallback: Some(Fallback::Rgba8),
            ..Default::default()
        };
        let (descriptor, pixels) = encode_fallback(
            &linear,
            TextureLayout::identity([16, 8]),
            options,
            false,
            &[],
        )
        .unwrap();
        assert_eq!(descriptor.format, TextureFormat::SrgbRgba8);
        assert_eq!(descriptor.mip_count, 5);
        descriptor.validate(pixels.len()).unwrap();
        assert!(encode(&linear, descriptor, Dither::None, false).unwrap().1);
    }

    #[test]
    fn chain_preserves_premultiplied_edges_and_morton_tail_extents() {
        for format in [Format::Rgba8, Format::Bc3] {
            for gxm_layout in [false, true] {
                let image = DynamicImage::ImageRgba8(RgbaImage::from_fn(13, 7, |_, _| {
                    image::Rgba([255, 0, 0, 128])
                }));
                let options = Options {
                    format,
                    mipmaps: true,
                    gxm_layout,
                    ..Default::default()
                };
                let (d, linear) = prepare_linear(image, options, 1.).unwrap();
                let (bytes, _) = encode(&linear, d, Dither::None, false).unwrap();
                d.validate(bytes.len()).unwrap();
                assert_eq!(d.layout.logical_size, [13, 7]);
                assert_eq!(d.layout.content_size, [13, 7]);
                assert_eq!(d.mip_size(d.mip_count - 1), [1, 1]);
                if matches!(format, Format::Rgba8) {
                    for pixel in bytes.as_chunks::<4>().0 {
                        assert_eq!(pixel, &[128, 0, 0, 128]);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[test]
fn transparent_rgb_does_not_bleed_into_coarser_levels() {
    let image = DynamicImage::ImageRgba8(RgbaImage::from_fn(2, 1, |x, _| {
        image::Rgba(if x == 0 {
            [255, 0, 0, 255]
        } else {
            [0, 0, 255, 0]
        })
    }));
    let (d, linear) = prepare_linear(
        image,
        Options {
            format: Format::Rgba8,
            mipmaps: true,
            ..Default::default()
        },
        1.,
    )
    .unwrap();
    let (bytes, _) = encode(&linear, d, Dither::None, false).unwrap();
    assert_eq!(
        &bytes[d.mip_offset(1).unwrap() as usize..],
        &[128, 0, 0, 128]
    );
}
