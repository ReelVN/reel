//! Opt-in opaque-image experiments; these payloads are not production resource formats.
use super::*;
use reel_package::archive::{ArchiveKind, ArchiveWriter};
use std::{fs, io::Cursor, path::PathBuf};

#[test]
#[ignore = "requires REEL_TEXTURE_PROBE_INPUT and REEL_TEXTURE_PROBE_OUTPUT; shader prototypes only"]
fn inspect_shader_candidates() -> Result<(), Box<dyn std::error::Error>> {
    let input = PathBuf::from(std::env::var_os("REEL_TEXTURE_PROBE_INPUT").unwrap());
    let output = PathBuf::from(std::env::var_os("REEL_TEXTURE_PROBE_OUTPUT").unwrap());
    fs::create_dir_all(&output)?;
    let options = Options {
        gxm_layout: true,
        fallback: Some(Fallback::Rgba8),
        ..Default::default()
    };
    let (descriptor, linear) = prepare_linear(image::open(input)?, options, 0.5)?;
    assert!(
        linear.pixels().all(|pixel| pixel[3] == 1.),
        "these prototypes require opaque artwork"
    );
    let size = descriptor.layout.storage_size;
    let stride = size[0] as usize;
    let base = encode(&linear, descriptor, false)?.0;
    let base_pixels = rgbcx::decode(size[0], size[1], &base, rgbcx::Format::Bc1)?;
    let native = |blocks: &[u8], block_bytes: usize| {
        let mut payload = vec![0; blocks.len()];
        for y in 0..size[1] / 4 {
            for x in 0..size[0] / 4 {
                let from = (y as usize * stride / 4 + x as usize) * block_bytes;
                let to = descriptor
                    .storage_layout
                    .block_offset(size, block_bytes, x, y);
                payload[to..to + block_bytes].copy_from_slice(&blocks[from..from + block_bytes]);
            }
        }
        payload
    };
    let record = |name: &str,
                  payload: &[u8],
                  sample: &dyn Fn(u32, u32) -> [f32; 4]|
     -> Result<serde_json::Value, Box<dyn std::error::Error>> {
        let metrics = measure_samples(&linear, sample).finish();
        image::RgbImage::from_fn(linear.width(), linear.height(), |x, y| {
            let pixel = sample(x, y);
            image::Rgb(std::array::from_fn(|channel| {
                display(pixel[channel]).round() as u8
            }))
        })
        .save(output.join(format!("{name}.png")))?;
        fs::write(output.join(format!("{name}.prototype")), payload)?;
        let mut archive = ArchiveWriter::new(Cursor::new(Vec::new()), ArchiveKind::Resources)?;
        archive.add("image.prototype", &mut &payload[..])?;
        let bytes = archive.finish()?.into_inner().len();
        Ok(
            serde_json::json!({"candidate":name,"prototype_only":true,"payload_bytes":payload.len(),
            "archive_bytes":bytes,"acceptable":!metrics.needs_refinement(),"metrics":metrics}),
        )
    };
    let mut report = Vec::new();
    for scale in [1. / 32., 1. / 16., 1. / 8.] {
        let residual = image::RgbaImage::from_fn(size[0], size[1], |x, y| {
            let reference = linear.get_pixel(x.min(linear.width() - 1), y.min(linear.height() - 1));
            let at = (y as usize * stride + x as usize) * 4;
            image::Rgba(std::array::from_fn(|channel| {
                if channel == 3 {
                    return 255;
                }
                let difference = reference[channel] - f32::from(base_pixels[at + channel]) / 255.;
                ((0.5 + difference / (2. * scale)).clamp(0., 1.) * 255.).round() as u8
            }))
        });
        let blocks = rgbcx::encode_parallel(
            size[0],
            size[1],
            residual.as_raw(),
            rgbcx::Format::Bc1,
            rgbcx::Quality::High,
        )?;
        let decoded = rgbcx::decode(size[0], size[1], &blocks, rgbcx::Format::Bc1)?;
        let mut payload = scale.to_le_bytes().to_vec();
        payload.extend(native(&base, 8));
        payload.extend(native(&blocks, 8));
        let sample = |x: u32, y: u32| {
            let at = (y as usize * stride + x as usize) * 4;
            std::array::from_fn(|channel| {
                if channel == 3 {
                    return 1.;
                }
                (f32::from(base_pixels[at + channel]) / 255.
                    + (f32::from(decoded[at + channel]) / 255. * 2. - 1.) * scale)
                    .clamp(0., 1.)
            })
        };
        report.push(record(
            &format!("bc1-residual-{}", (1. / scale) as u32),
            &payload,
            &sample,
        )?);
    }
    fs::write(
        output.join("shader-candidates.json"),
        serde_json::to_vec_pretty(&report)?,
    )?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}
