//! Build a relocatable author export through the ordinary ASB/AssetIo path.
use crate::{BuildProfile, PreparedCode, project::Loaded, resource_conversion, resource_files};
use reel_package::{
    archive::{ArchiveKind, ArchiveWriter},
    distribution::{Distribution, LooseResources, MAIN_PACKAGE, TEXT_POOL_ENTRY, relative_path},
    resource_target::ResourceTarget,
};
use serde::de::DeserializeOwned;
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Write},
    num::{NonZeroU32, NonZeroU64},
    path::{Path, PathBuf},
};

use reel_player::distribution::read_manifest;

mod android;
pub(crate) mod desktop;
mod vita;
mod web;

pub use vita::export_vita;

/// Check the names of the platform sections before a full export is needed.
pub fn check_config(project: &Path) -> io::Result<()> {
    read_config(project).map(|_| ())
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

/// Resolve the content-addressed sidecars for a standalone ASB build.
pub fn build_manifest(
    catalogs: &crate::localization::PreparedCatalogs,
    effects: Option<&Path>,
) -> io::Result<Option<Distribution>> {
    if catalogs.archive.is_none() && effects.is_none() {
        return Ok(None);
    }
    let name = |path: &Path| {
        path.file_name()
            .and_then(|s| s.to_str())
            .map(str::to_owned)
            .ok_or_else(|| io::Error::other("archive filename must be UTF-8"))
    };
    Ok(Some(Distribution {
        text: catalogs.archive.as_deref().map(name).transpose()?,
        resources: effects.map(name).transpose()?.into_iter().collect(),
        catalogs: catalogs.catalogs.clone(),
        loose: Some(LooseResources::Project),
        vita_script_memory_mib: None,
    }))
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

    /// Resolve the implicit runtime from the installed tool bundle.
    pub fn default_for_target(target: &ResourceTarget) -> io::Result<Option<Self>> {
        let host = std::env::consts::OS;
        match target.as_str() {
            name @ ("web" | "android") => {
                let runtime = std::env::current_exe()?
                    .with_file_name("runtimes")
                    .join(name);
                if runtime.is_dir() {
                    return Ok(Some(Self::Directory(runtime)));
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
        Ok(Some(Self::Executable(player)))
    }
}

pub struct ExportOptions {
    pub output: PathBuf,
    pub overwrite: bool,
    pub resources: Vec<Mount>,
    pub text: Vec<Mount>,
    /// Source-resource variants to select before writing either export profile.
    pub resource_target: ResourceTarget,
    pub pack_bytes: NonZeroU64,
    /// Platform runtime to copy into a release export. `None` exports game data.
    pub runtime: Option<Runtime>,
}

fn volume_name(number: usize) -> String {
    if number == 1 {
        "resources.rpk".to_owned()
    } else {
        format!("resources-{number:03}.rpk")
    }
}

fn resource_volumes(
    files: &BTreeMap<String, PathBuf>,
    staging: &Path,
    target: u64,
    web: bool,
) -> io::Result<(Vec<String>, u64)> {
    let mut names = vec![volume_name(1)];
    let mut writer = ArchiveWriter::new_lz4hc(
        File::create(staging.join(&names[0]))?,
        ArchiveKind::Resources,
    )?;
    let mut bytes = 0;
    let mut index = web.then(|| reel_package::distribution::WebManifest {
        version: 1,
        assets: BTreeMap::new(),
    });
    for (name, path) in files {
        if let Some(index) = &mut index
            && let Some(length) = web::stage_media(index, staging, name, path)?
        {
            bytes += length;
            continue;
        }
        let mut file = File::open(path)?;
        if !writer.is_empty() && writer.encoded_len_after(name, file.metadata()?.len())? > target {
            writer.finish()?.sync_all()?;
            let volume = volume_name(names.len() + 1);
            writer = ArchiveWriter::new_lz4hc(
                File::create(staging.join(&volume))?,
                ArchiveKind::Resources,
            )?;
            names.push(volume);
        }
        let entry = if web
            || (resource_conversion::has_mp4_extension(path)
                && resource_conversion::has_mp4_header(&mut file)?)
        {
            // Web byte ranges and native MP4 seeks address the payload directly.
            writer.add_raw(name, &mut file)?
        } else {
            writer.add(name, &mut file)?
        };
        bytes += entry.length;
    }
    writer.finish()?.sync_all()?;
    if let Some(index) = index {
        bytes += web::write_index(index, staging, &names)?;
    }
    Ok((names, bytes))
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
    /// Number of selected resources, text files and language catalogs.
    pub files: usize,
    /// Payload size reported by the packager, including any bundled runtime.
    pub bytes: u64,
}

fn copy(file: &Path, target: &Path) -> io::Result<u64> {
    fs::create_dir_all(target.parent().unwrap())?;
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

fn export_directory(
    loaded: &Loaded,
    path: &Path,
    manifest: &Path,
    overwrite: bool,
) -> io::Result<PathBuf> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let parent = parent.canonicalize()?;
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::other("export output needs a directory name"))?;
    let requested_output = parent.join(name);
    let output = match fs::symlink_metadata(&requested_output) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(io::Error::other("export output must not be a link"));
        }
        Ok(_) => requested_output.canonicalize()?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => requested_output,
        Err(error) => return Err(error),
    };
    for file in &loaded.files {
        if file.canonicalize()?.starts_with(&output) {
            return Err(io::Error::other(
                "export output contains an input source file",
            ));
        }
    }
    if output.exists() {
        if !overwrite {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "export exists; pass --overwrite to replace it",
            ));
        }
        validate_previous_export(&output, manifest)?;
    }
    Ok(output)
}

