//! Publish a relocatable game through the shared ASB and RPK formats.
use crate::resource_conversion::{MEMORY_BYTES, Resource};
use crate::{BuildProfile, PreparedCode, project::Loaded, resource_conversion, resource_files};
use convert::{Job, ordered};
use reel_package::{
    archive::{ArchiveIndex, ArchiveKind, ArchiveWriter, Entry, HEADER_LEN, index_record_len},
    distribution::{Distribution, LooseResources, MAIN_PACKAGE, TEXT_POOL_ENTRY, relative_path},
    resource_target::ResourceTarget,
};
use serde::de::DeserializeOwned;
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

fn parent_dir(path: &Path) -> io::Result<&Path> {
    path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("path has no parent directory: {}", path.display()),
        )
    })
}

fn file_name_os(path: &Path) -> io::Result<&OsStr> {
    path.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("path has no file name: {}", path.display()),
        )
    })
}

fn file_name_str(path: &Path) -> io::Result<&str> {
    file_name_os(path)?.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("path file name is not valid UTF-8: {}", path.display()),
        )
    })
}

use reel_player::distribution::read_manifest;

mod android;
mod convert;
mod desktop;
mod vita;
mod web;

/// Check the names of the platform sections before a full export is needed.
pub fn check_config(project: &Path) -> io::Result<()> {
    game_id(project).map(|_| ())
}

/// Resolve the stable project identity used by every target and patch.
pub fn game_id(project: &Path) -> io::Result<String> {
    let table = read_config(project)?;
    let id = match table.get("game_id") {
        Some(value) => value
            .as_str()
            .ok_or_else(|| io::Error::other("distribution.toml game_id must be a string"))?,
        None => project
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default(),
    };
    reel_package::distribution::validate_game_id(id)?;
    Ok(id.to_owned())
}

fn read_config(project: &Path) -> io::Result<toml::Table> {
    let path = project.join("distribution.toml");
    let Some(source) = crate::input::read_optional(&path)? else {
        return Ok(toml::Table::new());
    };
    let table = toml::from_str::<toml::Table>(&source).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{}: {error}", path.display()),
        )
    })?;
    for (key, section) in &table {
        if key == "game_id" {
            continue;
        }
        if !matches!(key.as_str(), "desktop" | "vita" | "web" | "android") || !section.is_table() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "{}: expected [desktop], [vita], [web] or [android], found {key:?}",
                    path.display()
                ),
            ));
        }
    }
    Ok(table)
}

// Only the selected platform requires complete metadata. A data-only export
// may also read a subset of its fields, e.g. the Vita memory budget.
fn read_section<T: DeserializeOwned>(project: &Path, section: &str) -> io::Result<Option<T>> {
    read_config(project)?
        .remove(section)
        .map(|value| {
            value.try_into().map_err(|error| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("distribution.toml [{section}]: {error}"),
                )
            })
        })
        .transpose()
}

/// The path and ASB identity of a published standalone build archive.
#[derive(Debug, PartialEq, Eq)]
pub struct PublishedArchive {
    /// Content-addressed file on disk.
    pub path: PathBuf,
    identity: reel_package::archive::VolumeId,
}

impl PublishedArchive {
    pub(crate) fn existing(path: PathBuf) -> io::Result<Self> {
        let identity = ArchiveIndex::read(&mut File::open(&path)?)?.identity;
        Ok(Self { path, identity })
    }

    pub(crate) fn publish(
        path: PathBuf,
        file: tempfile::NamedTempFile,
        identity: reel_package::archive::VolumeId,
    ) -> io::Result<Self> {
        file.as_file().sync_all()?;
        match file.persist_noclobber(&path) {
            Ok(_) => Ok(Self { path, identity }),
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => Self::existing(path),
            Err(e) => Err(e.error),
        }
    }
}

/// Bind script-owned effects and reuse only the previous project's material
/// volumes. Building code never enumerates or converts source assets.
pub fn build_manifest(
    project: &Path,
    target: &ResourceTarget,
    code: &PreparedCode,
    directory: &Path,
    previous: Option<&Path>,
) -> io::Result<Distribution> {
    let mut manifest = Distribution {
        game_id: game_id(project)?,
        volumes: Vec::new(),
        text: None,
        resources: Vec::new(),
        loose: None,
    };
    if let Some(path) = previous
        && path.try_exists()?
    {
        let old = read_manifest(path)?;
        if old.game_id != manifest.game_id {
            return Err(io::Error::other(
                "game_id changed. Run 'reel build --pack' to rebuild resources",
            ));
        }
        let ids = old
            .volumes
            .into_iter()
            .skip(usize::from(old.text.is_some()));
        for (name, id) in old.resources.into_iter().zip(ids) {
            if is_volume_name(&name) {
                manifest.resources.push(name);
                manifest.volumes.push(id);
            }
        }
    }
    let effects = crate::prepare_effects::prepare(
        project,
        &code.effects,
        crate::prepare_effects::Target::for_export(target.as_str()),
    )?;
    if let Some(archive) = crate::prepare_effects::archive(&effects, directory)? {
        let name = file_name_str(&archive.path)?;
        manifest.resources.insert(0, name.to_owned());
        manifest.volumes.insert(0, archive.identity);
    }
    Ok(manifest)
}

