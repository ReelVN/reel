//! Compiler-to-container checks and a built author scene on the real Session.
#[path = "support/run.rs"]
pub mod run;
use reel_package::{self as rp, Limits};

fn artifact(source: &str, entry: Option<&str>) -> reel_cli::Artifact {
    reel_cli::build(
        &reel_cli::check(source, "stories/序章.aside").unwrap(),
        entry,
    )
    .unwrap()
}

#[test]
fn both_readers_reject_truncation_corruption_and_excessive_work() {
    let original = artifact("fn main(){1}", Some("main::main")).bytes;
    let reject = |bytes: &[u8], limits| {
        assert!(rp::decode(bytes, limits).is_err());
        assert!(rp::decode_reader(std::io::Cursor::new(bytes.to_vec()), limits).is_err());
    };
    for end in [0, rp::HEADER_LEN - 1, rp::HEADER_LEN, original.len() - 1] {
        reject(&original[..end], Limits::default());
    }
    for at in [0, 10, 12, 40, 72, rp::HEADER_LEN] {
        let mut bytes = original.clone();
        bytes[at] ^= 1;
        reject(&bytes, Limits::default());
    }
    let mut corrupt = original.clone();
    *corrupt.last_mut().unwrap() ^= 1;
    assert!(rp::decode(&corrupt, Limits::default()).is_err());
    let lazy = rp::decode_reader(std::io::Cursor::new(corrupt.clone()), Limits::default()).unwrap();
    assert!(lazy.program().is_paged());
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
