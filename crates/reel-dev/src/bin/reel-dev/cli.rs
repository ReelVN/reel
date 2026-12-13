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
    /// Verify that the GC tests detect broken root accounting in a temporary copy.
    RootNegative,
    /// Measure compiler work and allocations for a prebuilt probe.
    CompilerProbe {
        /// Select frontend, semantic or lowering.
        probe: String,
        mode: Option<String>,
    },
    /// Run selected UI measurements from a Cargo JSON build log.
    Measure {
        build: PathBuf,
        /// Select contracts or r01_measurements.
        target: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        arguments: Vec<String>,
    },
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
        Action::RootNegative => maintenance::negative_controls()?,
        Action::CompilerProbe { probe, mode } => {
            maintenance::compiler_probe(&probe, mode.as_deref())?
        }
        Action::Measure {
            build,
            target,
            arguments,
        } => maintenance::measure(&build, &target, &arguments)?,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_inspect_requires_a_directory_and_accepts_a_slot_limit() {
        assert!(Cli::try_parse_from(["reel-dev", "save-inspect"]).is_err());
        assert!(
            Cli::try_parse_from([
                "reel-dev",
                "save-inspect",
                "--saves",
                "saves",
                "--max-snapshot-bytes",
                "0"
            ])
            .is_err()
        );
        let parsed = Cli::try_parse_from([
            "reel-dev",
            "save-inspect",
            "--saves",
            "saves",
            "--slot",
            "manual-1",
            "--native-kind",
            "reel.activity.clock",
            "--native-kind",
            "reel.activity.running",
            "--max-snapshot-bytes",
            "65536",
        ])
        .unwrap();
        let Action::SaveInspect(options) = parsed.command else {
            panic!("save-inspect action");
        };
        assert_eq!(options.saves, PathBuf::from("saves"));
        assert_eq!(options.slot.as_deref(), Some("manual-1"));
        assert_eq!(
            options.native_kind,
            ["reel.activity.clock", "reel.activity.running"]
        );
        assert_eq!(options.max_snapshot_bytes, 65536);
    }

    #[test]
    fn package_size_resources_is_optional_and_preserves_positionals() {
        for resources in [false, true] {
            let mut args = vec!["reel-dev", "package-size", "game.asb", "size.json"];
            if resources {
                args.extend(["--resources", "data"]);
            }
            let parsed = Cli::try_parse_from(args).unwrap();
            let Action::PackageSize {
                input,
                output,
                resources: root,
            } = parsed.command
            else {
                panic!("package-size action");
            };
            assert_eq!(input, PathBuf::from("game.asb"));
            assert_eq!(output, PathBuf::from("size.json"));
            assert_eq!(root, resources.then(|| PathBuf::from("data")));
        }
    }

    #[test]
    fn command_tree_and_forwarded_arguments() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
        let parsed = Cli::try_parse_from([
            "reel-dev",
            "measure",
            "build.json",
            "contracts",
            "--test-threads=1",
            "--nocapture",
        ])
        .unwrap();
        let Action::Measure { arguments, .. } = parsed.command else {
            panic!("measure");
        };
        assert_eq!(arguments, ["--test-threads=1", "--nocapture"]);
        assert!(
            Cli::try_parse_from(["reel-dev", "perf", "--help"])
                .is_err_and(|e| e.kind() == clap::error::ErrorKind::DisplayHelp)
        );
    }
}
