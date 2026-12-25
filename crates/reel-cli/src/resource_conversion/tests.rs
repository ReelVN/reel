use super::*;
use reel_core::texture::{TextureFormat, TextureHeader};

fn prepare_project(root: &Path, target: &ResourceTarget) -> io::Result<Prepared> {
    prepare_project_with_limit(root, target, MEMORY_BYTES)
}

#[test]
fn copied_mp4_uses_the_selected_target_profile() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    fs::create_dir(root.join("resources")).unwrap();
    let source = root.join("resources/clip.mp4");
    let clip = include_bytes!("../../../reel-media/tests/fixtures/baseline-aac.mp4");
    let configuration = root.join("resources.toml");
    let vita = ResourceTarget::parse("vita").unwrap();
    let desktop = ResourceTarget::parse("windows").unwrap();
    let mut oversized = clip.to_vec();
    let size = clip.windows(4).rposition(|kind| kind == b"avc1").unwrap() + 28;
    oversized[size..size + 2].copy_from_slice(&1920_u16.to_be_bytes());

    for copy_rule in [
        "",
        r#"
[[targets.vita]]
match = "clip.mp4"
convert = "copy"
"#,
    ] {
        fs::write(&configuration, copy_rule).unwrap();
        fs::write(&source, clip).unwrap();
        let prepared = prepare_project(root, &vita).unwrap();
        assert_eq!(fs::read(&prepared.files["clip.mp4"]).unwrap(), clip);

        fs::write(&source, &oversized).unwrap();
        let error = prepare_project(root, &vita).err().unwrap().to_string();
        for text in [
            "clip.mp4",
            "for vita",
            "1920x",
            "960x544",
            "convert = \"video\"",
        ] {
            assert!(error.contains(text), "{error}");
        }
        prepare_project(root, &desktop).unwrap();
    }

    let mut high = clip.to_vec();
    let profile = clip.windows(4).position(|kind| kind == b"avcC").unwrap() + 5;
    high[profile] = 100;
    fs::write(&source, &high).unwrap();
    let error = prepare_project(root, &desktop).err().unwrap().to_string();
    assert!(error.contains("H.264 profile 100 (High)"), "{error}");
    prepare_project(root, &vita).unwrap();

    fs::write(
        &configuration,
        r#"
[[targets.vita]]
match = "clip.mp4"
convert = "video"
size = [1920, 1080]
"#,
    )
    .unwrap();
    let error = prepare_project(root, &vita).err().unwrap().to_string();
    assert!(
        error.contains("Vita video size must fit within [960, 544]"),
        "{error}"
    );
}