/// Stage the project's code, shaders and material volumes together, then replace
/// the last build for this target and profile. Original text stays in the ASB.
pub fn pack_build(
    loaded: &Loaded,
    code: PreparedCode,
    target: &ResourceTarget,
    progress: &dyn Fn(usize, usize),
) -> io::Result<(crate::Artifact, Exported)> {
    let path = crate::project::build_path(&loaded.project_root, target, code.profile);
    let options = ExportOptions {
        progress,
        output: None,
        overwrite: true,
        resources: Mount::project(loaded),
        text: Vec::new(),
        resource_target: target.clone(),
        runtime: None,
    };
    let destination = Destination::new(
        loaded,
        &options,
        parent_dir(&path)?.to_owned(),
        PreviousExport::Package(MAIN_PACKAGE.into()),
    )?;
    let staging = destination.staging.path();
    let (resources, _) = select_resources(loaded, &options, &destination.output)?;
    let mut manifest = build_manifest(&loaded.project_root, target, &code, staging, None)?;
    let (size, reused) = Volumes {
        previous: &destination.output,
        staging,
        target,
        cap: volume_limit(target),
    }
    .pack(&mut manifest, &resources, &mut None, progress)?;
    let artifact = code
        .finish(Some(&manifest))
        .map_err(|e| io::Error::other(e.diagnostics[0].diagnostic.message.clone()))?;
    fs::write(staging.join(MAIN_PACKAGE), &artifact.bytes)?;
    let (_, result) = destination.publish(Exported {
        kind: ExportKind::Directory,
        reused,
        files: resources.len(),
        bytes: size + artifact.bytes.len() as u64,
    })?;
    Ok((artifact, result))
}

fn volume_limit(target: &ResourceTarget) -> u64 {
    if target.as_str() == "vita" {
        u64::from(u32::MAX)
    } else {
        u64::MAX
    }
}

pub fn player_path(cli: &Path) -> PathBuf {
    cli.with_file_name(format!("reel-game{}", std::env::consts::EXE_SUFFIX))
}

pub fn exported_player_name() -> String {
    format!("game{}", std::env::consts::EXE_SUFFIX)
}

#[derive(Clone, Debug)]
pub struct Mount {
    pub prefix: String,
    pub directory: PathBuf,
}
impl Mount {
    /// Select the standard resource directory when the project has one.
    pub fn project(loaded: &Loaded) -> Vec<Self> {
        let directory = loaded.assets();
        if directory.is_dir() {
            vec![Self {
                prefix: ".".into(),
                directory,
            }]
        } else {
            Vec::new()
        }
    }

    pub fn parse(value: &str) -> Result<Self, String> {
        let (prefix, directory) = value.split_once('=').ok_or("expected prefix=directory")?;
        relative_path(prefix).map_err(|e| e.to_string())?;
        if prefix.starts_with("__reel") || directory.is_empty() {
            return Err("use a resource prefix outside __reel and a nonempty directory".into());
        }
        Ok(Self {
            prefix: prefix.into(),
            directory: directory.into(),
        })
    }
}

/// Platform runtime used when assembling a release.
pub enum Runtime {
    /// The current tool bundle's player, published as the default game executable.
    Executable(PathBuf),
    /// Another platform's complete runtime, with relative paths preserved.
    Directory(PathBuf),
}
impl Runtime {
    fn path(&self) -> &Path {
        match self {
            Self::Executable(path) | Self::Directory(path) => path,
        }
    }

    /// Resolve a release runtime from an explicit path or the installed tool bundle.
    pub fn resolve(target: &ResourceTarget, path: Option<&Path>) -> io::Result<Self> {
        if let Some(path) = path {
            let metadata = fs::metadata(path).map_err(|error| {
                io::Error::new(error.kind(), format!("runtime {}: {error}", path.display()))
            })?;
            return Ok(if metadata.is_file() {
                Self::Executable(path.to_owned())
            } else {
                Self::Directory(path.to_owned())
            });
        }
        let host = std::env::consts::OS;
        match target.as_str() {
            name @ ("web" | "android") => {
                let runtime = std::env::current_exe()?
                    .with_file_name("runtimes")
                    .join(name);
                if runtime.is_dir() {
                    return Ok(Self::Directory(runtime));
                }
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!(
                        "missing {name} runtime at {}. Pass --runtime PATH or use --data-only for game data",
                        runtime.display()
                    ),
                ));
            }
            "vita" => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Vita release requires --runtime with a compiled player; use --data-only for game data",
                ));
            }
            name @ ("windows" | "linux" | "macos") if name != host => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "exporting for {name} from {host} requires --runtime PATH or --data-only"
                    ),
                ));
            }
            _ => {}
        }
        let player = player_path(&std::env::current_exe()?);
        if !player.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "platform player {} is missing; download the complete Reel tool package, including reel-game",
                    player.display()
                ),
            ));
        }
        Ok(Self::Executable(player))
    }
}

