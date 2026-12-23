use super::*;
use reel_core::{
    identity::ContentVersion,
    test_support::{MemoryAsset, MemoryAssetIo},
};
use reel_package::resource_target::ResourceTarget;
use reel_ui::{peniko::ImageAlphaType, resources::ColorEncoding};

use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

const PNG: &[u8] = include_bytes!("../../../../tests/fixtures/assets/panels.png");
const JPEG: &[u8] = include_bytes!("../../../../tests/fixtures/assets/sun.jpg");
pub(crate) mod memory_reader;
mod packed;
mod streaming;
use memory_reader::MemoryReader;

pub(crate) fn with_reader(
    options: AssetOptions,
    create: impl FnOnce(WakeSignal) -> Box<dyn AssetIo>,
) -> Assets {
    Assets::with_io(options, |_, wake, _, _| {
        Ok::<_, std::convert::Infallible>(create(wake))
    })
    .unwrap()
}

pub(crate) fn cwd_assets(options: AssetOptions) -> Assets {
    Assets::directory(options, ResourceTarget::default().directory(".".into()))
}

pub(crate) fn fixture_directory() -> ResourceDirectory {
    ResourceTarget::default()
        .directory(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures"))
}

impl Service {
    fn open_adapters(&self) -> &Adapters {
        self.adapters
            .as_ref()
            .expect("expected an open asset service")
    }
}

#[test]
fn resident_assets_borrow_unused_metadata_capacity() {
    let options = AssetOptions {
        resident_bytes: 64,
        metadata_bytes: 32,
        ..AssetOptions::default()
    };
    let (metadata, resident) = options.resident_pools(true);
    let index = metadata.reserve(12).unwrap();
    let images = resident.reserve(74).unwrap();
    assert_eq!(resident.available_bytes(), 10);
    assert!(resident.reserve(11).is_err());
    assert!(metadata.reserve(11).is_err());
    drop(images);
    assert!(metadata.reserve(21).is_err());
    assert_eq!(resident.available_bytes(), 96 - index.bytes());
}

/// Supply compiled source/ASB definitions through the ordinary asset IO and
/// shader-envelope admission path used by the exported player.
pub(crate) fn prepared_effect_assets(
    products: &reel_engine::aside::source::EffectProducts,
) -> Assets {
    use reel_render::effect::{Language, compile_fragment};
    use reel_ui::resources::{EffectShaderDescriptor, EffectShaderFormat};
    with_reader(AssetOptions::default(), |wake| {
        let limits = QueueLimits {
            max_requests: 32,
            max_bytes: 64 << 20,
        };
        let input = BudgetPool::new(BudgetCategory::CpuInput, limits);
        let mut io = MemoryAssetIo::new(limits, limits, wake.clone());
        for definition in products.definitions() {
            {
                let (language, format) = (Language::Wgsl, EffectShaderFormat::Wgsl);
                let fragment = compile_fragment(&definition.program, language, 4 << 20).unwrap();
                let descriptor = EffectShaderDescriptor::with_textures(
                    definition.id,
                    format,
                    definition
                        .program
                        .parameters()
                        .iter()
                        .map(|p| p.ty)
                        .collect(),
                    definition.program.textures().len() as u32,
                    fragment.source_sampler,
                    fragment.output_type,
                    fragment.source.as_bytes(),
                )
                .unwrap();
                let bytes = descriptor
                    .encode_payload(fragment.source.as_bytes())
                    .unwrap();
                let version = ResourceVersion {
                    key: AssetKey(format.asset_path(definition.id)),
                    version: ContentVersion(*blake3::hash(&bytes).as_bytes()),
                };
                let bytes =
                    OwnedBytes::new(bytes.clone(), input.reserve(bytes.len() as u64).unwrap())
                        .unwrap();
                io.insert_asset(
                    version,
                    MemoryAsset {
                        bytes,
                        media_type: None,
                    },
                )
                .unwrap();
            }
        }
        Box::new(MemoryReader::new(io, wake, true, None))
    })
}

#[test]
fn prepared_texture_preserves_blocks_without_decode_workspace() {
    use reel_core::texture::*;
    for format in [
        TextureFormat::Rgba8,
        TextureFormat::Bc1Rgb,
        TextureFormat::Bc3Rgba,
    ] {
        let descriptor = TextureDescriptor {
            storage_layout: reel_core::texture::TextureStorageLayout::Linear,
            mip_count: 1,
            format,
            source_encoding: ColorEncoding::Srgb,
            layout: TextureLayout {
                logical_size: [192, 108],
                content_size: [96, 54],
                storage_size: [128, 64],
            },
        };
        let blocks = vec![0; descriptor.byte_len().unwrap() as usize];
        let mut bytes = TextureHeader::new(descriptor, blocks.len() as u64)
            .unwrap()
            .encode()
            .to_vec();
        bytes.extend_from_slice(&blocks);
        let assets = cwd_assets(AssetOptions {
            resident_bytes: 65536,
            input_bytes: 65536,
            decode_bytes: 0,
            ..Default::default()
        });
        let id = assets
            .request_encoded("prepared.reel-texture".into(), &bytes)
            .unwrap();
        let lease = load_until_done(&assets, id).unwrap();
        let actual = lease.texture_descriptor().expect("prepared texture");
        let data = lease.read_pixels().expect("prepared texture bytes");
        assert_eq!(actual, descriptor);
        assert_eq!(data.bytes(), blocks);
        assert_eq!(lease.image_size(), Some([192, 108]));
        assert_eq!(assets.temporary_pool().usage().peak_bytes, 0);
        assert_eq!(assets.output_pool().usage().bytes, bytes.len() as u64);
        drop(data);
        drop(lease);
        assets.cancel(id);
        assets.maintain();
        assert_eq!(assets.output_pool().usage().bytes, 0);
    }
}

fn encoded_address(assets: &Assets, id: LoadId) -> *const u8 {
    let service = assets.0.borrow();
    let Phase::Input(input) = &service.loads[&id].phase else {
        panic!("expected encoded image before admission")
    };
    input.as_slice().as_ptr()
}

#[test]
fn prepared_raster_moves_its_exact_pixels_into_the_ordinary_image_path() {
    let header = RasterHeader::new([2, 1]).unwrap();
    let pixels = [200, 44, 81, 127, 8, 17, 250, 0];
    let mut file = header.encode().to_vec();
    file.extend_from_slice(&pixels);
    let assets = memory_assets();
    let id = assets.request_encoded("source.png".into(), &file).unwrap();
    let address = encoded_address(&assets, id);
    let lease = load_until_done(&assets, id).unwrap();
    let descriptor = lease.image_descriptor().unwrap();
    assert_eq!([descriptor.width, descriptor.height], header.size());
    assert_eq!(descriptor.encoding, ColorEncoding::Srgb);
    assert_eq!(descriptor.alpha_type, ImageAlphaType::Alpha);
    let data = lease.read_pixels().unwrap();
    assert_eq!(data.bytes(), pixels);
    assert_eq!(
        data.bytes().as_ptr(),
        address.wrapping_add(RasterHeader::LEN)
    );
    assert_eq!(assets.temporary_pool().usage().peak_bytes, 0);
    assert_eq!(assets.output_pool().usage().bytes, file.len() as u64);

    let short = assets
        .request_encoded("short.png".into(), &file[..file.len() - 1])
        .unwrap();
    assert!(
        load_until_done(&assets, short)
            .unwrap_err()
            .contains("prepared raster")
    );

    let tight = cwd_assets(AssetOptions {
        resident_bytes: header.byte_len(),
        ..Default::default()
    });
    let id = tight.request_encoded("source.png".into(), &file).unwrap();
    let copied = load_until_done(&tight, id).unwrap().read_pixels().unwrap();
    assert_eq!(copied.bytes(), pixels);
    assert_eq!(tight.output_pool().usage().bytes, header.byte_len());
}

#[test]
fn prepared_texture_fast_path_avoids_probe_jobs_and_raw_payload_copies() {
    use reel_core::texture::*;
    let descriptor = TextureDescriptor {
        storage_layout: reel_core::texture::TextureStorageLayout::Linear,
        mip_count: 1,
        format: TextureFormat::Bc3Rgba,
        source_encoding: ColorEncoding::Linear,
        layout: TextureLayout::identity([64, 64]),
    };
    let blocks = vec![0; descriptor.byte_len().unwrap() as usize];
    let mut file = TextureHeader::new(descriptor, blocks.len() as u64)
        .unwrap()
        .encode()
        .to_vec();
    file.extend_from_slice(&blocks);
    for exact_budget in [false, true] {
        let assets = cwd_assets(AssetOptions {
            input_bytes: 65536,
            resident_bytes: if exact_budget {
                blocks.len() as u64
            } else {
                65536
            },
            decode_bytes: 65536,
            ..Default::default()
        });
        let id = assets
            .request_encoded("image.reel-texture".into(), &file)
            .unwrap();
        let address = encoded_address(&assets, id);
        assets.maintain();
        assert!(
            matches!(assets.0.borrow().loads[&id].phase, Phase::Decoding(..)),
            "a prepared texture needs no probe"
        );
        let lease = load_until_done(&assets, id).unwrap();
        assert!(lease.image_coverage().is_some());
        let bytes = lease.read_pixels().expect("prepared texture bytes");
        assert_eq!(bytes.bytes(), blocks);
        if exact_budget {
            assert_eq!(assets.output_pool().usage().bytes, blocks.len() as u64);
        } else {
            assert_eq!(
                bytes.bytes().as_ptr(),
                address.wrapping_add(TextureHeader::LEN),
                "raw payload retains the original read allocation"
            );
            assert_eq!(assets.0.borrow().storage.input.usage().bytes, 0);
        }
    }
}

#[test]
fn raw_texture_and_font_move_one_full_group_allocation_without_copy() {
    use reel_core::texture::*;
    let descriptor = TextureDescriptor {
        storage_layout: TextureStorageLayout::Linear,
        mip_count: 1,
        format: TextureFormat::Rgba8,
        source_encoding: ColorEncoding::Srgb,
        layout: TextureLayout::identity([8, 8]),
    };
    let payload = vec![3; descriptor.byte_len().unwrap() as usize];
    let mut encoded = TextureHeader::new(descriptor, payload.len() as u64)
        .unwrap()
        .encode()
        .to_vec();
    encoded.extend_from_slice(&payload);
    let limit = encoded.len() as u64;
    let group = BudgetGroup::new(limit);
    let limits = QueueLimits {
        max_requests: 32,
        max_bytes: limit,
    };
    let assets = memory_assets();
    {
        let mut service = assets.0.borrow_mut();
        service.storage.input = group.pool(BudgetCategory::CpuInput, limits);
        service.storage.output = group.pool(BudgetCategory::CpuOutput, limits);
    }
    let id = assets.request_encoded("raw".into(), &encoded).unwrap();
    let address = encoded_address(&assets, id);
    let lease = load_until_done(&assets, id).unwrap();
    let bytes = lease.read_pixels().expect("expected texture");
    assert_eq!(
        bytes.bytes().as_ptr(),
        address.wrapping_add(TextureHeader::LEN)
    );
    assert_eq!(group.usage().bytes, limit);
    assert_eq!(group.usage().peak_bytes, limit);
    drop(bytes);
    drop(lease);
    assert_eq!(group.usage().bytes, 0);

    let content = vec![5; 128];
    let address = content.as_ptr();
    let ticket = assets.0.borrow().storage.input.reserve(128).unwrap();
    let id = assets
        .enqueue(Load {
            reloadable: false,
            phase: Phase::Input(OwnedBytes::new(content, ticket).unwrap()),
            ..Load::new(
                AssetSource {
                    key: AssetKey("font".into()),
                    version: Some(ContentVersion([1; 32])),
                },
                AssetKind::Font,
            )
        })
        .unwrap();
    let lease = load_until_done(&assets, id).unwrap();
    let reel_ui::resources::ResourceView::Font(font) = lease.view() else {
        panic!("expected font")
    };
    assert_eq!(font.data().as_ptr(), address);
    assert_eq!(group.usage().bytes, 128);
    drop(lease);
    assert_eq!(group.usage().bytes, 0);
}

#[test]
fn small_png_metadata_uses_the_configured_decoder_budget() {
    use image::ImageEncoder;
    let pixels = vec![128; 19 * 5 * 4];
    let mut encoded = Vec::new();
    image::codecs::png::PngEncoder::new(&mut encoded)
        .write_image(&pixels, 19, 5, image::ExtendedColorType::Rgba8)
        .unwrap();
    let mut comment = b"tEXtComment\0".to_vec();
    comment.resize(16 << 10, b'x');
    let mut crc = flate2::Crc::new();
    crc.update(&comment);
    let mut chunk = ((comment.len() - 4) as u32).to_be_bytes().to_vec();
    chunk.extend(comment);
    chunk.extend(crc.sum().to_be_bytes());
    encoded.splice(33..33, chunk);
    for (limit, succeeds) in [(64 << 10, true), (1024, false)] {
        let assets = cwd_assets(AssetOptions {
            decode_bytes: limit,
            ..Default::default()
        });
        let id = assets.request_encoded("tiny.png".into(), &encoded).unwrap();
        let result = load_until_done(&assets, id);
        if succeeds {
            let lease = result.unwrap();
            let image = crate::test_image::data(&lease);
            assert_eq!([image.width, image.height], [19, 5]);
            assert_eq!(image.data.as_ref(), pixels);
            drop(lease);
        } else {
            assert!(
                result.is_err(),
                "metadata must remain within the configured budget"
            );
        }
        assets.cancel(id);
        assert_eq!(assets.temporary_pool().usage().bytes, 0);
        assert_eq!(assets.0.borrow().storage.input.usage().bytes, 0);
        assert_eq!(assets.0.borrow().storage.output.usage().bytes, 0);
    }
}

#[test]
fn pngs_with_fixed_metadata_decode_without_a_worker_probe() {
    for (color, channels) in [(png::ColorType::Rgb, 3), (png::ColorType::Rgba, 4)] {
        let expected = (0..19 * 5)
            .flat_map(|sample: u8| [25 + sample, 50 + sample, 75 + sample, 255])
            .collect::<Vec<_>>();
        let pixels = expected
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|pixel| pixel[..channels].iter().copied())
            .collect::<Vec<_>>();
        let mut encoded = Vec::new();
        let mut encoder = png::Encoder::new(&mut encoded, 19, 5);
        encoder.set_color(color);
        encoder.set_pixel_dims(Some(png::PixelDimensions {
            xppu: 2835,
            yppu: 2835,
            unit: png::Unit::Meter,
        }));
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&pixels)
            .unwrap();

        let assets = cwd_assets(AssetOptions::default());
        let id = assets.request_encoded("test".into(), &encoded).unwrap();
        assets.maintain();
        assert_eq!(assets.pending_image_size(id), Some([19, 5]));
        {
            let service = assets.0.borrow();
            let Phase::Decoding(_, size) = service.loads[&id].phase else {
                panic!("expected an admitted decode")
            };
            assert_eq!(size, [19, 5]);
            assert_eq!(service.storage.output.usage().bytes, expected.len() as u64);
            assert_eq!(service.open_adapters().image_jobs.len(), 1);
        }
        let lease = load_until_done(&assets, id).unwrap();
        assert_eq!(lease.read_pixels().unwrap().bytes(), expected);
    }
}