const ANDROID_APK: &str = "game-unsigned.apk";
/// Unsigned Play bundle produced by the Android exporter.
pub const ANDROID_BUNDLE: &str = "game-unsigned.aab";

/// Identify an ordered list of flat package files independently of their installation path.
fn package_revision(paths: &[PathBuf]) -> io::Result<String> {
    let mut id = blake3::Hasher::new();
    for path in paths {
        id.update(path.file_name().unwrap().as_encoded_bytes());
        id.update(&[0]);
        id.update(crate::input::hash_file(path)?.as_bytes());
    }
    Ok(id.finalize().to_hex().to_string())
}

fn validate_previous_export(output: &Path, manifest: &Path) -> io::Result<()> {
    if manifest == Path::new(ANDROID_APK) {
        return android::validate_output(output);
    }
    read_manifest(&output.join(manifest)).map(|_| ())
}

#[derive(Clone, Copy)]
enum Application {
    Web,
    Android,
}

/// Export game data, optionally packaging a supplied runtime in release builds.
/// Use [`export_vita`] to create a Vita installer instead of copying the runtime.
pub fn export(
    loaded: &Loaded,
    artifact: &PreparedCode<'_>,
    options: &ExportOptions,
) -> io::Result<(PathBuf, Exported)> {
    let target = &options.resource_target;
    let runtime = options
        .runtime
        .as_ref()
        .filter(|_| artifact.profile == BuildProfile::Release);
    let application = match target.as_str() {
        "web" => Some(Application::Web),
        "android" => Some(Application::Android),
        _ => None,
    };
    if let (Some(application), Some(runtime)) = (application, runtime) {
        return export_application(loaded, artifact, options, application, runtime.path());
    }
    let vita_script_memory_mib = if target.as_str() == "vita" {
        vita::script_memory_mib(&loaded.project_root)?
    } else {
        None
    };
    let desktop = runtime.and_then(|_| desktop::Target::resolve(target));
    let release = if let Some(target) = desktop {
        desktop::Release::read(&loaded.project_root, target)?
    } else {
        None
    };
    let requested = release.as_ref().map_or_else(
        || options.output.clone(),
        |release| release.output(&options.output),
    );
    let data = release
        .as_ref()
        .map_or(Path::new(""), desktop::Release::data_path);
    let manifest = data.join(MAIN_PACKAGE);
    let output = export_directory(loaded, &requested, &manifest, options.overwrite)?;
    let icon = release
        .as_ref()
        .map(|release| release.load_icon(&output))
        .transpose()?
        .flatten();
    let candidate = tempfile::Builder::new()
        .prefix(".reel-export-")
        .tempdir_in(output.parent().unwrap())?;
    let staging = candidate.path();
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
            if root.starts_with(&output) || output.starts_with(&root) {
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
        &output,
        &staging.join(data),
        StageOptions {
            // A data-only Web release still needs range-addressable resources.
            web_resources: matches!(application, Some(Application::Web)),
            vita_script_memory_mib,
            ..Default::default()
        },
    )?;
    for (name, file) in runtime_files {
        result.bytes += copy(&file, &runtime_dir.join(name))?;
    }
    if let Some(release) = release {
        release.write(staging, icon, &mut result)?;
    }
    publish_directory(staging, &output, &manifest, options.overwrite)?;
    Ok((requested, result))
}