/// Inputs and publication policy for a project export.
pub struct ExportOptions<'a> {
    /// Report the number of staged resources and the total on the caller's thread.
    pub progress: &'a dyn Fn(usize, usize),
    /// Explicit destination. Omit to use the platform layout under `dist/<target>`.
    pub output: Option<PathBuf>,
    /// Allow replacing a recognized previous export at an explicit destination.
    pub overwrite: bool,
    /// Resource roots, subject to target selection.
    pub resources: Vec<Mount>,
    /// Text roots with target-independent names.
    pub text: Vec<Mount>,
    /// Source-resource variants to select before writing either export profile.
    pub resource_target: ResourceTarget,
    /// Package this runtime in release builds. `None` exports game data.
    pub runtime: Option<Runtime>,
}

impl ExportOptions<'_> {
    /// Base destination for diagnostics before platform metadata is available.
    /// Use the path returned by [`export`] to locate a finished application.
    pub fn base_directory(&self, project: &Path, profile: BuildProfile) -> PathBuf {
        self.directory(project, profile.name())
    }

    fn directory(&self, project: &Path, name: &str) -> PathBuf {
        self.output.clone().unwrap_or_else(|| {
            project
                .join("dist")
                .join(self.resource_target.as_str())
                .join(name)
        })
    }
}

const KINDS: [&str; 4] = ["image", "audio", "video", "data"];

fn volume_name(kind: &str, number: usize) -> String {
    if number == 1 {
        format!("{kind}.rpk")
    } else {
        format!("{kind}_{number:02}.rpk")
    }
}

/// Accept only the canonical resource filenames produced by release export.
pub fn is_volume_name(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".rpk") else {
        return false;
    };
    let Some((kind, suffix)) = stem.split_once('_') else {
        return KINDS.contains(&stem);
    };
    KINDS.contains(&kind)
        && suffix
            .parse::<usize>()
            .is_ok_and(|n| n >= 2 && name == volume_name(kind, n))
}

fn finish_volume(
    writer: ArchiveWriter<File>,
    manifest: &mut Distribution,
    web: &mut Option<reel_package::distribution::WebManifest>,
) -> io::Result<()> {
    let len = writer.index_len();
    let (file, id) = writer.finish()?;
    file.sync_all()?;
    manifest.volumes.push(id);
    if let Some(web) = web {
        let offset: [u8; 8] = id[1..9]
            .try_into()
            .map_err(|_| io::Error::other("volume identity missing index offset"))?;
        web.ranges.push([u64::from_le_bytes(offset), len]);
    }
    Ok(())
}

fn write_entry<'a>(
    writer: &'a mut ArchiveWriter<impl Write + Seek>,
    name: &str,
    asset: &Resource,
    target: &ResourceTarget,
    workspace: u64,
) -> io::Result<Entry<'a>> {
    if reel_engine::localization::language(name).is_some()
        || target.as_str() == "web"
        || asset.kind() != "data"
        // A partial read can require both buffers within the smallest player's
        // temporary decode budget. Keep large data directly seekable.
        || fs::metadata(&asset.source)?.len() > reel_player::assets::VITA_DECODE_BYTES / 2
    {
        writer.stream(name, |out| asset.write(name, target, out, workspace))
    } else {
        let mut data = Vec::new();
        asset.write(name, target, &mut data, workspace)?;
        writer.add_data(name, &data)
    }
}

enum Payload<'a> {
    Previous(&'a File),
    Encoded(tempfile::SpooledTempFile),
}

/// A one-entry writer applies exactly the release compression and hashing rules.
/// Its index is already in memory. Only the stored payload needs to be copied.
fn stage_entry<'a>(
    name: &'a str,
    asset: &Resource,
    target: &ResourceTarget,
    workspace: u64,
    buffer: usize,
) -> io::Result<(Entry<'a>, Payload<'a>)> {
    let mut output = tempfile::spooled_tempfile(buffer);
    let mut writer = ArchiveWriter::new(&mut output, ArchiveKind::Resources)?;
    let entry = write_entry(&mut writer, name, asset, target, workspace)?;
    let entry = Entry {
        path: name,
        ..entry
    };
    Ok((entry, Payload::Encoded(output)))
}

struct PreviousVolume {
    path: PathBuf,
    file: File,
    index: ArchiveIndex,
}

fn previous_volumes(root: &Path, id: &str) -> io::Result<BTreeMap<String, PreviousVolume>> {
    let mut old = BTreeMap::new();
    if !root.is_dir() {
        return Ok(old);
    }
    for item in fs::read_dir(root)? {
        let item = item?;
        if let Ok(name) = item.file_name().into_string()
            && is_volume_name(&name)
            && item.file_type()?.is_file()
        {
            let path = item.path();
            let mut file = File::open(&path)?;
            if let Ok(index) = ArchiveIndex::read(&mut file)
                && index.kind() == ArchiveKind::Resources
                && index.game_id.as_ref() == id
            {
                old.insert(name, PreviousVolume { path, file, index });
            }
        }
    }
    Ok(old)
}

