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
    };
    match result {
        Ok(()) => Ok(0),
        Err(Exit::Reported(code)) => Ok(code),
        Err(Exit::Write(error)) => Err(error),
    }
}

pub(super) fn extract(
    input: PathBuf,
    output: Option<PathBuf>,
    target: ResourceTarget,
) -> io::Result<u8> {
    use aside_vm::bytecode::{self as bc, Arguments, CallTarget, ConstId, Descriptor, Opcode};
    let direct = input.join("game.asb");
    let asb = if input.is_dir() { &direct } else { &input };
    let program = if asb.is_file() {
        match reel_player::distribution::load(asb, None) {
            Ok(game) => game.package.program().clone(),
            Err(e) => {
                failure(false, "tl", asb.to_str(), &e.to_string())?;
                return Ok(1);
            }
        }
    } else {
        let loaded = match project::load(&input) {
            Ok(project) => project,
            Err(e) => return load_error(false, e),
        };
        match loaded.check_with_progress(&target, &mut |_| {}) {
            Ok(checked) => checked.compilation.program,
            Err(e) => {
                source_error(false, loaded.sources(), e)?;
                return Ok(1);
            }
        }
    };
    let p = program.package();
    let write = |out: &mut dyn Write| -> io::Result<()> {
        let mut out = io::BufWriter::new(out);
        let defaults = std::collections::HashSet::<_>::from_iter(p.native_defaults());
        let mut seen = std::collections::HashSet::new();
        for i in 0..p.constants.len() {
            if !defaults.contains(&i)
                && let Some(s) = program.string_constant(ConstId(i as u32))?
                && !s.is_empty()
                && seen.insert(blake3::hash(s.as_bytes()))
            {
                serde_json::to_writer(&mut out, &[s.as_ref(), ""])?;
                writeln!(out)?;
            }
        }
        for i in 0..p.functions.len() {
            program.inspect_function(bc::FunctionId(i as u32), |code, desc| {
                let mut literals = std::collections::HashMap::new();
                for (pc, ins) in code.iter().enumerate() {
                    let [a, b, _] = ins.operands;
                    let op = bc::instruction_spec(ins.opcode).unwrap().opcode;
                    if op == Opcode::LoadConst {
                        literals.insert(a, ConstId(b));
                    }
                    if !op.is_call() {
                        continue;
                    }
                    let arguments = std::mem::take(&mut literals);
                    let Descriptor::Call(call) = &desc[b as usize] else {
                        unreachable!()
                    };
                    let CallTarget::Native(n) = call.target else {
                        continue;
                    };
                    let name = p.symbols[p.natives[n.index()].symbol.index()].as_str();
                    if !matches!(
                        name,
                        "reel::tr" | "reel::narrator" | "reel::choose" | "reel::say"
                    ) {
                        continue;
                    }
                    let key = reel_engine::localization::site(&program, i, pc, 0);
                    let hint = match call.arguments {
                        Arguments::Window(w) => arguments.get(&u32::from(w.start.0)).copied(),
                        _ => None,
                    }
                    .map(|id| program.string_constant(id))
                    .transpose()?
                    .flatten();
                    serde_json::to_writer(&mut out, &(key, "", hint.as_deref().unwrap_or(name)))?;
                    writeln!(out)?;
                }
                Ok(())
            })?;
        }
        out.flush()
    };
    let result = match &output {
        Some(path) => reel_storage::publish(path, false, |file| write(file)).map(|_| ()),
        None => write(&mut io::stdout().lock()),
    };
    match result {
        Ok(()) => Ok(0),
        Err(e) => {
            let dest = output.as_deref().and_then(Path::to_str);
            failure(false, "tl", dest, &e.to_string())?;
            Ok(2)
        }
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

    fn load(&mut self, project: Option<&commands::Project>) -> Result<Loaded, Exit> {
        self.progress.phase("Reading project");
        let mut report = |event| self.update(event);
        let project = match project {
            Some(args) => {
                project::load_entry_with_progress(&args.project, &args.entry, &mut report)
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
        project: Option<&commands::Project>,
        target: &ResourceTarget,
    ) -> Result<(Loaded, Checked), Exit> {
        let loaded = self.load(project)?;
        let compilation = loaded.check_with_progress(target, &mut |event| self.update(event));
        let checked = self.source_result(&loaded, compilation)?;
        Ok((loaded, checked))
    }

    fn check(&mut self, args: commands::Check) -> Result<(), Exit> {
        const MAX_FIX_PASSES: usize = 8;
        let mut applied_fixes = Vec::new();
        let (loaded, checked, warnings) = if args.fix {
            let mut pass = 0usize;
            loop {
                let loaded = self.load(Some(&args.project))?;
                let compilation = loaded.check_resource_literals_with_progress(
                    &args.resource_target,
                    &mut |event| self.update(event),
                );
                match compilation {
                    Ok((checked, warnings)) => {
                        if pass < MAX_FIX_PASSES {
                            let fixed = reel_cli::fix::apply_fixes(
                                &loaded.project_root,
                                loaded.sources(),
                                &warnings,
                            )
                            .map_err(|error| self.failed(2, "fix", None, error))?;
                            if !fixed.is_empty() {
                                applied_fixes.extend(fixed);
                                pass += 1;
                                continue;
                            }
                        }
                        break (loaded, checked, warnings);
                    }
                    Err(failure) => {
                        if pass < MAX_FIX_PASSES {
                            let fixed = reel_cli::fix::apply_fixes(
                                &loaded.project_root,
                                loaded.sources(),
                                &failure.diagnostics,
                            )
                            .map_err(|error| self.failed(2, "fix", None, error))?;
                            if !fixed.is_empty() {
                                applied_fixes.extend(fixed);
                                pass += 1;
                                continue;
                            }
                        }
                        self.progress.stop();
                        source_error_with_fixes(
                            self.json,
                            loaded.sources(),
                            failure,
                            Some(&applied_fixes),
                        )?;
                        return Err(Exit::Reported(1));
                    }
                }
            }
        } else {
            let loaded = self.load(Some(&args.project))?;
            let compilation = loaded.check_resource_literals_with_progress(
                &args.resource_target,
                &mut |event| self.update(event),
            );
            let (checked, warnings) = self.source_result(&loaded, compilation)?;
            (loaded, checked, warnings)
        };
        distribution::check_config(&loaded.project_root)
            .map_err(|error| self.failed(1, "distribution", None, error))?;
        self.progress.finish("Checked");
        let diagnostics = if self.json {
            diagnostic_data(loaded.sources(), &warnings, None)
        } else {
            print_diagnostics(loaded.sources(), &warnings, None)?;
            Vec::new()
        };
        compilation_report_with_fixes(
            &checked,
            None,
            None,
            self.json,
            &loaded.entry,
            &diagnostics,
            None,
            args.fix.then_some(applied_fixes.as_slice()),
        )?;
        Ok(())
    }

    fn build(&mut self, args: commands::Build) -> Result<(), Exit> {
        let (loaded, checked) = self.compile(Some(&args.project), &args.resource_target)?;
        self.progress.phase("Building ASB");
        let profile = args.settings.profile();
        let code = self.source_result(
            &loaded,
            reel_cli::prepare_build(&checked, Some(&loaded.entry), profile),
        )?;
        let implicit = args.output.is_none();
        let output = args.output.unwrap_or_else(|| {
            project::build_path(&loaded.project_root, &args.resource_target, profile)
        });
        if args.pack {
            self.progress.phase("Packing resources");
            let (artifact, packed) =
                distribution::pack_build(&loaded, code, &args.resource_target, &|done, total| {
                    self.progress.update("Packing resources", done, total)
                })
                .map_err(|e| self.failed(1, "resources", output.to_str(), e))?;
            self.progress.finish("Built");
            compilation_report(
                &checked,
                Some((&artifact, &output)),
                None,
                self.json,
                &loaded.entry,
                &[],
                Some(&packed),
            )?;
            return Ok(());
        }
        let directory = archive_directory(&output, implicit)
            .map_err(|error| self.failed(2, "output", output.to_str(), error))?;
        self.progress.phase("Preparing effect shaders");
        let manifest = distribution::build_manifest(
            &loaded.project_root,
            &args.resource_target,
            &code,
            &directory,
            implicit.then_some(output.as_path()),
        )
        .map_err(|error| self.failed(1, "build", Some(SOURCE), error))?;
        let artifact = self.source_result(&loaded, code.finish(Some(&manifest)))?;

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
            None,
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
        if resources.is_empty() && args.text.is_empty() {
            resources = Mount::project(&loaded);
        }
        let options = ExportOptions {
            progress: &|done, total| self.progress.update("Packing resources", done, total),
            output: args.output,
            overwrite: args.settings.overwrite,
            resources,
            text: args.text,
            resource_target: args.resource_target,
            runtime,
        };
        self.progress.phase("Packing resources");
        let (output, result) = match distribution::export(&loaded, &artifact, &options) {
            Ok(exported) => exported,
            Err(error) => {
                let path = options.base_directory(&loaded.project_root, profile);
                return Err(self.failed(1, "export", path.to_str(), error));
            }
        };
        self.progress.finish("Exported");
        export_report(self.json, &output, &artifact, result)?;
        Ok(())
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

pub(super) fn load_error(json_format: bool, error: project::LoadError) -> io::Result<u8> {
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
    packed: Option<&Exported>,
) -> io::Result<()> {
    compilation_report_with_fixes(
        checked,
        built,
        cleanup_warning,
        json_format,
        entry,
        diagnostics,
        packed,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn compilation_report_with_fixes(
    checked: &reel_cli::Checked,
    built: Option<(&reel_cli::Artifact, &Path)>,
    cleanup_warning: Option<&str>,
    json_format: bool,
    entry: &str,
    diagnostics: &[Value],
    packed: Option<&Exported>,
    applied_fixes: Option<&[reel_cli::fix::AppliedFix]>,
) -> io::Result<()> {
    if json_format {
        let mut payload = json!({"schema_version": 1, "status": if built.is_some() { "built" } else { "verified" }, "source": SOURCE,
            "scope": if built.is_some() { "static-compilation-asb" } else { "static-compilation" },
            "executed": false, "runtime_admitted": false, "release_package": false, "diagnostics": diagnostics,
            "encoded_bytes": built.map_or(checked.compilation.program.stats().encoded_bytes, |(a, _)| a.bytecode_bytes),
            "entry": {"kind": "project-initializer", "function_id": checked.compilation.initializer.0},
            "story_entry": entry,
            "resources": packed.map(|p| p.files), "reused": packed.map(|p| p.reused),
            "modules": checked.compilation.modules.iter().map(|m| json!({"module": m.metadata.canonical_path, "source_version": m.metadata.source_version})).collect::<Vec<_>>(),
            "limits": package_limits_json(),
            "artifact": built.map(|(a, output)| json!({"path": output.to_str(), "format": "ASB", "major": reel_package::VERSION, "minor": 0,
                "bytes": a.bytes.len(), "blake3": a.blake3, "game_entry": a.game_entry, "module_only": a.game_entry.is_none(),
                "profile": a.profile.name(), "source_included": a.profile == BuildProfile::Debug,
                "atomic_visibility": true, "power_loss_durability": "not_promised", "cleanup_warning": cleanup_warning}))});
        if let Some(fixes) = applied_fixes {
            payload["fixed"] = json!(fixes.len());
            payload["applied_fixes"] = json!(
                fixes
                    .iter()
                    .map(|f| json!({
                        "source": f.source,
                        "message": f.message,
                        "replacement": f.replacement,
                    }))
                    .collect::<Vec<_>>()
            );
        }
        report_json(&payload)?;
    } else {
        if let Some(fixes) = applied_fixes
            && !fixes.is_empty()
        {
            let mut out = io::stdout().lock();
            writeln!(out, "Fixed {} issue(s):", fixes.len())?;
            for fix in fixes {
                writeln!(out, "  {}: {}", fix.source, fix.message)?;
            }
        }
        writeln!(io::stdout().lock(), "{SOURCE}: check passed ({entry})")?;
        if let Some((artifact, output)) = built {
            writeln!(
                io::stdout().lock(),
                "Built {} ({} bytes, {}). Ready to run.",
                output_label(output),
                artifact.bytes.len(),
                artifact.profile.name()
            )?;
            if let Some(packed) = packed {
                writeln!(
                    io::stdout().lock(),
                    "Packed {} resources ({} reused).",
                    packed.files,
                    packed.reused
                )?;
            }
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
    artifact: &reel_cli::PreparedCode,
    result: Exported,
) -> io::Result<()> {
    if json_format {
        report_json(
            &json!({"status":"exported", "profile":artifact.profile.name(), "output":output,
            "resources":result.files,"reused":result.reused,"payload_bytes":result.bytes,
            "text_pool_bytes":artifact.text_pool.as_ref().map_or(0, Vec::len)}),
        )?;
    } else {
        writeln!(
            io::stdout().lock(),
            "Exported {} ({}, {} resources, {} reused, {} payload bytes)",
            output_label(output),
            artifact.profile.name(),
            result.files,
            result.reused,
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

pub(super) fn source_error(
    json_format: bool,
    sources: &[SourceModule],
    failed: reel_cli::Failure,
) -> io::Result<()> {
    source_error_with_fixes(json_format, sources, failed, None)
}

fn source_error_with_fixes(
    json_format: bool,
    sources: &[SourceModule],
    failed: reel_cli::Failure,
    applied_fixes: Option<&[reel_cli::fix::AppliedFix]>,
) -> io::Result<()> {
    if json_format {
        let diagnostics = diagnostic_data(sources, &failed.diagnostics, failed.code.as_deref());
        let mut payload = json!({"schema_version": 1, "status": "error", "source": SOURCE, "limits": package_limits_json(),
                "stage": failed.stage, "executed": false, "diagnostics": diagnostics});
        if let Some(fixes) = applied_fixes {
            payload["fixed"] = json!(fixes.len());
            payload["applied_fixes"] = json!(
                fixes
                    .iter()
                    .map(|f| json!({
                        "source": f.source,
                        "message": f.message,
                        "replacement": f.replacement,
                    }))
                    .collect::<Vec<_>>()
            );
        }
        report_json(&payload)?;
    } else {
        if let Some(fixes) = applied_fixes
            && !fixes.is_empty()
        {
            let mut err = io::stderr().lock();
            writeln!(err, "Fixed {} issue(s), remaining errors:", fixes.len())?;
            for fix in fixes {
                writeln!(err, "  {}: {}", fix.source, fix.message)?;
            }
        }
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
