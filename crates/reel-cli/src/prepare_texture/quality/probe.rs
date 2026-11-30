//! Opt-in measurements of real artwork with the production codecs and archive writer.
use super::*;
use reel_package::archive::{ArchiveKind, ArchiveWriter};
use std::{fs, io::Cursor, path::PathBuf};

#[test]
#[ignore = "requires REEL_TEXTURE_PROBE_INPUT and REEL_TEXTURE_PROBE_OUTPUT"]
fn inspect_texture_candidates() -> Result<(), Box<dyn std::error::Error>> {
    let input = PathBuf::from(std::env::var_os("REEL_TEXTURE_PROBE_INPUT").unwrap());
    let output = PathBuf::from(std::env::var_os("REEL_TEXTURE_PROBE_OUTPUT").unwrap());
    fs::create_dir_all(&output)?;
    let options = Options {
        gxm_layout: true,
        fallback: Some(Fallback::Rgba8),
        ..Default::default()
    };
    let (bc, linear) = prepare_linear(image::open(input)?, options, 0.5)?;
    let (width, height) = linear.dimensions();
    let original = image::RgbImage::from_fn(width, height, |x, y| {
        image::Rgb(std::array::from_fn(|channel| {
            display(linear.get_pixel(x, y)[channel]).round() as u8
        }))
    });
    original.save(output.join("reference.png"))?;
    let mut candidates = Vec::new();
    let (yuv, _) = super::super::yuv422_candidates(bc.layout, options, u64::MAX);
    let (automatic, payload) = encode_texture(&linear, bc, options, &yuv)?;
    candidates.push(("auto", automatic, payload));
    candidates.push(("bc", bc, mips::encode(&linear, bc, Dither::None, false)?.0));
    let pixels = quantized_pixels(&linear, bc, Dither::None);
    let srgb = TextureDescriptor {
        format: if bc.format == TextureFormat::Bc1Rgb {
            TextureFormat::SrgbBc1Rgb
        } else {
            TextureFormat::SrgbBc3Rgba
        },
        ..bc
    };
    candidates.push((
        "bc-srgb",
        srgb,
        mips::encode(&linear, srgb, Dither::None, false)?.0,
    ));
    let codec = if bc.format == TextureFormat::Bc1Rgb {
        rgbcx::Format::Bc1
    } else {
        rgbcx::Format::Bc3
    };
    for (name, quality) in [
        ("bc-balanced", rgbcx::Quality::Balanced),
        ("bc-high", rgbcx::Quality::High),
    ] {
        let size = bc.layout.storage_size;
        let blocks = rgbcx::encode_parallel(size[0], size[1], pixels.as_raw(), codec, quality)?;
        let mut payload = vec![0; blocks.len()];
        let block_bytes = bc.format.block_bytes() as usize;
        for y in 0..size[1].div_ceil(4) {
            for x in 0..size[0].div_ceil(4) {
                let from = (y as usize * size[0].div_ceil(4) as usize + x as usize) * block_bytes;
                let to = bc.storage_layout.block_offset(size, block_bytes, x, y);
                payload[to..to + block_bytes].copy_from_slice(&blocks[from..from + block_bytes]);
            }
        }
        candidates.push((name, bc, payload));
    }
    let full = texture_descriptor(bc.layout, options, TextureFormat::LinearRgba16Float)?;
    let mut full_pixels = Vec::with_capacity(full.byte_len()? as usize);
    for y in 0..full.layout.storage_size[1] {
        for x in 0..full.layout.storage_size[0] {
            for channel in linear.get_pixel(x.min(width - 1), y.min(height - 1)).0 {
                full_pixels.extend_from_slice(&half::f16::from_f32(channel).to_le_bytes());
            }
        }
    }
    candidates.push(("rgba16f-full", full, full_pixels));
    for (name, format, dither) in [
        ("rgb8", TextureFormat::Rgb8, Dither::None),
        ("rgb8-srgb", TextureFormat::SrgbRgb8, Dither::None),
        ("rgb8-ordered", TextureFormat::Rgb8, Dither::Ordered),
        ("rgba16f", TextureFormat::LinearRgba16Float, Dither::None),
        ("p8", TextureFormat::Indexed8Rgba, Dither::None),
    ] {
        if matches!(format, TextureFormat::Rgb8 | TextureFormat::SrgbRgb8)
            && linear.pixels().any(|pixel| pixel[3] != 1.)
        {
            continue;
        }
        let descriptor = texture_descriptor(bc.layout, options, format)?;
        let payload = match format {
            TextureFormat::Rgb8 | TextureFormat::SrgbRgb8 => {
                quantized_pixels(&linear, descriptor, dither)
                    .pixels()
                    .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]])
                    .collect()
            }
            TextureFormat::LinearRgba16Float => mips::encode(&linear, descriptor, dither, false)?.0,
            TextureFormat::Indexed8Rgba => {
                let Some(payload) = palette::encode(&linear, descriptor, true)? else {
                    continue;
                };
                payload
            }
            _ => unreachable!(),
        };
        candidates.push((name, descriptor, payload));
    }
    let mut report = Vec::new();
    for (name, descriptor, payload) in candidates {
        let stride = descriptor.layout.storage_size[0] as usize;
        let decoded_bc = if descriptor.format.is_compressed() {
            let size = descriptor.layout.storage_size;
            let block_bytes = descriptor.format.block_bytes() as usize;
            let mut blocks = vec![0; payload.len()];
            for y in 0..size[1].div_ceil(4) {
                for x in 0..size[0].div_ceil(4) {
                    let from = descriptor
                        .storage_layout
                        .block_offset(size, block_bytes, x, y);
                    let to = (y as usize * size[0].div_ceil(4) as usize + x as usize) * block_bytes;
                    blocks[to..to + block_bytes]
                        .copy_from_slice(&payload[from..from + block_bytes]);
                }
            }
            let format = if matches!(
                descriptor.format,
                TextureFormat::Bc1Rgb | TextureFormat::SrgbBc1Rgb
            ) {
                rgbcx::Format::Bc1
            } else {
                rgbcx::Format::Bc3
            };
            Some(rgbcx::decode(size[0], size[1], &blocks, format)?)
        } else {
            None
        };
        let sample = |x: u32, y: u32| -> [f32; 4] {
            let at = y as usize * stride + x as usize;
            match descriptor.format {
                TextureFormat::Rgba8 | TextureFormat::SrgbRgba8 => decoded_pixel(
                    payload[at * 4..at * 4 + 4].try_into().unwrap(),
                    descriptor.format.is_srgb(),
                ),
                TextureFormat::LinearRgba16Float => std::array::from_fn(|channel| {
                    let offset = at * 8 + channel * 2;
                    half::f16::from_le_bytes(payload[offset..offset + 2].try_into().unwrap())
                        .to_f32()
                }),
                TextureFormat::Rgb8 | TextureFormat::SrgbRgb8 => decoded_pixel(
                    [
                        payload[at * 3],
                        payload[at * 3 + 1],
                        payload[at * 3 + 2],
                        255,
                    ],
                    descriptor.format.is_srgb(),
                ),
                TextureFormat::Yuv422 => {
                    use reel_core::texture::yuv422;
                    let [x, y] = descriptor.storage_layout.physical_texel([x, y]);
                    let row_bytes = descriptor.mip_size(0)[0] as usize * 2;
                    let row = y as usize * row_bytes;
                    let pairs = payload[row..row + row_bytes].as_chunks::<4>().0;
                    let [r, g, b] = yuv422::texel(pairs, x, false).map(yuv422::linear);
                    [r, g, b, 1.]
                }
                TextureFormat::Indexed8Rgba => {
                    let offset = descriptor.palette_offset().unwrap() as usize
                        + usize::from(payload[at]) * 4;
                    let pixel: [u8; 4] = payload[offset..offset + 4].try_into().unwrap();
                    pixel.map(|v| f32::from(v) / 255.)
                }
                _ => {
                    let pixel: [u8; 4] = decoded_bc.as_ref().unwrap()[at * 4..at * 4 + 4]
                        .try_into()
                        .unwrap();
                    decoded_bc_pixel(pixel, descriptor.format)
                }
            }
        };
        let metrics = measure_samples(&linear, sample).finish();
        image::RgbImage::from_fn(width, height, |x, y| {
            let pixel = sample(x, y);
            image::Rgb(std::array::from_fn(|channel| {
                display(pixel[channel].min(pixel[3])).round() as u8
            }))
        })
        .save(output.join(format!("{name}.png")))?;
        if descriptor.format.is_compressed() {
            let decoded = texture_descriptor(descriptor.layout, options, TextureFormat::SrgbRgba8)?;
            let size = decoded.layout.storage_size;
            let pixels = image::RgbaImage::from_fn(size[0], size[1], |x, y| {
                let pixel = sample(x.min(width - 1), y.min(height - 1));
                image::Rgba(std::array::from_fn(|channel| {
                    if channel == 3 {
                        (pixel[3] * 255.).round() as u8
                    } else {
                        // Ordinary RGBA storage requires premultiplied RGB.
                        // BC3's separately fitted planes may violate it until
                        // the paint shader clamps after sampling. This cache
                        // is a valid per-texel reference, not a guarantee that
                        // clamping commutes with bilinear filtering.
                        display(pixel[channel].min(pixel[3])).round() as u8
                    }
                }))
            });
            let mut bytes = TextureHeader::new(decoded, pixels.as_raw().len() as u64)?
                .encode()
                .to_vec();
            bytes.extend_from_slice(pixels.as_raw());
            fs::write(output.join(format!("decoded-{name}.reel-texture")), bytes)?;
        }
        let mut bytes = TextureHeader::new(descriptor, payload.len() as u64)?
            .encode()
            .to_vec();
        bytes.extend_from_slice(&payload);
        fs::write(output.join(format!("{name}.reel-texture")), &bytes)?;
        let mut archive = ArchiveWriter::new(Cursor::new(Vec::new()), ArchiveKind::Resources)?;
        archive.add("image.png", &mut bytes.as_slice())?;
        let packed_bytes = archive.finish()?.into_inner().len();
        report.push(serde_json::json!({"candidate": name, "payload_bytes": payload.len(),
            "archive_bytes": packed_bytes, "format": format!("{:?}", descriptor.format), "acceptable": !metrics.needs_refinement(), "metrics": metrics}));
    }
    let report = serde_json::to_string_pretty(&report)?;
    fs::write(output.join("candidates.json"), &report)?;
    println!("{report}");
    Ok(())
}

