//! Exercise the author workflow from project directories without starting a window.
use crate::support::cli;

use cli::{command, json_report, success, write};
use reel_cli::{BuildProfile, build_export, distribution, project};
use reel_package::resource_target::ResourceTarget;
use std::{fs, process::Command};

fn temporary() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("reel-project-workflow-")
        .tempdir()
        .unwrap()
}

#[test]
fn init_creates_a_formatted_offline_project_and_preserves_existing_files() {
    let temporary = temporary();
    let parent = temporary.path();
    let root = parent.join("new story");
    let output = command(parent, &["init", "new story"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let checked = success(command(parent, &["check", "new story", "--format", "json"]));
    assert_eq!(checked["diagnostics"], serde_json::json!([]));
    assert!(command(&root, &["fmt", "--check"]).status.success());
    assert!(root.join("resources/fonts/OFL.txt").is_file());
    assert!(!root.join("build").exists());

    write(&root, "src/main.aside", "fn main() { 42 }");
    assert_eq!(command(&root, &["init"]).status.code(), Some(2));
    assert_eq!(
        fs::read_to_string(root.join("src/main.aside")).unwrap(),
        "fn main() { 42 }"
    );

    let font = "resources/fonts/AtkinsonHyperlegible-Regular.ttf";
    write(parent, font, "my font");
    assert_eq!(command(parent, &["init"]).status.code(), Some(2));
    assert_eq!(fs::read_to_string(parent.join(font)).unwrap(), "my font");
    assert!(!parent.join("resources/fonts/OFL.txt").exists());
    assert!(!parent.join("src/main.aside").exists());
}

#[test]
fn packed_entry_executes_after_a_script_only_rebuild() {
    const ARTIFACT: &str = "REEL_TEST_ENTRY_ARTIFACT";
    if let Some(artifact) = std::env::var_os(ARTIFACT) {
        use reel_engine::aside::{SliceBudget, VmLimits};
        use reel_engine::{Epoch, Reading, SessionId};
        use reel_player::session::{Game, Progress};

        let story = reel_player::distribution::decode_story(&fs::read(artifact).unwrap()).unwrap();
        let session = Reading::new(SessionId(1), Epoch(1)).unwrap();
        let mut driver = Game::from_compiled(
            session,
            story,
            "en",
            VmLimits::default(),
            reel_player::assets::Assets::selected(Default::default(), Default::default()),
            Default::default(),
        )
        .unwrap();
        for _ in 0..1000 {
            match driver.run_script(SliceBudget::default(), 32, || 0).unwrap() {
                Progress::Finished => return,
                Progress::Faulted(_) => panic!("{:?}", driver.session.fault().unwrap()),

                _ => {}
            }
        }
        panic!("entry did not return");
    }

    let temporary = temporary();
    let project = temporary.path().join("game project");
    let root = project.as_path();
    write(
        root,
        "src/main.aside",
        r#"fn main() { log("Default entry"); }"#,
    );
    write(root, "src/preview/support.aside", "pub fn marker() { 42 }");
    write(
        root,
        "src/preview/chapters.aside",
        r#"use game::preview::support::marker;
        fn intro() { if log(f"预览章节 {marker()}") != null { throw "log must return null"; } }"#,
    );
    let entry = "preview::chapters::intro";
    let check = |name| {
        command(
            temporary.path(),
            &["check", "game project", "--entry", name, "--format", "json"],
        )
    };
    let report = success(check(entry));
    assert_eq!(report["story_entry"], entry);
    assert_eq!(report["modules"].as_array().unwrap().len(), 3);
    assert_eq!(report["executed"], false);
    let failure = json_report(check("preview::chapters::missing"), 1);
    assert_eq!(failure["stage"], "entry");
    assert_eq!(
        failure["diagnostics"][0]["source"],
        "src/preview/chapters.aside"
    );
    assert!(!root.join("build").exists());
    write(root, "resources/tl/fr.jsonl", "[\"x\",\"y\"]\n");
    let pack = || command(root, &["build", "--pack", "--format", "json"]);
    assert_eq!(success(pack())["resources"], 1);
    let package = project::build_path(root, &ResourceTarget::default(), BuildProfile::Debug);
    let baseline = fs::read(&package).unwrap();
    // A broken replacement recipe must leave the previous package playable.
    write(root, "resources.toml", "[");
    assert_eq!(json_report(pack(), 1)["stage"], "resources");
    assert_eq!(fs::read(&package).unwrap(), baseline);
    fs::remove_dir_all(root.join("resources")).unwrap();

    let built = success(command(
        temporary.path(),
        &[
            "build",
            "game project",
            "--entry",
            entry,
            "--format",
            "json",
        ],
    ));
    assert_eq!(built["story_entry"], entry);
    assert!(!temporary.path().join("build").exists());
    let mount = reel_player::distribution::load(&package, None).unwrap();
    assert!(mount.indexes()[0].get("tl/fr.jsonl").is_some());
    drop(mount);

    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "project_workflow::packed_entry_executes_after_a_script_only_rebuild",
            "--nocapture",
        ])
        .env(ARTIFACT, package)
        .output()
        .unwrap();
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{errors}");
    assert!(errors.lines().any(|line| line == "预览章节 42"), "{errors}");
    assert!(!errors.contains("Default entry"), "{errors}");
}

