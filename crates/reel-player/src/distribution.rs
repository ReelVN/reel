//! Runtime ASB loading and relocatable resource resolution, shared by platform hosts.
//! Author project discovery and source compilation belong to the CLI.
use crate::{
    assets::{Archives, AssetOptions, Assets, file::File},
    player::PlayerOptions,
};
use aside_vm::bytecode::{self as bc, TextPool};
use reel_core::budget::{BudgetPool, Domain};
use reel_engine::aside::source::{CompiledStory, EffectProducts, EncodedEffectBinding};
use reel_package::{
    archive::{ArchiveIndex, ArchiveKind, EntryStorage},
    distribution::{Distribution, LooseResources, TEXT_POOL_ENTRY},
    resource_target::{ResourceDirectory, ResourceTarget},
};
use std::{
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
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
    /// Canonical ASB directory used for save identity.
    pub root: PathBuf,
    /// Immutable archives in mount order.
    pub archives: Archives,
    /// Optional directory of already encoded resources.
    pub overlay: Option<ResourceDirectory>,
}

impl FileAssets {
    /// Directory that identifies this game's saves when the host has no override.
    pub fn save_identity(&self) -> &Path {
        &self.root
    }

    /// Transfer the mounted files into the asset service.
    pub fn open(self) -> Result<Assets, reel_core::io::IoError> {
        Assets::packaged(self.options, self.archives, self.overlay)
    }
}

impl LoadedDistribution {
    /// Already mounted indexes in manifest order, shared with subsequent playback.
    pub fn indexes(&self) -> &[ArchiveIndex] {
        &self.archives.volumes
    }

    /// Launch using the mounted volumes and optional runtime-ready loose files.
    pub fn into_file_story(self, target: ResourceTarget) -> io::Result<FileStory> {
        let options = player_options(
            &self.root,
            self.loose.as_deref().map(|root| (root, &target)),
            &self.archives,
            self.base_volumes,
        )?;
        Ok(FileStory {
            story: story_from_package(self.package).map_err(io::Error::other)?,
            files: FileAssets {
                options: AssetOptions::default(),
                root: self.root,
                archives: self.archives,
                overlay: self.loose.map(|root| target.directory(root)),
            },
            options,
        })
    }
}

fn append_patches(root: &Path, packages: &mut Vec<PathBuf>) -> io::Result<()> {
    let base = packages.len();
    let patches = root.join("patches");
    // Vita's opendir reports ENOTDIR for a missing directory. Check the
    // optional subdirectory before opening it, as for loose translations.
    let extra = patches.try_exists()?.then_some(patches.as_path());
    for directory in std::iter::once(root).chain(extra) {
        let entries = std::fs::read_dir(directory).map_err(|error| {
            io::Error::new(error.kind(), format!("{}: {error}", directory.display()))
        })?;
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

const MAX_TRANSLATION_FILE_BYTES: u64 = 16 << 20;
const MAX_TRANSLATION_TOTAL_BYTES: u64 = 32 << 20;

/// Index native translations after selecting the resource root and target.
/// Later directories override matching archive and resource paths. Only
/// patches and loose tables beside the game can select the initial locale.
fn player_options(
    root: &Path,
    resources: Option<(&Path, &ResourceTarget)>,
    archives: &Archives,
    base: usize,
) -> io::Result<PlayerOptions> {
    use reel_engine::localization::{language, matches_locale};
    let mut files = std::collections::BTreeMap::new();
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
    let mut dirs = if let Some((path, target)) = resources {
        target.source_directories(path, "tl")?
    } else {
        Vec::new()
    };
    dirs.reverse();
    let resource_count = dirs.len();
    let game_tables = root.join("tl");
    #[cfg(target_os = "vita")]
    let game_tables_meta = std::fs::metadata(&game_tables);
    #[cfg(not(target_os = "vita"))]
    let game_tables_meta = std::fs::symlink_metadata(&game_tables);
    match game_tables_meta {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "translation directory must not be a symlink: {}",
                    game_tables.display()
                ),
            ));
        }
        Ok(metadata) if metadata.is_dir() => dirs.push(game_tables),
        Ok(_) => {}
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) => {}
        Err(error) => return Err(error),
    }
    let first = archives.volumes.len();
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
    let mut extra = std::collections::BTreeSet::new();
    for (path, (_, selects_locale, ..)) in &files {
        if *selects_locale {
            extra.extend(language(path));
        }
    }
    if extra.len() == 1 {
        options.locale = extra.pop_first().unwrap().into();
    }
    let tables = Arc::get_mut(&mut options.translations).unwrap();
    let budget = BudgetPool::with_limits(
        MAX_TRANSLATION_TOTAL_BYTES,
        &[(Domain::Archive, MAX_TRANSLATION_TOTAL_BYTES)],
    );
    const CHUNK: usize = 256 << 10;
    for (path, (_, _, file, start, len)) in &files {
        if *len > MAX_TRANSLATION_FILE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "translation file {path} size {len} exceeds limit of {MAX_TRANSLATION_FILE_BYTES} bytes"
                ),
            ));
        }
        budget.try_reserve(Domain::Archive, *len).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("translation files exceed archive budget: {}", error.message),
            )
        })?;
        let tag = language(path).unwrap_or_default();
        let read = Arc::new(ranges(file.clone(), *start));
        if !matches_locale(tag, &options.locale) {
            tables.defer(path, *len, CHUNK, None, read, || {});
            continue;
        }
        let mut index = tables.index(path, *len, read.clone());
        for at in (0..*len).step_by(CHUNK) {
            index(&read(at, (len - at).min(CHUNK as u64) as usize)?)?;
        }
    }
    Ok(options)
}