#[test]
#[ignore = "requires REEL_TEXTURE_PROBE_OUTPUT; writes device filtering fixtures"]
fn write_sampling_fixtures() -> Result<(), Box<dyn std::error::Error>> {
    let output = PathBuf::from(std::env::var_os("REEL_TEXTURE_PROBE_OUTPUT").unwrap());
    fs::create_dir_all(&output)?;
    let options = Options {
        gxm_layout: true,
        ..Default::default()
    };
    let linear = image::Rgba32FImage::from_fn(8, 8, |x, y| {
        // Wide dark steps exercise transfer precision; black/white neighbors
        // distinguish decoding before filtering from decoding the filtered value.
        let value = if y < 4 {
            [0, 2, 7, 15, 31, 63, 127, 255][x as usize]
        } else if x % 2 == 0 {
            0
        } else {
            255
        };
        image::Rgba(decoded_pixel([value, value, value, 255], true))
    });
    for (name, format) in [
        ("filter-srgb", TextureFormat::SrgbRgb8),
        ("filter-linear", TextureFormat::LinearRgba16Float),
    ] {
        let descriptor = texture_descriptor(TextureLayout::identity([8, 8]), options, format)?;
        let payload = if format == TextureFormat::SrgbRgb8 {
            quantized_pixels(&linear, descriptor, Dither::None)
                .pixels()
                .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]])
                .collect()
        } else {
            linear
                .pixels()
                .flat_map(|pixel| pixel.0)
                .flat_map(|value| half::f16::from_f32(value).to_le_bytes())
                .collect::<Vec<_>>()
        };
        let mut bytes = TextureHeader::new(descriptor, payload.len() as u64)?
            .encode()
            .to_vec();
        bytes.extend_from_slice(&payload);
        fs::write(output.join(format!("{name}.reel-texture")), bytes)?;
    }
    // Keep all decoded RGB below the smallest alpha. The uncompressed CPU
    // control then obeys the same premultiplication contract before filtering.
    let descriptor = TextureDescriptor {
        format: TextureFormat::SrgbBc3Rgba,
        storage_layout: reel_core::texture::TextureStorageLayout::GxmBcMorton,
        mip_count: 1,
        source_encoding: ColorEncoding::Srgb,
        layout: TextureLayout::identity([8, 8]),
    };
    let mut rows = vec![0; 64];
    let mut morton = vec![0; 64];
    for index in 0..4 {
        let mut block = [0; 16];
        block[..2].copy_from_slice(&[255, 64]);
        let mut selectors = 0u64;
        for texel in 0..16 {
            selectors |= (((texel + index) % 8) as u64) << (texel * 3);
        }
        block[2..8].copy_from_slice(&selectors.to_le_bytes()[..6]);
        let color = ((4u16 << 11) | (16 << 5) | 10).to_le_bytes();
        block[8..10].copy_from_slice(&color);
        block[10..12].copy_from_slice(&color);
        rows[index * 16..index * 16 + 16].copy_from_slice(&block);
        let offset =
            descriptor
                .storage_layout
                .block_offset([8, 8], 16, index as u32 % 2, index as u32 / 2);
        morton[offset..offset + 16].copy_from_slice(&block);
    }
    let decoded = rgbcx::decode(8, 8, &rows, rgbcx::Format::Bc3)?;
    assert!(decoded.as_chunks::<4>().0.iter().all(|pixel| {
        decoded_pixel(*pixel, true)[..3]
            .iter()
            .all(|&channel| channel <= f32::from(pixel[3]) / 255.)
    }));
    for (name, format, storage_layout, payload) in [
        (
            "bc3-valid",
            TextureFormat::SrgbBc3Rgba,
            descriptor.storage_layout,
            morton,
        ),
        (
            "decoded-bc3-valid",
            TextureFormat::SrgbRgba8,
            Default::default(),
            decoded,
        ),
    ] {
        let descriptor = TextureDescriptor {
            format,
            storage_layout,
            ..descriptor
        };
        let mut bytes = TextureHeader::new(descriptor, payload.len() as u64)?
            .encode()
            .to_vec();
        bytes.extend_from_slice(&payload);
        fs::write(output.join(format!("{name}.reel-texture")), bytes)?;
    }
    Ok(())
}

