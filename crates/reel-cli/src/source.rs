//! Project compilation and command-specific publication.
use crate::{
    commands::{self, SourceCommand},
    failure, output_label,
    progress::Progress,
    report_json,
};
use aside_compiler::{SourceMap, semantic::SourceModule};
use codespan_reporting::{files::SimpleFiles, term};
use reel_cli::{
    BuildProfile, Checked, diagnostic_json_with,
    distribution::{self, ANDROID_BUNDLE, ExportKind, ExportOptions, Exported, Mount},
    package_limits_json,
    project::{self, Loaded},
};
use reel_package::resource_target::ResourceTarget;
use serde_json::{Value, json};
use std::{
    fmt,
    io::{self, Write},
    path::{Path, PathBuf},
};

const SOURCE: &str = "src/main.aside";

/// A command diagnostic already has a CLI status. A failed write must still
/// reach main so it can report the broken diagnostic stream.
enum Exit {
    Reported(u8),
    Write(io::Error),
}

impl From<io::Error> for Exit {
    fn from(error: io::Error) -> Self {
        Self::Write(error)
    }
}

struct Run {
    json: bool,
    progress: Progress,
}

pub(super) fn run(command: SourceCommand) -> io::Result<u8> {
    let json = command.format().json();
    let mut run = Run {
        json,
        progress: Progress::new(json),
    };
    let result = match command {
        SourceCommand::Check(args) => run.check(args),
        SourceCommand::Build(args) => run.build(args),
        SourceCommand::Export(args) => run.export(args),
        SourceCommand::Dev(args) => run.dev(args),
    };
    match result {
        Ok(()) => Ok(0),
        Err(Exit::Reported(code)) => Ok(code),
        Err(Exit::Write(error)) => Err(error),
    }
}

impl Run {
    fn failed(
        &mut self,
        code: u8,
        stage: &str,
        path: Option<&str>,
        message: impl fmt::Display,
    ) -> Exit {
        self.progress.stop();
        match failure(self.json, stage, path, &message.to_string()) {
            Ok(()) => Exit::Reported(code),
            Err(error) => Exit::Write(error),
        }
    }

    fn source_result<T>(
        &mut self,
        loaded: &Loaded,
        result: Result<T, reel_cli::Failure>,
    ) -> Result<T, Exit> {
        match result {
            Ok(value) => Ok(value),
            Err(error) => {
                self.progress.stop();
                source_error(self.json, loaded.sources(), error)?;
                Err(Exit::Reported(1))
            }
        }
    }

    fn update(&self, event: aside_compiler::Progress) {
        use aside_compiler::ProgressStage;
        let label = match event.stage {
            ProgressStage::Discover => "Reading project",
            ProgressStage::Parse => "Parsing modules",
            ProgressStage::Analyze => "Analyzing modules",
            ProgressStage::Lower => "Compiling modules",
            ProgressStage::Verify => "Preparing executable code",
        };
        self.progress.update(label, event.completed, event.total);
    }

    fn load(&mut self, preview: Option<&commands::Preview>) -> Result<Loaded, Exit> {
        self.progress.phase("Reading project");
        let mut report = |event| self.update(event);
        let project = match preview {
            Some(args) => {
                project::load_preview_with_progress(&args.project, &args.entry, &mut report)
            }
            None => project::load_with_progress(Path::new("."), &mut report),
        };
        match project {
            Ok(loaded) => {
                self.progress.phase("Compiling source");
                Ok(loaded)
            }
            Err(error) => {
                self.progress.stop();
                Err(Exit::Reported(load_error(self.json, error)?))
            }
        }
    }

    fn compile(
        &mut self,
        preview: Option<&commands::Preview>,
        target: &ResourceTarget,
    ) -> Result<(Loaded, Checked), Exit> {
        let loaded = self.load(preview)?;
        let compilation = loaded.check_with_progress(target, &mut |event| self.update(event));
        let checked = self.source_result(&loaded, compilation)?;
        Ok((loaded, checked))
    }

    fn check(&mut self, args: commands::Check) -> Result<(), Exit> {
        let loaded = self.load(Some(&args.preview))?;
        let compilation = loaded
            .check_resource_literals_with_progress(&args.resource_target, &mut |event| {
                self.update(event)
            });
        let (checked, warnings) = self.source_result(&loaded, compilation)?;
        distribution::check_config(&loaded.project_root)
            .map_err(|error| self.failed(1, "distribution", None, error))?;
        self.progress.phase("Checking translations");
        reel_cli::localization::check_project(&loaded.project_root, &checked.catalogs)
            .map_err(|error| self.failed(1, "localization", Some(SOURCE), error))?;
        self.progress.finish("Checked");
        let diagnostics = if self.json {
            diagnostic_data(loaded.sources(), &warnings, None)
        } else {
            print_diagnostics(loaded.sources(), &warnings, None)?;
            Vec::new()
        };
        compilation_report(&checked, None, None, self.json, &loaded.entry, &diagnostics)?;
        Ok(())
    }

