//! Execute relocated exports with the real catalog loader and resource service.
use reel_cli::{
    BuildProfile, build_export,
    distribution::{self, ExportOptions, Mount},
    project,
};
use reel_engine::{
    Epoch, InteractionView, Reading, SessionId,
    aside::{SliceBudget, VmLimits},
};
use reel_package::{
    archive::{ArchiveIndex, ArchiveKind, ArchiveWriter, ReadScratch},
    distribution::TEXT_POOL_ENTRY,
    resource_target::ResourceTarget,
};
use reel_player::{
    session::{Game, Progress},
    assets::{AssetKind, AssetOptions, Assets},
};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    path::Path,
    time::{Duration, Instant},
};

fn asset_bytes(assets: &Assets, path: &str) -> Result<Vec<u8>, String> {
    let id = assets.request(path, AssetKind::Bytes).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        assets.maintain();
        match assets.take_bytes(id) {
            Ok(Some((_, bytes))) => return Ok(bytes.as_slice().to_vec()),
            Err(error) => return Err(error),
            Ok(None) => {}
        }
        assert!(
            Instant::now() < deadline,
            "asset worker did not finish: {path}"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn resource_target_selection_matches_live_reads_and_relocated_exports_in_both_profiles() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let source = root.join("source");
    let resources = source.join("resources");
    for (path, content) in [
        ("src/main.aside", "fn main() { 1 }"),
        ("resources/bg/room.bin", "common room"),
        ("resources/common.bin", "common only"),
        ("resources/@vita/bg/room.bin", "vita room"),
        ("resources/@vita/only.bin", "vita only"),
        ("resources/@other/excluded.bin", "other target"),
        ("resources/nested/@labels/value.bin", "nested directory"),
    ] {
        let path = source.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }
    let vita = ResourceTarget::parse("vita").unwrap();
    let expected = BTreeMap::from([
        ("bg/room.bin", b"vita room".as_slice()),
        ("common.bin", b"common only".as_slice()),
        ("nested/@labels/value.bin", b"nested directory".as_slice()),
        ("only.bin", b"vita only".as_slice()),
    ]);
    let live = Assets::directory(
        AssetOptions::default(),
        vita.clone().directory(resources.clone()),
    );
    for (key, bytes) in &expected {
        assert_eq!(asset_bytes(&live, key).unwrap(), *bytes);
    }
    assert!(asset_bytes(&live, "excluded.bin").is_err());
    assert!(asset_bytes(&live, "@other/excluded.bin").is_err());
    live.close();
    drop(live);
    let loaded = project::load(&source).unwrap_or_else(|error| panic!("{:?}", error.failure));
    let checked = loaded.check().unwrap();
    let mut outputs = Vec::new();
    for profile in [BuildProfile::Debug, BuildProfile::Release] {
        let output = root.join(profile.name());
        let options = ExportOptions {
            output: Some(output.clone()),
            overwrite: false,
            resources: vec![Mount {
                prefix: ".".into(),
                directory: resources.clone(),
            }],
            text: vec![],
            resource_target: vita.clone(),
            runtime: None,
        };
        let artifact = build_export(&checked, project::ENTRY, profile).unwrap();
        if profile == BuildProfile::Debug {
            let conflict = resources.join("@vita/@other/conflict.bin");
            fs::create_dir_all(conflict.parent().unwrap()).unwrap();
            fs::write(&conflict, b"reserved logical namespace").unwrap();
            let error = distribution::export(&loaded, &artifact, &options)
                .err()
                .unwrap();
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
            assert!(error.to_string().contains("@other/conflict.bin"));
            assert!(!output.exists());
            fs::remove_file(&conflict).unwrap();
            fs::remove_dir(conflict.parent().unwrap()).unwrap();
        }
        distribution::export(&loaded, &artifact, &options).unwrap();
        let relocated = root.join(format!("relocated-{}", profile.name()));
        fs::rename(output, &relocated).unwrap();
        outputs.push((profile, relocated));
    }
    fs::remove_dir_all(source).unwrap();
    for (profile, relocated) in outputs {
        let mut loaded =
            reel_player::distribution::load(&relocated.join("game.asb"), None).unwrap();
        if profile == BuildProfile::Release {
            let mut names = Vec::new();
            for index in loaded.indexes() {
                if index.kind() == ArchiveKind::Resources {
                    names.extend(index.entries().map(|entry| entry.path.to_string()));
                }
            }
            assert_eq!(
                names.iter().map(String::as_str).collect::<Vec<_>>(),
                expected.keys().copied().collect::<Vec<_>>()
            );
        }
        let prepared = (profile == BuildProfile::Release).then(|| {
            let marker = relocated.join("loose.bin");
            fs::write(&marker, b"prepared only").unwrap();
            loaded.loose = Some(relocated.clone());
            reel_player::assets::SelectedFiles {
                files: BTreeMap::from([("mapped.bin".into(), marker)]),
                ..Default::default()
            }
        });
        let game = loaded.into_file_story(vita.clone(), prepared).unwrap();
        let assets = game.files.open().unwrap();
        if profile == BuildProfile::Release {
            assert_eq!(
                asset_bytes(&assets, "mapped.bin").unwrap(),
                b"prepared only"
            );
            assert!(asset_bytes(&assets, "loose.bin").is_err());
        }
        for (key, bytes) in &expected {
            assert_eq!(asset_bytes(&assets, key).unwrap(), *bytes);
        }
        assert!(asset_bytes(&assets, "excluded.bin").is_err());
        assert!(asset_bytes(&assets, "@vita/bg/room.bin").is_err());
        assets.close();
    }
}

fn read_line(path: &Path) -> String {
    let game = reel_player::distribution::load(path, None)
        .unwrap()
        .into_file_story(ResourceTarget::default(), None)
        .unwrap();
    let assets = game.files.open().unwrap();
    let mut driver = Game::from_compiled(
        Reading::new(SessionId(1), Epoch(1)).unwrap(),
        game.story,
        "zh-CN",
        VmLimits::default(),
        assets,
        game.options.catalogs,
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        assert!(Instant::now() < deadline, "catalog/story did not complete");
        driver.assets().maintain();
        driver.session.maintain_localization().unwrap();
        match driver.run_script(SliceBudget::default(), 64, || 0).unwrap() {
            Progress::Faulted(_) => panic!("{:?}", driver.session.fault().unwrap()),

            _ => {}
        }
        if let Some(InteractionView::Dialogue(dialogue)) =
            driver.session.reader().view().interaction
        {
            return dialogue.lines()[0].content().fallback().to_owned();
        }
        std::thread::yield_now();
    }
}

#[test]
fn development_and_release_relocate_and_release_uses_only_declared_packages() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let source = root.join("source");
    let scripts = source.join("src");
    let library = scripts.join("shared");
    let catalogs = root.join("catalogs");
    let resources = root.join("assets");
    let player = root.join("platform-player");
    fs::write(&player, b"platform player fixture").unwrap();
    for directory in [&scripts, &library, &catalogs, &resources] {
        fs::create_dir_all(directory).unwrap();
    }
    let nested = scripts.join("local");
    let unused = scripts.join("unused");
    fs::create_dir(&nested).unwrap();
    fs::create_dir(&unused).unwrap();
    fs::write(unused.join("unused.aside"), "fn invalid(").unwrap();
    fs::write(
        scripts.join("main.aside"),
        r#"
        use game::shared::opening::line;
        use game::local::message::select_language;
        fn main() {
            select_language();
            narrator(line());
        }
    "#,
    )
    .unwrap();
    fs::write(
        library.join("opening.aside"),
        r#"pub fn line() { tr("只在文本池保存的正文。", {en: "Packaged translation."}) }"#,
    )
    .unwrap();
    fs::write(
        nested.join("message.aside"),
        r#"pub fn select_language() { localization.set_locale("en"); }"#,
    )
    .unwrap();
    fs::write(catalogs.join("notes.txt"), "Additional packaged text.").unwrap();
    fs::write(resources.join("sample.bin"), b"range-readable resource").unwrap();
    fs::write(resources.join("00-small.bin"), [1; 17]).unwrap();
    fs::write(resources.join("01-large.bin"), [2; 1024]).unwrap();
    let loaded = project::load(&source).unwrap_or_else(|e| panic!("{:?}", e.failure));
    let checked = loaded.check().unwrap();
    let mut options = ExportOptions {
        resource_target: ResourceTarget::default(),
        output: None,
        overwrite: false,
        runtime: Some(reel_cli::distribution::Runtime::Executable(player)),
        resources: vec![Mount {
            prefix: "assets".into(),
            directory: resources.clone(),
        }],
        text: vec![Mount {
            prefix: "locales".into(),
            directory: catalogs,
        }],
    };
    for (profile, name) in [
        (BuildProfile::Debug, "development"),
        (BuildProfile::Release, "release"),
    ] {
        options.output = Some(root.join(name));
        let artifact = build_export(&checked, project::ENTRY, profile).unwrap();
        let (output, _) = distribution::export(&loaded, &artifact, &options).unwrap();
        let relocated = root.join(format!("relocated-{name}"));
        fs::rename(output, &relocated).unwrap();
        assert!(!relocated.join("release.json").exists());
        let manifest =
            reel_player::distribution::read_manifest(&relocated.join("game.asb")).unwrap();
        if profile == BuildProfile::Debug {
            let copied = project::load(&relocated).unwrap_or_else(|e| panic!("{:?}", e.failure));
            copied.check().unwrap();
            assert!(relocated.join("src/shared/opening.aside").exists());
            assert!(relocated.join("src/local/message.aside").exists());
            assert!(!relocated.join("src/unused").exists());
            assert!(relocated.join("resources/assets/sample.bin").exists());
            assert_eq!(
                manifest.loose,
                Some(reel_package::distribution::LooseResources::Directory(
                    "resources".into()
                ))
            );
            // dev follows the relocated editable source; run still uses the ASB.
            fs::write(relocated.join("src/main.aside"), "fn main(").unwrap();
            let failed = std::process::Command::new(env!("CARGO_BIN_EXE_reel"))
                .arg("dev")
                .current_dir(&relocated)
                .output()
                .unwrap();
            assert!(!failed.status.success());
            assert!(
                String::from_utf8_lossy(&failed.stderr).contains("main.aside"),
                "{}",
                String::from_utf8_lossy(&failed.stderr)
            );
        } else {
            assert_eq!(
                fs::read(relocated.join(distribution::exported_player_name())).unwrap(),
                b"platform player fixture"
            );
            assert!(manifest.loose.is_none());
            assert!(!relocated.join("src").exists());
            assert!(!relocated.join("locales").exists());
            assert!(!relocated.join("assets").exists());
            assert_eq!(manifest.resources, ["data.rpk"]);
            for name in &manifest.resources {
                let mut file = File::open(relocated.join(name)).unwrap();
                let index = ArchiveIndex::read(&mut file).unwrap();
                assert_eq!(index.entries().len(), 3);
                for entry in index.entries() {
                    let mut content = vec![0; entry.length.try_into().unwrap()];
                    entry
                        .read_range(&mut file, 0, &mut content, &mut ReadScratch::new(), || {
                            false
                        })
                        .unwrap();
                    assert_eq!(
                        content,
                        fs::read(resources.join(entry.path.strip_prefix("assets/").unwrap()))
                            .unwrap()
                    );
                }
            }
            let asb = relocated.join("game.asb");
            // Change an index entry's content version, leaving names, lengths,
            // storage and the original text pool intact.
            for name in ["game.rtp", "data.rpk"] {
                let file = relocated.join(name);
                let mut bytes = fs::read(&file).unwrap();
                let index = ArchiveIndex::read(&mut std::io::Cursor::new(&bytes)).unwrap();
                let version = index
                    .entries()
                    .find(|entry| entry.path != TEXT_POOL_ENTRY)
                    .unwrap()
                    .version;
                let pos = bytes.windows(32).rposition(|part| part == version).unwrap();
                bytes[pos] ^= 1;
                fs::write(&file, &bytes).unwrap();
                assert!(
                    reel_player::distribution::load(&asb, None)
                        .err()
                        .unwrap()
                        .to_string()
                        .contains("does not match ASB"),
                    "{name}"
                );
                bytes[pos] ^= 1;
                fs::write(&file, bytes).unwrap();
            }
            let decoded = reel_player::distribution::load(&asb, None).unwrap();
            let program = decoded.package.program();
            assert!(program.package().sources.is_empty());
            let code = program.package();
            let defaults = code
                .natives
                .iter()
                .flat_map(|n| &code.signatures[n.signature.index()].parameters)
                .filter_map(|p| match p.default {
                    Some(aside_vm::bytecode::ParameterDefault::Constant(id)) => Some(id.index()),
                    _ => None,
                })
                .collect::<std::collections::HashSet<_>>();
            assert!(
                code.constants
                    .iter()
                    .enumerate()
                    .all(|(i, c)| !matches!(c, aside_vm::bytecode::Const::Utf8(_))
                        || defaults.contains(&i))
            );
            assert!(
                code.constants
                    .iter()
                    .any(|c| matches!(c, aside_vm::bytecode::Const::Text { .. }))
            );
            let identity = decoded.package.metadata().bytecode_blake3.clone();
            // Stray files must not silently override a published translation.
            fs::create_dir(relocated.join("locales")).unwrap();
            fs::write(
                relocated.join("locales/en.ftl"),
                "opening = Wrong loose translation.\n",
            )
            .unwrap();
            assert_eq!(
                read_line(&relocated.join("game.asb")),
                "Packaged translation."
            );
            // Starting the worker must still work after all original paths disappear.
            let game = decoded
                .into_file_story(ResourceTarget::default(), None)
                .unwrap();
            let moved = relocated.join("moved.rtp");
            fs::rename(relocated.join("game.rtp"), &moved).unwrap();
            let assets = game.files.open().unwrap();
            fs::rename(&moved, relocated.join("game.rtp")).unwrap();
            drop(assets);
            // Updating the translation and its ASB record preserves execution identity.
            let mut writer = ArchiveWriter::new(
                File::create(relocated.join("game.rtp")).unwrap(),
                ArchiveKind::Text,
            )
            .unwrap();
            writer
                .add_raw(
                    TEXT_POOL_ENTRY,
                    &mut artifact.text_pool.as_ref().unwrap().as_slice(),
                )
                .unwrap();
            writer
                .add(
                    "__reel/catalogs/en.ftl",
                    &mut format!(
                        "{} = Updated translation.\n",
                        artifact.catalogs.messages[0].key
                    )
                    .as_bytes(),
                )
                .unwrap();
            let (_, id) = writer.finish().unwrap();
            let mut manifest = manifest;
            manifest.volumes[0] = id;
            fs::write(&asb, artifact.encode(Some(&manifest)).unwrap()).unwrap();
            assert_eq!(
                reel_player::distribution::load(&relocated.join("game.asb"), None)
                    .unwrap()
                    .package
                    .metadata()
                    .bytecode_blake3,
                identity
            );
            assert_eq!(
                read_line(&relocated.join("game.asb")),
                "Updated translation."
            );
            fs::remove_file(relocated.join("game.rtp")).unwrap();
            assert!(reel_player::distribution::load(&relocated.join("game.asb"), None).is_err());
            continue;
        }
        assert_eq!(
            read_line(&relocated.join("game.asb")),
            "Packaged translation."
        );
    }
    let archive = root.join("relocated-release/data.rpk");
    let index = ArchiveIndex::read(&mut File::open(archive).unwrap()).unwrap();
    assert_eq!(index.get("assets/sample.bin").unwrap().length, 23);
}

