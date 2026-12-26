//! Apply resource selection once, then choose an explicit conversion or the
//! default for the logical path. Export and preview use the same recipes.
pub(crate) mod webp;
use crate::{input::hash_file, resource_files};
use globset::{GlobBuilder, GlobMatcher};
use reel_package::resource_target::ResourceTarget;
use reel_player::assets::SelectedFiles;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Read, Seek},
    path::{Path, PathBuf},
    sync::{Arc, OnceLock, atomic::{AtomicBool, Ordering}},
};

/// Maximum conversion workspace used by automatic project commands (512 MiB).
/// Image conversion reserves its complete pixel/workspace estimate before decode;
/// audio uses its streaming decoder and encoder's shared budget pool.
pub const MEMORY_BYTES: u64 = 512 << 20;

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Configuration {
    #[serde(default)]
    targets: BTreeMap<String, Vec<RuleInput>>,
}

impl Configuration {
    fn rules(mut self, target: &ResourceTarget) -> impl Iterator<Item = (&str, usize, RuleInput)> {
        target.overlays().flat_map(move |name| {
            self.targets
                .remove(name)
                .unwrap_or_default()
                .into_iter()
                .enumerate()
                .map(move |(index, input)| (name, index + 1, input))
        })
    }
}

#[derive(Deserialize)]
#[serde(tag = "convert", rename_all = "lowercase", deny_unknown_fields)]
enum RuleInput {
    Copy {
        #[serde(rename = "match")]
        pattern: String,
    },
    Webp {
        #[serde(rename = "match")]
        pattern: String,
        scale: Option<f64>,
        max_size: Option<[u32; 2]>,
        trim: Option<bool>,
    },
    Opus {
        #[serde(rename = "match")]
        pattern: String,
        bitrate: Option<u32>,
    },
    Video {
        #[serde(rename = "match")]
        pattern: String,
        size: [u32; 2],
        bitrate: Option<u32>,
        #[serde(default)]
        alpha_layout: crate::prepare_video::AlphaLayout,
    },
    Font {
        #[serde(rename = "match")]
        pattern: String,
        #[serde(default)]
        unicode: Vec<String>,
        #[serde(default)]
        text: Vec<String>,
    },
}

#[derive(Serialize, Clone)]
#[serde(tag = "convert", rename_all = "lowercase")]
enum Recipe {
    Copy,
    Webp {
        scale: f64,
        max_size: Option<[u32; 2]>,
        trim: bool,
    },
    Opus {
        bitrate: Option<u32>,
        voice: bool,
    },
    Video {
        size: [u32; 2],
        bitrate: u32,
        alpha_layout: crate::prepare_video::AlphaLayout,
    },
    Font {
        characters: Arc<BTreeSet<u32>>,
    },
}

struct Rule {
    matcher: GlobMatcher,
    recipe: Recipe,
}

impl RuleInput {
    fn pattern(&self) -> &str {
        match self {
            Self::Copy { pattern }
            | Self::Webp { pattern, .. }
            | Self::Opus { pattern, .. }
            | Self::Video { pattern, .. }
            | Self::Font { pattern, .. } => pattern,
        }
    }

    fn matcher(&self) -> io::Result<GlobMatcher> {
        let pattern = self.pattern();
        if pattern.is_empty() || pattern.contains('\\') || pattern.starts_with('/') {
            return Err(invalid(
                "match must be a nonempty relative glob using '/' separators",
            ));
        }
        Ok(GlobBuilder::new(pattern)
            .literal_separator(true)
            .backslash_escape(false)
            .build()
            .map_err(invalid)?
            .compile_matcher())
    }

