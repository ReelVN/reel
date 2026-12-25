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
        let input = BudgetPool::new(limits.max_bytes);
        let mut io = MemoryAssetIo::new(limits, wake.clone());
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
                let bytes = OwnedBytes::new(bytes.clone(), &input, Domain::Archive).unwrap();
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
        assert_eq!(assets.temporary_pool().usage().bytes, 0);
    }
}

#[test]
fn waiting_foreground_probe_keeps_the_workspace_draining() {
    let qoi = qoi::encode_to_vec([1, 2, 3, 255], 1, 1).unwrap();
    let mut raster = RasterHeader::new([1, 1]).unwrap().encode().to_vec();
    raster.extend_from_slice(&[4, 5, 6, 255]);
    let assets = cwd_assets(AssetOptions::default());
    // Hold a single byte to model work still finishing on another lane.
    let peer = OwnedBytes::with_capacity(1, &assets.temporary_pool(), Domain::Decode).unwrap();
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

    let jpeg = assets.request_encoded("last".into(), JPEG).unwrap();
    assets.maintain();
    assert!(!assets.needs_poll());
    drop(peer);
    assert!(assets.needs_poll());
    load_until_done(&assets, jpeg).unwrap();
    assert_eq!(assets.temporary_pool().usage().bytes, 0);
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
    let usage = assets.temporary_pool().usage();
    assert_eq!(usage.bytes, 0);
    assert!(usage.peak_bytes > 0 && usage.peak_bytes < AssetOptions::default().decode_bytes);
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

pub(crate) fn memory_assets() -> Assets {
    memory_assets_with_description(None)
}
fn memory_assets_with_description(version: Option<Option<ContentVersion>>) -> Assets {
    with_reader(AssetOptions::default(), |wake| {
        let limits = QueueLimits {
            max_requests: 32,
            max_bytes: 768 << 20,
        };
        let pool = BudgetPool::new(limits.max_bytes);
        let mut io = MemoryAssetIo::new(limits, wake.clone());
        for (key, bytes) in [("assets/panels.png", PNG), ("assets/sun.jpg", JPEG)] {
            io.insert_asset(
                ResourceVersion {
                    key: AssetKey(key.into()),
                    version: ContentVersion(*blake3::hash(bytes).as_bytes()),
                },
                MemoryAsset {
                    bytes: OwnedBytes::new(bytes.to_vec(), &pool, Domain::Archive).unwrap(),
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