#[test]
fn web_release_separates_player_game_and_save_identity() {
    let project = tempfile::tempdir().unwrap();
    let root = project.path();
    for directory in ["src", "resources/@web", "player"] {
        fs::create_dir_all(root.join(directory)).unwrap();
    }
    fs::write(root.join("src/main.aside"), "fn main() { 1 }").unwrap();
    fs::write(root.join("resources/@web/logo.bin"), b"small").unwrap();
    fs::write(root.join("resources/background.bin"), [7; 4096]).unwrap();
    fs::write(
        root.join("resources/tone.wav"),
        include_bytes!("../../../tests/fixtures/assets/chime.wav"),
    )
    .unwrap();
    let clip = include_bytes!("../../reel-media/tests/fixtures/baseline-aac.mp4");
    fs::write(root.join("resources/intro.MP4"), clip).unwrap();
    fs::write(root.join("resources/alias.mp4"), clip).unwrap();
    fs::write(
        root.join("distribution.toml"),
        "[web]\nid = 'org.example.train'\ntitle = '</title><script> & @REV@'\n[android]\n",
    )
    .unwrap();
    let runtime = root.join("player");
    fs::write(
        runtime.join("preview.js"),
        "export function mountGame() { game.setResources() }",
    )
    .unwrap();
    fs::write(
        runtime.join("reel_web.js"),
        "export class WebGame { setResources() {} }",
    )
    .unwrap();
    fs::write(runtime.join("private.txt"), "not a runtime asset").unwrap();
    let wasm = runtime.join("reel_web_bg.wasm");
    fs::write(&wasm, b"\0asm\x01\0\0\0").unwrap();
    let export = || {
        std::process::Command::new(env!("CARGO_BIN_EXE_reel"))
            .current_dir(root)
            .args(["export", "--release", "-t", "web", "--runtime", "player"])
            .output()
            .unwrap()
    };
    let output = root.join("dist/web/release");
    let page = output.join("index.html");
    let publish = || {
        let result = export();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let html = fs::read_to_string(&page).unwrap();
        assert!(html.contains("data-game=\"org.example.train\""));
        assert!(html.contains("&lt;/title&gt;&lt;script&gt; &amp; @REV@"));
        let (player, _) = html.split_once("/preview.js").unwrap();
        let player = player.rsplit_once("./").unwrap().1;
        assert!(output.join(player).join("reel_web_bg.wasm").is_file());
        assert!(!output.join(player).join("private.txt").exists());
        let revision = html
            .split_once("game.asb?v=")
            .unwrap()
            .1
            .split('"')
            .next()
            .unwrap();
        (player.to_owned(), revision.to_owned())
    };
    let first = publish();
    let index: reel_package::distribution::WebManifest =
        serde_json::from_slice(&fs::read(output.join("game.web.json")).unwrap()).unwrap();
    assert_eq!(index.version, 4);
    let [total, end] = index.code.map(|n| n as usize);
    let code = fs::read(output.join("game.asb")).unwrap();
    assert_eq!(total, code.len());
    assert!(end < total);
    let package =
        reel_package::decode_directory(&code[..end], total, Default::default(), |_, _| {
            panic!("body read at startup")
        })
        .unwrap();
    assert!(package.program().is_paged());
    let audio = &index.media["tone.wav"];
    assert!(audio.file.ends_with(".ogg"));
    assert!(
        fs::read(output.join(&audio.file))
            .unwrap()
            .windows(8)
            .any(|tag| tag == b"OpusHead")
    );
    let media = &index.media["intro.MP4"];
    assert_eq!(media.file, index.media["alias.mp4"].file);
    assert_eq!(media.file, format!("media/{}.mp4", blake3::hash(clip)));
    assert_eq!(fs::read(output.join(&media.file)).unwrap(), clip);
    let manifest = reel_player::distribution::read_manifest(&output.join("game.asb")).unwrap();
    let volume = fs::read(output.join(&manifest.resources[0])).unwrap();
    let rtp = fs::read(output.join(manifest.text.as_ref().unwrap())).unwrap();
    let [size, tail] = index.ranges[0];
    let spans = [
        &rtp[..reel_package::archive::HEADER_LEN as usize],
        &rtp[rtp.len() - tail as usize..],
    ]
    .concat();
    let text = ArchiveIndex::read_ranges(&spans, size, 32 << 20).unwrap();
    assert_eq!(text.identity, manifest.volumes[0]);
    assert!(matches!(
        text.get(TEXT_POOL_ENTRY).unwrap().storage,
        reel_package::archive::EntryStorage::Raw
    ));
    let [len, tail] = index.ranges[1];
    assert_eq!(len, volume.len() as u64);
    let ranges = [
        &volume[..reel_package::archive::HEADER_LEN as usize],
        &volume[volume.len() - tail as usize..],
    ]
    .concat();
    let directory = ArchiveIndex::read_ranges(&ranges, len, 32 << 20).unwrap();
    assert_eq!(directory.identity, manifest.volumes[1]);
    let background = directory.get("background.bin").unwrap();
    let start = background.offset as usize;
    assert_eq!(volume[start..start + background.length as usize], [7; 4096]);
    assert!(directory.get("intro.MP4").is_none());
    fs::write(root.join("resources/@web/logo.bin"), b"updated").unwrap();
    let second = publish();
    assert_eq!(first.0, second.0);
    assert_ne!(first.1, second.1);
    fs::write(
        runtime.join("preview.js"),
        "export function mountGame() { return game.setResources() }",
    )
    .unwrap();
    let third = publish();
    assert_ne!(second.0, third.0);
    assert_eq!(second.1, third.1);

    // A broken runtime must not replace a working site or its archives.
    let previous = fs::read(&page).unwrap();
    fs::write(wasm, b"bad wasm").unwrap();
    assert!(!export().status.success());
    assert_eq!(fs::read(page).unwrap(), previous);
}

