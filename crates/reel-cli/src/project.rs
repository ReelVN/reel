//! Discover the imported source graph of the nearest Reel project.
use super::{Checked, Failure, ReportedDiagnostic, error, read_source};
use aside_compiler::{
    DiagnosticCode, TextRange,
    semantic::{self, PreparedProjectSources, SourceModule, canonical_import},
};
use reel_package::resource_target::ResourceTarget;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io,
    path::{Path, PathBuf},
    sync::Mutex,
};

/// The default project entry, always used by build and export.
pub const ENTRY: &str = "main::main";

/// Project directory and its fixed source entry.
pub struct Location {
    pub root: PathBuf,
    pub input: PathBuf,
}

/// List every Aside file in the project's source tree in stable path order.
/// Formatting and cache invalidation include modules outside the entry's import graph.
pub fn source_files(project_root: &Path) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in walkdir::WalkDir::new(project_root.join("src")).min_depth(1) {
        let entry = entry?;
        if entry.file_type().is_dir() {
            continue;
        }
        if !entry.file_type().is_file() {
            return Err(io::Error::other(format!(
                "expected a regular source file or directory: {}",
                entry.path().display()
            )));
        }
        if entry.path().extension().is_some_and(|ext| ext == "aside") {
            files.push(entry.into_path());
        }
    }
    files.sort_unstable();
    Ok(files)
}

/// Find `src/main.aside` in this directory or an ancestor, without scanning trees.
pub fn locate(directory: &Path) -> io::Result<Location> {
    locate_with(&canonical_directory(directory)?, &Path::is_file)
}

/// Query project membership for compiled artifacts that may live without source.
pub fn find(directory: &Path) -> io::Result<Option<Location>> {
    Ok(find_with(&canonical_directory(directory)?, &Path::is_file))
}

/// Find the entry using the supplied directory spelling, as used by editor buffers.
pub fn locate_with(directory: &Path, exists: &dyn Fn(&Path) -> bool) -> io::Result<Location> {
    find_with(directory, exists).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "Reel project not found: expected src/main.aside here or in a parent directory. To start a project, run 'reel init'.",
        )
    })
}

fn canonical_directory(directory: &Path) -> io::Result<PathBuf> {
    let directory = directory.canonicalize()?;
    if !directory.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            "project discovery requires a directory",
        ));
    }
    Ok(directory)
}

fn find_with(directory: &Path, exists: &dyn Fn(&Path) -> bool) -> Option<Location> {
    directory
        .ancestors()
        .find(|root| exists(&root.join("src/main.aside")))
        .map(|root| Location {
            root: root.to_path_buf(),
            input: root.join("src/main.aside"),
        })
}

pub struct Loaded {
    /// Entry selected when discovering this source graph.
    pub entry: String,
    /// Source module root, independent of the project's resource/build directory.
    pub root: PathBuf,
    /// Canonical project directory for default outputs and loose resources.
    pub project_root: PathBuf,
    pub input: PathBuf,
    sources: Vec<SourceModule>,
    prepared: Mutex<Option<PreparedProjectSources>>,
    pub files: Vec<PathBuf>,
    pub aliases: BTreeMap<String, String>,
}
pub struct LoadError {
    pub failure: Failure,
    pub sources: Vec<SourceModule>,
    pub input_error: Option<Box<super::InputError>>,
}
fn failure(
    stage: &'static str,
    path: &str,
    range: TextRange,
    message: String,
    sources: Vec<SourceModule>,
) -> LoadError {
    let mut failure = error(stage, DiagnosticCode::ModuleResolution, range, message);
    failure.diagnostics[0].source = Some(path.into());
    LoadError {
        failure,
        sources,
        input_error: None,
    }
}
fn module_file(module: &str, root: &Path, input: &Path) -> Option<PathBuf> {
    match module {
        "main" => Some(input.to_path_buf()),
        "game" => Some(root.join("mod.aside")),
        _ => {
            let mut file = root.to_path_buf();
            for part in module.strip_prefix("game::")?.split("::") {
                file.push(part);
            }
            file.set_extension("aside");
            Some(file)
        }
    }
}

impl Loaded {
    /// Source files admitted during discovery, in discovery order.
    pub fn sources(&self) -> &[SourceModule] {
        &self.sources
    }