    fn build(&mut self, args: commands::Build) -> Result<(), Exit> {
        let (loaded, checked) = self.compile(None, &args.resource_target)?;
        self.progress.phase("Building ASB");
        let profile = args.settings.profile();
        let code = self.source_result(
            &loaded,
            reel_cli::prepare_build(&checked, Some(&loaded.entry), profile),
        )?;
        let implicit = args.output.is_none();
        let output = args.output.unwrap_or_else(|| {
            loaded
                .project_root
                .join(format!("build/{}/game.asb", profile.name()))
        });
        let directory = archive_directory(&output, implicit)
            .map_err(|error| self.failed(2, "output", output.to_str(), error))?;

        self.progress.phase("Packing translations");
        let catalogs = reel_cli::localization::prepare_project(
            &loaded.project_root,
            &checked.catalogs,
            &directory,
        )
        .map_err(|error| self.failed(1, "localization", Some(SOURCE), error))?;
        self.progress.phase("Preparing effect shaders");
        let manifest = reel_cli::prepare_effects::prepare(
            &loaded.project_root,
            &checked.effects,
            reel_cli::prepare_effects::Target::for_export(args.resource_target.as_str()),
        )
        .and_then(|effects| reel_cli::prepare_effects::archive(&effects, &directory))
        .and_then(|effects| distribution::build_manifest(&catalogs, effects.as_deref()))
        .map_err(|error| self.failed(1, "effects", Some(SOURCE), error))?;
        let artifact = self.source_result(&loaded, code.finish(manifest.as_ref()))?;

        self.progress.phase("Writing build");
        let published = reel_cli::output::write(
            &output,
            &loaded.input,
            &artifact.bytes,
            implicit || args.settings.overwrite,
        )
        .map_err(|error| self.failed(2, "output", output.to_str(), error))?;
        self.progress.finish("Built");
        compilation_report(
            &checked,
            Some((&artifact, &output)),
            published.cleanup_warning.as_deref(),
            self.json,
            &loaded.entry,
            &[],
        )?;
        Ok(())
    }

    fn export(&mut self, args: commands::Export) -> Result<(), Exit> {
        let runtime = args
            .resolve_runtime()
            .map_err(|error| self.failed(1, "export", None, error))?;
        let (loaded, checked) = self.compile(None, &args.resource_target)?;
        self.progress.phase("Preparing export");
        let profile = args.settings.profile();
        self.progress.phase("Building ASB");
        let artifact = self.source_result(
            &loaded,
            reel_cli::build_export(&checked, &loaded.entry, profile),
        )?;
        let mut resources = args.resources;
        if resources.is_empty() && args.text.is_empty() && loaded.assets().is_dir() {
            resources.push(Mount {
                prefix: ".".into(),
                directory: loaded.assets(),
            });
        }
        let options = ExportOptions {
            output: args.output,
            overwrite: args.settings.overwrite,
            resources,
            text: args.text,
            resource_target: args.resource_target,
            pack_bytes: args
                .pack_bytes
                .unwrap_or(std::num::NonZeroU64::new(2 << 30).unwrap()),
            runtime,
        };
        self.progress.phase("Packing resources");
        let (output, result) =
            distribution::export(&loaded, &artifact, &options).map_err(|error| {
                let path = options.base_directory(&loaded.project_root, profile);
                self.failed(1, "export", path.to_str(), error)
            })?;
        self.progress.finish("Exported");
        export_report(self.json, &output, &artifact, result)?;
        Ok(())
    }

    fn dev(&mut self, args: commands::Dev) -> Result<(), Exit> {
        self.progress.phase("Checking development cache");
        let target = &args.playback.resource_target;
        let cache = reel_cli::development::Cache::probe(
            &args.preview.project,
            target.as_str(),
            &args.preview.entry,
        )
        .ok();
        if let Some(cache) = &cache
            && let Some(story) = cache.read()
        {
            return self.launch(
                story,
                cache.project_root(),
                args.playback,
                "Using cached code; starting game",
            );
        }

        let (loaded, checked) = self.compile(Some(&args.preview), target)?;
        self.progress.phase("Saving development cache");
        let cached = cache.map(|cache| cache.store(&checked));
        let story = self.source_result(&loaded, reel_cli::into_story(checked, &loaded.entry))?;
        if let Some(Err(error)) = cached {
            self.progress.stop();
            writeln!(io::stderr().lock(), "warning: compilation cache: {error}")?;
        }
        // Release source text and discovery data before entering the game loop.
        let root = loaded.project_root.clone();
        drop(loaded);
        self.launch(story, &root, args.playback, "Starting game")
    }

