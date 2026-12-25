use anyhow::Result;
use clap::{Parser, Subcommand};
use reel_dev::{package_size, performance, save_inspect};
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "reel-dev",
    about = "Inspect packages, saves and player captures"
)]
struct Cli {
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Open a source project for manual diagnosis and save its logs and frame timings.
    Debug(performance::DebugOptions),
    /// Prepare, run and report a player capture on a host, Vita or emulator.
    Perf(performance::Options),
    /// Account for an ASB's bytecode without starting a game or decoding assets.
    PackageSize {
        input: PathBuf,
        output: PathBuf,
        /// Account for the declared archives in this exported data directory.
        #[arg(long, value_name = "DATA_ROOT")]
        resources: Option<PathBuf>,
    },
    /// Read committed saves without starting a story or restoring native resources.
    SaveInspect(save_inspect::Options),
}

pub(super) fn run() -> Result<()> {
    match Cli::parse().command {
        Action::Debug(options) => performance::debug(options)?,
        Action::Perf(options) => performance::execute(options)?,
        Action::PackageSize {
            input,
            output,
            resources,
        } => package_size::report_with_resources(&input, &output, resources.as_deref())?,
        Action::SaveInspect(options) => save_inspect::report(&options)?,
    }
    Ok(())
}