    /// Project resources retain their logical path relative to `resources/`.
    pub fn assets(&self) -> PathBuf {
        self.project_root.join("resources")
    }
    /// Compile the loaded modules and validate the selected entry.
    pub fn check(&self) -> Result<Checked, Failure> {
        self.check_with_progress(&ResourceTarget::default(), &mut |_| {})
    }
    /// Compile the loaded graph while reporting its real stage/module boundaries.
    pub fn check_with_progress(
        &self,
        target: &ResourceTarget,
        progress: &mut dyn FnMut(aside_compiler::Progress),
    ) -> Result<Checked, Failure> {
        self.check_preview_with_progress(target, &self.entry, progress)
    }

    /// Compile the preview's source graph and require its selected entry.
    pub fn check_preview_with_progress(
        &self,
        target: &ResourceTarget,
        entry: &str,
        progress: &mut dyn FnMut(aside_compiler::Progress),
    ) -> Result<Checked, Failure> {
        self.check_with_module_check(target, entry, progress, &mut |_, _| {})
    }

    /// Check literal asset paths against the same source overlays as development playback.
    pub fn check_resource_literals_with_progress(
        &self,
        target: &ResourceTarget,
        progress: &mut dyn FnMut(aside_compiler::Progress),
    ) -> Result<(Checked, Vec<crate::ReportedDiagnostic>), Failure> {
        let resources = target.clone().directory(self.assets());
        let mut checked_paths = std::collections::HashMap::new();
        let mut warnings = Vec::new();
        let checked = self.check_with_module_check(
            target,
            &self.entry,
            progress,
            &mut |module, selected| {
                for diagnostic in crate::resource_files::literal_warnings(
                    module,
                    selected,
                    target,
                    &resources,
                    &mut checked_paths,
                ) {
                    warnings.push(crate::ReportedDiagnostic {
                        source: Some(module.source_path().into()),
                        diagnostic,
                    });
                }
            },
        )?;
        Ok((checked, warnings))
    }

    fn check_with_module_check(
        &self,
        target: &ResourceTarget,
        entry: &str,
        progress: &mut dyn FnMut(aside_compiler::Progress),
        check: &mut dyn FnMut(
            aside_compiler::editor::EditorModule<'_>,
            &aside_compiler::lowering::BranchSelection,
        ),
    ) -> Result<Checked, Failure> {
        let prepared = self.prepared.lock().unwrap().take();
        let checked = super::check_sources_with_module_check(
            &self.sources,
            prepared,
            &self.aliases,
            target.as_str(),
            progress,
            check,
        )?;
        super::artifact::select_entry(&checked, Some(entry))?;
        Ok(checked)
    }
}
pub fn load(input: &Path) -> Result<Loaded, LoadError> {
    load_with_progress(input, &mut |_| {})
}

/// Run the same pipeline while reporting completed stages and modules.
pub fn load_with_progress(
    input: &Path,
    progress: &mut dyn FnMut(aside_compiler::Progress),
) -> Result<Loaded, LoadError> {
    load_preview_with_progress(input, ENTRY, progress)
}