#[test]
fn release_cli_routes_vita_and_foreign_desktop_runtimes() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/main.aside"), "fn main() { 1 }").unwrap();
    let export = |target: &str, extra: &[&str]| {
        std::process::Command::new(env!("CARGO_BIN_EXE_reel"))
            .current_dir(root)
            .args(["export", "--release", "--resource-target", target])
            .args(extra)
            .output()
            .unwrap()
    };

    let vita_without_runtime = export("vita", &[]);
    assert!(!vita_without_runtime.status.success());
    assert!(String::from_utf8_lossy(&vita_without_runtime.stderr).contains("requires --runtime"));

    let vita = export("vita", &["--data-only"]);
    assert!(
        vita.status.success(),
        "{}",
        String::from_utf8_lossy(&vita.stderr)
    );
    let vita_output = root.join("dist/vita/release");
    let vita_package = vita_output.join("game.asb");
    assert_eq!(
        reel_player::distribution::read_manifest(&vita_package)
            .unwrap()
            .vita_script_memory_mib,
        None
    );
    assert!(
        !vita_output
            .join(distribution::exported_player_name())
            .exists()
    );

    // Spelling the default path explicitly still requires overwrite permission.
    let explicit = export(
        "vita",
        &[
            "--data-only",
            "--output",
            "dist/vita/release",
            "--format",
            "json",
        ],
    );
    assert_eq!(explicit.status.code(), Some(1));
    let report: serde_json::Value = serde_json::from_slice(&explicit.stdout).unwrap();
    assert_eq!(report["stage"], "export");
    assert_eq!(report["source"], "dist/vita/release");
    assert!(
        report["diagnostics"][0]["message"]
            .as_str()
            .unwrap()
            .contains("--overwrite")
    );

    fs::create_dir(root.join("runtime")).unwrap();
    fs::write(root.join("runtime/native-player"), "player fixture").unwrap();
    let metadata = root.join("distribution.toml");
    let vita_metadata =
        "[vita]\ntitle_id = \"REELPROBE\"\ntitle = \"Release probe\"\nversion = \"01.00\"\n";
    fs::write(&metadata, format!("{vita_metadata}script_memory_mib = 0\n")).unwrap();
    let invalid_budget = export("vita", &["--data-only", "--overwrite"]);
    assert!(!invalid_budget.status.success());
    assert!(String::from_utf8_lossy(&invalid_budget.stderr).contains("script_memory_mib"));
    assert_eq!(
        reel_player::distribution::read_manifest(&vita_package)
            .unwrap()
            .vita_script_memory_mib,
        None
    );
    fs::write(
        &metadata,
        format!("{vita_metadata}script_memory_mib = 96\n"),
    )
    .unwrap();
    let configured = export("vita", &["--data-only", "--overwrite"]);
    assert!(
        configured.status.success(),
        "{}",
        String::from_utf8_lossy(&configured.stderr)
    );
    assert_eq!(
        reel_player::distribution::read_manifest(&vita_package)
            .unwrap()
            .vita_script_memory_mib
            .map(std::num::NonZeroU32::get),
        Some(96)
    );
    let missing_eboot = export("vita", &["--runtime", "runtime"]);
    assert!(!missing_eboot.status.success());
    assert!(String::from_utf8_lossy(&missing_eboot.stderr).contains("eboot.bin"));
    fs::write(root.join("runtime/eboot.bin"), "Vita player fixture").unwrap();
    let with_eboot = export("vita", &["--runtime", "runtime"]);
    assert!(!with_eboot.status.success());
    assert!(String::from_utf8_lossy(&with_eboot.stderr).contains("expected a Vita SELF"));
    assert!(!root.join("dist/vita/REELPROBE").exists());

    let foreign = if std::env::consts::OS == "linux" {
        "windows"
    } else {
        "linux"
    };
    let missing_runtime = export(foreign, &[]);
    assert!(!missing_runtime.status.success());
    assert!(String::from_utf8_lossy(&missing_runtime.stderr).contains("requires --runtime"));
    let foreign_output = root.join("dist").join(foreign).join("release");
    assert!(!foreign_output.exists());
    let data_only = export(foreign, &["--data-only"]);
    assert!(
        data_only.status.success(),
        "{}",
        String::from_utf8_lossy(&data_only.stderr)
    );
    assert!(foreign_output.join("game.asb").is_file());
    assert!(
        !foreign_output
            .join(distribution::exported_player_name())
            .exists()
    );
    let with_runtime = export(foreign, &["--runtime", "runtime"]);
    assert!(
        with_runtime.status.success(),
        "{}",
        String::from_utf8_lossy(&with_runtime.stderr)
    );
    assert!(foreign_output.join("native-player").is_file());
    let with_executable = export(foreign, &["--runtime", "runtime/native-player"]);
    assert!(
        with_executable.status.success(),
        "{}",
        String::from_utf8_lossy(&with_executable.stderr)
    );
    let executable = if foreign == "windows" {
        "game.exe"
    } else {
        "game"
    };
    assert_eq!(
        fs::read(foreign_output.join(executable)).unwrap(),
        b"player fixture"
    );
}

