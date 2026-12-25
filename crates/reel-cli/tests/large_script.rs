//! Run the same release export and player in separate processes. Set REEL_SCRIPT_EXPORT
//! and then REEL_SCRIPT_LOAD to the same empty directory for the full-size workload.
#[path = "support/run.rs"]
mod run;

use reel_engine::{InteractionView, aside::StoryState};
use reel_player::distribution::{load, story_from_package};
use std::{env, fmt::Write, fs, path::PathBuf, process::Command, time::Instant};

const LINE: &str = "海风吹过空荡荡的站台，末班车的灯光从隧道深处缓缓升起。";
const LINES: usize = 100;

fn script(chapters: usize, jumps: usize) -> String {
    let mut source = String::new();
    for chapter in 0..chapters {
        writeln!(source, "fn scene_{chapter}(line) {{").unwrap();
        for line in 0..LINES {
            writeln!(
                source,
                "if line == {line} {{ return \"{chapter:04}-{line:02} {LINE}{LINE}{LINE}\"; }}"
            )
            .unwrap();
        }
        source.push_str("throw line; }\n");
    }
    source.push_str("fn main() { let chapters = [");
    for chapter in 0..chapters {
        write!(source, "scene_{chapter},").unwrap();
    }
    writeln!(
        source,
        "]; let mut seed = 37; for i in 0..{jumps} {{
        seed = seed * 16807 % 2147483647;
        let scene = chapters[seed % {chapters}];
        seed = seed * 16807 % 2147483647;
        narrator(scene(seed % {LINES}));
    }} }}"
    )
    .unwrap();
    source
}

#[test]
fn release_script_preserves_dialogue_and_random_access() {
    let export = env::var_os("REEL_SCRIPT_EXPORT").map(PathBuf::from);
    let input = env::var_os("REEL_SCRIPT_LOAD").map(PathBuf::from);
    let (chapters, jumps) = if export.is_some() || input.is_some() {
        (1000, 10_000)
    } else {
        (3, 8)
    };
    let tmp = tempfile::tempdir().unwrap();
    let root = input
        .as_ref()
        .or(export.as_ref())
        .map_or(tmp.path(), |p| p.as_path());
    if input.is_none() {
        fs::create_dir_all(root.join("src")).unwrap();
        let source = script(chapters, jumps + 1);
        println!(
            "source={} chapters={chapters} blake3={}",
            source.len(),
            blake3::hash(source.as_bytes())
        );
        fs::write(root.join("src/main.aside"), source).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_reel"))
            .current_dir(root)
            .args(["export", "--release", "--data-only", "--output", "dist"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        if export.is_some() {
            return;
        }
    }
    let start = Instant::now();
    let game = load(&root.join("dist/game.asb"), None).unwrap();
    let story = story_from_package(game.package).unwrap();
    let load_us = start.elapsed().as_micros();
    let program = &story.program;
    let stats = program.stats();
    let p = program.package();
    let pool = p.text_pool.unwrap().byte_len;
    if chapters == 1000 {
        assert!(pool >= 20 << 20);
    }
    assert!(program.is_paged());
    let pages = program.text_cache_bytes();
    let skeleton = stats.owned_capacity_bytes - pages;
    println!(
        "pool={pool} skeleton={skeleton} text_cache={pages} retained={} constants={} symbols={} instructions={} load_us={load_us}",
        stats.owned_capacity_bytes,
        p.constants.capacity() * size_of::<aside_vm::bytecode::Const>(),
        p.symbols.capacity() * size_of::<String>()
            + p.symbols.iter().map(String::capacity).sum::<usize>(),
        stats.instruction_bytes
    );
    let mut session = run::open(story);
    let report = |session: &reel_engine::Session| {
        let vm = session.vm().stats();
        let total = vm.program_bytes + vm.function_cache_bytes;
        println!(
            "functions={} loads={} evictions={} total_script={total}",
            vm.function_cache_bytes, vm.function_loads, vm.function_evictions
        );
        assert!(vm.function_loads > 0);
        if chapters == 1000 {
            assert!(total <= 8 << 20, "script bytes {total}");
        }
    };
    report(&session);
    println!("first_dialogue_us={}", start.elapsed().as_micros());
    if env::var_os("REEL_SCRIPT_BOOT_ONLY").is_some() {
        return;
    }
    let mut seed = 37u64;
    let mut samples = Vec::with_capacity(jumps);
    for i in 0..=jumps {
        seed = seed * 16807 % 2147483647;
        let chapter = seed % chapters as u64;
        seed = seed * 16807 % 2147483647;
        let line = seed % LINES as u64;
        let Some(InteractionView::Dialogue(d)) = session.reader().view().interaction else {
            panic!("missing dialogue")
        };
        assert_eq!(
            d.text(),
            format!("{chapter:04}-{line:02} {LINE}{LINE}{LINE}")
        );
        if i == jumps {
            break;
        }
        let start = Instant::now();
        run::advance(&mut session);
        if session.vm().heap().collection_due() {
            session.begin_collection().unwrap();
            while !session
                .gc_step(session.vm().heap().gc_budget())
                .unwrap()
                .cycle_complete
            {}
        }
        samples.push(start.elapsed().as_nanos());
    }
    run::advance(&mut session);
    assert_eq!(session.state(), StoryState::Finished);
    samples.sort_unstable();
    report(&session);
    println!(
        "jumps={jumps} seed={seed} p50_ns={} p95_ns={} p99_ns={} max_ns={} after_seek={} heap_peak={}",
        samples[jumps / 2],
        samples[jumps * 95 / 100],
        samples[jumps * 99 / 100],
        samples[jumps - 1],
        session.vm().program().stats().owned_capacity_bytes,
        session.vm().stats().heap.peak_charged_bytes
    );
}