fn previous_key(mut file: &File, entry: Entry<'_>) -> io::Result<[u8; 64]> {
    let mut key = [0; 64];
    file.seek(SeekFrom::Start(entry.offset - 64))?;
    file.read_exact(&mut key)?;
    Ok(key)
}

fn previous_entry<'a>(
    old: &'a BTreeMap<String, PreviousVolume>,
    name: &str,
    key: &[u8; 64],
) -> io::Result<Option<(&'a File, Entry<'a>)>> {
    for volume in old.values() {
        if let Some(entry) = volume.index.get(name)
            && entry.offset >= HEADER_LEN + 64
            && previous_key(&volume.file, entry)? == *key
        {
            return Ok(Some((&volume.file, entry)));
        }
    }
    Ok(None)
}

// Defer opening the output while the ordered stream matches the old volume.
// Only a count and the encoded length are needed, even for a multi-GB prefix.
struct ResourceVolume<'a> {
    path: PathBuf,
    previous: Option<&'a PreviousVolume>,
    matched: usize,
    length: u64,
    writer: Option<ArchiveWriter<File>>,
}

impl ResourceVolume<'_> {
    fn len_after(&self, path: &str, payload: u64) -> io::Result<u64> {
        self.length
            .checked_add(64 + index_record_len(path))
            .and_then(|len| len.checked_add(payload))
            .ok_or_else(|| io::Error::other("archive exceeds format width"))
    }

    fn defer(&mut self, file: &File, entry: Entry<'_>) -> bool {
        if let Some(old) = self.previous
            && std::ptr::eq(file, &old.file)
            && old.index.entry_at(self.matched) == Some(entry)
        {
            self.matched += 1;
            return true;
        }
        false
    }

    fn writer(&mut self, id: &str) -> io::Result<&mut ArchiveWriter<File>> {
        if let Some(ref mut writer) = self.writer {
            return Ok(writer);
        }
        let file = File::create_new(&self.path)?;
        let mut writer = ArchiveWriter::new(file, ArchiveKind::Resources)?.with_game_id(id)?;
        if let Some(old) = self.previous.take() {
            for entry in old.index.entries().take(self.matched) {
                writer.fingerprint(&previous_key(&old.file, entry)?)?;
                writer.copy_stored(entry, &mut &old.file)?;
            }
        }
        Ok(self.writer.insert(writer))
    }

    fn finish(
        mut self,
        manifest: &mut Distribution,
        web: &mut Option<reel_package::distribution::WebManifest>,
    ) -> io::Result<()> {
        if let Some(old) = self.previous
            && self.matched == old.index.entries().len()
            && fs::hard_link(&old.path, &self.path).is_ok()
        {
            manifest.volumes.push(old.index.identity);
            if let Some(web) = web {
                web.ranges.push([self.length, old.index.index_len()]);
            }
            return Ok(());
        }
        self.writer(&manifest.game_id)?;
        let writer = self
            .writer
            .ok_or_else(|| io::Error::other("resource volume writer was not initialized"))?;
        finish_volume(writer, manifest, web)
    }
}

struct Volumes<'a> {
    previous: &'a Path,
    staging: &'a Path,
    target: &'a ResourceTarget,
    cap: u64,
}

