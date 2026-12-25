//! Apply resource selection once, then choose an explicit conversion or the
//! default for the logical path. Export and preview use the same recipes.
pub(crate) mod webp;
use crate::{input::hash_file, resource_files};
use globset::{GlobBuilder, GlobMatcher};
use reel_package::resource_target::ResourceTarget;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Read, Seek},
    path::{Path, PathBuf},
};

/// Maximum conversion workspace used by automatic project commands (512 MiB).
/// Image conversion reserves its complete pixel/workspace estimate before decode;
/// audio uses its streaming decoder and encoder's shared budget pool.
pub const MEMORY_BYTES: u64 = 512 << 20;

/// Aggregate work for a preparation invocation; byte counts cover selected files.
#[derive(Default, Debug, Serialize)]
pub struct Report {
    /// Resources converted during this invocation.
    pub converted: usize,
    /// Previously prepared resources reused by content identity.
    pub reused: usize,
    /// Resources whose selected source is consumed directly.
    pub unchanged: usize,
    /// Selected original payload length, before conversion.
    pub source_bytes: u64,
    /// Selected prepared or unchanged payload length.
    pub output_bytes: u64,
    /// Peak image reservation, audio budget use or video workspace estimate.
    /// External media codec allocations and thread stacks are not metered here.
    pub workspace_bytes: u64,
}

/// A complete selected resource view for development reads or packaging.
pub struct Prepared {
    /// Logical author paths mapped to immutable prepared files or selected sources.
    pub files: BTreeMap<String, PathBuf>,
    /// Actual work performed by this invocation.
    pub report: Report,
    /// Index published by explicit preparation or export for a configured target.
    pub index: Option<PathBuf>,
}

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

#[derive(Serialize)]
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
        characters: BTreeSet<u32>,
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
                characters: font_characters(root, unicode, text)?,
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

/// The first matching entry in the selected targets' resource rules.
#[derive(Serialize)]
pub struct RuleMatch {
    /// Name of the target table containing the rule.
    pub target: String,
    /// One-based position within that target table.
    pub position: usize,
    /// Logical-path glob as written in `resources.toml`.
    pub pattern: String,
}

/// Resolve one resource and report its first matching rule without preparing it.
pub fn explain(
    root: &Path,
    target: &ResourceTarget,
    logical: &str,
) -> io::Result<(PathBuf, Option<RuleMatch>)> {
    let resources = target.clone().directory(root.join("resources"));
    let source = resources.find_file(logical)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("resource not found: {logical}"),
        )
    })?;
    // Match globs before recipe preparation, which can read source text for fonts.
    for (name, position, input) in configuration(root)?.rules(target) {
        let matcher = input
            .matcher()
            .map_err(|error| rule_error(root, name, position, error))?;
        if matcher.is_match(logical) {
            return Ok((
                source,
                Some(RuleMatch {
                    target: name.to_owned(),
                    position,
                    pattern: input.pattern().to_owned(),
                }),
            ));
        }
    }
    Ok((source, None))
}

/// Convert project artwork for the same runtime reader used by packaged games.
pub(crate) fn prepare_preview(
    root: &Path,
    resources: &Path,
    target: &ResourceTarget,
) -> io::Result<Prepared> {
    prepare_with_rules(
        root,
        target,
        directory_files(target, resources)?,
        MEMORY_BYTES,
        rules(root, target)?,
        converter_identity,
    )
}

/// Prepare the project with an explicit workspace limit in bytes.
/// Existing immutable cache objects are reused regardless of this invocation's
/// limit because reusing a file performs no image or audio conversion.
pub fn prepare_project_with_limit(
    root: &Path,
    target: &ResourceTarget,
    memory_bytes: u64,
) -> io::Result<Prepared> {
    let selected = directory_files(target, &root.join("resources"))?;
    prepare_with_identity(root, target, selected, memory_bytes, converter_identity)
}

fn directory_files(target: &ResourceTarget, root: &Path) -> io::Result<BTreeMap<String, PathBuf>> {
    if root.is_dir() {
        // The resource walk admits regular files and directories. Resolve the
        // project root once so every selected file already has an absolute path.
        resource_files::selected(&root.canonicalize()?, target)
    } else {
        Ok(BTreeMap::new())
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

/// Prepare an already selected logical resource map, including explicit mounts.
/// Mount selection and duplicate-name validation remain the caller's responsibility.
pub fn prepare_selected(
    root: &Path,
    target: &ResourceTarget,
    mut selected: BTreeMap<String, PathBuf>,
) -> io::Result<Prepared> {
    for path in selected.values_mut() {
        *path = path.canonicalize()?;
    }
    prepare_with_identity(root, target, selected, MEMORY_BYTES, converter_identity)
}

fn converter_identity(recipe: &Recipe) -> &'static str {
    use crate::conversion_identity as identity;
    match recipe {
        Recipe::Copy => unreachable!(),
        Recipe::Webp { .. } => identity::for_kind("webp"),
        Recipe::Opus { .. } => identity::for_kind("opus"),
        Recipe::Video { .. } => identity::for_kind("video"),
        Recipe::Font { .. } => identity::for_kind("font"),
    }
}

fn prepare_with_identity<'a>(
    root: &Path,
    target: &ResourceTarget,
    selected: BTreeMap<String, PathBuf>,
    memory_bytes: u64,
    identity: impl Fn(&Recipe) -> &'a str,
) -> io::Result<Prepared> {
    let rules = rules(root, target)?;
    let publish_index = !rules.is_empty();
    let mut prepared = prepare_with_rules(root, target, selected, memory_bytes, rules, identity)?;
    if publish_index {
        let directory = root
            .canonicalize()?
            .join("build/resources")
            .join(target.as_str());
        fs::create_dir_all(&directory)?;
        let index = directory.join("index.json");
        let published = reel_storage::publish(&index, true, |file| {
            serde_json::to_writer(file, &prepared.files).map_err(io::Error::other)
        })?;
        if let Some(warning) = published.cleanup_warning {
            eprintln!("{warning}");
        }
        prepared.index = Some(index);
    }
    Ok(prepared)
}

