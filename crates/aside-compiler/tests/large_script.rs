//! Release-size workload. Set ASIDE_SCRIPT_EXPORT to write the 100,000-line
//! build. ASIDE_SCRIPT_LOAD reads that directory in a fresh test process.
use aside_compiler::{AnalysisOptions, analyze_module, lowering, semantic::NoModules};
use aside_vm::bytecode as bc;
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};
use std::{alloc::System, fmt::Write, fs, path::PathBuf, time::Instant};

#[global_allocator]
static ALLOC: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

fn release(chapters: usize) -> (Vec<u8>, Vec<u8>) {
    let mut source = String::new();
    for chapter in 0..chapters {
        writeln!(source, "fn scene_{chapter}(say, portrait) {{").unwrap();
        for line in 0..100 {
            if line % 10 == 0 {
                writeln!(source, "portrait({});", line / 10).unwrap();
            }
            writeln!(source, "say(\"{chapter:04}-{line:02} 海风吹过空荡荡的站台，末班车的灯光从隧道深处缓缓升起。\");").unwrap();
        }
        source.push_str("}\n");
    }
    let m = analyze_module(&source, &AnalysisOptions::default(), &mut NoModules)
        .unwrap()
        .into_module()
        .unwrap();
    let compiled = lowering::compile(
        &m,
        &lowering::Linkage::default(),
        &[],
        lowering::Options::default(),
    )
    .unwrap();
    let mut package = compiled.program.package().clone();
    package.sources.clear();
    for f in &mut package.functions {
        f.source_map = Default::default();
    }
    let pool = bc::externalize_text(&mut package).unwrap();
    let limits = bc::Limits::default();
    let bytes = bc::verify(package, limits)
        .unwrap()
        .encode(limits)
        .unwrap()
        .into_bytes();
    println!(
        "source={} chapters={chapters} text_digest={:02x?}",
        source.len(),
        pool.descriptor().digest
    );
    (bytes, pool.as_bytes().to_vec())
}

#[test]
fn release_script_preserves_dialogue_and_random_access() {
    let export = std::env::var_os("ASIDE_SCRIPT_EXPORT").map(PathBuf::from);
    let load = std::env::var_os("ASIDE_SCRIPT_LOAD").map(PathBuf::from);
    let chapters = if export.is_some() || load.is_some() {
        1000
    } else {
        2
    };
    let region = Region::new(ALLOC);
    let start = Instant::now();
    let (bytes, text) = if let Some(dir) = &load {
        (
            fs::read(dir.join("program.bc")).unwrap(),
            fs::read(dir.join("dialogue.txt")).unwrap(),
        )
    } else {
        release(chapters)
    };
    if let Some(dir) = &export {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("program.bc"), &bytes).unwrap();
        fs::write(dir.join("dialogue.txt"), &text).unwrap();
    }
    let (wire, backing) = (bytes.len(), text.len());
    let pool = bc::TextPool::from_bytes(text).unwrap();
    let program =
        bc::VerifiedProgram::decode_with_text_pool(&bytes, bc::Limits::default(), pool).unwrap();
    drop(bytes);
    let elapsed = start.elapsed();
    let retained = region.change();
    let p = program.package();
    let stats = program.stats();
    let mut lines = 0;
    for (idx, c) in p.constants.iter().enumerate() {
        if let bc::Const::Text { .. } = c {
            let text = program.constant_bytes(bc::ConstId(idx as u32)).unwrap();
            assert!(text.ends_with("升起。".as_bytes()));
            lines += 1;
        }
    }
    assert_eq!(lines, chapters * 100);
    let words: usize = p.functions.iter().map(|f| f.code.end_pc()).sum();
    let maps: usize = p
        .functions
        .iter()
        .map(|f| f.source_map.capacity_bytes())
        .sum();
    let slots: usize = p
        .functions
        .iter()
        .map(|f| f.descriptors.capacity_bytes())
        .sum();
    let constants = p.constants.capacity() * size_of::<bc::Const>();
    let metadata =
        stats.owned_capacity_bytes - stats.instruction_bytes - constants - backing - maps - slots;
    println!(
        "wire={wire} text={backing} words={words} constants={constants} metadata={metadata} maps={maps} descriptor_index={slots} declared={} retained={} scratch={} load_us={}",
        stats.owned_capacity_bytes,
        retained.bytes_allocated - retained.bytes_deallocated,
        stats.validation_scratch_peak,
        elapsed.as_micros()
    );
    let mut rng = 0x16566f2bu32;
    let mut checksum = 0u64;
    let seek = Instant::now();
    for _ in 0..10_000 {
        rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
        let f = &p.functions[rng as usize % p.functions.len()];
        let pos = (rng >> 16) as usize % f.code.end_pc();
        let pc = if f.code.is_boundary(pos) {
            pos
        } else {
            pos - 1
        };
        let op = f.code.instruction(pc).unwrap();
        checksum += u64::from(op.opcode) + u64::from(op.operands[1]);
    }
    let seek_us = seek.elapsed().as_micros();
    let live = region.change();
    println!(
        "seeks=10000 seek_us={seek_us} checksum={checksum} after_seek={} code={}",
        live.bytes_allocated - live.bytes_deallocated,
        program.stats().instruction_bytes
    );
}
