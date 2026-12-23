mod cleaning;
mod commands;
mod formatting;
mod init;
mod progress;
mod serve;
mod source;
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
        Command::Source(command) => source::run(command),
        Command::Run(args) => run_package(args),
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
        Command::PrepareImage(args) => prepare_image_command(args),
        Command::PrepareTexture(args) => prepare_texture_command(args),
        Command::PrepareResources(args) => prepare_resources_command(args),
        Command::Clean(args) => match cleaning::run(args.resources) {
            Ok(()) => Ok(0),
            Err(error) => {
                failure(false, "clean", None, &error.to_string())?;
                Ok(2)
            }
        },
        Command::Fmt(args) => formatting::run(args.file, args.check),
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
    let source = if let Some(source) = args.source {
        source
    } else {
        match reel_cli::project::locate(Path::new(".")) {
            Ok(project) => project.root.join(if args.release {
                "build/release/game.asb"
            } else {
                "build/debug/game.asb"
            }),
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
    match reel_cli::playback::run(
        &source,
        args.playback.assets,
        args.playback.save_directory,
        args.playback.resource_target,
    ) {
        Ok(()) => Ok(0),
        Err(error) => {
            failure(false, "package", Some(path), &error)?;
            Ok(1)
        }
    }
}

fn prepare_image_command(args: commands::PrepareImage) -> io::Result<u8> {
    match reel_cli::prepare_image::prepare(
        &args.source,
        &args.output,
        args.tile_size,
        args.tile_encoding,
    ) {
        Ok(manifest) => {
            writeln!(
                io::stdout().lock(),
                "Prepared {}×{}, {} levels, tile interior {}: {}",
                manifest.width,
                manifest.height,
                manifest.levels(),
                manifest.tile_edge,
                args.output.display()
            )?;
            Ok(0)
        }
        Err(error) => {
            failure(false, "prepare-image", args.source.to_str(), &error)?;
            Ok(1)
        }
    }
}

fn prepare_resources_command(args: commands::PrepareResources) -> io::Result<u8> {
    let json_format = args.format.json();
    if let Some(logical) = &args.explain {
        return explain_resource(logical, &args.resource_target, json_format);
    }
    let mut progress = progress::Progress::new(json_format);
    progress.phase("Preparing resources");
    let result = reel_cli::project::locate(Path::new(".")).and_then(|project| {
        reel_cli::resource_conversion::prepare_project_with_limit(
            &project.root,
            &args.resource_target,
            args.memory_bytes.get(),
        )
    });
    match result {
        Ok(prepared) => {
            progress.finish("Prepared resources");
            if json_format {
                report_json(
                    &json!({"schema_version":1,"status":"prepared","resource_target":args.resource_target.as_str(),
                    "resources":prepared.files.len(),"index":prepared.index,"report":prepared.report}),
                )?;
            } else {
                writeln!(
                    io::stdout().lock(),
                    "Prepared {} resources for {} ({} converted, {} reused, {} unchanged; {} payload bytes)",
                    prepared.files.len(),
                    args.resource_target.as_str(),
                    prepared.report.converted,
                    prepared.report.reused,
                    prepared.report.unchanged,
                    prepared.report.output_bytes
                )?;
            }
            Ok(0)
        }
        Err(error) => {
            progress.stop();
            failure(
                json_format,
                "resources",
                Some("resources.toml"),
                &error.to_string(),
            )?;
            Ok(1)
        }
    }
}

fn explain_resource(
    logical: &str,
    target: &reel_package::resource_target::ResourceTarget,
    json_format: bool,
) -> io::Result<u8> {
    let (source, rule) = match reel_cli::project::locate(Path::new("."))
        .and_then(|project| reel_cli::resource_conversion::explain(&project.root, target, logical))
    {
        Ok(explanation) => explanation,
        Err(error) => {
            failure(json_format, "resources", Some(logical), &error.to_string())?;
            return Ok(1);
        }
    };
    if json_format {
        report_json(&json!({
            "schema_version": 1,
            "status": "explained",
            "resource_target": target.as_str(),
            "logical_path": logical,
            "source": source,
            "rule": rule,
        }))?;
    } else {
        let mut output = io::stdout().lock();
        writeln!(
            output,
            "{logical} for {} uses {}",
            target.as_str(),
            source.display()
        )?;
        if let Some(rule) = rule {
            writeln!(
                output,
                "Matched [[targets.{}]] rule {} ({:?})",
                rule.target, rule.position, rule.pattern
            )?;
        } else {
            writeln!(output, "Unchanged (no matching rule)")?;
        }
    }
    Ok(0)
}

fn prepare_texture_command(args: commands::PrepareTexture) -> io::Result<u8> {
    let options = reel_cli::prepare_texture::Options {
        max_size: args.size,
        gxm_layout: false,
        power_of_two: args.power_of_two,
        mipmaps: args.mipmaps,
        format: args.format,
        fallback: None,
        dither: args.dither,
    };
    match reel_cli::prepare_texture::prepare(&args.source, &args.output, options) {
        Ok(header) => {
            let descriptor = header.descriptor();
            writeln!(
                io::stdout().lock(),
                "Prepared {:?}: logical {:?}, content {:?}, storage {:?}, {} texture bytes, {} payload bytes: {}",
                descriptor.format,
                descriptor.layout.logical_size,
                descriptor.layout.content_size,
                descriptor.layout.storage_size,
                descriptor.byte_len().unwrap(),
                header.payload_len(),
                args.output.display()
            )?;
            Ok(0)
        }
        Err(error) => {
            failure(false, "prepare-texture", args.source.to_str(), &error)?;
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
