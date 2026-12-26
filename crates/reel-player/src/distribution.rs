//! Runtime ASB loading and relocatable resource resolution, shared by platform hosts.
//! Author project discovery and source compilation belong to the CLI.
use crate::{
    assets::{ArchiveOverlay, Archives, AssetOptions, Assets, SelectedFiles, file::File},
    player::PlayerOptions,
};
use aside_vm::bytecode::{self as bc, TextPool};
use reel_engine::aside::source::{CompiledStory, EffectProducts, EncodedEffectBinding};
use reel_package::{
    archive::{ArchiveIndex, ArchiveKind, EntryStorage},
    distribution::{Distribution, LooseResources, TEXT_POOL_ENTRY},
    resource_target::{ResourceDirectory, ResourceTarget},
};
use std::{
    sync::{Arc, Mutex},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

/// Decode and verify an ASB with embedded text and require its declared game entry.
/// Use [`load`] for distributions whose text pool resides in an adjacent archive.
pub fn decode_story(bytes: &[u8]) -> Result<CompiledStory, reel_package::Error> {
    story_from_package(reel_package::decode(
        bytes,
        reel_package::Limits::default(),
    )?)
}
/// Transfer a verified package and its declared initializer and game entry into
/// the story admitted by [`crate::session::Game::from_compiled`].
/// Runtime native admission remains the driver's responsibility.
pub fn story_from_package(
    package: reel_package::CodePackage,
) -> Result<CompiledStory, reel_package::Error> {
    let (program, metadata, products) = package.into_parts();
    let bindings = products
        .bindings
        .into_iter()
        .map(|binding| EncodedEffectBinding {
            function: bc::FunctionId(binding.function),
            definition_index: binding.definition,
            mask_key: match binding.kind {
                reel_package::EffectBindingKind::Function => None,
                reel_package::EffectBindingKind::MaskTemplate { key } => Some(key),
            },
        });
    let effects = EffectProducts::decode(
        &program,
        products
            .definitions
            .into_iter()
            .map(|definition| definition.bytes),
        bindings,
        Default::default(),
    )
    .map_err(|error| reel_package::Error {
        kind: reel_package::ErrorKind::Metadata,
        detail: error.to_string(),
    })?;
    let entry = metadata.game_entry.ok_or_else(|| reel_package::Error {
        kind: reel_package::ErrorKind::Metadata,
        detail: "code package has no game entry".into(),
    })?;
    Ok(CompiledStory {
        program,
        initializer: bc::FunctionId(metadata.initializer),
        entry: bc::FunctionId(entry),
        effects: std::sync::Arc::new(effects),
    })
}

/// Read the embedded distribution index without decoding the program.
/// ASBs without an index return an error.
pub fn read_manifest(path: &Path) -> io::Result<Distribution> {
    reel_package::read_distribution(&mut File::open(path)?, Default::default())?
        .ok_or_else(|| io::Error::other("ASB has no embedded distribution"))
}

/// Verified code, bound original text and resolved asset locations for one ASB.
/// Archives retain resource payloads for on-demand reads.
pub struct LoadedDistribution {
    /// Code and entry metadata, with the external text pool bound when required.
    pub package: reel_package::CodePackage,
    /// Canonical directory containing the ASB.
    pub root: PathBuf,
    /// Text archive followed by resource volumes, in declared lookup order.
    pub packages: Vec<PathBuf>,
    archives: Archives,
    /// Optional loose-resource directory; `None` keeps archive-only resolution.
    pub loose: Option<PathBuf>,
    table_root: PathBuf,
    base_volumes: usize,
}

/// A compiled story and the file selection consumed by its native launch.
pub struct FileStory {
    /// Verified program, game entry and prepared effect definitions.
    pub story: CompiledStory,
    /// File resolution and asset budgets for this mount.
    pub files: FileAssets,
    /// Runtime and host settings retained independently of the file selection.
    pub options: PlayerOptions,
}

/// Inputs for one file-backed asset service.
#[derive(Debug)]
pub struct FileAssets {
    /// Resource budgets independent of file selection.
    pub options: AssetOptions,
    /// The complete lookup policy transferred to the service.
    pub source: FileSource,
}

/// The resource search order for a single launch.
#[derive(Debug)]
pub enum FileSource {
    /// Prepared files first, then the target-specific directory and its base.
    Directory {
        /// Source directory with its selected target variant.
        directory: ResourceDirectory,
        /// Logical paths supplied by the authoring tools. May be empty.
        prepared: SelectedFiles,
    },
    /// An optional directory or file selection first, then the packaged entries.
    Archives {
        /// ASB directory used to identify default saves, independent of overrides.
        root: PathBuf,
        /// Text archive followed by resource volumes. Later archives take precedence.
        archives: Archives,
        /// How development resources take precedence over archive entries.
        overlay: ArchiveOverlay,
    },
}

impl FileAssets {
    /// Directory that identifies this game's saves when the host has no override.
    pub fn save_identity(&self) -> &Path {
        match &self.source {
            FileSource::Directory { directory, .. } => directory.root(),
            FileSource::Archives { root, .. } => root,
        }
    }

    /// Transfer this selection into a shared asset service for one launch.
    pub fn open(self) -> Result<Assets, reel_core::io::IoError> {
        match self.source {
            FileSource::Directory {
                directory,
                prepared,
            } => Ok(Assets::directory_with_prepared(
                self.options,
                directory,
                prepared,
            )),
            FileSource::Archives {
                archives, overlay, ..
            } => Assets::packaged(self.options, archives, overlay),
        }
    }
}

impl LoadedDistribution {
    /// Already mounted indexes in manifest order, shared with subsequent playback.
    pub fn indexes(&self) -> &[ArchiveIndex] {
        &self.archives.volumes
    }

    /// Prepare a file-backed launch. A supplied selection replaces loose lookup,
    /// including when the selection is empty. Archives remain available in both modes.
    pub fn into_file_story(
        self,
        target: ResourceTarget,
        prepared: Option<SelectedFiles>,
    ) -> io::Result<FileStory> {
        let options = project_options(
            &self.table_root,
            self.loose.as_deref().map(|root| (root, &target)),
            Some((&self.archives, self.base_volumes)),
        )?;
        let overlay = match (prepared, self.loose) {
            (Some(files), _) => ArchiveOverlay::Prepared(files),
            (None, Some(root)) => ArchiveOverlay::Loose(target.directory(root)),
            (None, None) => ArchiveOverlay::None,
        };
        Ok(FileStory {
            story: story_from_package(self.package).map_err(io::Error::other)?,
            files: FileAssets {
                options: AssetOptions::default(),
                source: FileSource::Archives {
                    root: self.root,
                    archives: self.archives,
                    overlay,
                },
            },
            options,
        })
    }
}

/// Resource locations resolved once for either an ASB launch or editable export.
pub struct ResourceContext {
    /// Text archive followed by resource volumes, resolved against the ASB root.
    pub packages: Vec<PathBuf>,
    /// Optional loose-resource directory selected by the manifest.
    pub loose: Option<PathBuf>,
}

/// Interpret a distribution's package and loose-asset rules without decoding code.
/// The manifest must already have passed [`Distribution::validate`].
/// `project_resources` is an optional resource directory resolved by the embedding
/// author tool. It affects only [`LooseResources::Project`]; without it that mode
/// uses `resources` beside the ASB. This function performs no project discovery.
pub fn resource_context(
    root: &Path,
    manifest: Distribution,
    project_resources: Option<&Path>,
) -> ResourceContext {
    let mut packages = Vec::new();
    if let Some(text) = manifest.text {
        packages.push(root.join(text));
    }
    packages.extend(manifest.resources.into_iter().map(|name| root.join(name)));
    let loose = match manifest.loose {
        Some(LooseResources::Directory(directory)) => Some(root.join(directory)),
        Some(LooseResources::Project) => {
            Some(project_resources.map_or_else(|| root.join("resources"), Path::to_path_buf))
        }
        None => None,
    };
    ResourceContext { packages, loose }
}

fn append_patches(root: &Path, packages: &mut Vec<PathBuf>) -> io::Result<()> {
    let base = packages.len();
    for directory in [root.to_owned(), root.join("patches")] {
        let entries = match std::fs::read_dir(directory) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            entries => entries?,
        };
        for entry in entries {
            let entry = entry?;
            if entry
                .file_name()
                .to_str()
                .is_some_and(|s| s.is_ascii() && s.starts_with("patch") && s.ends_with(".rpk"))
                && entry.file_type()?.is_file()
            {
                packages.push(entry.path());
            }
        }
    }
    packages[base..].sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    Ok(())
}