#[test]
fn qoi_decodes_into_reserved_pixels_without_a_worker_probe() {
    let expected = (0..19 * 5)
        .flat_map(|sample: u8| [25 + sample, 50 + sample, 75 + sample, sample])
        .collect::<Vec<_>>();
    for channels in [3, 4] {
        let pixels = expected
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|pixel| pixel[..channels].iter().copied())
            .collect::<Vec<_>>();
        let encoded = qoi::encode_to_vec(&pixels, 19, 5).unwrap();
        let assets = cwd_assets(AssetOptions {
            decode_bytes: 0,
            resident_bytes: expected.len() as u64,
            ..Default::default()
        });
        let id = assets
            .request_encoded("artwork.png".into(), &encoded)
            .unwrap();
        assets.maintain();
        {
            let service = assets.0.borrow();
            let Phase::Decoding(_, size) = service.loads[&id].phase else {
                panic!("expected an admitted decode")
            };
            assert_eq!(size, [19, 5]);
            assert_eq!(service.open_adapters().image_jobs.len(), 1);
        }
        let lease = load_until_done(&assets, id).unwrap();
        let decoded = lease.read_pixels().unwrap();
        for (&out, &source) in decoded
            .bytes()
            .as_chunks::<4>()
            .0
            .iter()
            .zip(expected.as_chunks::<4>().0)
        {
            assert_eq!(&out[..3], &source[..3]);
            assert_eq!(out[3], if channels == 3 { 255 } else { source[3] });
        }
        assert_eq!(assets.temporary_pool().usage().bytes, 0);
        assert_eq!(assets.0.borrow().storage.input.usage().bytes, 0);
    }

    let linear = qoi::Encoder::new(&expected, 19, 5)
        .unwrap()
        .with_colorspace(qoi::ColorSpace::Linear)
        .encode_to_vec()
        .unwrap();
    let shared = crate::artwork::decoder(std::io::Cursor::new(&linear), linear.len() as u64, 0);
    assert_eq!(
        shared.err().unwrap(),
        "QOI artwork requires sRGB color channels"
    );
    let assets = cwd_assets(AssetOptions::default());
    let id = assets
        .request_encoded("linear.qoi".into(), &linear)
        .unwrap();
    assert_eq!(
        load_until_done(&assets, id).err().unwrap(),
        "QOI artwork requires sRGB color channels"
    );
}

