//! Compiler-to-container checks and a built author scene on the real Session.
#[path = "support/run.rs"]
pub mod run;
use reel_package::{self as rp, ErrorKind, Limits};

fn artifact(source: &str, entry: Option<&str>) -> reel_cli::Artifact {
    reel_cli::build(
        &reel_cli::check(source, "stories/序章.aside").unwrap(),
        entry,
    )
    .unwrap()
}

#[test]
fn linked_entry_cannot_be_replaced_by_a_same_named_nested_function() {
    let original = artifact(
        "fn main(){1} fn outer(){fn main(){2} main()}",
        Some("main::main"),
    );
    let package = rp::decode(&original.bytes, Limits::default()).unwrap();
    let mut meta = package.metadata().clone();
    let nested = meta.modules[0].functions[2].output.unwrap();
    let declaration = &mut meta.modules[0].declarations[0];
    declaration.source_function_id = 2;
    declaration.function_id = nested;
    meta.game_entry.as_mut().unwrap().function_id = nested;
    let encoded = package.program().encode(Default::default()).unwrap();
    let error =
        rp::encode(&encoded, &meta, None, package.effects(), Limits::default()).unwrap_err();
    assert!(
        error.detail.contains("linked B02 global/function binding"),
        "{error}"
    );
}

#[test]
fn entry_is_optional_and_only_real_module_functions_can_be_selected() {
    assert!(
        rp::decode(&artifact("let x = 1;", None).bytes, Limits::default())
            .unwrap()
            .metadata()
            .game_entry
            .is_none()
    );
    for (source, entry) in [
        ("let main = || { 1 };", "main::main"),
        ("fn outer() { fn main() { 1 } }", "main::main"),
        ("fn main(x) { x }", "main::main"),
        ("fn main() { 1 }", "other::main"),
        ("fn main() { 1 }", "main::missing"),
    ] {
        let checked = reel_cli::check(source, "stories/序章.aside").unwrap();
        let error = reel_cli::build(&checked, Some(entry)).err().unwrap();
        assert_eq!(error.stage, "entry");
        assert!(!error.diagnostics.is_empty());
    }
}

#[test]
fn both_readers_reject_truncation_corruption_and_excessive_work() {
    let original = artifact("fn main(){1}", Some("main::main")).bytes;
    let reject = |bytes: &[u8], limits| {
        assert!(rp::decode(bytes, limits).is_err());
        assert!(rp::decode_reader(&mut std::io::Cursor::new(bytes), limits).is_err());
    };
    for end in [0, rp::HEADER_LEN - 1, rp::HEADER_LEN, original.len() - 1] {
        reject(&original[..end], Limits::default());
    }
    for at in [0, 10, 12, 40, rp::HEADER_LEN, original.len() - 1] {
        let mut bytes = original.clone();
        bytes[at] ^= 1;
        reject(&bytes, Limits::default());
    }
    for limits in [
        Limits {
            max_metadata_bytes: 8,
            ..Default::default()
        },
        Limits {
            max_json_depth: 1,
            ..Default::default()
        },
        Limits {
            max_work: 1,
            ..Default::default()
        },
    ] {
        reject(&original, limits);
    }
}

#[test]
fn reading_the_manifest_verifies_the_volume_table_but_skips_code() {
    use rp::distribution::{Distribution, LooseResources};
    use std::io::Cursor;
    let a = artifact("fn main() {1}", Some("main::main"));
    let package = rp::decode(&a.bytes, Limits::default()).unwrap();
    let manifest = Distribution {
        volumes: vec![[2; 41], [1; 41]],
        text: Some("game.rtp".into()),
        resources: vec!["resources.rpk".into()],
        catalogs: Default::default(),
        loose: Some(LooseResources::Directory("resources/序章".into())),
        vita_script_memory_mib: None,
    };
    let mut bytes = rp::encode(
        &package.program().encode(Default::default()).unwrap(),
        package.metadata(),
        Some(&manifest),
        package.effects(),
        Limits::default(),
    )
    .unwrap();
    let read = |data: &[u8]| rp::read_distribution(&mut Cursor::new(data), Limits::default());
    assert_eq!(
        rp::decode(&bytes, Limits::default())
            .unwrap()
            .distribution(),
        Some(&manifest)
    );
    let payload = rp::HEADER_LEN + u64::from_le_bytes(bytes[32..40].try_into().unwrap()) as usize;
    bytes[payload] ^= 1;
    assert_eq!(read(&bytes).unwrap(), Some(manifest));
    assert_eq!(
        rp::decode(&bytes, Limits::default()).unwrap_err().kind,
        ErrorKind::Integrity
    );
    bytes[rp::HEADER_LEN + 9] ^= 1;
    assert!(read(&bytes).is_err());
}