    fn compile(self, root: &Path) -> io::Result<Rule> {
        let matcher = self.matcher()?;
        let recipe = match self {
            Self::Copy { .. } => Recipe::Copy,
            Self::Webp {
                scale,
                max_size,
                trim,
                ..
            } => {
                let scale = scale.unwrap_or(1.0);
                if !scale.is_finite()
                    || scale <= 0.0
                    || max_size.is_some_and(|size| size.contains(&0))
                {
                    return Err(invalid("WebP scale and max_size must be positive"));
                }
                Recipe::Webp {
                    scale,
                    max_size,
                    trim: trim.unwrap_or(true),
                }
            }
            Self::Font { unicode, text, .. } => Recipe::Font {
                characters: Arc::new(font_characters(root, unicode, text)?),
            },
            Self::Video {
                size,
                bitrate,
                alpha_layout,
                ..
            } => {
                let bitrate = bitrate.unwrap_or(4_000_000);
                if size.iter().any(|&value| value < 2) || !(16_000..=100_000_000).contains(&bitrate)
                {
                    return Err(invalid(
                        "video size dimensions must be at least two and bitrate 16000..100000000",
                    ));
                }
                Recipe::Video {
                    size,
                    bitrate,
                    alpha_layout,
                }
            }
            Self::Opus { bitrate, .. } => {
                if bitrate.is_some_and(|v| !(6_000..=512_000).contains(&v)) {
                    return Err(invalid(
                        "opus bitrate must be between 6000 and 512000 bits per second",
                    ));
                }
                Recipe::Opus {
                    bitrate,
                    voice: false,
                }
            }
        };
        Ok(Rule { matcher, recipe })
    }
}

fn invalid(message: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.to_string())
}

fn font_characters(
    root: &Path,
    ranges: Vec<String>,
    patterns: Vec<String>,
) -> io::Result<BTreeSet<u32>> {
    let mut characters = BTreeSet::new();
    let scalar = |text: &str| -> io::Result<u32> {
        u32::from_str_radix(text.strip_prefix("U+").unwrap_or(text), 16)
            .ok()
            .filter(|&value| value <= 0x10ffff)
            .ok_or_else(|| invalid(format!("invalid Unicode scalar: {text}")))
    };
    for range in ranges {
        let (start, end) = range.split_once('-').unwrap_or((&range, &range));
        let (start, end) = (scalar(start)?, scalar(end)?);
        if start > end {
            return Err(invalid(format!("reversed Unicode range: {range}")));
        }
        characters.extend((start..=end).filter(|&value| char::from_u32(value).is_some()));
    }
    let mut files = BTreeSet::new();
    for pattern in patterns {
        let path = Path::new(&pattern);
        if pattern.is_empty()
            || pattern.contains('\\')
            || path
                .components()
                .any(|part| !matches!(part, std::path::Component::Normal(_)))
        {
            return Err(invalid(
                "font text globs must be relative paths using '/' separators",
            ));
        }
        let matcher = GlobBuilder::new(&pattern)
            .literal_separator(true)
            .backslash_escape(false)
            .build()
            .map_err(invalid)?
            .compile_matcher();
        let mut base = root.to_path_buf();
        for part in pattern.split('/') {
            if part.contains(['*', '?', '[', '{']) {
                break;
            }
            base.push(part);
        }
        let mut matched = false;
        for entry in walkdir::WalkDir::new(base).follow_root_links(false) {
            let entry = entry?;
            if entry.file_type().is_file()
                && matcher.is_match(entry.path().strip_prefix(root).unwrap())
            {
                files.insert(entry.into_path());
                matched = true;
            }
        }
        if !matched {
            return Err(invalid(format!(
                "font text glob matched no files: {pattern}"
            )));
        }
    }
    for file in files {
        let text = fs::read_to_string(&file)?;
        characters.extend(text.chars().map(u32::from));
        for rest in text.split("\\u{").skip(1) {
            if let Some((hex, _)) = rest.split_once('}')
                && let Ok(value) = u32::from_str_radix(hex, 16)
                && char::from_u32(value).is_some()
            {
                characters.insert(value);
            }
        }
    }
    if characters.is_empty() {
        return Err(invalid(
            "font rules require nonempty unicode ranges or text files",
        ));
    }
    Ok(characters)
}

fn configuration(root: &Path) -> io::Result<Configuration> {
    let path = root.join("resources.toml");
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(Configuration::default());
        }
        Err(error) => return Err(error),
    };
    let config: Configuration =
        toml::from_str(&text).map_err(|error| invalid(format!("{}: {error}", path.display())))?;
    for name in config.targets.keys() {
        ResourceTarget::parse(name)
            .map_err(|error| invalid(format!("{}: targets.{name}: {error}", path.display())))?;
    }
    Ok(config)
}