fn ranges(
    file: Arc<Mutex<File>>,
    start: u64,
) -> impl Fn(u64, usize) -> io::Result<Vec<u8>> + Clone {
    move |at, len| {
        let mut bytes = vec![0; len];
        let mut file = file.lock().unwrap();
        file.seek(SeekFrom::Start(start + at))?;
        file.read_exact(&mut bytes)?;
        Ok(bytes)
    }
}

/// Index native translations after selecting the resource root and target.
/// Later directories override matching archive and resource paths. Only
/// patches and loose tables beside the game can select the initial locale.
pub fn project_options(
    root: &Path,
    resources: Option<(&Path, &ResourceTarget)>,
    mount: Option<(&Archives, usize)>,
) -> io::Result<PlayerOptions> {
    use reel_engine::localization::language;
    let mut files = std::collections::BTreeMap::new();
    let base = mount.map_or(0, |(_, count)| count);
    if let Some((archives, _)) = mount {
        for (i, (vol, file)) in archives.volumes.iter().zip(&archives.files).enumerate() {
            for e in vol.entries().filter(|e| language(e.path).is_some()) {
                if !matches!(e.storage, EntryStorage::Raw) {
                    return Err(io::Error::other(format!("expected raw table {}", e.path)));
                }
                files.insert(
                    e.path.to_owned(),
                    (i, i >= base, file.clone(), e.offset, e.length),
                );
            }
        }
    }
    let mut dirs = if let Some((path, target)) = resources {
        target.source_directories(path, "tl")?
    } else {
        Vec::new()
    };
    dirs.reverse();
    let resource_count = dirs.len();
    let game_tables = root.join("tl");
    if game_tables.try_exists()? {
        dirs.push(game_tables);
    }
    let first = mount.map_or(0, |(archives, _)| archives.volumes.len());
    for (i, dir) in dirs.iter().enumerate() {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path = format!("tl/{}", entry.file_name().to_string_lossy());
            if language(&path).is_some() && entry.file_type()?.is_file() {
                let file = File::open(entry.path())?;
                let len = file.metadata()?.len();
                let table = (
                    first + i,
                    i == resource_count,
                    Arc::new(Mutex::new(file)),
                    0,
                    len,
                );
                files.insert(path, table);
            }
        }
    }
    let mut files = Vec::from_iter(files);
    files.sort_by_key(|(_, (i, ..))| *i);
    let mut options = PlayerOptions::default();
    let tables = Arc::get_mut(&mut options.translations).unwrap();
    let mut extra = std::collections::BTreeSet::new();
    for (path, (_, selects_locale, file, start, len)) in &files {
        if *selects_locale {
            extra.extend(language(path));
        }
        let read = Arc::new(ranges(file.clone(), *start));
        let mut index = tables.index(path, *len, read.clone());
        const CHUNK: usize = 256 << 10;
        for at in (0..*len).step_by(CHUNK) {
            index(&read(at, (len - at).min(CHUNK as u64) as usize)?)?;
        }
    }
    if extra.len() == 1 {
        options.locale = extra.pop_first().unwrap().into();
    }
    Ok(options)
}

