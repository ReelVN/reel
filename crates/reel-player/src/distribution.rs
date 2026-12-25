//! Runtime ASB loading and relocatable resource resolution, shared by platform hosts.
//! Author project discovery and source compilation belong to the CLI.
use crate::{
    assets::{ArchiveOverlay, Archives, AssetOptions, Assets, file::File},
    player::PlayerOptions,
};
use aside_vm::bytecode::{self as bc, TextPool};
use reel_engine::aside::source::{CompiledStory, EffectProducts, EncodedEffectBinding};
use reel_package::{
    archive::{ArchiveIndex, ArchiveKind, EntryStorage, ReadScratch},
    distribution::{Distribution, LooseResources, TEXT_POOL_ENTRY},
    resource_target::{ResourceDirectory, ResourceTarget},
};
use std::{
    collections::BTreeMap,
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
        initializer: bc::FunctionId(metadata.initializer.function_id),
        entry: bc::FunctionId(entry.function_id),
        catalogs: Default::default(),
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
/// Archives retain catalog and resource payloads for on-demand asset reads.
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
    /// Canonical language tags mapped to logical text-archive entries.
    pub catalogs: BTreeMap<String, String>,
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
        prepared: BTreeMap<String, PathBuf>,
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
        prepared: Option<BTreeMap<String, PathBuf>>,
    ) -> Result<FileStory, reel_package::Error> {
        let overlay = match (prepared, self.loose) {
            (Some(files), _) => ArchiveOverlay::Prepared(files),
            (None, Some(root)) => ArchiveOverlay::Loose(target.directory(root)),
            (None, None) => ArchiveOverlay::None,
        };
        Ok(FileStory {
            story: story_from_package(self.package)?,
            files: FileAssets {
                options: AssetOptions::default(),
                source: FileSource::Archives {
                    root: self.root,
                    archives: self.archives,
                    overlay,
                },
            },
            options: PlayerOptions {
                catalogs: self.catalogs.into(),
                ..Default::default()
            },
        })
    }
}

/// Resource locations resolved once for either an ASB launch or editable export.
pub struct ResourceContext {
    /// Text archive followed by resource volumes, resolved against the ASB root.
    pub packages: Vec<PathBuf>,
    /// Optional loose-resource directory selected by the manifest.
    pub loose: Option<PathBuf>,
    /// Validated language index, with catalog contents left in the text archive.
    pub catalogs: BTreeMap<String, String>,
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
    ResourceContext {
        packages,
        loose,
        catalogs: manifest.catalogs,
    }
}

/// Decode and verify an ASB, bind its external original text, and resolve its
/// resource and catalog index. Resource payloads remain in their archives.
/// `project_resources` follows [`resource_context`]; native distribution hosts
/// can pass `None` to resolve project-mode loose files beside the ASB.
pub fn load(path: &Path, project_resources: Option<&Path>) -> io::Result<LoadedDistribution> {
    let root = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    load_from(root, path, project_resources, |path| File::open(path))
}

pub(crate) fn load_from(
    root: PathBuf,
    path: &Path,
    project_resources: Option<&Path>,
    mut open: impl FnMut(&Path) -> io::Result<File>,
) -> io::Result<LoadedDistribution> {
    let mut package = reel_package::decode_reader(&mut open(path)?, Default::default())?;
    let mut manifest = package
        .distribution()
        .cloned()
        .unwrap_or_else(|| Distribution {
            volumes: Vec::new(),
            text: None,
            resources: vec![],
            catalogs: BTreeMap::new(),
            loose: Some(LooseResources::Project),
            vita_script_memory_mib: None,
        });
    let ids = std::mem::take(&mut manifest.volumes);
    let has_text = manifest.text.is_some();
    let context = resource_context(&root, manifest, project_resources);
    let mut archives = Archives::read(
        &context.packages,
        AssetOptions::default().metadata_bytes,
        open,
    )?;
    if archives.volumes.iter().map(|v| v.identity).ne(ids) {
        return Err(io::Error::other("archive volume does not match ASB"));
    }
    if has_text {
        package = bind_text_archive(package, &archives.volumes[0], &mut archives.files[0])?;
    } else if package.program().package().text_pool.is_some() {
        return Err(io::Error::other("ASB requires a text package"));
    }
    Ok(LoadedDistribution {
        package,
        root,
        archives,
        packages: context.packages,
        loose: context.loose,
        catalogs: context.catalogs,
    })
}

/// Check the declared language index and bind the original text pool from a
/// native file or a downloaded RTP. Catalog payloads remain in the archive.
pub fn bind_text_archive(
    mut package: reel_package::CodePackage,
    index: &ArchiveIndex,
    file: &mut (impl Read + Seek),
) -> io::Result<reel_package::CodePackage> {
    let manifest = package
        .distribution()
        .ok_or_else(|| io::Error::other("ASB has no embedded distribution"))?;
    if index.kind() != ArchiveKind::Text {
        return Err(io::Error::other("text package has resource kind"));
    }
    for (locale, key) in &manifest.catalogs {
        if index.get(key).is_none() {
            return Err(io::Error::other(format!(
                "text archive lacks indexed catalog {locale}: {key}"
            )));
        }
    }
    if let Some(descriptor) = package.program().package().text_pool {
        let entry = index
            .get(TEXT_POOL_ENTRY)
            .ok_or_else(|| io::Error::other("text package has no original text pool"))?;
        if u64::from(descriptor.byte_len) != entry.length || descriptor.digest != entry.version {
            return Err(io::Error::other("text pool does not match ASB"));
        }
        let len = descriptor.byte_len as usize;
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(len).map_err(io::Error::other)?;
        bytes.resize(len, 0);
        match entry.storage {
            EntryStorage::Raw => {
                file.seek(SeekFrom::Start(entry.offset))?;
                file.read_exact(&mut bytes)?;
            }
            EntryStorage::Blocks { .. } => {
                entry.read_range(file, 0, &mut bytes, &mut ReadScratch::new(), || false)?;
            }
        }
        let pool = TextPool::from_bytes(bytes).map_err(io::Error::other)?;
        package = package.bind_text_pool(pool).map_err(io::Error::other)?;
    }
    Ok(package)
}