fn rule_error(root: &Path, target: &str, position: usize, error: io::Error) -> io::Error {
    invalid(format!(
        "{}: targets.{target}[{position}]: {error}",
        root.join("resources.toml").display()
    ))
}

fn rules(root: &Path, target: &ResourceTarget) -> io::Result<Vec<Rule>> {
    let mut selected = Vec::new();
    for (name, position, input) in configuration(root)?.rules(target) {
        let rule = input
            .compile(root)
            .map_err(|error| rule_error(root, name, position, error))?;
        if name == "vita"
            && let Recipe::Video { size, .. } = &rule.recipe
            && size
                .iter()
                .zip(reel_media::video::VITA_VIDEO_DIMENSIONS)
                .any(|(&requested, maximum)| requested > maximum)
        {
            let [width, height] = reel_media::video::VITA_VIDEO_DIMENSIONS;
            return Err(rule_error(
                root,
                name,
                position,
                invalid(format!(
                    "Vita video size must fit within [{width}, {height}]"
                )),
            ));
        }
        selected.push(rule);
    }
    Ok(selected)
}

fn preview_directory(files: &mut SelectedFiles) -> io::Result<&Path> {
    if files.temporary.is_none() {
        files.temporary = Some(tempfile::tempdir()?);
    }
    Ok(files.temporary.as_ref().unwrap().path())
}

pub(crate) fn temporary(files: &mut SelectedFiles, ext: &str) -> io::Result<PathBuf> {
    let n = files.files.len();
    Ok(preview_directory(files)?.join(format!("{n}.{ext}")))
}

pub(crate) struct Resource {
    pub source: PathBuf,
    recipe: Recipe,
}

pub(crate) fn select(
    root: &Path,
    target: &ResourceTarget,
    selected: BTreeMap<String, PathBuf>,
) -> io::Result<BTreeMap<String, Resource>> {
    let rules = rules(root, target)?;
    let mut resources = BTreeMap::new();
    for (name, source) in selected {
        if reel_engine::localization::language(&name).is_some() {
            resources.insert(name, Resource::copy(source));
            continue;
        }
        let recipe = rules
            .iter()
            .find(|rule| rule.matcher.is_match(&name))
            .map(|rule| &rule.recipe);
        let recipe = match recipe {
            Some(Recipe::Copy) | None if webp::matches(Path::new(&name)) => &Recipe::Webp {
                scale: 1.,
                max_size: None,
                trim: true,
            },
            Some(Recipe::Opus { bitrate, .. }) => &Recipe::Opus {
                bitrate: *bitrate,
                voice: crate::prepare_audio::voice(&name),
            },
            Some(Recipe::Copy) | None if crate::prepare_audio::matches(&name) => &Recipe::Opus {
                bitrate: None,
                voice: crate::prepare_audio::voice(&name),
            },
            Some(recipe) => recipe,
            None => &Recipe::Copy,
        };
        resources.insert(
            name,
            Resource {
                source,
                recipe: recipe.clone(),
            },
        );
    }
    Ok(resources)
}

impl Resource {
    pub fn copy(source: PathBuf) -> Self {
        Self {
            source,
            recipe: Recipe::Copy,
        }
    }

