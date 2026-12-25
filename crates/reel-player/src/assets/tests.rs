use super::*;
use reel_core::{
    identity::ContentVersion,
    test_support::{MemoryAsset, MemoryAssetIo},
};
use reel_package::resource_target::ResourceTarget;
use reel_core::texture::ImageLayout;
use std::sync::LazyLock;

use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

pub(crate) fn webp([w, h]: [u32; 2], pixels: &[u8]) -> Vec<u8> {
    use image::ImageEncoder;
    let mut bytes = Vec::new();
    image::codecs::webp::WebPEncoder::new_lossless(&mut bytes)
        .write_image(pixels, w, h, image::ExtendedColorType::Rgba8)
        .unwrap();
    bytes
}
fn packaged_image(size: [u32; 2], pixels: &[u8]) -> Vec<u8> {
    let mut bytes = ImageLayout::identity(size).prefix().unwrap().to_vec();
    bytes.extend(webp(size, pixels));
    bytes
}

pub(crate) static PANELS: LazyLock<Vec<u8>> = LazyLock::new(|| {
    let pixels = (0..160 * 90)
        .flat_map(|i| {
            if i % 160 < 80 {
                [224, 64, 48, 255]
            } else {
                [32, 112, 224, 128]
            }
        })
        .collect::<Vec<_>>();
    packaged_image([160, 90], &pixels)
});
static SUN: LazyLock<Vec<u8>> =
    LazyLock::new(|| packaged_image([96, 96], &[244, 172, 32, 255].repeat(96 * 96)));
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

pub(crate) const CHIME: &[u8] = include_bytes!("../../../reel-media/tests/fixtures/stereo.opus");
pub(crate) fn fixture_directory() -> ResourceDirectory {
    static ROOT: LazyLock<tempfile::TempDir> = LazyLock::new(|| {
        let dir = tempfile::tempdir().unwrap();
        let assets = dir.path().join("assets");
        std::fs::create_dir(&assets).unwrap();
        std::fs::write(assets.join("panels.png"), &*PANELS).unwrap();
        std::fs::write(assets.join("sun.jpg"), &*SUN).unwrap();
        std::fs::write(assets.join("chime.wav"), CHIME).unwrap();
        dir
    });
    ResourceTarget::default().directory(ROOT.path().to_owned())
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
        Box::new(MemoryReader::new(io, wake, true))
    })
}

fn image_service(options: AssetOptions, threads: usize) -> Assets {
    let directory = ResourceTarget::default().directory(".".into());
    Assets::open(options, threads, |limits, wake, _, _| {
        Ok::<_, std::convert::Infallible>(Box::new(DirectoryIo::new(
            directory,
            Default::default(),
            limits,
            wake,
        )))
    })
    .unwrap()
}

#[test]
fn encoded_webp_uses_bounded_workers_and_expands_rgb() {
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
    with_reader(AssetOptions::default(), |wake| {
        let limits = QueueLimits {
            max_requests: 32,
            max_bytes: 768 << 20,
        };
        let pool = BudgetPool::new(limits.max_bytes);
        let mut io = MemoryAssetIo::new(limits, wake.clone());
        for (key, bytes) in [
            ("assets/panels.png", PANELS.as_slice()),
            ("assets/sun.jpg", SUN.as_slice()),
        ] {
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
        Box::new(MemoryReader::new(io, wake, true))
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
            if path.ends_with(".png") {
                PANELS.as_slice()
            } else {
                SUN.as_slice()
            }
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
