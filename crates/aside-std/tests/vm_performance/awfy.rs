//! Assemble each port as its own Aside module. No game or platform code is linked.
use super::{
    runner::{Host, Machine},
    support::{self, Dispatch, ProgramFormat, Script},
};
use aside_compiler::{SourceMap, analyze_module};
use aside_vm::executor::VmLimits;
use std::{fs, path::Path};

pub struct Program {
    pub name: &'static str,
    pub check: i64,
    pub standard: i64,
    pub upstream: i64,
    pub fragments: &'static [&'static str],
}

const fn program(
    name: &'static str,
    [check, standard, upstream]: [i64; 3],
    fragments: &'static [&'static str],
) -> Program {
    Program {
        name,
        check,
        standard,
        upstream,
        fragments,
    }
}

// Input sizes are distinct from the number of timed samples. The third value
// matches rebench.conf, including the default inner loop in repeat.aside.
pub const PROGRAMS: &[Program] = &[
    program("Bounce", [1, 1, 1500], &["random", "bounce", "repeat"]),
    program("List", [1, 1, 1500], &["list", "repeat"]),
    program("Mandelbrot", [1, 50, 500], &["mandelbrot"]),
    program("NBody", [1, 1000, 250000], &["nbody"]),
    program("Permute", [1, 1, 1000], &["permute", "repeat"]),
    program("Queens", [1, 1, 1000], &["queens", "repeat"]),
    program("Sieve", [1, 1, 3000], &["sieve", "repeat"]),
    program("Storage", [1, 1, 1000], &["random", "storage", "repeat"]),
    program("Towers", [1, 1, 600], &["towers", "repeat"]),
    program(
        "DeltaBlue",
        [1, 10, 12000],
        &["vector", "graphs", "deltablue"],
    ),
    program("Richards", [1, 1, 100], &["richards", "repeat"]),
    program(
        "Json",
        [1, 1, 100],
        &["vector", "json_input", "json", "repeat"],
    ),
    program("CD", [10, 10, 250], &["vector", "cd"]),
    program("Havlak", [1, 1, 1500], &["vector", "graphs", "havlak"]),
];

pub fn load(name: &str, fragments: &[&str]) -> (Machine, String) {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vm_performance/awfy");
    let mut source = String::new();
    let mut files = Vec::new();
    for fragment in fragments {
        let path = directory.join(format!("{fragment}.aside"));
        files.push((source.len(), path.clone()));
        let body = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        source.push_str(&body);
        source.push('\n');
    }
    let analysis = analyze_module(&source, &Default::default(), &mut support::resolver()).unwrap();
    if !analysis.is_ok() {
        for error in &analysis.diagnostics {
            let offset = usize::from(error.range.start());
            let (start, path) = files.iter().rev().find(|(pos, _)| *pos <= offset).unwrap();
            let pos = SourceMap::new(&source[*start..])
                .position(offset - start)
                .unwrap();
            eprintln!(
                "{}:{}:{} {} {}",
                path.display(),
                pos.line + 1,
                pos.scalar_column + 1,
                error.code.as_str(),
                error.message
            );
        }
        panic!("AWFY {name} failed analysis");
    }
    let script = Script::lower(analysis.module().unwrap());
    let mut limits = VmLimits::default();
    if name == "Havlak" {
        // DFS walks the entire 5,213-node graph recursively.
        limits.max_frames = 8192;
    }
    let (vm, library) = script.load(ProgramFormat::Asb, Dispatch::ReadOnlyLeaves, limits);
    (
        Machine::new(vm, Host::Standard(library), script.initializer),
        source,
    )
}