fn export_application(
    loaded: &Loaded,
    artifact: &PreparedCode<'_>,
    options: &ExportOptions,
    application: Application,
    runtime: &Path,
) -> io::Result<(PathBuf, Exported)> {
    let manifest = Path::new(match application {
        Application::Android => ANDROID_APK,
        Application::Web => MAIN_PACKAGE,
    });
    let output = export_directory(loaded, &options.output, manifest, options.overwrite)?;
    let runtime = runtime.canonicalize()?;
    if runtime.starts_with(&output) || output.starts_with(&runtime) {
        return Err(io::Error::other("export output overlaps the runtime"));
    }
    let candidate = tempfile::Builder::new()
        .prefix(".reel-app-")
        .tempdir_in(output.parent().unwrap())?;
    let staging = candidate.path().join("release");
    let project = &loaded.project_root;
    let result = match application {
        Application::Android => {
            let config = read_section::<android::Config>(project, "android")?.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "distribution.toml [android] is required for an Android application export",
                )
            })?;
            fs::create_dir(&staging)?;
            android::package(&config, &runtime, &staging, |data, volume_cap| {
                stage_export(
                    loaded,
                    artifact,
                    options,
                    &output,
                    data,
                    StageOptions {
                        volume_cap,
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
                &output,
                &staging,
                StageOptions {
                    web_resources: true,
                    ..Default::default()
                },
            )?;
            web::package(&config, &runtime, &staging, &mut result)?;
            result.kind = ExportKind::Website;
            result
        }
    };
    publish_directory(&staging, &output, manifest, options.overwrite)?;
    Ok((options.output.clone(), result))
}

#[derive(Default)]
struct StageOptions {
    web_resources: bool,
    vita_script_memory_mib: Option<NonZeroU32>,
    volume_cap: Option<u64>,
}