    fn launch(
        &mut self,
        story: reel_engine::aside::source::CompiledStory,
        project: &Path,
        playback: commands::Playback,
        status: &str,
    ) -> Result<(), Exit> {
        self.progress.phase("Preparing resources");
        let files = reel_cli::playback::prepare_story_assets(
            project,
            playback.assets,
            &playback.resource_target,
            &story.effects,
        )
        .map_err(|error| self.failed(1, "resources", None, error))?;
        let game = reel_player::distribution::FileStory {
            story,
            files,
            options: reel_player::player::PlayerOptions {
                save_directory: playback.save_directory,
                ..Default::default()
            },
        };
        self.progress.finish(status);
        reel_cli::playback::launch(game)
            .map_err(|message| self.failed(1, "player", Some(SOURCE), message))
    }
}

fn archive_directory(output: &Path, implicit: bool) -> io::Result<PathBuf> {
    let parent = output
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if implicit {
        std::fs::create_dir_all(parent)?;
    }
    let directory = parent.canonicalize()?;
    if !directory.is_dir() {
        return Err(io::Error::other("output parent must be a directory"));
    }
    Ok(directory)
}

fn load_error(json_format: bool, error: project::LoadError) -> io::Result<u8> {
    if !error.sources.is_empty() {
        source_error(json_format, &error.sources, error.failure)?;
        return Ok(1);
    }
    if let Some(input) = error.input_error {
        if json_format {
            report_json(
                &json!({"schema_version": 1, "status": "error", "source": SOURCE, "stage": "input", "executed": false,
                "diagnostics": [{"code": input.code, "severity": "error", "message": input.message,
                "range": input.byte_range.map(|range| json!({"byte_start": range.start, "byte_end": range.end, "start": null, "end": null}))}]}),
            )?;
        } else {
            failure(false, "input", Some(SOURCE), &input.message)?;
        }
        return Ok(input.exit_code);
    }
    failure(
        json_format,
        error.failure.stage,
        Some(SOURCE),
        &error.failure.diagnostics[0].diagnostic.message,
    )?;
    Ok(2)
}

fn compilation_report(
    checked: &reel_cli::Checked,
    built: Option<(&reel_cli::Artifact, &Path)>,
    cleanup_warning: Option<&str>,
    json_format: bool,
    entry: &str,
    diagnostics: &[Value],
) -> io::Result<()> {
    if json_format {
        report_json(
            &json!({"schema_version": 1, "status": if built.is_some() { "built" } else { "verified" }, "source": SOURCE,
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
        writeln!(io::stdout().lock(), "{SOURCE}: check passed ({entry})")?;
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
    Ok(())
}

fn export_report(
    json_format: bool,
    output: &Path,
    artifact: &reel_cli::PreparedCode<'_>,
    result: Exported,
) -> io::Result<()> {
    if json_format {
        report_json(
            &json!({"status":"exported", "profile":artifact.profile.name(), "output":output,
            "resources":result.files,"payload_bytes":result.bytes,
            "text_pool_bytes":artifact.text_pool.as_ref().map_or(0, |pool| pool.as_bytes().len())}),
        )?;
    } else {
        writeln!(
            io::stdout().lock(),
            "Exported {} ({}, {} resources, {} payload bytes)",
            output_label(output),
            artifact.profile.name(),
            result.files,
            result.bytes
        )?;
        match result.kind {
            ExportKind::Website => writeln!(
                io::stdout().lock(),
                "Preview locally with reel serve \"{}\"",
                output_label(output)
            )?,
            ExportKind::AndroidBundle => writeln!(
                io::stdout().lock(),
                "Sign {ANDROID_BUNDLE} with jarsigner before uploading it to Google Play."
            )?,
            ExportKind::AndroidApk {
                external_data: true,
            } => writeln!(
                io::stdout().lock(),
                "Distribute the signed APK with the data folder. Select that folder on first launch."
            )?,
            ExportKind::Directory
            | ExportKind::VitaVpk
            | ExportKind::AndroidApk {
                external_data: false,
            } => {}
        }
    }
    Ok(())
}

fn source_error(
    json_format: bool,
    sources: &[SourceModule],
    failed: reel_cli::Failure,
) -> io::Result<()> {
    if json_format {
        let diagnostics = diagnostic_data(sources, &failed.diagnostics, failed.code.as_deref());
        report_json(
            &json!({"schema_version": 1, "status": "error", "source": SOURCE, "limits": package_limits_json(),
                    "stage": failed.stage, "executed": false, "diagnostics": diagnostics}),
        )?;
    } else {
        print_diagnostics(sources, &failed.diagnostics, failed.code.as_deref())?;
    }
    Ok(())
}

fn diagnostic_data(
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
                    input.source_path.as_deref().unwrap_or(SOURCE),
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

pub(super) fn print_diagnostics(
    sources: &[SourceModule],
    diagnostics: &[reel_cli::ReportedDiagnostic],
    code: Option<&str>,
) -> io::Result<()> {
    if diagnostics.is_empty() {
        return Ok(());
    }
    let mut files = SimpleFiles::new();
    for input in sources {
        files.add(
            input.source_path.as_deref().unwrap_or(SOURCE),
            &*input.source,
        );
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