/// Decode and verify an ASB, bind its external original text, and resolve its
/// resource volumes. Resource payloads remain in their archives.
/// An explicit directory overrides the ASB's loose files. All inputs must
/// already use runtime formats.
pub fn load(path: &Path, assets: Option<&Path>) -> io::Result<LoadedDistribution> {
    let root = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    load_from(root, path, assets, |path| {
        File::open(path)
            .map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", path.display())))
    })
}

pub(crate) fn load_from(
    root: PathBuf,
    path: &Path,
    assets: Option<&Path>,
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
            loose: None,
        });
    let ids = std::mem::take(&mut manifest.volumes);
    let has_text = manifest.text.is_some();
    let game_id = std::mem::take(&mut manifest.game_id);
    let mut packages: Vec<_> = manifest
        .text
        .into_iter()
        .chain(manifest.resources)
        .map(|name| root.join(name))
        .collect();
    let loose = assets
        .map(Path::to_path_buf)
        .or_else(|| match manifest.loose {
            Some(LooseResources::Directory(path)) => Some(root.join(path)),
            Some(LooseResources::Project) => Some(root.join("resources")),
            None => None,
        });
    if !game_id.is_empty() {
        append_patches(&root, &mut packages)?;
    }
    let archives = Archives::read(&packages, AssetOptions::default().metadata_bytes, open)?;
    let (base, patches) = archives.volumes.split_at(ids.len());
    if base.iter().map(|v| v.identity).ne(ids) {
        return Err(io::Error::other("archive volume does not match ASB"));
    }
    for (patch, path) in patches.iter().zip(&packages[base.len()..]) {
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
        packages,
        loose,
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn empty_archives() -> Archives {
        Archives::read(&[], 1 << 20, |p| File::open(p)).unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn player_options_rejects_symlinked_tl_directory() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game");
        let outside = dir.path().join("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("ja.jsonl"), b"[\"a\",\"b\"]\n").unwrap();
        symlink(&outside, root.join("tl")).unwrap();

        let err = player_options(&root, None, &empty_archives(), 0)
            .err()
            .expect("symlinked tl directory must fail");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn player_options_skips_missing_tl_and_rejects_oversized_translation_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game");
        fs::create_dir_all(&root).unwrap();

        // Missing tl directory is allowed.
        let options = player_options(&root, None, &empty_archives(), 0).unwrap();
        assert_eq!(options.locale, "en");

        // Oversized translation file exceeds MAX_TRANSLATION_FILE_BYTES.
        fs::create_dir_all(root.join("tl")).unwrap();
        let oversized = fs::File::create(root.join("tl/en.jsonl")).unwrap();
        oversized.set_len(MAX_TRANSLATION_FILE_BYTES + 1).unwrap();
        let err = player_options(&root, None, &empty_archives(), 0)
            .err()
            .expect("oversized translation file must fail");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn player_options_defers_non_initial_locales() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("game");
        fs::create_dir_all(root.join("tl")).unwrap();
        // Valid English table (initial default locale when multiple locales exist)
        fs::write(root.join("tl/en.jsonl"), b"[\"hello\",\"Hello\"]\n").unwrap();
        // Invalid JSON in non-initial locale must not fail startup because it is deferred.
        fs::write(root.join("tl/ja.jsonl"), b"not valid json\n").unwrap();

        let options = player_options(&root, None, &empty_archives(), 0).unwrap();
        assert_eq!(options.locale, "en");
    }
}
