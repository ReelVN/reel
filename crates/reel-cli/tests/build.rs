//! Author CLI build processes only compile and validate; no Aside runs.
#[path = "support/run.rs"]
pub mod run;
#[path = "support/cli.rs"]
mod cli;

use cli::{command, json_report, success, write};
use reel_package as rp;
use std::{
    fs,
    process::{Command, Output},
};

struct Case {
    dir: tempfile::TempDir,
}
impl Case {
    fn new(source: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "src/main.aside", source);
        Self { dir }
    }
    fn run(&self, extra: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_reel"))
            .current_dir(self.dir.path())
            .args(["build", "--output", "result.asb", "--format", "json"])
            .args(extra)
            .output()
            .unwrap()
    }
    fn bytes(&self) -> Vec<u8> {
        fs::read(self.dir.path().join("result.asb")).unwrap()
    }
    fn assert_no_staging(&self) {
        assert!(fs::read_dir(self.dir.path()).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".reel-stage-")
        }));
    }
}

#[test]
fn release_build_strips_debug_data_and_check_dev_reject_release() {
    let case = Case::new("// private author note\nfn main() { \"正文不能删除\" }");
    let report = success(case.run(&["--release"]));
    assert_eq!(report["artifact"]["profile"], "release");
    assert_eq!(report["artifact"]["source_included"], false);
    let story = reel_player::distribution::decode_story(&case.bytes()).unwrap();
    assert!(story.program.package().sources.is_empty());
    assert!(
        story
            .program
            .package()
            .functions
            .iter()
            .all(|f| f.source_map.is_empty())
    );
    assert_eq!(report["encoded_bytes"], story.program.stats().encoded_bytes);
    assert!(
        !case
            .bytes()
            .windows(b"private author note".len())
            .any(|bytes| bytes == b"private author note")
    );
    for command in ["check", "dev"] {
        let output = Command::new(env!("CARGO_BIN_EXE_reel"))
            .args([command, "--release", "--format", "json"])
            .output()
            .unwrap();
        let report = json_report(output, 2);
        assert_eq!(report["stage"], "usage");
        assert!(
            report["diagnostics"][0]["message"]
                .as_str()
                .unwrap()
                .contains("--release")
        );
    }
}