#[test]
fn bounded_pngs_separate_resident_pixels_from_codec_workspace() {
    let (width, height) = (640, 360);
    let expected = (0..width * height)
        .flat_map(|sample| {
            let shade = (sample % 95) as u8;
            [25 + shade, 50 + shade, 75 + shade, 255]
        })
        .collect::<Vec<_>>();
    for (color, channels) in [(png::ColorType::Rgb, 3), (png::ColorType::Rgba, 4)] {
        let pixels = expected
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|pixel| pixel[..channels].iter().copied())
            .collect::<Vec<_>>();
        let mut encoded = Vec::new();
        let mut encoder = png::Encoder::new(&mut encoded, width, height);
        encoder.set_color(color);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&pixels)
            .unwrap();

        for (decode_bytes, succeeds) in [(768 << 10, true), (128 << 10, false)] {
            let resident_bytes = expected.len() as u64;
            let assets = cwd_assets(AssetOptions {
                resident_bytes,
                decode_bytes,
                ..Default::default()
            });
            let id = assets
                .request_encoded("bounded.png".into(), &encoded)
                .unwrap();
            let result = load_until_done(&assets, id);
            if succeeds {
                let image = result.unwrap();
                assert_eq!(image.read_pixels().unwrap().bytes(), expected);
                assert_eq!(assets.output_pool().usage().bytes, resident_bytes);
            } else {
                assert_eq!(result.err().unwrap(), "image decode limit exceeded");
            }
            assert_eq!(assets.temporary_pool().usage().bytes, 0);
            assert_eq!(assets.output_pool().usage().bytes, 0);
        }
    }
}