#[test]
fn release_separates_media_and_keeps_mp4_seekable() {
    use reel_package::archive::EntryStorage;

    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::write(root.join("src/main.aside"), "fn main() { 1 }").unwrap();
    fs::create_dir(root.join("resources")).unwrap();
    let clip = include_bytes!("../../reel-media/tests/fixtures/baseline-aac.mp4");
    fs::write(root.join("resources/clip.mp4"), clip).unwrap();
    fs::write(root.join("resources/data.bin"), [9; 1024]).unwrap();
    fs::write(
        root.join("distribution.toml"),
        "game_id = 'com.example.reel'",
    )
    .unwrap();
    fs::write(
        root.join("resources/bg.png"),
        include_bytes!("../../../tests/fixtures/assets/panels.png"),
    )
    .unwrap();
    fs::write(
        root.join("resources/tone.wav"),
        include_bytes!("../../../tests/fixtures/assets/chime.wav"),
    )
    .unwrap();

    let export = || {
        std::process::Command::new(env!("CARGO_BIN_EXE_reel"))
            .current_dir(root)
            .args([
                "export",
                "--release",
                "--resource-target",
                "windows",
                "--data-only",
                "--format=json",
            ])
            .output()
            .unwrap()
    };
    let output = root.join("dist/windows/release");
    let first = export();
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let audio = fs::read(output.join("audio.rpk")).unwrap();
    fs::write(root.join("resources/bg.png"), b"bad image").unwrap();
    assert!(!export().status.success());
    assert_eq!(fs::read(output.join("audio.rpk")).unwrap(), audio);
    image::RgbaImage::new(64, 64)
        .save(root.join("resources/bg.png"))
        .unwrap();
    let second = export();
    assert!(
        second.status.success(),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&second.stdout).unwrap();
    assert_eq!(result["reused"], 3);
    assert_eq!(fs::read(output.join("audio.rpk")).unwrap(), audio);
    assert!(!root.join("build/resources").exists());
    let manifest = reel_player::distribution::read_manifest(&output.join("game.asb")).unwrap();
    assert_eq!(manifest.game_id, "com.example.reel");
    assert_eq!(
        manifest.resources,
        ["image.rpk", "audio.rpk", "video.rpk", "data.rpk"]
    );
    let mut archive = File::open(output.join("video.rpk")).unwrap();
    let index = ArchiveIndex::read(&mut archive).unwrap();
    let entry = index.get("clip.mp4").unwrap();
    assert_eq!(entry.storage, EntryStorage::Raw);
    assert_eq!(entry.stored_length, clip.len() as u64);
    assert_eq!(entry.version, *blake3::hash(clip).as_bytes());
    let mut scratch = ReadScratch::new();
    let mut bytes = [0; 128];
    for offset in [clip.len() - bytes.len(), 23] {
        entry
            .read_range(
                &mut archive,
                offset as u64,
                &mut bytes,
                &mut scratch,
                || false,
            )
            .unwrap();
        assert_eq!(bytes, clip[offset..offset + bytes.len()]);
    }
    let mut archive = File::open(output.join("data.rpk")).unwrap();
    let index = ArchiveIndex::read(&mut archive).unwrap();
    assert!(matches!(
        index.get("data.bin").unwrap().storage,
        EntryStorage::Blocks { .. }
    ));
    fs::create_dir(output.join("patches")).unwrap();
    let patch = |path: &str, game: &str, bytes: &[u8]| {
        let mut writer = ArchiveWriter::new(
            File::create(output.join(path)).unwrap(),
            ArchiveKind::Resources,
        )
        .unwrap()
        .with_game_id(game)
        .unwrap();
        writer.add_raw("data.bin", &mut &bytes[..]).unwrap();
        writer.finish().unwrap();
    };
    let mount = || reel_player::distribution::load(&output.join("game.asb"), None);
    let read = || {
        let game = mount()
            .unwrap()
            .into_file_story(ResourceTarget::default(), None)
            .unwrap();
        let assets = game.files.open().unwrap();
        let bytes = asset_bytes(&assets, "data.bin").unwrap();
        assets.close();
        bytes
    };
    patch("patch_01.rpk", &manifest.game_id, b"hotfix");
    patch("patches/patch_00.rpk", &manifest.game_id, b"older");
    assert_eq!(read(), b"hotfix");
    patch("patches/patch_01.rpk", &manifest.game_id, b"translator");
    assert_eq!(read(), b"translator");
    patch("patch_02.rpk", "another.game", b"unrelated");
    assert!(mount().err().unwrap().to_string().contains("game_id"));
}

