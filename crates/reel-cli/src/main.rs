mod cleaning;
mod commands;
mod formatting;
mod init;
mod progress;
mod serve;
use aside_compiler::{SourceMap, semantic::SourceModule};
use clap::Parser;
use codespan_reporting::{files::SimpleFiles, term};
use commands::{Cli, Command, SourceCommand};
use reel_cli::{BuildProfile, diagnostic_json_with, package_limits_json, prepare_build};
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
        Command::Source(command) => source_command(command),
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

fn source_command(command: SourceCommand) -> io::Result<u8> {
    let json_format = command.format().json();
    let mut progress = progress::Progress::new(json_format);
    let path = "src/main.aside";
    let runtime = match &command {
        SourceCommand::Export(args) => match args.resolve_runtime() {
            Ok(runtime) => runtime,
            Err(error) => {
                failure(json_format, "export", None, &error.to_string())?;
                return Ok(1);
            }
        },
        _ => None,
    };
    let cache = if let SourceCommand::Dev(args) = &command {
        progress.phase("Checking development cache");
        let cache = reel_cli::development::Cache::probe(
            &args.preview.project,
            command.target().as_str(),
            &args.preview.entry,
        )
        .ok();
        if let Some(cache) = &cache
            && let Some(story) = cache.read()
        {
            return launch_development(
                story,
                cache.project_root(),
                &args.playback,
                &mut progress,
                "Using cached code; starting game",
            );
        }
        cache
    } else {
        None
    };
    progress.phase("Reading project");
    let mut report = |event: aside_compiler::Progress| {
        use aside_compiler::ProgressStage;
        let label = match event.stage {
            ProgressStage::Discover => "Reading project",
            ProgressStage::Parse => "Parsing modules",
            ProgressStage::Analyze => "Analyzing modules",
            ProgressStage::Lower => "Compiling modules",
            ProgressStage::Verify => "Preparing executable code",
        };
        progress.update(label, event.completed, event.total);
    };
    let preview = match &command {
        SourceCommand::Dev(args) => Some(&args.preview),
        SourceCommand::Check(args) => Some(&args.preview),
        SourceCommand::Build(_) | SourceCommand::Export(_) => None,
    };
    let loaded = match preview {
        Some(args) => {
            reel_cli::project::load_preview_with_progress(&args.project, &args.entry, &mut report)
        }
        None => reel_cli::project::load_with_progress(Path::new("."), &mut report),
    };
    let loaded = match loaded {
        Ok(project) => project,
        Err(error) if error.sources.is_empty() => {
            progress.stop();
            if let Some(input) = error.input_error {
                if json_format {
                    report_json(
                        &json!({"schema_version": 1, "status": "error", "source": path, "stage": "input", "executed": false,
                        "diagnostics": [{"code": input.code, "severity": "error", "message": input.message,
                        "range": input.byte_range.map(|range| json!({"byte_start": range.start, "byte_end": range.end, "start": null, "end": null}))}]}),
                    )?;
                } else {
                    failure(false, "input", Some(path), &input.message)?;
                }
                return Ok(input.exit_code);
            }
            failure(
                json_format,
                error.failure.stage,
                Some(path),
                &error.failure.diagnostics[0].diagnostic.message,
            )?;
            return Ok(2);
        }
        Err(error) => {
            progress.stop();
            return source_error(json_format, path, &error.sources, error.failure);
        }
    };
    let inputs = loaded.sources();
    let entry = loaded.entry.as_str();
    progress.phase("Compiling source");
    let compilation = match &command {
        SourceCommand::Check(_) => {
            loaded.check_resource_literals_with_progress(command.target(), &mut report)
        }
        _ => loaded
            .check_with_progress(command.target(), &mut report)
            .map(|checked| (checked, Vec::new())),
    };
    let (checked, warnings) = match compilation {
        Ok(checked) => checked,
        Err(error) => {
            progress.stop();
            return source_error(json_format, path, inputs, error);
        }
    };
    match command {
        SourceCommand::Check(_) => {
            if let Err(error) = reel_cli::distribution::check_config(&loaded.project_root) {
                progress.stop();
                failure(json_format, "distribution", None, &error.to_string())?;
                return Ok(1);
            }
            progress.phase("Checking translations");
            if let Err(error) =
                reel_cli::localization::check_project(&loaded.project_root, &checked.catalogs)
            {
                progress.stop();
                failure(json_format, "localization", Some(path), &error.to_string())?;
                return Ok(1);
            }
            progress.finish("Checked");
            let diagnostics = if json_format {
                diagnostic_data(path, inputs, &warnings, None)
            } else {
                print_diagnostics(path, inputs, &warnings, None)?;
                Vec::new()
            };
            compilation_report(&checked, None, None, json_format, path, entry, &diagnostics)
        }
        SourceCommand::Build(args) => {
            progress.phase("Building ASB");
            let code = match prepare_build(&checked, Some(entry), args.settings.profile()) {
                Ok(artifact) => artifact,
                Err(error) => {
                    progress.stop();
                    return source_error(json_format, path, inputs, error);
                }
            };
            let default_output = args.output.is_none();
            let output = args.output.unwrap_or_else(|| {
                loaded
                    .project_root
                    .join(format!("build/{}/game.asb", args.settings.profile().name()))
            });
            if default_output && let Err(error) = std::fs::create_dir_all(output.parent().unwrap())
            {
                progress.stop();
                failure(json_format, "output", output.to_str(), &error.to_string())?;
                return Ok(2);
            }
            let archive_directory = output
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            let archive_directory = match archive_directory.canonicalize() {
                Ok(directory) if directory.is_dir() => directory,
                Ok(_) => {
                    progress.stop();
                    failure(
                        json_format,
                        "output",
                        output.to_str(),
                        "output parent must be a directory",
                    )?;
                    return Ok(2);
                }
                Err(error) => {
                    progress.stop();
                    failure(json_format, "output", output.to_str(), &error.to_string())?;
                    return Ok(2);
                }
            };
            progress.phase("Packing translations");
            let prepared = match reel_cli::localization::prepare_project(
                &loaded.project_root,
                &checked.catalogs,
                &archive_directory,
            ) {
                Ok(prepared) => prepared,
                Err(error) => {
                    progress.stop();
                    failure(json_format, "localization", Some(path), &error.to_string())?;
                    return Ok(1);
                }
            };
            progress.phase("Preparing effect shaders");
            let manifest = reel_cli::prepare_effects::prepare(
                &loaded.project_root,
                &checked.effects,
                reel_cli::prepare_effects::Target::for_export(args.resource_target.as_str()),
            )
            .and_then(|effects| reel_cli::prepare_effects::archive(&effects, &archive_directory))
            .and_then(|effects| {
                reel_cli::distribution::build_manifest(&prepared, effects.as_deref())
            });
            let manifest = match manifest {
                Ok(manifest) => manifest,
                Err(error) => {
                    progress.stop();
                    failure(json_format, "effects", Some(path), &error.to_string())?;
                    return Ok(1);
                }
            };
            let artifact = match code.finish(manifest.as_ref()) {
                Ok(artifact) => artifact,
                Err(error) => {
                    progress.stop();
                    return source_error(json_format, path, inputs, error);
                }
            };
            progress.phase("Writing build");
            let published = match reel_cli::output::write(
                &output,
                &loaded.input,
                &artifact.bytes,
                default_output || args.settings.overwrite,
            ) {
                Ok(published) => published,
                Err(error) => {
                    progress.stop();
                    failure(json_format, "output", output.to_str(), &error.to_string())?;
                    return Ok(2);
                }
            };
            progress.finish("Built");
            compilation_report(
                &checked,
                Some((&artifact, &output)),
                published.cleanup_warning.as_deref(),
                json_format,
                path,
                entry,
                &[],
            )
        }
        SourceCommand::Export(args) => {
            progress.phase("Preparing export");
            let profile = args.settings.profile();
            progress.phase("Building ASB");
            let artifact = match reel_cli::build_export(&checked, entry, profile) {
                Ok(artifact) => artifact,
                Err(error) => {
                    progress.stop();
                    return source_error(json_format, path, inputs, error);
                }
            };
            let default_output = args.output.is_none();
            let vita_vpk =
                args.settings.release && args.resource_target.as_str() == "vita" && !args.data_only;
            let resources = if args.resources.is_empty()
                && args.text.is_empty()
                && loaded.project_root.join("resources").is_dir()
            {
                vec![reel_cli::distribution::Mount {
                    prefix: ".".into(),
                    directory: loaded.project_root.join("resources"),
                }]
            } else {
                args.resources
            };
            let options = reel_cli::distribution::ExportOptions {
                output: args.output.unwrap_or_else(|| {
                    loaded
                        .project_root
                        .join("dist")
                        .join(args.resource_target.as_str())
                        .join(profile.name())
                }),
                overwrite: default_output || args.settings.overwrite,
                resources,
                text: args.text,
                resource_target: args.resource_target,
                pack_bytes: args
                    .pack_bytes
                    .unwrap_or(std::num::NonZeroU64::new(2 << 30).unwrap()),
                runtime,
            };
            progress.phase("Packing resources");
            let result = if vita_vpk {
                reel_cli::distribution::export_vita(
                    &loaded,
                    &artifact,
                    &options,
                    (!default_output).then_some(options.output.as_path()),
                )
            } else {
                reel_cli::distribution::export(&loaded, &artifact, &options)
            };
            match result {
                Ok((output, result)) => {
                    progress.finish("Exported");
                    if json_format {
                        report_json(
                            &json!({"status":"exported", "profile":profile.name(), "output":output,
                            "resources":result.files,"payload_bytes":result.bytes,
                            "text_pool_bytes":artifact.text_pool.as_ref().map_or(0, |pool| pool.as_bytes().len())}),
                        )?;
                    } else {
                        writeln!(
                            io::stdout().lock(),
                            "Exported {} ({}, {} resources, {} payload bytes)",
                            output_label(&output),
                            profile.name(),
                            result.files,
                            result.bytes
                        )?;
                        if options.runtime.is_some() && options.resource_target.as_str() == "web" {
                            writeln!(
                                io::stdout().lock(),
                                "Preview locally with reel serve \"{}\"",
                                output_label(&output)
                            )?;
                        }
                        if options.runtime.is_some()
                            && options.resource_target.as_str() == "android"
                        {
                            let bundle = reel_cli::distribution::ANDROID_BUNDLE;
                            if output.join(bundle).is_file() {
                                writeln!(
                                    io::stdout().lock(),
                                    "Sign {bundle} with jarsigner before uploading it to Google Play."
                                )?;
                            } else if output.join("data").is_dir() {
                                writeln!(
                                    io::stdout().lock(),
                                    "Distribute the signed APK with the data folder. Select that folder on first launch."
                                )?;
                            }
                        }
                    }
                    Ok(0)
                }
                Err(error) => {
                    progress.stop();
                    failure(
                        json_format,
                        "export",
                        options.output.to_str(),
                        &error.to_string(),
                    )?;
                    Ok(1)
                }
            }
        }
        SourceCommand::Dev(args) => {
            progress.phase("Saving development cache");
            let cached = cache.map(|cache| cache.store(&checked));
            match reel_cli::into_story(checked, entry) {
                Ok(story) => {
                    if let Some(Err(error)) = cached {
                        progress.stop();
                        writeln!(io::stderr().lock(), "warning: compilation cache: {error}")?;
                    }
                    let root = loaded.project_root.clone();
                    drop(loaded);
                    launch_development(story, &root, &args.playback, &mut progress, "Starting game")
                }
                Err(error) => {
                    progress.stop();
                    source_error(false, path, inputs, error)
                }
            }
        }
    }
}