#[test]
fn default_export_preserves_inputs_and_explicit_mounts_select_the_complete_set() {
    let temporary = temporary();
    let root = temporary.path();
    let source = "fn main() { 1 }";
    write(root, "src/main.aside", source);
    write(root, "resources/images/sample.bin", "original resource");
    write(root, "extras/credits.txt", "credits");
    success(command(root, &["export", "--format", "json"]));
    let output = root.join("dist").join(std::env::consts::OS).join("debug");
    assert_eq!(
        fs::read_to_string(output.join("resources/images/sample.bin")).unwrap(),
        "original resource"
    );
    assert_eq!(
        fs::read_to_string(output.join("src/main.aside")).unwrap(),
        source
    );
    assert!(output.join("resources").is_dir());
    let manifest = reel_player::distribution::read_manifest(&output.join("game.asb")).unwrap();
    assert_eq!(
        manifest.loose,
        Some(reel_package::distribution::LooseResources::Directory(
            "resources".into()
        ))
    );
    write(root, "resources/images/sample.bin", "updated resource");
    success(command(root, &["export", "--format", "json"]));
    assert_eq!(
        fs::read_to_string(output.join("resources/images/sample.bin")).unwrap(),
        "updated resource"
    );
    assert_eq!(
        fs::read_to_string(root.join("src/main.aside")).unwrap(),
        source
    );
    assert_eq!(
        fs::read_to_string(root.join("resources/images/sample.bin")).unwrap(),
        "updated resource"
    );
    success(command(
        root,
        &[
            "export",
            "--output",
            "build/text-only",
            "--text",
            "extras=extras",
            "--format",
            "json",
        ],
    ));
    assert!(
        root.join("build/text-only/resources/extras/credits.txt")
            .is_file()
    );
    assert!(
        !root
            .join("build/text-only/resources/images/sample.bin")
            .exists()
    );
    success(command(
        root,
        &[
            "export",
            "--output",
            "build/root-mount",
            "--resource",
            ".=resources",
            "--format",
            "json",
        ],
    ));
    assert!(
        root.join("build/root-mount/resources/images/sample.bin")
            .is_file()
    );
    assert!(
        !command(
            root,
            &[
                "export",
                "--output",
                "build/root-mount",
                "--resource",
                ".=resources",
                "--format",
                "json"
            ]
        )
        .status
        .success()
    );
    write(root, "resources/game.asb", "ordinary resource");
    success(command(root, &["export", "--format", "json"]));
    reel_player::distribution::load(&output.join("game.asb"), None).unwrap();
    assert_eq!(
        fs::read_to_string(output.join("resources/game.asb")).unwrap(),
        "ordinary resource"
    );
    let output = root.join("dist/vita/debug");
    write(root, "resources/@vita/images/sample.bin", "vita resource");
    write(root, "resources/@vita/target-only.bin", "vita only");
    write(root, "resources/@other/excluded.bin", "other target");
    success(command(
        root,
        &["export", "--resource-target", "vita", "--format", "json"],
    ));
    assert_eq!(
        fs::read_to_string(output.join("resources/images/sample.bin")).unwrap(),
        "vita resource"
    );
    assert_eq!(
        fs::read_to_string(output.join("resources/target-only.bin")).unwrap(),
        "vita only"
    );
    assert!(!output.join("resources/@vita").exists());
    assert!(!output.join("resources/@other").exists());
    assert!(!output.join("resources/excluded.bin").exists());
    assert_eq!(
        fs::read_to_string(root.join("resources/images/sample.bin")).unwrap(),
        "updated resource"
    );
}