#[test]
fn failed_player_copy_preserves_previous_export_and_overwrite_requires_embedded_manifest() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let source = root.join("source");
    fs::create_dir_all(source.join("src")).unwrap();
    fs::write(
        source.join("src/main.aside"),
        "fn main() { narrator(\"original\"); }",
    )
    .unwrap();
    let loaded = project::load(&source).unwrap_or_else(|error| panic!("{:?}", error.failure));
    let checked = loaded.check().unwrap();
    let artifact = build_export(&checked, "main::main", BuildProfile::Release).unwrap();
    let player = root.join("player");
    fs::write(&player, "player fixture").unwrap();
    let mut options = ExportOptions {
        resource_target: ResourceTarget::default(),
        output: Some(root.join("release")),
        overwrite: false,
        resources: vec![],
        text: vec![],
        runtime: Some(reel_cli::distribution::Runtime::Executable(player)),
    };
    let (output, _) = distribution::export(&loaded, &artifact, &options).unwrap();
    let original = fs::read(output.join("game.asb")).unwrap();
    options.overwrite = true;
    options.runtime = Some(reel_cli::distribution::Runtime::Executable(
        root.join("missing-player"),
    ));
    assert!(distribution::export(&loaded, &artifact, &options).is_err());
    assert_eq!(fs::read(output.join("game.asb")).unwrap(), original);
    assert_eq!(read_line(&output.join("game.asb")), "original");
    let runtime = root.join("native-runtime");
    fs::create_dir_all(runtime.join("module")).unwrap();
    fs::write(runtime.join("eboot.bin"), b"native executable").unwrap();
    fs::write(runtime.join("module/driver.suprx"), b"native module").unwrap();
    options.runtime = Some(distribution::Runtime::Directory(runtime.clone()));
    distribution::export(&loaded, &artifact, &options).unwrap();
    assert_eq!(
        fs::read(output.join("eboot.bin")).unwrap(),
        b"native executable"
    );
    assert_eq!(
        fs::read(output.join("module/driver.suprx")).unwrap(),
        b"native module"
    );
    assert!(!output.join(distribution::exported_player_name()).exists());
    assert_eq!(read_line(&output.join("game.asb")), "original");
    fs::write(runtime.join("game.asb"), b"conflicting runtime file").unwrap();
    assert!(distribution::export(&loaded, &artifact, &options).is_err());
    assert_eq!(fs::read(output.join("game.asb")).unwrap(), original);
    let legacy = root.join("legacy");
    options.runtime = None;
    distribution::export(&loaded, &artifact, &options).unwrap();
    assert_eq!(read_line(&output.join("game.asb")), "original");
    let mut files = fs::read_dir(&output)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect::<Vec<_>>();
    files.sort();
    assert_eq!(files, ["game.asb", "game.rtp"]);
    fs::create_dir(&legacy).unwrap();
    fs::write(legacy.join("release.json"), r#"{"code":"game.asb"}"#).unwrap();
    options.output = Some(legacy.clone());
    assert!(distribution::export(&loaded, &artifact, &options).is_err());
    assert!(legacy.join("release.json").exists());
}