impl Volumes<'_> {
    fn pack(
        &self,
        manifest: &mut Distribution,
        files: &BTreeMap<String, Resource>,
        index: &mut Option<reel_package::distribution::WebManifest>,
        progress: &dyn Fn(usize, usize),
    ) -> io::Result<(u64, usize)> {
        let old = previous_volumes(self.previous, &manifest.game_id)?;
        let mut groups = BTreeMap::<_, Vec<_>>::new();
        let mut media = Vec::new();
        for (name, asset) in files {
            if index.is_some()
                && let Some(ext) = web::media_extension(name, asset)
            {
                media.push((name.as_str(), asset, ext));
            } else {
                groups
                    .entry(asset.kind())
                    .or_default()
                    .push((name.as_str(), asset));
            }
        }
        let mut done = 0;
        let mut advance = || {
            done += 1;
            progress(done, files.len());
        };
        let (mut bytes, mut reused) = match index {
            Some(index) if !media.is_empty() => web::stage_media(self, index, media, &mut advance)?,
            _ => (0, 0),
        };
        for kind in KINDS {
            let Some(files) = groups.remove(kind) else {
                continue;
            };
            let mut number = 0;
            let mut start = |manifest: &mut Distribution| {
                number += 1;
                let name = volume_name(kind, number);
                let volume = ResourceVolume {
                    path: self.staging.join(&name),
                    previous: old.get(&name),
                    matched: 0,
                    length: HEADER_LEN,
                    writer: None,
                };
                manifest.resources.push(name);
                volume
            };
            let mut volume = start(manifest);
            let jobs = files.into_iter().map(|(name, asset)| {
                let key = asset.fingerprint(self.target)?;
                if let Some((file, entry)) = previous_entry(&old, name, &key)? {
                    let hit = Some((entry, Payload::Previous(file)));
                    return Ok(Job::Direct((name, asset, key, hit)));
                }
                let Some(workspace) = asset.parallel_workspace(name)? else {
                    return Ok(Job::Direct((name, asset, key, None)));
                };
                // Small encoded assets stay in memory. Account for Vec growth
                // and spill larger outputs to a short-lived file until written.
                let buffer = ((MEMORY_BYTES - workspace) / 2).min(1 << 20);
                Ok(Job::Convert(
                    workspace + 2 * buffer,
                    Box::new(move || {
                        let stored =
                            stage_entry(name, asset, self.target, workspace, buffer as usize)?;
                        Ok((name, asset, key, Some(stored)))
                    }),
                ))
            });
            ordered(jobs, |(name, asset, key, mut stored)| {
                if stored.is_none()
                    && self.cap < u64::MAX
                    && (asset.extension().is_some()
                        || volume.len_after(name, fs::metadata(&asset.source)?.len())? > self.cap)
                {
                    stored = Some(stage_entry(name, asset, self.target, MEMORY_BYTES, 0)?);
                }
                if let Some((entry, source)) = stored {
                    let mut length = volume.len_after(name, entry.stored_length)?;
                    if length > self.cap && volume.length > HEADER_LEN {
                        let full = std::mem::replace(&mut volume, start(manifest));
                        full.finish(manifest, index)?;
                        length = volume.len_after(name, entry.stored_length)?;
                    }
                    if length > self.cap {
                        return Err(io::Error::other(format!(
                            "{name} exceeds the platform volume limit"
                        )));
                    }
                    volume.length = length;
                    match source {
                        Payload::Previous(mut file) => {
                            if !volume.defer(file, entry) {
                                let writer = volume.writer(&manifest.game_id)?;
                                writer.fingerprint(&key)?;
                                writer.copy_stored(entry, &mut file)?;
                            }
                            reused += 1;
                        }
                        Payload::Encoded(mut data) => {
                            let writer = volume.writer(&manifest.game_id)?;
                            writer.fingerprint(&key)?;
                            writer.copy_stored(entry, &mut data)?;
                        }
                    }
                    bytes += entry.length;
                } else {
                    let writer = volume.writer(&manifest.game_id)?;
                    writer.fingerprint(&key)?;
                    bytes += write_entry(writer, name, asset, self.target, MEMORY_BYTES)?.length;
                    volume.length = writer.encoded_len()?;
                }
                advance();
                Ok(())
            })?;
            volume.finish(manifest, index)?;
        }
        Ok((bytes, reused))
    }
}

#[test]
fn volume_limit_uses_the_encoded_payload_and_complete_index() {
    let temp = tempfile::tempdir().unwrap();
    let input = temp.path().join("bytes");
    fs::write(&input, [7; 4096]).unwrap();
    let files = BTreeMap::from(
        ["a", "b", "c"].map(|name| (name.to_owned(), Resource::copy(input.clone()))),
    );
    let volumes = Volumes {
        previous: &temp.path().join("old"),
        staging: temp.path(),
        target: &ResourceTarget::default(),
        cap: 540,
    };
    let mut manifest = Distribution {
        game_id: "limit".into(),
        volumes: vec![],
        text: None,
        resources: vec![],
        loose: None,
    };
    volumes
        .pack(&mut manifest, &files, &mut None, &|_, _| {})
        .unwrap();
    assert_eq!(manifest.resources, ["data.rpk", "data_02.rpk"]);
    for (name, count) in manifest.resources.iter().zip([2, 1]) {
        let mut file = File::open(temp.path().join(name)).unwrap();
        assert!(file.metadata().unwrap().len() <= volumes.cap);
        assert_eq!(
            ArchiveIndex::read(&mut file).unwrap().entries().len(),
            count
        );
    }
}

/// The layout published in a successful export's output directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportKind {
    /// Game files, optionally accompanied by a player or desktop application.
    Directory,
    /// A browser-ready site including the Web player.
    Website,
    /// An Android APK that must be signed before installation.
    AndroidApk {
        /// Resource volumes are shipped alongside the APK in the data directory.
        external_data: bool,
    },
    /// An unsigned Android App Bundle for Google Play.
    AndroidBundle,
    /// A Vita installer with game data under the title ID.
    VitaVpk,
}

/// Output layout and payload accounting for a completed export.
pub struct Exported {
    /// The layout actually produced by the packager.
    pub kind: ExportKind,
    /// Number of selected resources and text files.
    pub files: usize,
    /// Resource payloads retained from the previous output without conversion.
    pub reused: usize,
    /// Payload size reported by the packager, including any bundled runtime.
    pub bytes: u64,
}

fn copy(file: &Path, target: &Path) -> io::Result<u64> {
    fs::create_dir_all(parent_dir(target)?)?;
    if target.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "exported source/resource paths overlap: {}",
                target.display()
            ),
        ));
    }
    fs::copy(file, target)
}