fn prepare_with_rules<'a>(
    root: &Path,
    target: &ResourceTarget,
    selected: BTreeMap<String, PathBuf>,
    memory_bytes: u64,
    rules: Vec<Rule>,
    identity: impl Fn(&Recipe) -> &'a str,
) -> io::Result<Prepared> {
    let root = root.canonicalize()?;
    let mut prepared = Prepared {
        files: BTreeMap::new(),
        report: Report::default(),
        index: None,
    };
    let mut video_tools = None;
    for (name, source) in selected {
        let source_bytes = fs::metadata(&source)?.len();
        prepared.report.source_bytes += source_bytes;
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
        // Browser decoders determine support for unconverted media on the Web.
        if target.as_str() != "web" && matches!(recipe, Recipe::Copy) && has_mp4_extension(&source)
        {
            let mut file = io::BufReader::new(File::open(&source)?);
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
        if matches!(recipe, Recipe::Copy) {
            prepared.report.unchanged += 1;
            prepared.insert(name, source, source_bytes)?;
            continue;
        }
        let mut hash = blake3::Hasher::new();
        hash.update(b"Reel resource conversion v2\0");
        hash.update(target.as_str().as_bytes());
        hash.update(identity(recipe).as_bytes());
        hash.update(hash_file(&source)?.as_bytes());
        let objects = root.join("build/resources/objects");
        hash.update(&serde_json::to_vec(recipe).map_err(io::Error::other)?);
        if matches!(recipe, Recipe::Video { .. }) {
            if video_tools.is_none() {
                video_tools = Some(crate::prepare_video::external_tools_identity()?);
            }
            hash.update(video_tools.as_ref().unwrap().as_bytes());
        }
        let key = hash.finalize().to_hex().to_string();
        let object = objects.join(&key);
        let output_name = match recipe {
            Recipe::Webp { .. } => "resource.webp",
            Recipe::Opus { .. } => "resource.opus",
            Recipe::Video { .. } => "resource.mp4",
            Recipe::Font { .. } => "resource.ttf",
            Recipe::Copy => unreachable!(),
        };
        let output = object.join(output_name);
        let conversion_error = |error: io::Error| {
            io::Error::other(format!("resource {name:?} ({}): {error}", source.display()))
        };
        if let Ok(metadata) = fs::metadata(&output)
            && metadata.is_file()
        {
            prepared.report.reused += 1;
        } else {
            fs::create_dir_all(&objects)?;
            let staging = tempfile::Builder::new()
                .prefix(".prepare-")
                .tempdir_in(&objects)?;
            let staged_output = staging.path().join(output_name);
            let workspace = convert(
                &source,
                &staged_output,
                recipe,
                memory_bytes,
                target.as_str() == "vita",
            )
            .map_err(conversion_error)?;
            prepared.report.workspace_bytes = prepared.report.workspace_bytes.max(workspace);
            match fs::rename(staging.path(), &object) {
                Ok(()) => {}
                Err(_) if output.is_file() => {}
                Err(error) => return Err(error),
            }
            prepared.report.converted += 1;
        }
        prepared.insert(name, output.clone(), fs::metadata(&output)?.len())?;
    }
    Ok(prepared)
}

impl Prepared {
    fn insert(&mut self, name: String, path: PathBuf, bytes: u64) -> io::Result<()> {
        use std::collections::btree_map::Entry;
        match self.files.entry(name) {
            Entry::Occupied(entry) => Err(invalid(format!(
                "generated resource conflicts with {:?}",
                entry.key()
            ))),
            Entry::Vacant(entry) => {
                self.report.output_bytes += bytes;
                entry.insert(path);
                Ok(())
            }
        }
    }
}

fn convert(
    source: &Path,
    output: &Path,
    recipe: &Recipe,
    memory_bytes: u64,
    vita: bool,
) -> io::Result<u64> {
    match recipe {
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
        ),
        Recipe::Opus { bitrate, voice } => {
            crate::prepare_audio::prepare(source, output, *bitrate, *voice, memory_bytes)
        }
        Recipe::Copy => unreachable!(),
    }
}

#[cfg(test)]
mod tests;