#[test]
#[ignore = "requires REEL_TEXTURE_CAPTURE_DIR with comparisons.json and 960x544 RGBA captures"]
fn inspect_device_captures() -> Result<(), Box<dyn std::error::Error>> {
    #[derive(serde::Deserialize)]
    struct Comparison {
        name: String,
        reference: String,
        candidate: String,
        max_byte_error: Option<u8>,
    }
    let root = PathBuf::from(std::env::var_os("REEL_TEXTURE_CAPTURE_DIR").unwrap());
    let comparisons: Vec<Comparison> =
        serde_json::from_slice(&fs::read(root.join("comparisons.json"))?)?;
    let mut report = Vec::new();
    for comparison in comparisons {
        let reference = fs::read(root.join(format!("{}.rgba", comparison.reference)))?;
        let candidate = fs::read(root.join(format!("{}.rgba", comparison.candidate)))?;
        assert_eq!(reference.len(), 960 * 544 * 4);
        assert_eq!(candidate.len(), reference.len());
        let linear = image::Rgba32FImage::from_fn(960, 544, |x, y| {
            let at = (y as usize * 960 + x as usize) * 4;
            image::Rgba(decoded_pixel(
                reference[at..at + 4].try_into().unwrap(),
                true,
            ))
        });
        let metrics = measure_samples(&linear, |x, y| {
            let at = (y as usize * 960 + x as usize) * 4;
            decoded_pixel(candidate[at..at + 4].try_into().unwrap(), true)
        })
        .finish();
        let max_byte_error = reference
            .iter()
            .zip(&candidate)
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap();
        if let Some(limit) = comparison.max_byte_error {
            assert!(
                max_byte_error <= limit,
                "{}: byte error {max_byte_error} exceeds {limit}",
                comparison.name
            );
        }
        report.push(
            serde_json::json!({"comparison":comparison.name, "metrics":metrics,
            "max_byte_error":max_byte_error}),
        );
    }
    let json = serde_json::to_string_pretty(&report)?;
    fs::write(root.join("capture-metrics.json"), &json)?;
    println!("{json}");
    Ok(())
}