#[test]
fn webp_packaging_and_texture_fallback_keep_logical_paths() {
    let (directory, tool, vita) = fixture();
    let root = directory.path();
    let desktop = ResourceTarget::parse("desktop").unwrap();
    let source = root.join("resources/images");
    let artwork = image::RgbaImage::from_fn(16, 16, |x, y| {
        image::Rgba([(x * 17) as u8, (y * 17) as u8, 200, ((x ^ y) * 17) as u8])
    });
    artwork.save(source.join("artwork.png")).unwrap();
    artwork.save(source.join("artwork.webp")).unwrap();
    fs::write(
        root.join("resources.toml"),
        r#"
[[targets.desktop]]
match = "images/artwork.png"
convert = "webp"

[[targets.vita]]
match = "images/{artwork.webp,ui.png}"
convert = "texture"
size = [13, 11]
fallback = "rgba8"
"#,
    )
    .unwrap();

    let release = prepare(root, &tool, &desktop, MEMORY_BYTES).unwrap();
    let webp = &release.files["images/artwork.png"];
    assert_eq!(webp.extension().unwrap(), "webp");
    let (decoder, _) = reel_player::artwork::open(webp, MEMORY_BYTES).unwrap();
    let decoded = image::DynamicImage::from_decoder(decoder)
        .unwrap()
        .into_rgba8();
    assert_eq!(decoded, artwork);

    let release = prepare(root, &tool, &vita, MEMORY_BYTES).unwrap();
    let fallback = fs::read(&release.files["images/artwork.webp"]).unwrap();
    let (header, pixels) = TextureHeader::parse(&fallback).unwrap();
    let descriptor = header.descriptor();
    assert_eq!(descriptor.format, TextureFormat::Rgba8);
    assert_eq!(descriptor.layout.logical_size, [16, 16]);
    assert_eq!(descriptor.layout.content_size, [11, 11]);
    assert_eq!(descriptor.layout.storage_size, [16, 11]);
    let explicit = root.join("explicit.reel-texture");
    prepare_texture::prepare(
        &source.join("artwork.webp"),
        &explicit,
        prepare_texture::Options {
            max_size: Some([13, 11]),
            format: prepare_texture::Format::Rgba8,
            gxm_layout: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        pixels,
        TextureHeader::parse(&fs::read(explicit).unwrap())
            .unwrap()
            .1
    );
    let texture = fs::read(&release.files["images/ui.png"]).unwrap();
    assert_eq!(
        TextureHeader::parse(&texture)
            .unwrap()
            .0
            .descriptor()
            .format,
        TextureFormat::Bc1Rgb
    );
    assert_eq!(
        prepare(root, &tool, &vita, MEMORY_BYTES).unwrap().files,
        release.files
    );
}

fn fixture() -> (tempfile::TempDir, PathBuf, ResourceTarget) {
    let directory = tempfile::Builder::new()
        .prefix("reel-resource-conversion-")
        .tempdir()
        .unwrap();
    let root = directory.path();
    fs::create_dir_all(root.join("resources/images")).unwrap();
    fs::create_dir_all(root.join("resources/@vita/images")).unwrap();
    fs::create_dir_all(root.join("resources/@other")).unwrap();
    fs::write(root.join("resources/plain.txt"), "common text").unwrap();
    fs::write(root.join("resources/@vita/only.txt"), "target only").unwrap();
    fs::write(root.join("resources/@other/excluded.txt"), "excluded").unwrap();
    image::RgbaImage::from_pixel(8, 4, image::Rgba([255, 0, 0, 255]))
        .save(root.join("resources/images/room.png"))
        .unwrap();
    image::RgbaImage::from_pixel(12, 6, image::Rgba([0, 255, 0, 128]))
        .save(root.join("resources/@vita/images/room.png"))
        .unwrap();
    image::RgbaImage::from_pixel(4, 2, image::Rgba([0, 0, 255, 255]))
        .save(root.join("resources/images/ui.png"))
        .unwrap();
    fs::write(
        root.join("resources.toml"),
        r#"
[[targets.vita]]
match = "images/ui.png"
convert = "copy"

[[targets.vita]]
match = "images/**"
convert = "texture"
scale = 0.5
format = "auto"
power_of_two = true
"#,
    )
    .unwrap();
    let tool = root.join("tool");
    fs::write(&tool, "converter one").unwrap();
    (directory, tool, ResourceTarget::parse("vita").unwrap())
}

fn prepare(root: &Path, tool: &Path, target: &ResourceTarget, memory: u64) -> io::Result<Prepared> {
    let identity = hash_file(tool)?.to_hex();
    prepare_with_identity(
        root,
        target,
        directory_files(target, &root.join("resources"))?,
        memory,
        |_| identity.as_str(),
    )
}

#[test]
fn target_selection_precedes_rules_and_scaled_textures_keep_author_coordinates() {
    let (directory, tool, target) = fixture();
    let prepared = prepare(directory.path(), &tool, &target, MEMORY_BYTES).unwrap();
    assert_eq!(prepared.files.len(), 4);
    assert_eq!(
        (
            prepared.report.converted,
            prepared.report.reused,
            prepared.report.unchanged
        ),
        (1, 0, 3)
    );
    assert_eq!(
        fs::read(&prepared.files["only.txt"]).unwrap(),
        b"target only"
    );
    assert_eq!(
        prepared.files["images/ui.png"],
        directory
            .path()
            .canonicalize()
            .unwrap()
            .join("resources/images/ui.png")
    );
    let bytes = fs::read(&prepared.files["images/room.png"]).unwrap();
    let (header, _) = TextureHeader::parse(&bytes).unwrap();
    assert_eq!(header.descriptor().layout.logical_size, [12, 6]);
    assert_eq!(header.descriptor().layout.content_size, [6, 3]);
    assert_eq!(header.descriptor().layout.storage_size, [8, 8]);
    assert_eq!(header.descriptor().format, TextureFormat::Bc3Rgba);
    let published: BTreeMap<String, PathBuf> =
        serde_json::from_slice(&fs::read(prepared.index.unwrap()).unwrap()).unwrap();
    assert_eq!(published, prepared.files);
    assert!(prepared.report.workspace_bytes > 0 && prepared.report.workspace_bytes <= MEMORY_BYTES);
}

#[test]
fn failed_conversion_keeps_the_complete_previous_index_and_cleans_staging() {
    let (directory, tool, target) = fixture();
    let root = directory.path();
    let first = prepare(root, &tool, &target, MEMORY_BYTES).unwrap();
    let index = first.index.unwrap();
    let previous = fs::read(&index).unwrap();
    fs::write(root.join("resources/@vita/images/room.png"), b"invalid png").unwrap();
    assert!(prepare(root, &tool, &target, MEMORY_BYTES).is_err());
    assert_eq!(fs::read(&index).unwrap(), previous);
    assert!(
        fs::read_dir(root.join("build/resources/objects"))
            .unwrap()
            .all(|entry| !entry
                .unwrap()
                .file_name()
                .as_encoded_bytes()
                .starts_with(b".prepare-"))
    );
    image::RgbaImage::from_pixel(12, 6, image::Rgba([20, 30, 40, 255]))
        .save(root.join("resources/@vita/images/room.png"))
        .unwrap();
    let error = prepare(root, &tool, &target, 1024)
        .err()
        .unwrap()
        .to_string();
    assert!(
        error.contains("workspace") && error.contains("1024"),
        "{error}"
    );
    assert_eq!(fs::read(&index).unwrap(), previous);
}

#[test]
fn tiled_recipe_keeps_logical_names_and_publishes_only_stored_levels() {
    use reel_core::prepared_image::PreparedImage;
    let (directory, tool, target) = fixture();
    let root = directory.path();
    fs::write(root.join("resources.toml"), "[[targets.vita]]\nmatch = 'images/room.png'\nconvert = 'tiles'\ntile_size = 2\nfirst_level = 1\npower_of_two = true\nfallback = 'rgba8'\n").unwrap();
    let first = prepare(root, &tool, &target, MEMORY_BYTES).unwrap();
    let manifest =
        PreparedImage::decode(&fs::read(&first.files["images/room.png"]).unwrap()).unwrap();
    assert_eq!(
        [manifest.width, manifest.height, manifest.first_level],
        [12, 6, 1]
    );
    let mut tiles = 0;
    for level in manifest.first_level..manifest.levels() {
        let [width, height] = manifest.dimensions(level);
        for y in 0..height.div_ceil(manifest.tile_edge) {
            for x in 0..width.div_ceil(manifest.tile_edge) {
                let name = manifest.tile_source("images/room.png", level, x, y);
                let bytes = fs::read(&first.files[&name]).unwrap();
                let (header, _) = TextureHeader::parse(&bytes).unwrap();
                assert_eq!(
                    header.descriptor().storage_layout,
                    reel_core::texture::TextureStorageLayout::GxmBcMorton
                );
                assert_eq!(
                    header.descriptor().layout.logical_size,
                    manifest.tile_dimensions(level, x, y).unwrap()
                );
                assert!(
                    header
                        .descriptor()
                        .layout
                        .storage_size
                        .into_iter()
                        .all(u32::is_power_of_two)
                );
                tiles += 1;
            }
        }
    }
    assert_eq!(first.files.len(), 4 + tiles);
    assert!(
        !first
            .files
            .keys()
            .any(|name| name.starts_with("images/room.png.tiles/0/"))
    );
    let cached = prepare(root, &tool, &target, 1).unwrap();
    assert_eq!(first.files, cached.files);
    assert_eq!((cached.report.converted, cached.report.reused), (0, 1));
    let collision = root
        .join("resources")
        .join(manifest.tile_source("images/room.png", 1, 0, 0));
    fs::create_dir_all(collision.parent().unwrap()).unwrap();
    fs::write(collision, b"author asset").unwrap();
    assert!(
        prepare(root, &tool, &target, MEMORY_BYTES)
            .err()
            .unwrap()
            .to_string()
            .contains("conflicts")
    );
}

#[test]
fn exact_preview_uses_prepared_files_before_loose_target_resources() {
    use reel_player::{assets::AssetKind, distribution::FileSource};
    use std::time::{Duration, Instant};

    let (directory, _, _) = fixture();
    let root = directory.path();
    let resources = root.join("resources");
    fs::create_dir_all(resources.join("@windows/images")).unwrap();
    image::RgbaImage::from_pixel(3, 2, image::Rgba([10, 20, 30, 255]))
        .save(resources.join("@windows/images/room.png"))
        .unwrap();
    fs::write(resources.join("@windows/plain.txt"), b"target override").unwrap();
    fs::create_dir_all(resources.join("@desktop")).unwrap();
    fs::write(resources.join("@desktop/example.txt"), b"shared override").unwrap();
    fs::write(resources.join("@windows/EXAMPLE.txt"), b"uppercase target").unwrap();
    fs::write(
        root.join("resources.toml"),
        r#"
[[targets.windows]]
match = "images/room.png"
convert = "qoi"
[[targets.desktop]]
match = "images/room.png"
convert = "copy"
[[targets.desktop]]
match = "images/ROOM.png"
convert = "copy"
"#,
    )
    .unwrap();
    let target = ResourceTarget::parse("windows").unwrap();
    let preview =
        crate::playback::prepare_story_assets(root, None, &target, &Default::default()).unwrap();
    let FileSource::Directory {
        prepared: files, ..
    } = &preview.source
    else {
        panic!("expected a source preview");
    };
    assert_eq!(
        files.keys().map(String::as_str).collect::<Vec<_>>(),
        ["images/room.png"]
    );
    assert_eq!(files["images/room.png"].extension().unwrap(), "qoi");
    let assets = preview.open().unwrap();
    let read = |path| {
        let request = assets.request(path, AssetKind::Bytes).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            assets.maintain();
            if let Some((_, bytes)) = assets.take_bytes(request).unwrap() {
                return bytes.as_slice().to_vec();
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    let image = read("images/room.png");
    assert_eq!(&image[..4], b"qoif");
    assert_eq!(&image[4..8], &3_u32.to_be_bytes());
    assert_eq!(read("plain.txt"), b"target override");
    assert_eq!(read("example.txt"), b"shared override");
    assert_eq!(read("EXAMPLE.txt"), b"uppercase target");
    assets.close();
}

#[test]
fn prepared_logical_paths_reach_the_player_and_both_export_profiles() {
    use reel_player::assets::{AssetKind, AssetOptions, Assets};
    use std::time::{Duration, Instant};

    fn bytes(assets: &Assets, name: &str) -> Vec<u8> {
        let request = assets.request(name, AssetKind::Bytes).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            assets.maintain();
            if let Some((_, bytes)) = assets.take_bytes(request).unwrap() {
                return bytes.as_slice().to_vec();
            }
            assert!(
                Instant::now() < deadline,
                "resource worker timed out: {name}"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    let (directory, tool, target) = fixture();
    let root = directory.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/main.aside"), "fn main() { 1 }").unwrap();
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/assets/chime.wav"),
        root.join("resources/chime.wav"),
    )
    .unwrap();
    let mut config = fs::read_to_string(root.join("resources.toml")).unwrap();
    config.push_str("\n[[targets.vita]]\nmatch = '*.wav'\nconvert = 'opus'\nbitrate = 64000\n");
    fs::write(root.join("resources.toml"), config).unwrap();
    let prepared = prepare(root, &tool, &target, MEMORY_BYTES).unwrap();
    assert_eq!(prepared.report.converted, 2);
    let expected_image = fs::read(&prepared.files["images/room.png"]).unwrap();
    let expected_audio = fs::read(&prepared.files["chime.wav"]).unwrap();
    assert!(expected_audio.starts_with(b"OggS"));
    let live = Assets::selected(AssetOptions::default(), prepared.files);
    assert_eq!(bytes(&live, "images/room.png"), expected_image);
    assert_eq!(bytes(&live, "chime.wav"), expected_audio);
    let request = live.request("images/room.png", AssetKind::Image).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let image = loop {
        live.maintain();
        if let Some(image) = live.take_ready(request).unwrap() {
            break image;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    };
    assert_eq!(image.image_size(), Some([12, 6]));
    assert_eq!(
        image.texture_descriptor().unwrap().layout.content_size,
        [6, 3]
    );
    live.close();

    let project = crate::project::load(root).unwrap_or_else(|error| panic!("{:?}", error.failure));
    let checked = project.check().unwrap();
    for profile in [crate::BuildProfile::Debug, crate::BuildProfile::Release] {
        let artifact = crate::build_export(&checked, crate::project::ENTRY, profile).unwrap();
        let options = crate::distribution::ExportOptions {
            output: Some(root.join("build/export").join(profile.name())),
            overwrite: false,
            resources: vec![crate::distribution::Mount {
                prefix: ".".into(),
                directory: root.join("resources"),
            }],
            text: Vec::new(),
            resource_target: target.clone(),
            pack_bytes: (4 << 20).try_into().unwrap(),
            runtime: None,
        };
        let (output, _) = crate::distribution::export(&project, &artifact, &options).unwrap();
        let distribution = reel_player::distribution::load(&output.join("game.asb"), None).unwrap();
        let game = distribution.into_file_story(target.clone(), None).unwrap();
        let assets = game.files.open().unwrap();
        assert_eq!(bytes(&assets, "images/room.png"), expected_image);
        assert_eq!(bytes(&assets, "chime.wav"), expected_audio);
        assert!(bytes(&assets, "plain.txt").starts_with(b"common text"));
        assets.close();
    }
}

#[test]
fn atlas_cohort_publishes_one_page_distinct_views_and_reuses_cache() {
    use reel_core::prepared_atlas::PreparedAtlasView;
    let (directory, tool, target) = fixture();
    let root = directory.path();
    fs::write(root.join("resources.toml"), "[[targets.vita]]\nmatch = 'images/**'\nconvert = 'atlas'\nformat = 'rgba8'\npage_size = [64,64]\nscale = 0.5\n").unwrap();
    let first = prepare(root, &tool, &target, MEMORY_BYTES).unwrap();
    let room =
        PreparedAtlasView::decode(&fs::read(&first.files["images/room.png"]).unwrap()).unwrap();
    let ui = PreparedAtlasView::decode(&fs::read(&first.files["images/ui.png"]).unwrap()).unwrap();
    assert_eq!(room.page, ui.page);
    // Exercise the real selected-file resolver with offline-generated manifests.
    let assets = reel_player::assets::Assets::selected(Default::default(), first.files.clone());
    let room_load = assets
        .request("images/room.png", reel_player::assets::AssetKind::Image)
        .unwrap();
    let ui_load = assets
        .request("images/ui.png", reel_player::assets::AssetKind::Image)
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut loaded = [None, None];
    while loaded.iter().any(Option::is_none) {
        assets.maintain();
        for (slot, id) in loaded.iter_mut().zip([room_load, ui_load]) {
            if slot.is_none() {
                *slot = assets.take_ready(id).unwrap();
            }
        }
        assert!(std::time::Instant::now() < deadline, "atlas load timed out");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    let [room_lease, ui_lease] = loaded.map(Option::unwrap);
    assert_eq!(
        room_lease.image_backing().handle(),
        ui_lease.image_backing().handle()
    );
    assert_eq!(room_lease.image_size(), Some([12, 6]));
    assert_eq!(ui_lease.image_size(), Some([4, 2]));
    assert_eq!(room.image.logical_size, [12, 6]);
    assert_eq!(room.image.content_size, [6, 3]);
    assert_eq!(ui.image.logical_size, [4, 2]);
    assert_ne!(room.image.content_origin, ui.image.content_origin);
    let page_bytes = fs::read(&first.files[&room.page]).unwrap();
    let (header, payload) = TextureHeader::parse(&page_bytes).unwrap();
    let size = header.descriptor().layout.storage_size;
    assert!(size[0] < 64 && size[1] < 64);
    assert_eq!(header.descriptor().mip_count, 1);
    for view in [&room, &ui] {
        view.image.validate(size).unwrap();
        assert!(view.image.content_origin.iter().all(|n| n % 4 == 0));
        let [x, y] = view.image.content_origin;
        let at = |x: u32, y: u32| {
            &payload[((y * size[0] + x) * 4) as usize..((y * size[0] + x + 1) * 4) as usize]
        };
        assert_eq!(at(x, y), at(x - 1, y));
        assert_eq!(at(x, y), at(x, y - 1));
        assert_eq!(
            at(x + view.image.content_size[0] - 1, y),
            at(x + view.image.content_size[0], y)
        );
    }
    assert_eq!(first.report.converted, 2);
    let second = prepare(root, &tool, &target, MEMORY_BYTES).unwrap();
    assert_eq!(first.files, second.files);
    assert_eq!(second.report.reused, 2);
    assert_eq!(second.report.converted, 0);
    let tiny_cache_reuse = prepare(root, &tool, &target, 1).unwrap();
    assert_eq!(tiny_cache_reuse.files, first.files);
    image::RgbaImage::from_fn(13, 9, |x, y| {
        image::Rgba([
            ((x * 19 + y * 7) % 256) as u8,
            ((x * 11 + y * 23) % 256) as u8,
            ((x * 31 + y * 13) % 256) as u8,
            ((x * 17 + y * 29) % 256) as u8,
        ])
    })
    .save(root.join("resources/images/noise.png"))
    .unwrap();
    fs::write(
        root.join("resources.toml"),
        "[[targets.vita]]\nmatch='images/**'\nconvert='atlas'\nformat='bc3'\npage_size=[64,64]\n",
    )
    .unwrap();
    let compressed = prepare(root, &tool, &target, MEMORY_BYTES).unwrap();
    let room_bc =
        PreparedAtlasView::decode(&fs::read(&compressed.files["images/room.png"]).unwrap())
            .unwrap();
    let ui_bc =
        PreparedAtlasView::decode(&fs::read(&compressed.files["images/ui.png"]).unwrap()).unwrap();
    let noise_bc =
        PreparedAtlasView::decode(&fs::read(&compressed.files["images/noise.png"]).unwrap())
            .unwrap();
    let file = fs::read(&compressed.files[&room_bc.page]).unwrap();
    let (header, payload) = TextureHeader::parse(&file).unwrap();
    let descriptor = header.descriptor();
    assert_eq!(descriptor.format, TextureFormat::Bc3Rgba);
    let [w, h] = descriptor.layout.storage_size;
    let mut blocks = vec![0; payload.len()];
    for y in 0..h / 4 {
        for x in 0..w / 4 {
            let source = descriptor.storage_layout.block_offset([w, h], 16, x, y);
            let dest = ((y * w / 4 + x) * 16) as usize;
            blocks[dest..dest + 16].copy_from_slice(&payload[source..source + 16]);
        }
    }
    let pixels = rgbcx::decode(w, h, &blocks, rgbcx::Format::Bc3).unwrap();
    let sample = |view: &PreparedAtlasView| {
        let [x, y] = view.image.content_origin;
        let offset = ((y * w + x) * 4) as usize;
        <[u8; 4]>::try_from(&pixels[offset..offset + 4]).unwrap()
    };
    for (name, view, source) in [
        (
            "room",
            &room_bc,
            root.join("resources/@vita/images/room.png"),
        ),
        ("ui", &ui_bc, root.join("resources/images/ui.png")),
        ("noise", &noise_bc, root.join("resources/images/noise.png")),
    ] {
        let standalone_path = root.join(format!("{name}-standalone.reel-texture"));
        crate::prepare_texture::prepare(
            &source,
            &standalone_path,
            crate::prepare_texture::Options {
                format: crate::prepare_texture::Format::Bc3,
                ..Default::default()
            },
        )
        .unwrap();
        let file = fs::read(standalone_path).unwrap();
        let (standalone_header, standalone) = TextureHeader::parse(&file).unwrap();
        let [sw, sh] = standalone_header.descriptor().layout.storage_size;
        for y in 0..sh / 4 {
            for x in 0..sw / 4 {
                let source = ((y * sw / 4 + x) * 16) as usize;
                let target = descriptor.storage_layout.block_offset(
                    [w, h],
                    16,
                    view.image.content_origin[0] / 4 + x,
                    view.image.content_origin[1] / 4 + y,
                );
                assert_eq!(
                    &payload[target..target + 16],
                    &standalone[source..source + 16],
                    "{name} block {x},{y}"
                );
            }
        }
    }
    let green = sample(&room_bc);
    let blue = sample(&ui_bc);
    assert!(
        green[1] > 110 && green[3] > 110 && green[0] < 8 && green[2] < 8,
        "{green:?}"
    );
    assert!(
        blue[2] > 240 && blue[3] > 240 && blue[0] < 8 && blue[1] < 8,
        "{blue:?}"
    );
    fs::write(
        root.join("resources.toml"),
        "[[targets.vita]]\nmatch='images/**'\nconvert='atlas'\nformat='bc3'\npage_size=[64,64]\nfallback='rgba8'\n",
    )
    .unwrap();
    let prepared = prepare(root, &tool, &target, MEMORY_BYTES).unwrap();
    let view =
        PreparedAtlasView::decode(&fs::read(&prepared.files["images/noise.png"]).unwrap()).unwrap();
    assert_eq!(view.image, noise_bc.image);
    let page = fs::read(&prepared.files[&view.page]).unwrap();
    let (header, _) = TextureHeader::parse(&page).unwrap();
    assert_eq!(header.descriptor().format, TextureFormat::Indexed8Rgba);
    assert_eq!(
        header.descriptor().storage_layout,
        reel_core::texture::TextureStorageLayout::Linear
    );
    fs::write(
        root.join("resources.toml"),
        "[[targets.vita]]\nmatch='images/**'\nconvert='atlas'\nmipmaps=true\n",
    )
    .unwrap();
    assert!(
        prepare(root, &tool, &target, MEMORY_BYTES)
            .err()
            .unwrap()
            .to_string()
            .contains("one level")
    );
}
