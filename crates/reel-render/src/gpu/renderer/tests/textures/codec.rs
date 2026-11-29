//! Upload codecs decode once, before ordinary filtering and composition.
use super::*;
use std::sync::atomic::Ordering;

#[test]
#[ignore = "requires a BC-capable GPU and reads filtered pixels"]
fn ycocg_upload_matches_srgb_reference_through_crop_alpha_masks_and_effects() {
    let pool = r01_fixture::pool();
    let mut registry = ResourceRegistry::new(8, 65536).unwrap();
    let mut renderer = super::super::renderer(GpuLimits::default());
    assert!(
        renderer
            .gpu
            .device
            .features()
            .contains(wgpu::Features::TEXTURE_COMPRESSION_BC)
    );
    let layout = TextureLayout {
        logical_size: [32, 16],
        content_size: [11, 7],
        storage_size: [16, 16],
    };
    let register = |registry: &mut ResourceRegistry, descriptor, name: String, bytes: Vec<u8>| {
        let ticket = pool.reserve(bytes.capacity() as u64).unwrap();
        let handle = registry
            .register_texture(
                ResourceVersion {
                    key: AssetKey(name),
                    version: ContentVersion([0; 32]),
                },
                TexturePayload::new(descriptor, OwnedBytes::new(bytes, ticket).unwrap()).unwrap(),
            )
            .unwrap();
        registry.acquire(handle).unwrap()
    };
    let mut blocks = Vec::new();
    let mut expected = vec![0; 16 * 16 * 4];
    for by in 0..4usize {
        for bx in 0..4usize {
            // Exact constant endpoints and different neighboring scale codes
            // catch filtered metadata and the order of gamma and filtering.
            let code = [0u16, 1, 3][(bx + by) % 3];
            let r = 16 + bx as u16;
            let g = 32 + by as u16;
            let endpoint = (r << 11) | (g << 5) | code;
            let y = (35 + bx * 30 + by * 9) as u8;
            let mut block = [0; 16];
            block[0] = y;
            block[1] = y;
            block[8..10].copy_from_slice(&endpoint.to_le_bytes());
            block[10..12].copy_from_slice(&endpoint.to_le_bytes());
            blocks.extend(block);
            // Independent f64 reference, including the cache's UNORM write.
            let co = (f64::from((r << 3) | (r >> 2)) - 128.) / 255. / f64::from(code + 1);
            let cg = (f64::from((g << 2) | (g >> 4)) - 128.) / 255. / f64::from(code + 1);
            let luma = f64::from(y) / 255.;
            let rgb = [luma + co - cg, luma + cg, luma - co - cg];
            let color = [
                (rgb[0].clamp(0., 1.) * 255.).round() as u8,
                (rgb[1].clamp(0., 1.) * 255.).round() as u8,
                (rgb[2].clamp(0., 1.) * 255.).round() as u8,
                255,
            ];
            for y in by * 4..by * 4 + 4 {
                for x in bx * 4..bx * 4 + 4 {
                    expected[(y * 16 + x) * 4..(y * 16 + x + 1) * 4].copy_from_slice(&color);
                }
            }
        }
    }
    let reference = register(
        &mut registry,
        TextureDescriptor {
            storage_layout: TextureStorageLayout::Linear,
            mip_count: 1,
            format: TextureFormat::SrgbRgba8,
            layout,
            source_encoding: ColorEncoding::Srgb,
        },
        "codec-reference".into(),
        expected,
    );
    for storage_layout in [
        TextureStorageLayout::Linear,
        TextureStorageLayout::GxmBcMorton,
    ] {
        let mut payload = vec![0; blocks.len()];
        for y in 0..4 {
            for x in 0..4 {
                let from = ((y * 4 + x) * 16) as usize;
                let to = storage_layout.block_offset([16, 16], 16, x, y);
                payload[to..to + 16].copy_from_slice(&blocks[from..from + 16]);
            }
        }
        let lease = register(
            &mut registry,
            TextureDescriptor {
                storage_layout,
                mip_count: 1,
                format: TextureFormat::YCoCgBc3Rgb,
                layout,
                source_encoding: ColorEncoding::Srgb,
            },
            format!("codec-{storage_layout:?}"),
            payload,
        );
        let decodes = renderer
            .gpu
            .upload_creations
            .image_decodes
            .load(Ordering::Relaxed);
        for variant in [0, 1, 2, 3, 5, 6, 9, 10] {
            let render = |renderer: &mut Renderer, source: &ResourceLease| {
                let drawing = frame(source.clone(), variant, &pool);
                for _ in 0..16 {
                    match renderer.prepare(&drawing) {
                        Ok(prepared) => {
                            if source.texture_descriptor().unwrap().format
                                == TextureFormat::YCoCgBc3Rgb
                            {
                                let image = &prepared.images[&source.handle()];
                                assert_eq!(image.size, [16, 7]);
                                assert_eq!(image.texture_format, Some(TextureFormat::SrgbRgba8));
                                assert_eq!(image.residency.as_ref().unwrap().bytes(), 16 * 7 * 4);
                            }
                            return renderer.readback(prepared).unwrap();
                        }
                        Err(error) if error.is_retryable() => {
                            renderer
                                .gpu
                                .device
                                .poll(wgpu::PollType::wait_indefinitely())
                                .unwrap();
                            renderer.poll().unwrap();
                        }
                        Err(error) => panic!("codec preparation failed: {error:?}"),
                    }
                }
                panic!("codec upload did not finish");
            };
            let control = render(&mut renderer, &reference);
            let actual = render(&mut renderer, &lease);
            let error = control
                .iter()
                .zip(&actual)
                .flat_map(|(a, b)| a.iter().zip(b).map(|(a, b)| (a - b).abs()))
                .fold(0f32, f32::max);
            assert!(
                error < 0.005,
                "{storage_layout:?} variant={variant} error={error}"
            );
            assert_eq!(
                renderer
                    .gpu
                    .upload_creations
                    .image_decodes
                    .load(Ordering::Relaxed),
                decodes + 1,
                "resident images must not repeat the decode pass"
            );
        }
    }
}