fn compilation_report(
    checked: &reel_cli::Checked,
    built: Option<(&reel_cli::Artifact, &Path)>,
    cleanup_warning: Option<&str>,
    json_format: bool,
    path: &str,
    entry: &str,
    diagnostics: &[Value],
) -> io::Result<u8> {
    if json_format {
        report_json(
            &json!({"schema_version": 1, "status": if built.is_some() { "built" } else { "verified" }, "source": path,
            "scope": if built.is_some() { "static-compilation-asb" } else { "static-compilation" },
            "executed": false, "runtime_admitted": false, "release_package": false, "diagnostics": diagnostics,
            "encoded_bytes": built.map_or(checked.compilation.program.stats().encoded_bytes, |(a, _)| a.bytecode_bytes),
            "entry": {"kind": "project-initializer", "function_id": checked.compilation.initializer.0},
            "story_entry": entry,
            "modules": checked.modules.iter().map(|m| json!({"module": m.canonical_path, "source_version": m.source_version})).collect::<Vec<_>>(),
            "limits": package_limits_json(),
            "artifact": built.map(|(a, output)| json!({"path": output.to_str(), "format": "ASB", "major": reel_package::VERSION, "minor": 0,
                "bytes": a.bytes.len(), "blake3": a.blake3, "game_entry": a.game_entry, "module_only": a.game_entry.is_none(),
                "profile": a.profile.name(), "source_included": a.profile == BuildProfile::Debug,
                "atomic_visibility": true, "power_loss_durability": "not_promised", "cleanup_warning": cleanup_warning}))}),
        )?;
    } else {
        writeln!(io::stdout().lock(), "{path}: check passed ({entry})")?;
        if let Some((artifact, output)) = built {
            writeln!(
                io::stdout().lock(),
                "Built {} ({} bytes, {}). Ready to run.",
                output_label(output),
                artifact.bytes.len(),
                artifact.profile.name()
            )?;
            if let Some(warning) = cleanup_warning {
                writeln!(io::stderr().lock(), "warning: {warning}")?;
            }
        }
    }
    Ok(0)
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
fn source_error(
    json_format: bool,
    path: &str,
    sources: &[SourceModule],
    failed: reel_cli::Failure,
) -> io::Result<u8> {
    if json_format {
        let diagnostics =
            diagnostic_data(path, sources, &failed.diagnostics, failed.code.as_deref());
        report_json(
            &json!({"schema_version": 1, "status": "error", "source": path, "limits": package_limits_json(),
                    "stage": failed.stage, "executed": false, "diagnostics": diagnostics}),
        )?;
    } else {
        print_diagnostics(path, sources, &failed.diagnostics, failed.code.as_deref())?;
    }
    Ok(1)
}

fn diagnostic_data(
    path: &str,
    sources: &[SourceModule],
    diagnostics: &[reel_cli::ReportedDiagnostic],
    code: Option<&str>,
) -> Vec<Value> {
    // A single script may have hundreds of missing paths. Index its UTF-8
    // line boundaries once, and only for files that produced diagnostics.
    let mut files = std::collections::HashMap::new();
    diagnostics
        .iter()
        .map(|d| {
            let (name, map) = files.entry(d.source.as_deref()).or_insert_with(|| {
                let input = sources
                    .iter()
                    .find(|input| d.source.as_deref() == input.source_path.as_deref())
                    .unwrap_or(&sources[0]);
                (
                    input.source_path.as_deref().unwrap_or(path),
                    SourceMap::new(&input.source),
                )
            });
            let mut value = diagnostic_json_with(&d.diagnostic, map, |path| {
                sources
                    .iter()
                    .find(|source| source.source_path.as_deref() == Some(path))
                    .map(|source| source.source.as_ref())
            });
            value["source"] = json!(name);
            if let Some(code) = code {
                value["code"] = json!(code);
            }
            value
        })
        .collect()
}

fn print_diagnostics(
    path: &str,
    sources: &[SourceModule],
    diagnostics: &[reel_cli::ReportedDiagnostic],
    code: Option<&str>,
) -> io::Result<()> {
    if diagnostics.is_empty() {
        return Ok(());
    }
    let mut files = SimpleFiles::new();
    for input in sources {
        files.add(input.source_path.as_deref().unwrap_or(path), &*input.source);
    }
    let mut output = io::stderr().lock();
    for d in diagnostics {
        let file = sources
            .iter()
            .position(|input| d.source.as_deref() == input.source_path.as_deref())
            .unwrap_or(0);
        let mut rendered = d.diagnostic.to_codespan_with(file, |path| {
            sources
                .iter()
                .position(|source| source.source_path.as_deref() == Some(path))
        });
        if let Some(code) = code {
            rendered.code = Some(code.to_owned());
        }
        term::emit_to_io_write(&mut output, &term::Config::default(), &files, &rendered)
            .map_err(io::Error::other)?;
    }
    Ok(())
}

fn launch_development(
    mut story: reel_engine::aside::source::CompiledStory,
    project: &Path,
    playback: &commands::Playback,
    progress: &mut progress::Progress,
    status: &str,
) -> io::Result<u8> {
    progress.phase("Preparing resources");
    let (assets, resource_files) = match reel_cli::playback::prepare_story_assets(
        project,
        playback.assets.clone(),
        &playback.resource_target,
        &story.effects,
    ) {
        Ok(resources) => resources,
        Err(error) => {
            progress.stop();
            failure(false, "resources", None, &error.to_string())?;
            return Ok(1);
        }
    };
    // Preparing the default resource directory preserves its author-facing
    // keys. A different source root needs its own hints.
    if playback.assets.is_some() {
        reel_cli::playback::select_story_image_hints(
            &mut story,
            &assets,
            &playback.resource_target,
            resource_files.as_ref(),
        );
    }
    let mut options = reel_player::player::PlayerOptions::default();
    options.assets.root = assets;
    options.save_directory = playback.save_directory.clone();
    options.resource_target = playback.resource_target.as_str().to_owned();
    options.resource_files = resource_files;
    progress.finish(status);
    match reel_cli::playback::launch(story, options) {
        Ok(()) => Ok(0),
        Err(message) => {
            failure(false, "player", Some("src/main.aside"), &message)?;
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
