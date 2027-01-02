mod cleaning;
mod commands;
mod formatting;
mod init;
mod progress;
mod render;
mod serve;
mod source;
mod watch;
use clap::Parser;
use commands::{Cli, Command};
use reel_cli::package_limits_json;
use serde_json::{Value, json};
use std::{
    io::{self, Write},
    path::Path,
    process::ExitCode,
};
fn report_json(value: &Value) -> io::Result<()> {
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, value)?;
    writeln!(output)
}
fn failure(json_format: bool, stage: &str, path: Option<&str>, message: &str) -> io::Result<()> {
    if json_format {
        report_json(
            &json!({"schema_version": 1, "status": "error", "stage": stage,
            "source": path, "executed": false, "limits": package_limits_json(), "diagnostics": [{
                "code": format!("REEL-{}", stage.to_ascii_uppercase()), "severity": "error", "message": message, "range": null}]}),
        )
    } else {
        writeln!(
            io::stderr().lock(),
            "error[{stage}] {}: {message}",
            path.unwrap_or("reel")
        )
    }
}
fn run() -> io::Result<u8> {
    let raw: Vec<_> = std::env::args_os().collect();
    let cli = match Cli::try_parse_from(&raw) {
        Ok(cli) => cli,
        Err(error) => {
            if error.use_stderr() && commands::requested_json(&raw[1..]) {
                failure(true, "usage", None, &error.to_string())?;
            } else {
                error.print()?;
            }
            return Ok(error.exit_code() as u8);
        }
    };
    match cli.command {
        Command::Init { project } => init::run(&project),
        Command::Tl(commands::Tl::Extract {
            input,
            output,
            target,
        }) => source::extract(input, output, target),
        Command::Source(command) => source::run(command),
        Command::Run(args) => run_package(args),
        Command::Render(args) => render::run(args),
        Command::Serve { directory, port } => {
            let root = match directory {
                Some(path) => Ok(path),
                None => reel_cli::project::locate(Path::new("."))
                    .map(|project| project.root.join("dist/web/release")),
            };
            match root.and_then(|path| serve::run(&path, port)) {
                Ok(()) => Ok(0),
                Err(error) => {
                    failure(false, "serve", None, &error.to_string())?;
                    Ok(1)
                }
            }
        }
        Command::Clean => match cleaning::run() {
            Ok(()) => Ok(0),
            Err(error) => {
                failure(false, "clean", None, &error.to_string())?;
                Ok(2)
            }
        },
        Command::Fmt(args) => formatting::run(args.file, args.check),
        Command::ApiSchema(args) => match args.format {
            commands::ApiSchemaFormat::Json => {
                let mut output = io::stdout().lock();
                writeln!(output, "{}", reel_engine::aside::source::api_schema_json())?;
                Ok(0)
            }
        },
    }
}

// Keep canonical paths for file operations and JSON. In terminal output,
// show a path the author can reuse from the directory they ran Reel in.
fn output_label(path: &Path) -> std::path::Display<'_> {
    if path.is_absolute()
        && let Ok(cwd) = Path::new(".").canonicalize()
        && let Ok(relative) = path.strip_prefix(cwd)
        && !relative.as_os_str().is_empty()
    {
        return relative.display();
    }
    path.display()
}

fn run_package(args: commands::Run) -> io::Result<u8> {
    if args.watch {
        return watch::run_watch(args);
    }
    let source = if let Some(source) = args.source {
        source
    } else {
        match reel_cli::project::locate(Path::new(".")) {
            Ok(project) => reel_cli::project::build_path(
                &project.root,
                &args.resource_target,
                if args.release {
                    reel_cli::BuildProfile::Release
                } else {
                    reel_cli::BuildProfile::Debug
                },
            ),
            Err(error) => {
                failure(false, "project", None, &error.to_string())?;
                return Ok(2);
            }
        }
    };
    let Some(path) = source.to_str() else {
        failure(
            false,
            "input",
            None,
            "source path must be UTF-8 for diagnostic reporting",
        )?;
        return Ok(2);
    };
    let result = reel_player::distribution::load(&source, args.assets.as_deref())
        .and_then(|loaded| loaded.into_file_story(args.resource_target))
        .and_then(|mut game| {
            game.options.save_directory = args.save_directory;
            #[cfg(feature = "window")]
            return reel_player::platform::desktop::run_story(game)
                .map_err(|e| io::Error::other(e.to_string()));
            #[cfg(not(feature = "window"))]
            {
                drop(game);
                Err(io::Error::other(
                    "playback requires a Reel tool package with the desktop player",
                ))
            }
        });
    match result {
        Ok(()) => Ok(0),
        Err(error) => {
            failure(false, "package", Some(path), &error.to_string())?;
            Ok(1)
        }
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            let _ = writeln!(
                io::stderr().lock(),
                "reel: cannot write diagnostic report: {error}"
            );
            ExitCode::from(2)
        }
    }
}