#[test]
fn cleaning_build_products_keeps_distribution_source_and_saves() {
    let temporary = temporary();
    let root = temporary.path();
    let missing = command(root, &["clean"]);
    assert_eq!(missing.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&missing.stderr).contains("error[clean]"));
    let source = "fn main() { 1 }";
    write(root, "src/main.aside", source);
    write(root, "resources/image.bin", "resource");
    write(root, "saves/progress", "saved progress");
    success(command(root, &["build", "--release", "--format", "json"]));
    success(command(
        root,
        &[
            "export",
            "--release",
            "--data-only",
            "--resource-target",
            "vita",
            "--format",
            "json",
        ],
    ));
    let exported = root.join("dist/vita/release/game.asb");
    assert!(project::build_path(root, &ResourceTarget::default(), BuildProfile::Release).is_file());
    let cleaned = command(root, &["clean"]);
    assert!(cleaned.status.success());
    assert_eq!(
        String::from_utf8_lossy(&cleaned.stdout).trim(),
        "Removed build"
    );
    assert!(!root.join("build").exists());
    let distribution = reel_player::distribution::load(&exported, None).unwrap();
    assert_eq!(distribution.packages.len(), 2);
    for (path, content) in [
        ("src/main.aside", source),
        ("resources/image.bin", "resource"),
        ("saves/progress", "saved progress"),
    ] {
        assert_eq!(fs::read_to_string(root.join(path)).unwrap(), content);
    }
}

#[test]
fn export_allows_project_build_but_protects_imported_sources_and_resource_trees() {
    let temporary = temporary();
    let root = temporary.path();
    write(
        root,
        "src/main.aside",
        "use game::library::part::value; fn main() { value() }",
    );
    write(root, "src/library/part.aside", "pub fn value() { 1 }");
    write(root, "resources/image.bin", "resource");
    let loaded = project::load(root).unwrap_or_else(|error| panic!("{:?}", error.failure));
    let checked = loaded.check().unwrap();
    let player = root.join("player");
    fs::write(&player, "player fixture").unwrap();
    let mut options = distribution::ExportOptions {
        progress: &|_, _| {},
        output: Some(root.join("build/export/release")),
        overwrite: true,
        resources: vec![
            distribution::Mount::parse(&format!(".={}", root.join("resources").display())).unwrap(),
        ],
        text: vec![],
        resource_target: ResourceTarget::default(),
        runtime: Some(reel_cli::distribution::Runtime::Executable(player)),
    };
    let artifact = build_export(&checked, "main::main", BuildProfile::Release).unwrap();
    let (output, _) = distribution::export(&loaded, &artifact, &options).unwrap();
    assert!(output.join("data.rpk").is_file());
    assert_eq!(
        fs::read_to_string(output.join(distribution::exported_player_name())).unwrap(),
        "player fixture"
    );
    for (directory, message) in [
        ("src", "input source"),
        ("src/library", "input source"),
        ("resources/subdir", "resource directory"),
    ] {
        options.output = Some(root.join(directory));
        let error = distribution::export(&loaded, &artifact, &options)
            .err()
            .unwrap();
        assert!(error.to_string().contains(message), "{error}");
    }
    assert!(root.join("src/main.aside").is_file());
    assert!(root.join("src/library/part.aside").is_file());
    assert_eq!(
        fs::read_to_string(root.join("resources/image.bin")).unwrap(),
        "resource"
    );
}