fn sources(loaded: &Loaded, staging: &Path) -> io::Result<()> {
    let root = loaded.root.canonicalize()?;
    fs::create_dir_all(staging.join("src"))?;
    for file in &loaded.files {
        let file = file.canonicalize()?;
        let relative = file.strip_prefix(&root).map_err(|_| {
            io::Error::other(format!("source outside project src: {}", file.display()))
        })?;
        copy(&file, &staging.join("src").join(relative))?;
    }
    Ok(())
}

/// Each layout recognizes its own prior output. Android accepts an APK or
/// an App Bundle; file-based layouts read the ASB at their data path.
enum PreviousExport {
    Package(PathBuf),
    Android,
}

impl PreviousExport {
    fn validate(&self, directory: &Path) -> io::Result<()> {
        match self {
            Self::Package(manifest) => read_manifest(&directory.join(manifest)).map(|_| ()),
            Self::Android => android::validate_output(directory),
        }
    }
}

/// The caller sees the requested spelling, while input overlap checks and
/// publication both use the resolved destination. Failed staging drops only
/// the private candidate directory.
struct Destination {
    requested: PathBuf,
    output: PathBuf,
    staging: tempfile::TempDir,
    previous: PreviousExport,
    overwrite: bool,
}

impl Destination {
    fn new(
        loaded: &Loaded,
        options: &ExportOptions,
        requested: PathBuf,
        previous: PreviousExport,
    ) -> io::Result<Self> {
        let parent = requested
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(parent)?;
        let parent = parent.canonicalize()?;
        let name = requested
            .file_name()
            .ok_or_else(|| io::Error::other("export output needs a directory name"))?;
        let output = parent.join(name);
        let replacing = Self::occupied(&output)?;
        let output = if replacing {
            output.canonicalize()?
        } else {
            output
        };
        for file in &loaded.files {
            if file.canonicalize()?.starts_with(&output) {
                return Err(io::Error::other(
                    "export output contains an input source file",
                ));
            }
        }
        let overwrite = options.output.is_none() || options.overwrite;
        if replacing {
            if !overwrite {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "export exists; pass --overwrite to replace it",
                ));
            }
            previous.validate(&output)?;
        }
        let staging = tempfile::Builder::new()
            .prefix(".reel-export-")
            .tempdir_in(parent)?;
        Ok(Self {
            requested,
            output,
            staging,
            previous,
            overwrite,
        })
    }

    fn occupied(path: &Path) -> io::Result<bool> {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                Err(io::Error::other("export output must not be a link"))
            }
            Ok(_) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn publish(self, result: Exported) -> io::Result<(PathBuf, Exported)> {
        // A different exporter may have installed a result during staging.
        // Revalidate the destination immediately before the two local renames.
        let backup = tempfile::Builder::new()
            .prefix(".reel-previous-")
            .tempdir_in(parent_dir(&self.output)?)?;
        let old = backup.path().join("export");
        let replacing = Self::occupied(&self.output)?;
        if replacing {
            if !self.overwrite {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "another export created the output; pass --overwrite to replace it",
                ));
            }
            self.previous.validate(&self.output)?;
            fs::rename(&self.output, &old)?;
        }
        if let Err(error) = fs::rename(self.staging.path(), &self.output) {
            if replacing && let Err(restore) = fs::rename(&old, &self.output) {
                let retained = backup.keep();
                return Err(io::Error::other(format!(
                    "{error}; restoring previous export failed: {restore}; previous export retained at {}",
                    retained.join("export").display()
                )));
            }
            return Err(error);
        }
        // The directory changed name. Drop no longer owns its temporary path.
        let _ = self.staging.keep();
        backup.close()?;
        Ok((self.requested, result))
    }
}

const ANDROID_APK: &str = "game-unsigned.apk";
/// Unsigned Play bundle produced by the Android exporter.
pub const ANDROID_BUNDLE: &str = "game-unsigned.aab";

/// Identify an ordered list of flat package files independently of their installation path.
fn package_revision(paths: &[PathBuf]) -> io::Result<String> {
    let mut id = blake3::Hasher::new();
    for path in paths {
        id.update(file_name_os(path)?.as_encoded_bytes());
        id.update(&[0]);
        id.update(crate::input::hash_file(path)?.as_bytes());
    }
    Ok(id.finalize().to_hex().to_string())
}

#[derive(Clone, Copy)]
enum Application {
    Web,
    Android,
}