/// Decode and verify an ASB, bind its external original text, and resolve its
/// resource volumes. Resource payloads remain in their archives.
/// `project_resources` follows [`resource_context`]; native distribution hosts
/// can pass `None` to resolve project-mode loose files beside the ASB.
pub fn load(path: &Path, project_resources: Option<&Path>) -> io::Result<LoadedDistribution> {
    let root = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    load_from(root, path, project_resources, |path| {
        File::open(path).map_err(|error| {
            io::Error::new(error.kind(), format!("{}: {error}", path.display()))
        })
    })
}

pub(crate) fn load_from(
    root: PathBuf,
    path: &Path,
    project_resources: Option<&Path>,
    mut open: impl FnMut(&Path) -> io::Result<File>,
) -> io::Result<LoadedDistribution> {
    let mut package = reel_package::decode_reader(open(path)?, Default::default())?;
    let mut manifest = package
        .distribution()
        .cloned()
        .unwrap_or_else(|| Distribution {
            game_id: String::new(),
            volumes: Vec::new(),
            text: None,
            resources: vec![],
            loose: Some(LooseResources::Project),
            vita_script_memory_mib: None,
        });
    let ids = std::mem::take(&mut manifest.volumes);
    let has_text = manifest.text.is_some();
    let game_id = std::mem::take(&mut manifest.game_id);
    let table_root = project_resources
        .filter(|_| matches!(manifest.loose, Some(LooseResources::Project)))
        .and_then(Path::parent)
        .unwrap_or(&root)
        .to_path_buf();
    let mut context = resource_context(&root, manifest, project_resources);
    if !game_id.is_empty() {
        append_patches(&root, &mut context.packages)?;
    }
    let archives = Archives::read(
        &context.packages,
        AssetOptions::default().metadata_bytes,
        open,
    )?;
    let (base, patches) = archives.volumes.split_at(ids.len());
    if base.iter().map(|v| v.identity).ne(ids) {
        return Err(io::Error::other("archive volume does not match ASB"));
    }
    for (patch, path) in patches.iter().zip(&context.packages[base.len()..]) {
        if patch.kind() != ArchiveKind::Resources || patch.game_id.as_ref() != game_id {
            return Err(io::Error::other(format!(
                "{}: expected an RPK for game_id {game_id:?}",
                path.display()
            )));
        }
    }
    if has_text {
        package = bind_text_archive(
            package,
            &archives.volumes[0],
            ranges(archives.files[0].clone(), 0),
        )?;
    } else if package.program().package().text_pool.is_some() {
        return Err(io::Error::other("ASB requires a text package"));
    }
    let base_volumes = base.len();
    Ok(LoadedDistribution {
        package,
        root,
        archives,
        packages: context.packages,
        loose: context.loose,
        table_root,
        base_volumes,
    })
}

/// Bind a reader on the admitted raw original text archive.
pub fn bind_text_archive(
    mut package: reel_package::CodePackage,
    index: &ArchiveIndex,
    read: impl Fn(u64, usize) -> io::Result<Vec<u8>> + Send + Sync + 'static,
) -> io::Result<reel_package::CodePackage> {
    if index.kind() != ArchiveKind::Text {
        return Err(io::Error::other("text package has resource kind"));
    }
    if package.program().package().text_pool.is_some() {
        let entry = index
            .get(TEXT_POOL_ENTRY)
            .ok_or_else(|| io::Error::other("text package has no original text pool"))?;
        if !matches!(entry.storage, EntryStorage::Raw) {
            return Err(io::Error::other("expected raw text pool"));
        }
        let offset = entry.offset;
        let pool = TextPool::new(
            bc::TextPoolDescriptor {
                byte_len: u32::try_from(entry.length).map_err(io::Error::other)?,
                digest: entry.version,
            },
            move |at, len| read(offset + at, len),
        );
        package = package.bind_text_pool(pool).map_err(io::Error::other)?;
    }
    Ok(package)
}