#[test]
fn png_color_keys_and_palettes_decode_without_a_worker_probe() {
    let colors = [25, 50, 75, 1, 2, 3];
    for indexed in [false, true] {
        let mut encoded = Vec::new();
        let mut encoder = png::Encoder::new(&mut encoded, 2, 1);
        let pixels: &[u8] = if indexed {
            encoder.set_color(png::ColorType::Indexed);
            encoder.set_depth(png::BitDepth::One);
            encoder.set_palette(colors.to_vec());
            encoder.set_trns(vec![0]);
            &[0b0100_0000]
        } else {
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_trns(vec![0, 25, 0, 50, 0, 75]);
            &colors
        };
        encoder
            .write_header()
            .unwrap()
            .write_image_data(pixels)
            .unwrap();
        let assets = cwd_assets(AssetOptions::default());
        let id = assets.request_encoded("test".into(), &encoded).unwrap();
        assets.maintain();
        let service = assets.0.borrow();
        assert!(matches!(service.loads[&id].phase, Phase::Decoding(..)));
        assert_eq!(service.open_adapters().image_jobs.len(), 1);
        drop(service);
        let lease = load_until_done(&assets, id).unwrap();
        assert_eq!(
            lease.read_pixels().unwrap().bytes(),
            &[25, 50, 75, 0, 1, 2, 3, 255]
        );
    }
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
fn image_service(options: AssetOptions, threads: usize) -> Assets {
    let directory = ResourceTarget::default().directory(".".into());
    Assets::open(options, threads, |limits, wake, _, _| {
        Ok::<_, std::convert::Infallible>(Box::new(DirectoryIo::new(
            directory,
            BTreeMap::new(),
            limits,
            wake,
        )))
    })
    .unwrap()
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[test]
fn png_helpers_share_the_image_cpu_and_workspace_limits() {
    use image::ImageEncoder;
    let mut encoded = Vec::new();
    image::codecs::png::PngEncoder::new(&mut encoded)
        .write_image(
            &vec![128; 512 * 512 * 4],
            512,
            512,
            image::ExtendedColorType::Rgba8,
        )
        .unwrap();
    for (threads, pool_mib, requests, workers, helpers) in [
        (1, 8, 2, 1, 0),
        (2, 8, 2, 1, 0),
        (4, 8, 2, 2, 0),
        (16, 8, 8, 7, 1),
        (16, 2, 2, 2, 0),
    ] {
        let assets = image_service(
            AssetOptions {
                decode_bytes: pool_mib << 20,
                ..Default::default()
            },
            threads,
        );
        let ids: Vec<_> = (0..requests)
            .map(|index| assets.request_encoded(index.to_string(), &encoded).unwrap())
            .collect();
        assets.maintain();
        {
            let service = assets.0.borrow();
            let jobs = &service.open_adapters().image_jobs;
            assert_eq!(jobs.len(), workers);
            assert_eq!(jobs.values().filter(|job| job.png_helper).count(), helpers);
        }
        for id in ids {
            assert_eq!(
                load_until_done(&assets, id).unwrap().image_size(),
                Some([512, 512])
            );
        }
        assert_eq!(assets.temporary_pool().usage().tickets, 0);
    }
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[test]
fn independent_pngs_share_decode_workspace_and_cancellation_releases_the_slot() {
    let pixels = [25, 50, 75, 255].repeat(32 * 32);
    let mut encoded = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut encoded, 32, 32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&pixels)
            .unwrap();
    }
    let assets = image_service(
        AssetOptions {
            decode_bytes: 320 << 10,
            ..Default::default()
        },
        4,
    );
    let first = assets.request_encoded("first".into(), &encoded).unwrap();
    let second = assets.request_encoded("second".into(), &encoded).unwrap();
    let same = assets.request_encoded("first".into(), &encoded).unwrap();
    assets.maintain();
    {
        let service = assets.0.borrow();
        assert!(matches!(service.loads[&first].phase, Phase::Decoding(..)));
        assert!(matches!(service.loads[&second].phase, Phase::Decoding(..)));
        assert!(matches!(
            service.loads[&same].phase,
            Phase::Image(
                _,
                ImageStep::Decode(DecodePlan {
                    workspace: Workspace::Bounded { .. },
                    ..
                })
            )
        ));
        assert_eq!(service.open_adapters().image_jobs.len(), 2);
    }
    assets.cancel(first);
    for id in [second, same] {
        let image = load_until_done(&assets, id).unwrap();
        assert_eq!(image.read_pixels().unwrap().bytes(), pixels);
    }
    assert!(assets.0.borrow().open_adapters().image_jobs.is_empty());
    assert_eq!(assets.temporary_pool().usage().bytes, 0);
}

#[test]
fn static_webp_decodes_by_content_with_reserved_workspace() {
    let pixels = [1, 23, 45, 128].repeat(19 * 5);
    let mut encoded = Vec::new();
    image::codecs::webp::WebPEncoder::new_lossless(&mut encoded)
        .encode(&pixels, 19, 5, image::ExtendedColorType::Rgba8)
        .unwrap();
    for (decode_bytes, succeeds) in [(256 << 10, true), (64 << 10, false)] {
        let assets = cwd_assets(AssetOptions {
            decode_bytes,
            ..Default::default()
        });
        let id = assets
            .request_encoded("logical.png".into(), &encoded)
            .unwrap();
        let result = load_until_done(&assets, id);
        if succeeds {
            let lease = result.unwrap();
            let image = crate::test_image::data(&lease);
            assert_eq!([image.width, image.height], [19, 5]);
            assert_eq!(image.data.as_ref(), pixels);
        } else {
            assert_eq!(result.err().unwrap(), "image decode limit exceeded");
        }
        assets.cancel(id);
        assert_eq!(assets.temporary_pool().usage().bytes, 0);
    }
}

#[test]
fn lossless_and_extended_webp_submit_the_decode_directly() {
    let mut lossless = Vec::new();
    let pixels = [120, 30, 180, 210].repeat(19 * 5);
    image::codecs::webp::WebPEncoder::new_lossless(&mut lossless)
        .encode(&pixels, 19, 5, image::ExtendedColorType::Rgba8)
        .unwrap();
    let mut extended = lossless[..12].to_vec();
    extended.extend_from_slice(b"VP8X\x0a\0\0\0\x10\0\0\0\x12\0\0\x04\0\0");
    extended.extend_from_slice(&lossless[12..]);
    let riff_size = (extended.len() as u32 - 8).to_le_bytes();
    extended[4..8].copy_from_slice(&riff_size);

    let assets = cwd_assets(AssetOptions {
        decode_bytes: 32 << 20,
        ..Default::default()
    });
    for (key, bytes) in [("lossless", lossless), ("extended", extended)] {
        let id = assets.request_encoded(key.into(), &bytes).unwrap();
        assets.maintain();
        assert!(matches!(
            assets.0.borrow().loads[&id].phase,
            Phase::Decoding(..)
        ));
        let lease = load_until_done(&assets, id).unwrap();
        assert_eq!(lease.read_pixels().unwrap().bytes(), pixels);
    }
    assert_eq!(assets.temporary_pool().usage().bytes, 0);
}

#[test]
fn waiting_foreground_probe_keeps_the_workspace_draining() {
    let qoi = qoi::encode_to_vec([1, 2, 3, 255], 1, 1).unwrap();
    let mut raster = RasterHeader::new([1, 1]).unwrap().encode().to_vec();
    raster.extend_from_slice(&[4, 5, 6, 255]);
    let assets = cwd_assets(AssetOptions::default());
    // Hold a single byte to model work still finishing on another lane.
    let peer = assets.temporary_pool().reserve(1).unwrap();
    let jpeg = assets.request_encoded("first".into(), JPEG).unwrap();
    let png = assets.request_encoded("later".into(), PNG).unwrap();
    let direct = assets.request_encoded("direct".into(), &qoi).unwrap();
    let prepared = assets.request_encoded("prepared".into(), &raster).unwrap();
    assets.maintain();
    {
        let service = assets.0.borrow();
        assert!(matches!(
            service.loads[&jpeg].phase,
            Phase::Image(_, ImageStep::Probe)
        ));
        assert!(matches!(
            service.loads[&png].phase,
            Phase::Image(_, ImageStep::Decode(_))
        ));
        assert!(matches!(service.loads[&direct].phase, Phase::Decoding(..)));
    }
    let pixels = load_until_done(&assets, prepared).unwrap();
    assert_eq!(pixels.read_pixels().unwrap().bytes(), &[4, 5, 6, 255]);
    assets.cancel(jpeg);
    load_until_done(&assets, png).unwrap();
    load_until_done(&assets, direct).unwrap();

    // No other job remains to wake the service when this external ticket drops.
    let jpeg = assets.request_encoded("last".into(), JPEG).unwrap();
    assets.maintain();
    assert!(!assets.needs_poll());
    drop(peer);
    assert!(assets.needs_poll());
    load_until_done(&assets, jpeg).unwrap();
    assert_eq!(assets.temporary_pool().usage().tickets, 0);
}

#[test]
fn jpeg_paths_use_the_same_pixels_as_artwork_tools() {
    let mut grayscale = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut grayscale, 95)
        .encode(&[0, 48, 94, 238], 2, 2, image::ExtendedColorType::L8)
        .unwrap();
    let mut rgb = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut rgb, 95)
        .encode(
            &[20, 40, 90].repeat(4),
            2,
            2,
            image::ExtendedColorType::Rgb8,
        )
        .unwrap();
    // Explicit component identifiers distinguish RGB from YCbCr in JPEG.
    let frame = rgb
        .windows(2)
        .position(|bytes| bytes == [0xff, 0xc0])
        .unwrap();
    let scan = rgb
        .windows(2)
        .position(|bytes| bytes == [0xff, 0xda])
        .unwrap();
    for (index, component) in b"RGB".iter().copied().enumerate() {
        rgb[frame + 10 + 3 * index] = component;
        rgb[scan + 5 + 2 * index] = component;
    }
    let assets = cwd_assets(AssetOptions::default());
    for (key, jpeg) in [("color", JPEG), ("grayscale", &grayscale), ("rgb", &rgb)] {
        let expected = image::load_from_memory_with_format(jpeg, image::ImageFormat::Jpeg)
            .unwrap()
            .into_rgba8();
        let id = assets.request_encoded(key.into(), jpeg).unwrap();
        let lease = load_until_done(&assets, id).unwrap();
        assert_eq!(lease.read_pixels().unwrap().bytes(), expected.as_raw());
    }
    assert_eq!(assets.temporary_pool().usage().bytes, 0);
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[test]
fn simple_webp_shares_bounded_decode_lanes_without_a_probe() {
    // Red 2 × 2 image encoded by FFmpeg's libwebp encoder.
    const VP8: &[u8] = &[
        0x52, 0x49, 0x46, 0x46, 0x3c, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50, 0x56, 0x50, 0x38,
        0x20, 0x30, 0x00, 0x00, 0x00, 0xd0, 0x01, 0x00, 0x9d, 0x01, 0x2a, 0x02, 0x00, 0x02, 0x00,
        0x02, 0x00, 0x34, 0x25, 0xa0, 0x02, 0x74, 0xba, 0x01, 0xf8, 0x00, 0x03, 0xb0, 0x00, 0xfe,
        0xf0, 0xe8, 0xf7, 0xff, 0x20, 0xb9, 0x61, 0x75, 0xc8, 0xd7, 0xff, 0x20, 0x3f, 0xe4, 0x07,
        0xfc, 0x80, 0xff, 0xf8, 0xf2, 0x00, 0x00, 0x00,
    ];
    let expected = image::load_from_memory_with_format(VP8, image::ImageFormat::WebP)
        .unwrap()
        .into_rgba8();
    let assets = image_service(AssetOptions::default(), 4);
    let first = assets.request_encoded("first".into(), VP8).unwrap();
    let second = assets.request_encoded("second".into(), VP8).unwrap();
    assets.maintain();
    {
        let service = assets.0.borrow();
        for id in [first, second] {
            let Phase::Decoding(_, size) = service.loads[&id].phase else {
                panic!("expected an admitted decode")
            };
            assert_eq!(size, [2, 2]);
        }
        assert_eq!(service.open_adapters().image_jobs.len(), 2);
        assert!(service.storage.temporary.usage().bytes < service.storage.options.decode_bytes);
    }
    for id in [first, second] {
        let lease = load_until_done(&assets, id).unwrap();
        assert_eq!(
            lease.read_pixels().unwrap().bytes(),
            expected.as_raw().as_slice()
        );
    }
    assert_eq!(assets.temporary_pool().usage().bytes, 0);

    let small = cwd_assets(AssetOptions {
        decode_bytes: 256 << 10,
        ..Default::default()
    });
    let id = small.request_encoded("small".into(), VP8).unwrap();
    small.maintain();
    assert!(matches!(
        small.0.borrow().loads[&id].phase,
        Phase::Probing(..)
    ));
    let lease = load_until_done(&small, id).unwrap();
    assert_eq!(
        lease.read_pixels().unwrap().bytes(),
        expected.as_raw().as_slice()
    );
}