    pub fn extension(&self) -> Option<&'static str> {
        match self.recipe {
            Recipe::Copy => None,
            Recipe::Webp { .. } => Some("webp"),
            Recipe::Opus { .. } => Some("ogg"),
            Recipe::Video { .. } => Some("mp4"),
            Recipe::Font { .. } => Some("ttf"),
        }
    }

    pub fn kind(&self) -> &'static str {
        match self.recipe {
            Recipe::Webp { .. } => "image",
            Recipe::Opus { .. } => "audio",
            Recipe::Video { .. } => "video",
            Recipe::Copy if has_mp4_extension(&self.source) => "video",
            _ => "data",
        }
    }

    pub fn fingerprint(&self, target: &ResourceTarget) -> io::Result<[u8; 64]> {
        let recipe = &self.recipe;
        let mut hash = blake3::Hasher::new();
        hash.update(b"Reel release recipe 3\0");
        hash.update(target.as_str().as_bytes());
        hash.update(converter_identity(recipe).as_bytes());
        serde_json::to_writer(&mut hash, recipe).map_err(io::Error::other)?;
        if matches!(recipe, Recipe::Video { .. }) {
            hash.update(crate::prepare_video::external_tools_identity()?.as_bytes());
        }
        let mut key = [0; 64];
        key[..32].copy_from_slice(hash_file(&self.source)?.as_bytes());
        key[32..].copy_from_slice(hash.finalize().as_bytes());
        Ok(key)
    }

    pub fn validate_copy(&self, name: &str, target: &ResourceTarget) -> io::Result<()> {
        let source = &self.source;
        let recipe = &self.recipe;
        // Browser decoders determine support for unconverted media on the Web.
        if target.as_str() != "web" && matches!(recipe, Recipe::Copy) && has_mp4_extension(&source)
        {
            let mut file = io::BufReader::new(File::open(source)?);
            let source_bytes = file.get_ref().metadata()?.len();
            let validation = if target.as_str() != "vita" {
                reel_media::video::validate_desktop_mp4(file, source_bytes)
            } else if has_mp4_header(&mut file)? {
                reel_media::video::validate_vita_mp4(file, source_bytes)
            } else {
                Ok(())
            };
            validation.map_err(|error| {
                invalid(format!(
                    "resource {name:?} for {} ({}): {error}. Use convert = \"video\" in [[targets.{}]] to prepare it",
                    target.as_str(), source.display(), target.as_str()
                ))
            })?;
        }
        Ok(())
    }

    /// Reserve pixels and filters, font data or one streaming audio pipeline.
    /// Raw copies and external video encoders run on the ordered writer.
    pub fn parallel_workspace(&self, name: &str) -> io::Result<Option<u64>> {
        let bytes = match &self.recipe {
            Recipe::Webp {
                scale, max_size, ..
            } => image::ImageReader::open(&self.source)
                .and_then(|reader| reader.with_guessed_format())
                .and_then(|reader| reader.into_dimensions().map_err(invalid))
                .map(|(w, h)| {
                    // Reserve a whole number of RGBA working surfaces. Scaling
                    // can hold three float buffers at the larger resolution.
                    let bytes = if *scale == 1. && max_size.is_none() {
                        32
                    } else {
                        48
                    };
                    let factor = scale.max(1.).ceil() as u64;
                    (u64::from(w) * u64::from(h))
                        .saturating_mul(factor)
                        .saturating_mul(factor)
                        .saturating_mul(bytes)
                        .saturating_add(1 << 20)
                }),
            Recipe::Font { characters } => self.source.metadata().map(|file| {
                file.len()
                    .saturating_mul(16)
                    .saturating_add(characters.len() as u64 * 128 + (16 << 20))
            }),
            Recipe::Opus { .. } => crate::prepare_audio::workspace(&self.source),
            Recipe::Video { .. } | Recipe::Copy => return Ok(None),
        };
        bytes
            .map(|n| Some(n.min(MEMORY_BYTES)))
            .map_err(|e| self.conversion_error(name, e))
    }

    fn conversion_error(&self, name: &str, error: io::Error) -> io::Error {
        io::Error::other(format!(
            "resource {name:?} ({}): {error}",
            self.source.display()
        ))
    }

    pub fn write(
        &self,
        name: &str,
        target: &ResourceTarget,
        output: &mut dyn io::Write,
        memory_bytes: u64,
        cancelled: Option<&AtomicBool>,
    ) -> io::Result<()> {
        let source = &self.source;
        let vita = target.as_str() == "vita";
        match &self.recipe {
            Recipe::Webp {
                scale,
                max_size,
                trim,
            } => webp::prepare(source, output, memory_bytes, *scale, *max_size, *trim, vita),
            Recipe::Font { characters } => {
                crate::prepare_font::prepare(source, output, characters, memory_bytes)
            }
            Recipe::Video {
                size,
                bitrate,
                alpha_layout,
            } => crate::prepare_video::prepare(
                source,
                output,
                crate::prepare_video::Options {
                    size: *size,
                    bitrate: *bitrate,
                    alpha_layout: *alpha_layout,
                },
                memory_bytes,
                cancelled,
            ),
            Recipe::Opus { bitrate, voice } => {
                crate::prepare_audio::prepare(source, output, *bitrate, *voice, memory_bytes, cancelled)
            }
            Recipe::Copy => {
                self.validate_copy(name, target)?;
                io::copy(&mut File::open(source)?, output)
            }
        }
        .map(|_| ())
        .map_err(|e| self.conversion_error(name, e))
    }
}

