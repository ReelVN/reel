use anyhow::Result;
use clap::{Parser, Subcommand};
use reel_dev::{
    audio, frame_cost, maintenance, package_size, performance, render_cost, root, save_inspect,
};
use std::{path::PathBuf, process::Command};

#[derive(Parser)]
#[command(
    name = "reel-dev",
    about = "Reel repository checks and performance tools"
)]
struct Cli {
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Run the Aside compiler test suite.
    Check,
    /// Check workspace dependencies and platform boundaries.
    Deps,
    /// Run the audio mixer regression suite.
    AudioRegression {
        #[arg(long)]
        release: bool,
    },
    /// Check PCM allocations and background reclamation.
    AudioProbe,
    /// Open a source project for manual diagnosis and save its logs and frame timings.
    Debug(performance::DebugOptions),
    /// Prepare, run and verify performance captures on a host, Vita or emulator.
    Perf(performance::Options),
    /// Summarize presentation intervals and compare phase timings with a JSON budget.
    FrameCost {
        scope: String,
        input: PathBuf,
        output: PathBuf,
        budget: Option<PathBuf>,
    },
    /// Analyze fixed-frame repetitions, render passes and trace integrity.
    RenderCost {
        scope: String,
        input: PathBuf,
        output: PathBuf,
    },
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
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error)
            if matches!(
                error.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            ) =>
        {
            error.print()?;
            return Ok(());
        }
        Err(error) => return Err(error.into()),
    };
    match cli.command {
        Action::Check => {
            let status = Command::new("cargo")
                .current_dir(root())
                .args(["test", "--locked", "-p", "aside-compiler"])
                .status()?;
            anyhow::ensure!(status.success(), "Aside compiler tests failed");
        }
        Action::Deps => maintenance::dependencies()?,
        Action::AudioRegression { release } => audio::regression(release)?,
        Action::AudioProbe => audio::probes()?,
        Action::Debug(options) => performance::debug(options)?,
        Action::Perf(options) => performance::execute(options)?,
        Action::FrameCost {
            scope,
            input,
            output,
            budget,
        } => {
            frame_cost::report(&scope, &input, &output, budget.as_deref())?;
        }
        Action::RenderCost {
            scope,
            input,
            output,
        } => {
            render_cost::report(&scope, &input, &output)?;
        }
        Action::PackageSize {
            input,
            output,
            resources,
        } => package_size::report_with_resources(&input, &output, resources.as_deref())?,
        Action::SaveInspect(options) => save_inspect::report(&options)?,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_tree_is_consistent() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
        assert!(
            Cli::try_parse_from(["reel-dev", "perf", "--help"])
                .is_err_and(|e| e.kind() == clap::error::ErrorKind::DisplayHelp)
        );
    }
}