fn stage_export(
    loaded: &Loaded,
    artifact: &PreparedCode<'_>,
    options: &ExportOptions,
    output: &Path,
    staging: &Path,
    stage: StageOptions,
) -> io::Result<Exported> {
    let StageOptions {
        web_resources,
        vita_script_memory_mib,
        volume_cap,
    } = stage;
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
    let mut resources =
        crate::resource_conversion::prepare_selected(&loaded.project_root, target, resources)?
            .files;
    crate::prepare_effects::merge(
        &mut resources,
        crate::prepare_effects::prepare(
            &loaded.project_root,
            &artifact.effects,
            crate::prepare_effects::Target::for_export(target.as_str()),
        )?,
        None,
    )?;
    if resources.values().any(|path| path.starts_with(output)) {
        return Err(io::Error::other(
            "export output contains a prepared resource input",
        ));
    }
    if let Some(name) = text.keys().find(|name| resources.contains_key(*name)) {
        return Err(io::Error::other(format!(
            "text and resources both define {name}"
        )));
    }
    let catalogs = crate::localization::bundle_project(&loaded.project_root, &artifact.catalogs)?;
    for key in catalogs.files.keys() {
        if resources.contains_key(key) || text.contains_key(key) {
            return Err(io::Error::other(format!(
                "project language catalog conflicts with an explicit resource or text mount: {key}"
            )));
        }
    }
    fs::create_dir_all(staging)?;
    let result = {
        let mut manifest = Distribution {
            text: None,
            resources: vec![],
            catalogs: catalogs.catalogs,
            loose: None,
            vita_script_memory_mib,
        };
        let mut asset_bytes = 0;
        let release = artifact.profile == BuildProfile::Release;
        if release || !catalogs.files.is_empty() {
            let mut writer = ArchiveWriter::new(
                File::create_new(staging.join("game.rtp"))?,
                ArchiveKind::Text,
            )?;
            if release {
                let pool = artifact
                    .text_pool
                    .as_ref()
                    .ok_or_else(|| io::Error::other("release export requires external text"))?;
                asset_bytes += writer.add(TEXT_POOL_ENTRY, &mut pool.as_bytes())?.length;
                for (name, file) in &text {
                    asset_bytes += writer.add(name, &mut File::open(file)?)?.length;
                }
            }
            for (name, text) in &catalogs.files {
                asset_bytes += writer.add(name, &mut text.as_bytes())?.length;
            }
            writer.finish()?.sync_all()?;
            manifest.text = Some("game.rtp".into());
        }
        if release {
            let (volumes, bytes) = resource_volumes(
                &resources,
                staging,
                options.pack_bytes.get().min(volume_cap.unwrap_or(u64::MAX)),
                web_resources,
            )?;
            manifest.resources = volumes;
            asset_bytes += bytes;
        } else {
            fs::create_dir_all(staging.join("resources"))?;
            for (name, file) in resources.iter().chain(text.iter()) {
                asset_bytes += copy(file, &staging.join("resources").join(name))?;
            }
            manifest.loose = Some(LooseResources::Directory("resources".into()));
            sources(loaded, staging)?;
        }
        let encoded = artifact
            .encode_with_resources(&manifest, |path| {
                resources.contains_key(path) || text.contains_key(path)
            })
            .map_err(io::Error::other)?;
        File::create_new(staging.join(MAIN_PACKAGE))?.write_all(&encoded)?;
        if release && web_resources {
            web::check_startup(staging)?;
        }
        Exported {
            kind: ExportKind::Directory,
            files: resources.len() + text.len() + catalogs.files.len(),
            bytes: encoded.len() as u64 + asset_bytes,
        }
    };
    Ok(result)
}

fn publish_directory(
    staging: &Path,
    output: &Path,
    manifest: &Path,
    overwrite: bool,
) -> io::Result<()> {
    // Build every file before touching the previous export. Both renames stay
    // on the same filesystem; rollback keeps the old output if publication fails.
    let backup = tempfile::Builder::new()
        .prefix(".reel-previous-")
        .tempdir_in(output.parent().unwrap())?;
    let old = backup.path().join("export");
    let replacing = output.exists();
    if replacing && !overwrite {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "another export created the output; pass --overwrite to replace it",
        ));
    }
    if replacing {
        validate_previous_export(output, manifest)?;
        fs::rename(output, &old)?;
    }
    if let Err(error) = fs::rename(staging, output) {
        if replacing && let Err(restore) = fs::rename(&old, output) {
            let retained = backup.keep();
            return Err(io::Error::other(format!(
                "{error}; restoring previous export failed: {restore}; previous export retained at {}",
                retained.join("export").display()
            )));
        }
        return Err(error);
    }
    backup.close()
}