pub(crate) fn prepare_preview(
    root: &Path,
    resources: &Path,
    target: &ResourceTarget,
    mut prepared: SelectedFiles,
) -> io::Result<SelectedFiles> {
    let files = if resources.is_dir() {
        resource_files::selected(&resources.canonicalize()?, target)?
    } else {
        BTreeMap::new()
    };
    let mut pending = BTreeMap::new();
    for (name, resource) in select(root, target, files)? {
        if prepared.files.contains_key(&name) {
            return Err(invalid(format!(
                "resource conflicts with generated effect shader: {name}"
            )));
        }
        if let Some(ext) = resource.extension() {
            pending.insert(name, (resource, ext, OnceLock::new()));
        } else {
            resource.validate_copy(&name, target)?;
            prepared.files.insert(name, resource.source);
        }
    }
    if !pending.is_empty() {
        prepared.prepare = Some(Arc::new(Preview {
            directory: preview_directory(&mut prepared)?.to_owned(),
            target: target.clone(),
            files: pending,
        }));
    }
    Ok(prepared)
}

struct Preview {
    directory: PathBuf,
    target: ResourceTarget,
    files: BTreeMap<String, (Resource, &'static str, OnceLock<PathBuf>)>,
}

impl reel_player::assets::PrepareFile for Preview {
    fn pending(&self, name: &str) -> bool {
        self.files.get(name).is_some_and(|(_, _, path)| path.get().is_none())
    }

    fn resolve(&self, name: &str, cancelled: &AtomicBool) -> io::Result<Option<&Path>> {
        let Some((resource, ext, ready)) = self.files.get(name) else {
            return Ok(None);
        };
        if ready.get().is_none() {
            let mut temp = tempfile::Builder::new()
                .suffix(&format!(".{ext}"))
                .tempfile_in(&self.directory)?;
            resource.write(name, &self.target, temp.as_file_mut(), MEMORY_BYTES, Some(cancelled))?;
            if cancelled.load(Ordering::Acquire) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let (_, path) = temp.keep().map_err(|error| error.error)?;
            ready.set(path).expect("one preview conversion worker");
        }
        Ok(ready.get().map(PathBuf::as_path))
    }
}

pub(crate) fn has_mp4_extension(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("mp4"))
}

/// Recognize the normal MP4 header while leaving the input at its start.
pub(crate) fn has_mp4_header(input: &mut (impl Read + Seek)) -> io::Result<bool> {
    let mut header = [0; 8];
    let mp4 = match input.read_exact(&mut header) {
        Ok(()) => {
            &header[4..] == b"ftyp" && u32::from_be_bytes(header[..4].try_into().unwrap()) >= 16
        }
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => false,
        Err(error) => return Err(error),
    };
    input.rewind()?;
    Ok(mp4)
}

fn converter_identity(recipe: &Recipe) -> &'static str {
    use crate::conversion_identity as identity;
    match recipe {
        Recipe::Copy => "copy",
        Recipe::Webp { .. } => identity::for_kind("webp"),
        Recipe::Opus { .. } => identity::for_kind("opus"),
        Recipe::Video { .. } => identity::for_kind("video"),
        Recipe::Font { .. } => identity::for_kind("font"),
    }
}

#[cfg(test)]
mod tests;