pub(super) fn load_until_done(assets: &Assets, id: LoadId) -> Result<ResourceLease, String> {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        assets.maintain();
        if let Some(lease) = assets.take_ready(id)? {
            return Ok(lease);
        }
        assert!(std::time::Instant::now() < deadline, "asset worker stalled");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn retained_assets_preserve_provenance_and_fixed_versions() {
    let assets = memory_assets();
    let file = load_until_done(
        &assets,
        assets
            .request("assets/panels.png", AssetKind::Image)
            .unwrap(),
    )
    .unwrap();
    let saved = assets.retained_asset(&file).unwrap();
    assert_eq!(saved.version, *file.version());
    assert_eq!(saved.kind, RetainedAssetKind::Image);
    let reloaded = load_until_done(
        &assets,
        assets
            .request_version(saved.version.clone(), AssetKind::Image)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(reloaded.version(), file.version());
    let encoded = load_until_done(
        &assets,
        assets
            .request_encoded("assets/panels.png".into(), PNG)
            .unwrap(),
    )
    .unwrap();
    assert!(
        assets.retained_asset(&encoded).is_none(),
        "a matching key cannot turn author bytes into a reloadable asset"
    );
    let wrong = ResourceVersion {
        version: ContentVersion([0x55; 32]),
        ..saved.version
    };
    assert!(
        load_until_done(
            &assets,
            assets.request_version(wrong, AssetKind::Image).unwrap()
        )
        .is_err(),
        "restore silently substituted the current asset"
    );
    let invalid = memory_assets_with_description(Some(None));
    assert!(
        load_until_done(
            &invalid,
            invalid
                .request_version(file.version().clone(), AssetKind::Image)
                .unwrap(),
        )
        .unwrap_err()
        .contains("described a different version"),
        "the host erased the fixed version when Describe omitted it"
    );
}

#[test]
fn prepared_versions_share_only_live_matching_kinds_and_respect_explicit_retirement() {
    let assets = memory_assets();
    let first = load_until_done(
        &assets,
        assets
            .request("assets/panels.png", AssetKind::Image)
            .unwrap(),
    )
    .unwrap();
    let weak = first.downgrade();
    let shared = load_until_done(
        &assets,
        assets
            .request("assets/panels.png", AssetKind::Image)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(first.handle(), shared.handle());
    assert_eq!(assets.output_pool().usage().bytes, 160 * 90 * 4);
    let font = load_until_done(
        &assets,
        assets
            .request("assets/panels.png", AssetKind::Font)
            .unwrap(),
    )
    .unwrap();
    assert!(matches!(
        font.view(),
        reel_ui::resources::ResourceView::Font(_)
    ));
    assert_ne!(first.handle(), font.handle());
    first.prohibit_new_leases();
    assert!(weak.upgrade().is_none());
    let replacement = load_until_done(
        &assets,
        assets
            .request("assets/panels.png", AssetKind::Image)
            .unwrap(),
    )
    .unwrap();
    assert_ne!(first.handle(), replacement.handle());
    assert_eq!(first.version(), replacement.version());
    assert!(!replacement.is_retired());
    drop((first, shared, font));
    assert!(weak.is_released());

    // The accepted frame still owns this identity while another stage prepares.
    assert!(replacement.discard_uploaded_pixels());
    let stage = assets
        .request_stage_asset("assets/panels.png".into(), AssetKind::Image)
        .unwrap();
    assets.maintain(); // Submit the description.
    assets.maintain(); // Resolve the fixed version without a second payload read.
    let stage = assets.take_ready(stage).unwrap().unwrap();
    assert_eq!(stage.handle(), replacement.handle());
    assert!(!stage.pixels_resident());
    assert_eq!(assets.0.borrow().storage.input.usage().bytes, 0);
    assert_eq!(assets.output_pool().usage().bytes, 0);

    // The renderer may have to recover the pixels after GPU cache eviction.
    let recovered = load_until_done(
        &assets,
        assets
            .request_version(stage.version().clone(), AssetKind::Image)
            .unwrap(),
    )
    .unwrap();
    assert_ne!(recovered.handle(), stage.handle());
    assert_eq!(recovered.version(), stage.version());
    assert!(recovered.pixels_resident());
    stage.restore_pixels(&recovered).unwrap();
    assert!(stage.pixels_resident());
    drop((stage, recovered, replacement));
    assert_eq!(assets.output_pool().usage().bytes, 0);
}

#[test]
fn loose_resources_share_within_a_launch_and_reopen_on_the_next_launch() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let path = root.join("current.png");
    std::fs::write(&path, PNG).unwrap();
    let assets = Assets::directory(
        AssetOptions::default(),
        ResourceTarget::default().directory(root.to_owned()),
    );
    let first = load_until_done(
        &assets,
        assets.request("current.png", AssetKind::Image).unwrap(),
    )
    .unwrap();
    let shared = load_until_done(
        &assets,
        assets.request("current.png", AssetKind::Image).unwrap(),
    )
    .unwrap();
    assert_eq!(first.handle(), shared.handle());
    let identity = first.version().clone();
    drop((first, shared));
    assert_eq!(assets.output_pool().usage().bytes, 0);
    assets.close();
    drop(assets);
    std::fs::write(&path, JPEG).unwrap();
    let assets = Assets::directory(
        AssetOptions::default(),
        ResourceTarget::default().directory(root.to_owned()),
    );
    let changed = load_until_done(
        &assets,
        assets
            .request_version(identity.clone(), AssetKind::Image)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(*changed.version(), identity);
    assert_eq!(changed.image_size(), Some([96, 96]));
    drop(changed);
    assert_eq!(assets.output_pool().usage().bytes, 0);
    drop(assets);
}

pub(crate) fn memory_assets() -> Assets {
    memory_assets_with_description(None)
}
fn memory_assets_with_description(version: Option<Option<ContentVersion>>) -> Assets {
    with_reader(AssetOptions::default(), |wake| {
        let limits = QueueLimits {
            max_requests: 32,
            max_bytes: 768 << 20,
        };
        let pool = BudgetPool::new(BudgetCategory::CpuInput, limits);
        let mut io = MemoryAssetIo::new(limits, limits, wake.clone());
        for (key, bytes) in [("assets/panels.png", PNG), ("assets/sun.jpg", JPEG)] {
            io.insert_asset(
                ResourceVersion {
                    key: AssetKey(key.into()),
                    version: ContentVersion(*blake3::hash(bytes).as_bytes()),
                },
                MemoryAsset {
                    bytes: OwnedBytes::new(
                        bytes.to_vec(),
                        pool.reserve(bytes.len() as u64).unwrap(),
                    )
                    .unwrap(),
                    media_type: None,
                },
            )
            .unwrap();
        }
        Box::new(MemoryReader::new(io, wake, true, version))
    })
}

#[test]
fn concurrent_images_share_decode_capacity_and_source_identities() {
    let mut versions = Vec::new();
    let (packaged, _fixture) = packed::packaged_assets(64 << 20);
    for assets in [
        Assets::directory(AssetOptions::default(), fixture_directory()),
        memory_assets(),
        packaged,
    ] {
        let (send, receive) = mpsc::channel();
        assets.set_waker(Arc::new(move || {
            let _ = send.send(());
        }));
        let ids = [
            assets
                .request("assets/panels.png", AssetKind::Image)
                .unwrap(),
            assets.request("assets/sun.jpg", AssetKind::Image).unwrap(),
        ];
        let mut leases = [None, None];
        while leases.iter().any(Option::is_none) {
            assets.maintain();
            for (index, id) in ids.into_iter().enumerate() {
                if leases[index].is_none() {
                    leases[index] = assets.take_ready(id).unwrap();
                }
            }
            if leases.iter().any(Option::is_none) {
                receive
                    .recv_timeout(Duration::from_secs(10))
                    .expect("resource progress must wake host");
            }
        }
        let leases = leases.map(Option::unwrap);
        let actual = leases
            .iter()
            .map(|lease| lease.version().clone())
            .collect::<Vec<_>>();
        versions.push(actual);
        for (lease, size) in leases.iter().zip([[160, 90], [96, 96]]) {
            let image = crate::test_image::data(lease);
            assert_eq!([image.width, image.height], size);
        }
        let output = assets.output_pool();
        assert_eq!(output.usage().bytes, (160 * 90 + 96 * 96) * 4);
        assert_eq!(
            assets.temporary_pool().usage().bytes,
            assets.0.borrow().storage.io_workspace_bytes
        );
        assert_eq!(assets.0.borrow().storage.input.usage().bytes, 0);
        assert_eq!(assets.0.borrow().storage.completion.usage().bytes, 0);
        assert!(!assets.needs_poll());
        assets.close();
        assets.0.borrow().wake.wake(); // A worker may finish after service shutdown.
        assert!(
            !assets.needs_poll(),
            "a closed service must not keep the host polling"
        );
        assert!(
            output.usage().bytes > 0,
            "closing IO must preserve frame-owned pixels"
        );
        drop(leases);
        assert_eq!(output.usage().bytes, 0);
        let late = assets
            .request("assets/panels.png", AssetKind::Image)
            .unwrap_err();
        assert_eq!(late.code, RejectCode::Unavailable);
    }
    assert_eq!(
        versions[1], versions[2],
        "published digests agree across memory and archives"
    );
    assert_eq!(
        versions[0].iter().map(|v| &v.key).collect::<Vec<_>>(),
        versions[1].iter().map(|v| &v.key).collect::<Vec<_>>()
    );
}

#[test]
fn request_storage_charges_owned_key_capacity_and_returns_on_retirement() {
    let assets = cwd_assets(AssetOptions {
        metadata_bytes: 32 << 10,
        ..Default::default()
    });
    let pool = assets.0.borrow().storage.metadata.clone();
    let baseline = pool.usage().bytes;
    let mut key = String::with_capacity(24 << 10);
    key.push('a');
    let first = assets.request(key, AssetKind::Bytes).unwrap();
    assert!(pool.usage().bytes >= baseline + (24 << 10));
    let busy = assets
        .request_encoded("b".repeat(10 << 10), PNG)
        .unwrap_err();
    assert_eq!(busy.code, RejectCode::Busy);
    assert!(!assets.pending_io(), "rejection must release input");
    let second = assets.request("s", AssetKind::Bytes).unwrap();
    assert_eq!(second.0, first.0 + 1);
    assets.cancel(first);
    assert!(assets.wake_signal().is_pending());
    assets.cancel(second);
    assert_eq!(pool.usage().bytes, baseline);
    let id = assets.request_encoded("b".repeat(10 << 10), PNG).unwrap();
    assets.cancel(id);
    assert_eq!(pool.usage().bytes, baseline);
    assert_eq!(
        assets
            .request("x".repeat(32 << 10), AssetKind::Bytes)
            .unwrap_err()
            .code,
        RejectCode::InvalidRequest
    );
    assert_eq!(pool.usage().bytes, baseline);
}

#[test]
fn io_completions_keep_their_request_identity_when_neighbours_are_cancelled() {
    let assets = memory_assets();
    let requests = (0..32)
        .map(|index| {
            let path = if index % 2 == 0 {
                "assets/panels.png"
            } else {
                "assets/sun.jpg"
            };
            (assets.request(path, AssetKind::Bytes).unwrap(), path)
        })
        .collect::<Vec<_>>();
    assets.maintain();
    assert_eq!(
        assets.0.borrow().open_adapters().io_loads.len(),
        requests.len()
    );
    for (id, _) in requests.iter().copied().step_by(4) {
        assets.cancel(id);
    }
    assets.maintain();
    for (id, _) in requests.iter().copied().skip(1).step_by(4) {
        assets.cancel(id);
    }
    assets.maintain();
    for (index, (id, path)) in requests.into_iter().enumerate() {
        if index % 4 < 2 {
            continue;
        }
        let (version, bytes) = assets.take_bytes(id).unwrap().unwrap();
        assert_eq!(version.key.0, path);
        assert_eq!(
            bytes.as_slice(),
            if path.ends_with(".png") { PNG } else { JPEG }
        );
    }
    let service = assets.0.borrow();
    assert!(service.open_adapters().io_loads.is_empty());
    assert!(service.loads.is_empty());
    assert_eq!(service.storage.completion.usage().tickets, 0);
}

#[test]
fn concurrent_font_requests_share_one_resident_allocation() {
    const FONT: &[u8] = crate::TEST_LATIN_FONT;
    let assets = with_reader(
        AssetOptions {
            resident_bytes: FONT.len() as u64,
            ..Default::default()
        },
        |wake| {
            let limits = QueueLimits {
                max_requests: 32,
                max_bytes: 1 << 20,
            };
            let pool = BudgetPool::new(BudgetCategory::CpuInput, limits);
            let mut io = MemoryAssetIo::new(limits, limits, wake.clone());
            io.insert_asset(
                ResourceVersion {
                    key: AssetKey("font.ttf".into()),
                    version: ContentVersion(*blake3::hash(FONT).as_bytes()),
                },
                MemoryAsset {
                    bytes: OwnedBytes::new(FONT.to_vec(), pool.reserve(FONT.len() as u64).unwrap())
                        .unwrap(),
                    media_type: None,
                },
            )
            .unwrap();
            Box::new(MemoryReader::new(io, wake, true, None))
        },
    );
    let first = assets.request("font.ttf", AssetKind::Font).unwrap();
    let second = assets.request("font.ttf", AssetKind::Font).unwrap();
    for _ in 0..3 {
        assets.maintain();
    }
    let first = assets.take_ready(first).unwrap().unwrap();
    let second = assets.take_ready(second).unwrap().unwrap();
    assert_eq!(first.handle(), second.handle());
    assert_eq!(assets.output_pool().usage().bytes, FONT.len() as u64);
    assert_eq!(assets.0.borrow().storage.input.usage().bytes, 0);
    drop((first, second));
    assert_eq!(assets.output_pool().usage().bytes, 0);
}

#[test]
fn worker_stream_reads_ranges_seeks_and_cancels_through_the_shared_asset_service() {
    use std::io::{Read, Seek, SeekFrom};
    let (packaged, _fixture) = packed::packaged_assets(1024);
    for assets in [
        Assets::directory(
            AssetOptions {
                input_bytes: 1024,
                ..Default::default()
            },
            fixture_directory(),
        ),
        memory_assets(),
        packaged,
    ] {
        let (control, mut reader) = assets.stream("assets/panels.png").unwrap();
        let worker = std::thread::spawn(move || {
            let length = reader.open().unwrap();
            let mut first = [0; 8];
            reader.read_exact(&mut first).unwrap();
            assert_eq!(&first, &PNG[..8]);
            reader.seek(SeekFrom::End(-11)).unwrap();
            let mut tail = Vec::new();
            reader.read_to_end(&mut tail).unwrap();
            assert_eq!(tail, &PNG[PNG.len() - 11..]);
            reader.seek(SeekFrom::Start(0)).unwrap();
            let mut all = Vec::new();
            reader.read_to_end(&mut all).unwrap();
            assert_eq!(all, PNG);
            assert_eq!(length, PNG.len() as u64);
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !worker.is_finished() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
        worker.join().unwrap();
        drop(control);
        assets.maintain();
        assert_eq!(assets.0.borrow().storage.input.usage().bytes, 0);
        assert_eq!(assets.0.borrow().storage.completion.usage().bytes, 0);
        let (control, mut reader) = assets.stream("assets/panels.png").unwrap();
        control.cancel();
        assert_eq!(
            reader.open().unwrap_err().kind(),
            std::io::ErrorKind::BrokenPipe
        );
        drop(reader);
        drop(control);
        assets.maintain();
        let (_, mut reader) = assets.stream("assets/panels.png").unwrap();
        assets.close();
        assert_eq!(
            reader.open().unwrap_err().kind(),
            std::io::ErrorKind::BrokenPipe
        );
    }
}

#[test]
fn stream_input_headroom_survives_full_ordinary_admission_and_tiny_budgets() {
    use std::io::Read;
    for bytes in 0..=8u64 {
        let (assets, _fixture) = packed::packaged_assets(bytes);
        let ordinary = assets.0.borrow().storage.options.ordinary_input_bytes();
        let held = assets.0.borrow().storage.input.reserve(ordinary).unwrap();
        assert!(
            assets
                .request_encoded("too-large".into(), &vec![0; ordinary as usize + 1])
                .unwrap_err()
                .message
                .contains("capacity")
        );
        if bytes < 4 {
            assert!(assets.stream("assets/panels.png").is_err());
            continue;
        }
        let mut workers = Vec::new();
        for _ in 0..4 {
            let (_, mut reader) = assets.stream("assets/panels.png").unwrap();
            workers.push(std::thread::spawn(move || {
                let mut prefix = [0; 8];
                reader.read_exact(&mut prefix).unwrap();
                assert_eq!(&prefix, &PNG[..8]);
            }));
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while workers.iter().any(|worker| !worker.is_finished()) {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        for worker in workers {
            worker.join().unwrap();
        }
        assets.maintain();
        let service = assets.0.borrow();
        assert_eq!(service.storage.input.usage().bytes, ordinary);
        assert_eq!(service.storage.stream_input.usage().bytes, 0);
        assert!(service.storage.stream_input.usage().peak_bytes <= bytes / 4);
        assert_eq!(service.storage.completion.usage().bytes, 0);
        drop(service);
        drop(held);
    }
}

#[test]
fn catalog_batch_keeps_ready_bytes_when_the_parse_queue_fills() {
    use crate::localization::AssetCatalogLoader;
    use reel_engine::localization::CatalogLoader;

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("en.ftl"), "hello = Hello\n").unwrap();
    let assets = Assets::directory(
        AssetOptions::default(),
        ResourceTarget::default().directory(dir.path().to_owned()),
    );
    let mut loader = AssetCatalogLoader::new(assets.clone(), Default::default());
    let ids: Vec<_> = (0..=assets.worker_limits().max_requests)
        .map(|_| loader.load("en", "en.ftl").unwrap())
        .collect();
    // Deliver every read before the first parser pass, one more than the
    // parser can hold even if its worker finishes the earlier requests.
    let deadline = Instant::now() + Duration::from_secs(10);
    while !assets
        .0
        .borrow()
        .loads
        .values()
        .all(|load| matches!(load.phase, Phase::Bytes(..)))
    {
        assets.maintain();
        assert!(Instant::now() < deadline, "catalog reads stalled");
        std::thread::yield_now();
    }
    loader.maintain();
    assert!(loader.poll(*ids.last().unwrap()).is_none());
    for id in ids {
        loop {
            loader.maintain();
            if let Some(result) = loader.poll(id) {
                result.unwrap();
                break;
            }
            assert!(Instant::now() < deadline, "catalog parsing stalled");
            std::thread::yield_now();
        }
    }
    assert!(!assets.pending_io());
}

#[test]
fn idle_asset_service_preserves_external_wakes_without_polling_empty_workers() {
    let assets = cwd_assets(AssetOptions::default());
    assets.maintain();
    let before = assets.0.borrow().pumps;
    for _ in 0..4096 {
        assets.maintain();
    }
    assert_eq!(assets.0.borrow().pumps, before);
    println!(
        "idle_assets maintenance_calls=4096 worker_pumps={}",
        assets.0.borrow().pumps - before
    );
    assets.0.borrow().wake.wake();
    assets.maintain();
    assert_eq!(assets.0.borrow().pumps, before + 1);
    let completion = assets.0.borrow().storage.completion.reserve(64).unwrap();
    assets.maintain();
    assert_eq!(assets.0.borrow().pumps, before + 2);
    drop(completion);
    assets.maintain();
    assert_eq!(assets.0.borrow().pumps, before + 2);
}

#[test]
fn host_drains_cancelled_worker_completions_without_waking_settled_images() {
    let assets = cwd_assets(AssetOptions::default());
    let (send, wake) = mpsc::channel();
    assets.set_waker(Arc::new(move || {
        let _ = send.send(());
    }));
    let mut images = crate::images::Images::new(assets.clone());
    assert!(images.poll().unwrap());
    assert!(!images.has_result_pending());

    // A shared-service consumer starts work after the image demand has settled.
    let request = assets.request_encoded("cancelled.png".into(), PNG).unwrap();
    assets.maintain();
    wake.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(assets.0.borrow().storage.completion.usage().tickets, 1);
    assert_eq!(assets.0.borrow().open_adapters().image_jobs.len(), 1);
    assets.cancel(request);
    assert!(assets.0.borrow().loads.is_empty());
    assert!(
        assets
            .0
            .borrow()
            .open_adapters()
            .image_jobs
            .values()
            .all(|ticket| ticket.waiter.is_none())
    );
    assert!(assets.pending_io());
    assert!(!images.has_result_pending());
    assert!(assets.needs_poll());

    // Draining a worker terminal can itself notify peers about released capacity.
    let mut polls = 0;
    while assets.needs_poll() || assets.pending_io() {
        assert!(polls < 4, "cancelled worker left resource cleanup runnable");
        assets.maintain();
        assert!(!images.has_result_pending());
        polls += 1;
    }
    let service = assets.0.borrow();
    assert!(service.open_adapters().image_jobs.is_empty());
    for pool in [
        &service.storage.completion,
        &service.storage.input,
        &service.storage.output,
        &service.storage.temporary,
    ] {
        assert_eq!(pool.usage().tickets, 0);
        assert_eq!(pool.usage().bytes, 0);
    }
    assert!(images.loaded.is_empty());
    println!(
        "settled_cancelled_worker cleanup_polls={polls} completion_tickets=0 wake_pending=false"
    );
}