#[test]
fn an_unknown_section_must_be_optional_and_intact() {
    let a = artifact("fn main(){1}", None);
    let package = rp::decode(&a.bytes, Limits::default()).unwrap();
    let manifest = rp::distribution::Distribution {
        volumes: vec![],
        text: None,
        resources: vec![],
        catalogs: Default::default(),
        loose: Some(rp::distribution::LooseResources::Project),
        vita_script_memory_mib: None,
    };
    let mut bytes = rp::encode(
        &package.program().encode(Default::default()).unwrap(),
        package.metadata(),
        Some(&manifest),
        package.effects(),
        Limits::default(),
    )
    .unwrap();
    let at = rp::HEADER_LEN + 2 * rp::INDEX_ENTRY_LEN;
    bytes[at] = 99;
    for required in [1, 0] {
        bytes[at + 4] = required;
        let hash = blake3::hash(&bytes[rp::HEADER_LEN..at + rp::INDEX_ENTRY_LEN]);
        bytes[40..72].copy_from_slice(hash.as_bytes());
        let result = rp::decode(&bytes, Limits::default());
        if required == 1 {
            assert_eq!(result.unwrap_err().kind, ErrorKind::Version);
        } else {
            assert!(result.unwrap().distribution().is_none());
        }
    }
    *bytes.last_mut().unwrap() ^= 1;
    assert_eq!(
        rp::decode(&bytes, Limits::default()).unwrap_err().kind,
        ErrorKind::Integrity
    );
}

#[test]
fn authored_scene_builds_loads_and_runs_without_recompilation() {
    let text = "文".repeat(350_000); // A single UTF-8 constant exceeds the old 1 MiB cap.
    let narration = format!("{text} 完整结束");
    let source = format!(
        "//{}\n{}",
        "x".repeat(8 * 1024 * 1024 + 1),
        include_str!("../../reel-engine/tests/fixtures/scripts/author_stage.aside").replace(
            "narrator(\"先让画面停留片刻。\");",
            &format!("narrator(\"{text}\" + \" 完整结束\");")
        )
    );
    let artifact = artifact(&source, Some("main::main"));
    let story = reel_player::distribution::decode_story(&artifact.bytes).unwrap();
    let package = story.program.package();
    assert_eq!(
        package.symbols[package.sources[0].path.index()],
        "stories/序章.aside"
    );
    assert_eq!(
        package.symbols[package.modules[package.functions[story.entry.index()].module.index()]
            .path
            .index()],
        "main"
    );
    let mut vm = run::open(story);
    let Some(reel_engine::InteractionView::Dialogue(line)) = vm.reader().view().interaction else {
        panic!("expected narration")
    };
    assert_eq!(line.text(), narration);
    assert!(vm.reader().view().history.is_empty());
    let title = |vm: &reel_engine::Session| {
        let stage = vm.stage();
        let root = stage.root().unwrap();
        let column = stage.node(root).unwrap().children[1];
        let id = stage.node(column).unwrap().children[1];
        (root, id, stage.node(id).unwrap().kind.clone())
    };
    let before = title(&vm);
    run::advance(&mut vm);
    let after = title(&vm);
    assert_eq!((before.0, before.1), (after.0, after.1));
    assert_ne!(before.2, after.2);
    run::advance(&mut vm);
    assert_eq!(vm.state(), reel_engine::aside::StoryState::Finished);
}