#[test]
fn explicit_output_rules_and_source_protection() {
    let case = Case::new("fn main() { 1 }");
    for args in [
        vec!["build", "other.aside", "--format", "json"],
        vec!["build", "--output", "bad.rpk", "--format", "json"],
        vec!["build", "--output", "missing/out.asb", "--format", "json"],
        vec!["build", "--entry", "main::main", "--format", "json"],
    ] {
        let output = command(case.dir.path(), &args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
    }
    let source = "fn main() { 1 }";
    fs::write(case.dir.path().join("self.asb"), source).unwrap();
    let file = case.dir.path().join("self.asb");
    assert!(reel_cli::output::write(&file, &file, b"replacement", true).is_err());
    assert_eq!(
        fs::read_to_string(case.dir.path().join("self.asb")).unwrap(),
        source
    );
    case.assert_no_staging();
}

#[test]
fn concurrent_explicit_outputs_publish_exactly_one_complete_artifact() {
    let case = Case::new("fn main() { 1 }");
    let results = std::thread::scope(|scope| {
        let a = scope.spawn(|| case.run(&[]));
        let b = scope.spawn(|| case.run(&[]));
        [a.join().unwrap(), b.join().unwrap()]
    });
    assert_eq!(results.iter().filter(|r| r.status.success()).count(), 1);
    assert_eq!(
        results
            .iter()
            .filter(|r| r.status.code() == Some(2))
            .count(),
        1
    );
    rp::decode(&case.bytes(), rp::Limits::default()).unwrap();
    case.assert_no_staging();
}

mod build_profiles {
    //! Real ASB execution without a window or GPU.
    use reel_cli::{BuildProfile, build_with_profile, check};
    use reel_engine::{
        Epoch, Reading, SessionId,
        aside::{SliceBudget, VmLimits},
    };
    use reel_player::distribution::decode_story;

    #[test]
    fn release_keeps_runtime_data_and_faults_but_drops_resident_debug_data() {
        let source = format!(
            "// {}\nfn explode() {{ throw \"错误正文\"; }}\nfn main() {{ explode(); }}",
            "private author note ".repeat(4096),
        );
        let checked = check(&source, "story/opening.aside").unwrap();
        let debug = build_with_profile(&checked, Some("main::main"), BuildProfile::Debug).unwrap();
        let release =
            build_with_profile(&checked, Some("main::main"), BuildProfile::Release).unwrap();
        let d = decode_story(&debug.bytes).unwrap();
        let r = decode_story(&release.bytes).unwrap();
        assert_eq!(d.program.package(), checked.compilation.program.package());
        let encoded = reel_package::decode(&debug.bytes, Default::default()).unwrap();
        assert_eq!(encoded.metadata().modules, checked.modules);
        assert_eq!(encoded.metadata().game_entry, debug.game_entry);
        let mut expected = checked.compilation.program.package().clone();
        expected.sources.clear();
        for function in &mut expected.functions {
            function.source_map = aside_vm::bytecode::CompactSourceMap::default();
        }
        assert_eq!(r.program.package(), &expected);
        let encoded = reel_package::decode(&release.bytes, Default::default()).unwrap();
        let mut expected_modules = checked.modules.clone();
        for module in &mut expected_modules {
            module.debug = None;
        }
        assert_eq!(encoded.metadata().modules, expected_modules);
        assert_eq!(encoded.metadata().game_entry, release.game_entry);
        assert_eq!(d.program.package().sources[0].text, source);
        assert!(r.program.package().sources.is_empty());
        assert!(
            r.program
                .package()
                .functions
                .iter()
                .all(|f| f.source_map.is_empty())
        );
        assert_eq!(d.program.package().constants, r.program.package().constants);
        assert_eq!(d.program.package().symbols, r.program.package().symbols);
        assert!(release.bytes.len() < debug.bytes.len());
        assert!(debug.bytes.len() - release.bytes.len() < source.len());
        assert!(
            r.program.stats().owned_capacity_bytes + source.len()
                < d.program.stats().owned_capacity_bytes
        );
        for (d, r) in d
            .program
            .package()
            .functions
            .iter()
            .zip(&r.program.package().functions)
        {
            assert_eq!(d.code, r.code);
            assert_eq!(d.descriptors, r.descriptors);
            assert_eq!(d.regions, r.regions);
        }
        for (artifact, location) in [
            (&debug, "story/opening.aside:2:16:"),
            (&release, "main::explode [function "),
        ] {
            let driver = reel_player::session::Game::from_compiled(
                Reading::new(SessionId(1), Epoch(1)).unwrap(),
                decode_story(&artifact.bytes).unwrap(),
                "zh-CN",
                VmLimits::default(),
                reel_player::assets::Assets::selected(Default::default(), Default::default()),
                Default::default(),
            )
            .unwrap();
            let mut runtime = driver;
            let error = (0..10_000)
                .find_map(|_| runtime.tick(SliceBudget::default(), || 0).err())
                .expect("script must throw")
                .to_string();
            assert!(error.contains(location), "{error}");
            assert!(error.contains("Thrown: 错误正文"), "{error}");
            if artifact.profile == BuildProfile::Release {
                assert!(error.contains(", pc "), "{error}");
            }
        }
        let repeated =
            build_with_profile(&checked, Some("main::main"), BuildProfile::Release).unwrap();
        assert_eq!(repeated.bytes, release.bytes);
    }

    #[test]
    fn both_profiles_continue_the_story_after_dialogue() {
        let source = r#"
        let mut entries = 0;
        class Counter {
            let mut value: int = 0;
            fn next(self) { self.value += 1; self.value }
        }
        fn main() {
            entries += 1;
            let counter = Counter();
            let offset = 7;
            let add = |value| value + offset;
            narrator("保存位置");
            narrator(f"恢复 {add(counter.next())}，入口 {entries}");
        }
    "#;
        let checked = check(source, "main.aside").unwrap();
        let artifacts = [BuildProfile::Debug, BuildProfile::Release]
            .map(|profile| build_with_profile(&checked, Some("main::main"), profile).unwrap());
        for artifact in &artifacts {
            let mut vm = crate::run::open(decode_story(&artifact.bytes).unwrap());
            crate::run::advance(&mut vm);
            assert_eq!(
                vm.reader().view().history.last().unwrap().lines()[0].resolved_text(),
                "恢复 8，入口 1"
            );
        }
    }
}