/// Load the project and the selected development entry's module and imports.
pub fn load_preview_with_progress(
    input: &Path,
    entry: &str,
    progress: &mut dyn FnMut(aside_compiler::Progress),
) -> Result<Loaded, LoadError> {
    progress(aside_compiler::Progress {
        stage: aside_compiler::ProgressStage::Discover,
        completed: 0,
        total: 0,
    });
    let location = locate(input).map_err(|error| {
        let mut result = failure(
            "input",
            &input.to_string_lossy(),
            TextRange::empty(0.into()),
            error.to_string(),
            vec![],
        );
        result.input_error = Some(Box::new(super::InputError {
            code: "REEL-INPUT-IO",
            message: format!("cannot locate source: {error}"),
            byte_range: None,
            exit_code: 2,
        }));
        result
    })?;
    let input = location.input;
    let text = read_source(&input).map_err(|error| {
        let mut result = failure(
            "input",
            &input.to_string_lossy(),
            TextRange::empty(0.into()),
            error.message.clone(),
            vec![],
        );
        result.input_error = Some(Box::new(error));
        result
    })?;
    let source: SourceModule = SourceModule {
        canonical_path: "main".into(),
        source_path: Some("src/main.aside".into()),
        version: "1".into(),
        source: text.into(),
    };
    let root = location.root.join("src");
    let mut aliases = BTreeMap::from([("game::main".into(), "main".into())]);
    let mut first = Some(source);
    let mut scheduled = BTreeSet::from(["main".to_owned()]);
    let mut pending = VecDeque::from([(
        "main".to_owned(),
        input.clone(),
        None::<(String, TextRange)>,
    )]);
    if let Some((module, _)) = super::artifact::entry_parts(entry)
        && !matches!(module, "main" | "game::main")
    {
        let name = if module == "game" || module.starts_with("game::") {
            module.to_owned()
        } else {
            format!("game::{module}")
        };
        if let Some(file) = module_file(&name, &root, &input).filter(|file| file.is_file()) {
            scheduled.insert(name.clone());
            pending.push_back((name, file, None));
        }
    }
    let mut sources = Vec::new();
    let limits = semantic::AnalysisLimits::default();
    let mut prepared = PreparedProjectSources::new(limits);
    let mut files = Vec::new();
    let mut loaded = BTreeMap::<PathBuf, String>::new();
    let mut total_bytes = 0usize;
    while let Some((name, file, origin)) = pending.pop_front() {
        let (origin_path, span) =
            origin.unwrap_or_else(|| (input.to_string_lossy().into(), TextRange::empty(0.into())));
        let physical = file.canonicalize().map_err(|e| {
            failure(
                "input",
                &origin_path,
                span,
                format!("module {name}: {e}"),
                sources.clone(),
            )
        })?;
        if let Some(target) = loaded.get(&physical) {
            // The short and qualified spellings must reach the first physical
            // source directly. Never require a second pass over project aliases.
            if let Some(short) = name.strip_prefix("game::")
                && !matches!(
                    short.split("::").next(),
                    Some("main" | "game" | "reel" | "std")
                )
            {
                aliases.insert(short.into(), target.clone());
            }
            aliases.insert(name, target.clone());
            continue;
        }
        let source = if name == "main" {
            first.take().expect("entry loaded once")
        } else {
            let source = read_source(&file).map_err(|e| {
                failure(
                    "input",
                    &origin_path,
                    span,
                    format!("module {name}: {}", e.message),
                    sources.clone(),
                )
            })?;
            let label = file
                .strip_prefix(&location.root)
                .expect("project source")
                .to_string_lossy()
                .replace('\\', "/");
            SourceModule {
                canonical_path: name.clone(),
                source_path: Some(label),
                version: "1".into(),
                source: source.into(),
            }
        };
        total_bytes += source.source.len();
        if total_bytes > limits.max_total_source_bytes {
            return Err(failure(
                "input",
                &origin_path,
                span,
                "project source byte budget exceeded".into(),
                sources,
            ));
        }
        let discovery = prepared
            .push(&source)
            .map_err(|e| failure("parse", &origin_path, span, e.to_string(), sources.clone()))?;
        let label = source.source_path.clone().unwrap();
        loaded.insert(physical, name);
        sources.push(source);
        files.push(file);
        progress(aside_compiler::Progress {
            stage: aside_compiler::ProgressStage::Discover,
            completed: sources.len(),
            total: 0,
        });
        if !discovery.diagnostics.is_empty() {
            return Err(LoadError {
                failure: Failure {
                    stage: "parse",
                    code: None,
                    diagnostics: discovery
                        .diagnostics
                        .into_iter()
                        .map(|diagnostic| ReportedDiagnostic {
                            source: Some(label.clone()),
                            diagnostic,
                        })
                        .collect(),
                },
                sources,
                input_error: None,
            });
        }
        for (request, span) in discovery.requests {
            let Some(first) = request.path.first() else {
                continue;
            };
            if matches!(first.as_str(), "reel" | "std") {
                continue;
            }
            if !matches!(first.as_str(), "main" | "game") {
                aliases
                    .entry(first.clone())
                    .or_insert_with(|| format!("game::{first}"));
            }
            let request = canonical_import(&request, &aliases);
            let mut found = false;
            for candidate in request.module_candidates() {
                if scheduled.contains(candidate) {
                    found = true;
                } else if let Some(file) =
                    module_file(candidate, &root, &input).filter(|file| file.is_file())
                {
                    scheduled.insert(candidate.to_owned());
                    pending.push_back((candidate.to_owned(), file, Some((label.clone(), span))));
                    found = true;
                }
            }
            if !found {
                return Err(failure(
                    "resolve",
                    &label,
                    span,
                    format!("source module {} was not found", request.spelling),
                    sources,
                ));
            }
        }
    }
    progress(aside_compiler::Progress {
        stage: aside_compiler::ProgressStage::Discover,
        completed: sources.len(),
        total: sources.len(),
    });
    Ok(Loaded {
        entry: entry.to_owned(),
        root,
        project_root: location.root,
        input,
        sources,
        prepared: Mutex::new(Some(prepared)),
        files,
        aliases,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn loaded_projects_can_be_shared_with_check_workers() {
        fn send_sync<T: Send + Sync>() {}
        send_sync::<super::Loaded>();
    }
}