/// Publish a complete project and return its actual destination and layout.
/// A release with a runtime builds the selected platform's application. Debug
/// and data-only exports keep the target's resource and script-memory policies.
pub fn export(
    loaded: &Loaded,
    artifact: &PreparedCode,
    options: &ExportOptions,
) -> io::Result<(PathBuf, Exported)> {
    let runtime = options
        .runtime
        .as_ref()
        .filter(|_| artifact.profile == BuildProfile::Release);
    let stage = match (options.resource_target.as_str(), runtime) {
        ("vita", Some(runtime)) => return vita::export(loaded, artifact, options, runtime),
        ("web", Some(runtime)) => {
            return export_application(loaded, artifact, options, Application::Web, runtime.path());
        }
        ("android", Some(runtime)) => {
            return export_application(
                loaded,
                artifact,
                options,
                Application::Android,
                runtime.path(),
            );
        }
        // A data-only Web release still needs range-addressable resources.
        ("web", None) => StageOptions {
            web_resources: true,
            ..Default::default()
        },
        _ => StageOptions::default(),
    };
    export_files(loaded, artifact, options, runtime, stage)
}

fn export_files(
    loaded: &Loaded,
    artifact: &PreparedCode,
    options: &ExportOptions,
    runtime: Option<&Runtime>,
    stage: StageOptions,
) -> io::Result<(PathBuf, Exported)> {
    let target = &options.resource_target;
    let desktop = runtime.and_then(|_| desktop::Target::resolve(target));
    let release = if let Some(target) = desktop {
        desktop::Release::read(&loaded.project_root, target)?
    } else {
        None
    };
    let mut requested = options.base_directory(&loaded.project_root, artifact.profile);
    if let Some(release) = &release {
        requested = release.output(&requested);
    }
    let data = release
        .as_ref()
        .map_or(Path::new(""), desktop::Release::data_path);
    let destination = Destination::new(
        loaded,
        options,
        requested,
        PreviousExport::Package(data.join(MAIN_PACKAGE)),
    )?;
    let output = &destination.output;
    let staging = destination.staging.path();
    let icon = release
        .as_ref()
        .map(|release| release.load_icon(output))
        .transpose()?
        .flatten();
    let runtime_dir = staging.join(
        release
            .as_ref()
            .map_or(Path::new(""), desktop::Release::runtime_path),
    );
    let mut runtime_files = BTreeMap::new();
    match runtime {
        Some(Runtime::Executable(path)) => {
            let executable =
                desktop.map_or_else(exported_player_name, |target| target.executable().into());
            runtime_files.insert(executable, path.clone());
        }
        Some(Runtime::Directory(path)) => {
            let root = path.canonicalize()?;
            if root.starts_with(output) || output.starts_with(&root) {
                return Err(io::Error::other(
                    "export output overlaps the runtime directory",
                ));
            }
            resource_files::mount(&root, ".", None, &mut runtime_files)?;
            if runtime_files.is_empty() {
                return Err(io::Error::other("runtime directory contains no files"));
            }
        }
        None => {}
    }
    let mut result = stage_export(
        loaded,
        artifact,
        options,
        output,
        &staging.join(data),
        StageOptions {
            previous: Some(output.join(data)),
            ..stage
        },
    )?;
    for (name, file) in runtime_files {
        result.bytes += copy(&file, &runtime_dir.join(name))?;
    }
    if let Some(release) = release {
        release.write(staging, icon, &mut result)?;
    }
    destination.publish(result)
}

fn export_application(
    loaded: &Loaded,
    artifact: &PreparedCode,
    options: &ExportOptions,
    application: Application,
    runtime: &Path,
) -> io::Result<(PathBuf, Exported)> {
    let previous = match application {
        Application::Android => PreviousExport::Android,
        Application::Web => PreviousExport::Package(MAIN_PACKAGE.into()),
    };
    let requested = options.base_directory(&loaded.project_root, artifact.profile);
    let destination = Destination::new(loaded, options, requested, previous)?;
    let output = &destination.output;
    let staging = destination.staging.path();
    let runtime = runtime.canonicalize()?;
    if runtime.starts_with(output) || output.starts_with(&runtime) {
        return Err(io::Error::other("export output overlaps the runtime"));
    }
    let project = &loaded.project_root;
    let result = match application {
        Application::Android => {
            let config = read_section::<android::Config>(project, "android")?.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "distribution.toml [android] is required for an Android application export",
                )
            })?;
            android::package(&config, &runtime, staging, |data, volume_cap| {
                stage_export(
                    loaded,
                    artifact,
                    options,
                    output,
                    data,
                    StageOptions {
                        volume_cap,
                        previous: Some(output.join("data")),
                        ..Default::default()
                    },
                )
            })?
        }
        Application::Web => {
            let config = read_section::<web::Config>(project, "web")?.unwrap_or_default();
            let mut result = stage_export(
                loaded,
                artifact,
                options,
                output,
                staging,
                StageOptions {
                    web_resources: true,
                    ..Default::default()
                },
            )?;
            web::package(&config, &runtime, staging, &mut result)?;
            result.kind = ExportKind::Website;
            result
        }
    };
    destination.publish(result)
}

#[derive(Default)]
struct StageOptions {
    web_resources: bool,
    previous: Option<PathBuf>,
    volume_cap: Option<u64>,
}