#[cfg(feature = "window")]
#[test]
#[cfg(feature = "native-tests")]
fn exported_player_launches_beside_its_executable_from_foreign_cwd() {
    use reel_player::saves::{DirectorySaves, SaveStorage};
    use std::process::{Command, Stdio};
    fn run(mut command: Command) {
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(45);
        loop {
            if child.try_wait().unwrap().is_some() {
                break;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                let output = child.wait_with_output().unwrap();
                panic!(
                    "player did not exit: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path();
    let source = root.join("source");
    fs::create_dir_all(source.join("src")).unwrap();
    fs::write(
        source.join("src/main.aside"),
        r#"fn main() {
        game.configure(width: 320, height: 180, fonts: ["fonts/400.ttf"]);
        stage.replace(text("A", font_size: 32));
        await stage.presented();
        await persistent.write("launched", true);
        game.exit();
    }"#,
    )
    .unwrap();
    let output = root.join("export");
    let fonts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/font-weight");
    let exported = Command::new(env!("CARGO_BIN_EXE_reel"))
        .arg("export")
        .current_dir(&source)
        .arg("--release")
        .arg("--output")
        .arg(&output)
        .arg("--resource")
        .arg(format!("fonts={}", fonts.display()))
        .output()
        .unwrap();
    assert!(
        exported.status.success(),
        "{}",
        String::from_utf8_lossy(&exported.stderr)
    );
    let relocated = root.join("moved-game");
    fs::rename(&output, &relocated).unwrap();
    let cwd = root.join("unrelated");
    fs::create_dir(&cwd).unwrap();
    fs::write(cwd.join("game.asb"), "this is not the game").unwrap();
    let executable = relocated.join(distribution::exported_player_name());
    let mut default = Command::new(&executable);
    default.current_dir(&cwd);
    run(default);
    assert!(
        DirectorySaves::new(relocated.join("saves"), 1 << 20)
            .read_data("launched")
            .unwrap()
            .is_some()
    );
    assert!(!cwd.join("saves").exists());
    let custom = root.join("custom-saves");
    let mut overridden = Command::new(&executable);
    overridden
        .current_dir(&cwd)
        .arg("--save-directory")
        .arg(&custom);
    run(overridden);
    assert!(
        DirectorySaves::new(&custom, 1 << 20)
            .read_data("launched")
            .unwrap()
            .is_some()
    );
    let cli_saves = root.join("cli-saves");
    let mut cli = Command::new(env!("CARGO_BIN_EXE_reel"));
    cli.current_dir(&cwd)
        .arg("run")
        .arg(relocated.join("game.asb"))
        .arg("--save-directory")
        .arg(&cli_saves);
    run(cli);
    assert!(
        DirectorySaves::new(cli_saves, 1 << 20)
            .read_data("launched")
            .unwrap()
            .is_some()
    );
    let names: Vec<_> = fs::read_dir(&relocated)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(!names.iter().any(|name| name == "release.json"
        || name.ends_with(".cmd")
        || name == "src"
        || name == "fonts"));
}
