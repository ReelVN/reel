//! cargo bench -p aside-std --bench aside -- --help
pub mod awfy;
pub mod kernels;
mod report;
pub mod runner;
#[path = "../support/mod.rs"]
pub mod support;

use aside_vm::Value;
use clap::{Parser, ValueEnum};
use report::{Measurement, Report};
use runner::Mode;
use std::{
    path::{Path, PathBuf},
    process::ExitCode,
};

#[derive(Clone, Copy, ValueEnum)]
enum Suite {
    All,
    Awfy,
    Micro,
}

#[derive(Parser)]
#[command(about = "Run verified Aside bytecode workloads. See tests/vm_performance/README.md.")]
struct Options {
    // Cargo supplies this to custom benches, but not to cargo test --all-targets.
    #[arg(long, hide = true)]
    bench: bool,

    /// Show available workloads and their normal input sizes.
    #[arg(long)]
    list: bool,

    /// Verify each result once with the check inputs.
    #[arg(long, conflicts_with_all=["save","compare","samples","warmup"])]
    check: bool,

    /// Select the AWFY programs, individual VM operations, or both.
    #[arg(long, value_enum, default_value = "all")]
    suite: Suite,

    /// Use the full official AWFY inputs. Some take minutes per sample.
    #[arg(long, conflicts_with_all=["size","check","suite"])]
    upstream: bool,

    /// Override the input of a single named program.
    #[arg(long,value_parser=clap::value_parser!(u32).range(1..))]
    size: Option<u32>,

    /// Renew a 2 ms monotonic deadline before each VM slice.
    #[arg(long)]
    deadline: bool,

    /// Discard this many runs of the same initialized VM before timing.
    #[arg(long, default_value_t = 1)]
    warmup: u32,

    /// Number of verified measurements for each workload.
    #[arg(long,default_value_t=5,value_parser=clap::value_parser!(u32).range(1..))]
    samples: u32,

    /// Save all samples in target/reel-artifacts/aside-bench/NAME.json.
    #[arg(long,value_name="NAME",value_parser=report_path)]
    save: Option<PathBuf>,

    /// Compare medians with a prior report for the same inputs.
    #[arg(long,value_name="NAME",value_parser=report_path)]
    compare: Option<PathBuf>,

    /// Run only these exact workload names, ignoring case.
    names: Vec<String>,

    /// Exclude a named workload. May be specified more than once.
    #[arg(long, value_name = "NAME", conflicts_with = "names")]
    skip: Vec<String>,
}

fn report_path(name: &str) -> Result<PathBuf, String> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
    {
        return Err("use a report name with letters, numbers, dots, underscores or hyphens".into());
    }
    Ok(Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/reel-artifacts/aside-bench")
        .join(format!("{name}.json")))
}

enum Case {
    Awfy(&'static awfy::Program),
    Micro(&'static str),
}

impl Case {
    fn name(&self) -> &str {
        match self {
            Self::Awfy(program) => program.name,
            Self::Micro(name) => name,
        }
    }

    fn size(&self, opts: &Options) -> i64 {
        if let Some(n) = opts.size {
            return i64::from(n);
        }
        match self {
            Self::Awfy(p) if opts.check => p.check,
            Self::Awfy(p) if opts.upstream => p.upstream,
            Self::Awfy(p) => p.standard,
            Self::Micro(_) if opts.check => 7,
            Self::Micro(_) => 10_000,
        }
    }
}

fn select(opts: &Options) -> Result<Vec<Case>, String> {
    let mut cases = Vec::new();
    if !matches!(opts.suite, Suite::Micro) {
        cases.extend(awfy::PROGRAMS.iter().map(Case::Awfy));
    }
    if !matches!(opts.suite, Suite::Awfy) && !opts.upstream {
        cases.extend(kernels::CASES.iter().copied().map(Case::Micro));
    }
    if opts.size.is_some() && opts.names.len() != 1 {
        return Err("--size needs a single named workload".into());
    }
    let mut selected = Vec::new();
    for name in opts.names.iter().chain(&opts.skip) {
        let Some(index) = cases
            .iter()
            .position(|item| item.name().eq_ignore_ascii_case(name))
        else {
            return Err(format!(
                "unknown or duplicate workload {name:?} in this suite. Try --list"
            ));
        };
        selected.push(cases.remove(index));
    }
    if opts.names.is_empty() {
        selected = cases;
    }
    if selected.is_empty() {
        return Err("no workloads selected".into());
    }
    Ok(selected)
}

fn run(opts: Options) -> Result<(), String> {
    let selected = select(&opts)?;
    if opts.list {
        for case in selected {
            println!("{:<22} {}", case.name(), case.size(&opts));
        }
        return Ok(());
    }
    if cfg!(debug_assertions) && !opts.check {
        return Err("use cargo bench for an optimized build".into());
    }
    if let (Some(save), Some(compare)) = (&opts.save, &opts.compare)
        && save.as_os_str().eq_ignore_ascii_case(compare.as_os_str())
    {
        return Err("--save and --compare need different report names".into());
    }
    let (warmup, samples) = if opts.check {
        (0, 1)
    } else {
        (opts.warmup, opts.samples)
    };
    let mode = if opts.deadline {
        Mode::Deadline
    } else {
        Mode::Benchmark
    };
    let mut report = Report::new(warmup, opts.deadline);
    let baseline = opts
        .compare
        .as_deref()
        .map(|path| report.baseline(path))
        .transpose()?;
    println!(
        "{:<22} {:>8} {:>11} {:>10} {:>14} {:>11} {:>9}",
        "workload", "n", "median ms", "MAD ms", "instructions", "peak MiB", "change"
    );

    let mut fixture = None;
    let count = selected.len();
    let mut log_speedup = 0.0;
    for case in selected {
        let name = case.name();
        let n = case.size(&opts);
        eprintln!("Running {name} (n={n})");
        let (mut vm, entry, expected, mut result) = match case {
            Case::Awfy(program) => {
                let (machine, source) = awfy::load(name, program.fragments);
                (
                    machine,
                    "benchmark",
                    Value::bool(true),
                    Measurement::new(n, &source),
                )
            }
            Case::Micro(key) => {
                let fixture = fixture.get_or_insert_with(kernels::Fixture::compile);
                let expected = Value::int(kernels::oracle(key, n));
                (
                    fixture.load(true),
                    key,
                    expected,
                    Measurement::new(n, kernels::SOURCE),
                )
            }
        };
        let reference = baseline
            .as_ref()
            .map(|old| old.reference(name, &result))
            .transpose()?;
        for _ in 0..warmup {
            vm.run(entry, n, mode, expected);
        }
        for _ in 0..samples {
            result.push(vm.run(entry, n, mode, expected));
        }
        if let Some(previous) = reference {
            log_speedup += (previous / result.median()).ln();
        }
        report.record(name, result, reference);
    }
    if baseline.is_some() && count != 0 {
        println!(
            "Geometric mean speedup ({count} workloads) {:.4}x",
            (log_speedup / count as f64).exp()
        );
    }
    if let Some(path) = opts.save {
        report.save(&path)?;
    }
    Ok(())
}

fn main() -> ExitCode {
    if std::env::args_os().len() == 1 {
        // cargo test --all-targets also launches custom bench binaries.
        return ExitCode::SUCCESS;
    }
    match run(Options::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