fn select_resources(
    loaded: &Loaded,
    options: &ExportOptions,
    output: &Path,
) -> io::Result<(BTreeMap<String, Resource>, BTreeMap<String, PathBuf>)> {
    let target = &options.resource_target;
    let mut resources = BTreeMap::new();
    let mut text = BTreeMap::new();
    for (mounts, files, variants) in [
        (&options.resources, &mut resources, Some(target)),
        (&options.text, &mut text, None),
    ] {
        for mount in mounts {
            let root = mount.directory.canonicalize()?;
            if root.starts_with(output) || output.starts_with(&root) {
                return Err(io::Error::other(
                    "export output overlaps a resource directory",
                ));
            }
            resource_files::mount(&root, &mount.prefix, variants, files)?;
        }
    }
    let languages = loaded.project_root.join("tl");
    if languages.try_exists()? {
        resource_files::mount(&languages, "tl", None, &mut resources)?;
    }
    let resources = resource_conversion::select(&loaded.project_root, target, resources)?;
    Ok((resources, text))
}

fn stage_export(
    loaded: &Loaded,
    artifact: &PreparedCode,
    options: &ExportOptions,
    output: &Path,
    staging: &Path,
    stage: StageOptions,
) -> io::Result<Exported> {
    let StageOptions {
        web_resources,
        previous,
        volume_cap,
    } = stage;
    let target = &options.resource_target;
    let (mut resources, text) = select_resources(loaded, options, output)?;
    let shaders = crate::prepare_effects::prepare(
        &loaded.project_root,
        &artifact.effects,
        crate::prepare_effects::Target::for_export(target.as_str()),
    )?;
    for (name, path) in &shaders {
        if resources
            .insert(name.clone(), Resource::copy(path.to_path_buf()))
            .is_some()
        {
            return Err(io::Error::other(format!(
                "resource conflicts with generated effect shader: {name}"
            )));
        }
    }
    if let Some(name) = text.keys().find(|name| resources.contains_key(*name)) {
        return Err(io::Error::other(format!(
            "text and resources both define {name}"
        )));
    }
    fs::create_dir_all(staging)?;
    let result = {
        let mut manifest = Distribution {
            game_id: game_id(&loaded.project_root)?,
            volumes: Vec::new(),
            text: None,
            resources: vec![],
            loose: None,
        };
        let mut asset_bytes = 0;
        let mut index = (web_resources && artifact.profile == BuildProfile::Release).then(|| {
            reel_package::distribution::WebManifest {
                version: reel_package::distribution::WebManifest::VERSION,
                code: [0; 2],
                media: BTreeMap::new(),
                ranges: Vec::new(),
            }
        });
        let release = artifact.profile == BuildProfile::Release;
        if release {
            let mut writer = ArchiveWriter::new(
                File::create_new(staging.join("game.rtp"))?,
                ArchiveKind::Text,
            )?
            .with_game_id(&manifest.game_id)?;
            let pool = artifact
                .text_pool
                .as_ref()
                .ok_or_else(|| io::Error::other("release export requires external text"))?;
            asset_bytes += writer
                .add_raw(TEXT_POOL_ENTRY, &mut pool.as_slice())?
                .length;
            for (name, file) in &text {
                asset_bytes += writer.add_raw(name, &mut File::open(file)?)?.length;
            }
            finish_volume(writer, &mut manifest, &mut index)?;
            manifest.text = Some("game.rtp".into());
        }
        let mut reused = 0;
        if release {
            let volumes = Volumes {
                previous: previous.as_deref().unwrap_or(output),
                staging,
                target,
                cap: volume_cap.unwrap_or_else(|| volume_limit(target)),
            };
            let (size, hits) =
                volumes.pack(&mut manifest, &resources, &mut index, options.progress)?;
            asset_bytes += size;
            reused = hits;
        } else {
            fs::create_dir_all(staging.join("resources"))?;
            for (n, (name, resource)) in resources.iter().enumerate() {
                let path = if reel_engine::localization::language(name).is_some() {
                    staging.join(name)
                } else {
                    staging.join("resources").join(name)
                };
                fs::create_dir_all(parent_dir(&path)?)?;
                let mut file = File::create_new(&path)?;
                resource.write(name, target, &mut file, MEMORY_BYTES)?;
                asset_bytes += file.metadata()?.len();
                (options.progress)(n + 1, resources.len());
            }
            for (name, file) in &text {
                asset_bytes += copy(file, &staging.join("resources").join(name))?;
            }
            manifest.loose = Some(LooseResources::Directory("resources".into()));
            sources(loaded, staging)?;
        }
        let encoded = artifact.encode(Some(&manifest)).map_err(io::Error::other)?;
        File::create_new(staging.join(MAIN_PACKAGE))?.write_all(&encoded)?;
        if let Some(mut index) = index {
            index.code = [
                encoded.len() as u64,
                (encoded.len() - artifact.body_bytes()) as u64,
            ];
            asset_bytes += web::write_index(index, staging)?;
        }
        Exported {
            kind: ExportKind::Directory,
            reused,
            files: resources.len() + text.len(),
            bytes: encoded.len() as u64 + asset_bytes,
        }
    };
    Ok(result)
}
