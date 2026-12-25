use super::*;
use reel_core::texture::ImageLayout;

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
fn webp_trims_after_scaling_and_mask_keeps_its_canvas() {
    let (dir, tool, target) = fixture();
    let root = dir.path();
    let edge = image::RgbaImage::from_raw(2, 1, vec![255, 0, 0, 255, 0, 255, 0, 0]).unwrap();
    edge.save(root.join("resources/images/edge.png")).unwrap();
    let mut art = image::RgbaImage::new(20, 18);
    art.put_pixel(3, 2, image::Rgba([28, 77, 99, 1]));
    art.put_pixel(14, 10, image::Rgba([31, 55, 225, 255]));
    for name in ["portrait.png", "mask.webp"] {
        art.save(root.join("resources/images").join(name)).unwrap();
    }
    image::RgbaImage::new(16, 8)
        .save(root.join("resources/images/blank.png"))
        .unwrap();
    fs::write(
        root.join("resources.toml"),
        r#"
[[targets.vita]]
match="images/mask.webp"
convert="webp"
trim=false
[[targets.vita]]
match="images/edge.png"
convert="webp"
scale=0.5
[[targets.vita]]
match="images/room.png"
convert="webp"
max_size=[6,5]
"#,
    )
    .unwrap();
    let prepared = prepare(root, &tool, &target, MEMORY_BYTES).unwrap();
    let read = |name: &str| {
        let bytes = fs::read(&prepared.files[name]).unwrap();
        let pixels = image::load_from_memory_with_format(
            &bytes[ImageLayout::PREFIX..],
            image::ImageFormat::WebP,
        )
        .unwrap()
        .into_rgba8();
        (
            ImageLayout::from_prefix(&bytes, [pixels.width(), pixels.height()]).unwrap(),
            pixels,
        )
    };
    let edge = read("images/edge.png").1;
    assert_eq!(edge.get_pixel(0, 0).0, [255, 0, 0, 128]);
    let (layout, portrait) = read("images/portrait.png");
    assert_eq!(
        layout,
        ImageLayout {
            logical_size: [20, 18],
            scaled_size: [20, 18],
            trim: [3, 2],
            storage_size: [12, 9]
        }
    );
    assert_eq!(
        portrait,
        image::imageops::crop_imm(&art, 3, 2, 12, 9).to_image()
    );
    assert_eq!(
        read("images/mask.webp"),
        (ImageLayout::identity([20, 18]), art)
    );
    let (blank, px) = read("images/blank.png");
    assert_eq!(blank.storage_size, [1, 1]);
    assert_eq!(px.as_raw(), &[0; 4]);
    let (room, px) = read("images/room.png");
    assert_eq!((room.logical_size, room.scaled_size), ([12, 6], [6, 3]));
    assert_eq!(px.get_pixel(0, 0).0, [0, 255, 0, 128]);
    assert_eq!(
        fs::read(&prepared.files["only.txt"]).unwrap(),
        b"target only"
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
convert = "webp"
scale = 0.5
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
convert = "webp"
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
    assert_eq!(files["images/room.png"].extension().unwrap(), "webp");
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
    assert_eq!(
        ImageLayout::from_prefix(&image, [3, 2]),
        Some(ImageLayout::identity([3, 2]))
    );
    assert_eq!(
        &image[ImageLayout::PREFIX..ImageLayout::PREFIX + 4],
        b"RIFF"
    );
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
    assert_eq!(prepared.report.converted, 3);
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
        image.image_descriptor().unwrap().layout.storage_size,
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
