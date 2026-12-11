//! Prepare selected source resources while preserving their author-facing names.
//!
//! An optional project-root `resources.toml` contains ordered `[[targets.NAME]]`
//! rules. The first matching logical path selects `convert = "texture"`, `"tiles"`,
//! `"atlas"`, `"webp"`, `"qoi"`, `"raster"`, `"opus"`, `"video"`, `"font"`, or `"copy"`.
//! Unmatched resources retain their selected source file.
//! Raster rules store the decoded 8-bit sRGB samples with straight alpha.
//! `match` is a case-sensitive glob with `/` separators (`*` stays within one
//! component; `**` crosses directories). Source target selection runs first.
//! Texture `scale` changes texel density while preserving logical coordinates;
//! `size = [width, height]` instead fits artwork inside an explicit box.
//! Texture rules with `format = "rgba8"` may select `dither = "ordered"` to spread
//! linear RGB rounding across a fixed 8x8 pattern; the default is `"none"`.
//! Texture rules may opt into `mipmaps = true`; the default is a single level.
//! Vita texture rules may set `repack = true` for ordinary stage images.
//! Vita `auto` rules choose a higher-fidelity texture if BC exceeds the display
//! error threshold, using the unquantized source as reference. If 8-bit channel
//! rounding also exceeds the threshold, `auto` keeps linear RGBA16F pixels.
//! Explicit BC rules can opt into an 8-bit fallback with `fallback = "rgba8"`.
//! Mips filter the padded linear-premultiplied storage and retain author coordinates.
//! Tiles own their separate level pyramid and do not accept this option.
//! Alpha remains undithered. Ordered dithering does not apply to block formats or tiles.
//! BC textures and tiles select color fitting against the filtered source's
//! displayed error while retaining the selected format and GPU byte count.
//! Each atlas rule forms one explicit shared-residency cohort. `page_size` defaults to
//! [1024, 1024]; atlas pages have one mip level and use four-texel edge gutters.
//! Atlas members retain their original logical paths and share one page.
//! Tile rules retain the logical image path and publish adjacent pyramid tiles.
//! `tile_size` defaults to 510 content pixels plus a one-pixel gutter per side;
//! `first_level = 1` starts at half density. `format` and `power_of_two` apply to
//! each tile. The manifest and tiles share one atomic cache object.
//! Video rules use `size` and `bitrate` to encode H.264/AAC with FFmpeg on PATH.
//! Opus rules import MP4/M4A/AAC through FFmpeg/FFprobe on PATH and bounded PCM;
//! ordinary audio formats use the built-in decoder and the same Opus encoder.
//! `alpha_layout = "top_bottom"` preserves packed color and alpha half-frames.
//! Font rules opt into subsetting with explicit `unicode` ranges and UTF-8 `text`
//! file globs. Include the characters accepted by player input as well as story text.
//!
//! Conversion runs one resource at a time, with BC blocks encoded in parallel
//! within its reserved image workspace. Immutable cache objects are keyed by
//! source content, normalized recipe and the converter implementation identity.
//! Payloads remain on disk; hashing uses a fixed 64 KiB buffer. A complete index
//! is atomically published only after all selected resources are ready.
mod atlas;
mod qoi;
mod raster;
mod repack;
mod webp;
use crate::{input::hash_file, prepare_texture, resource_files};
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
    },
    Qoi {
        #[serde(rename = "match")]
        pattern: String,
    },
    Raster {
        #[serde(rename = "match")]
        pattern: String,
    },
    Texture {
        #[serde(rename = "match")]
        pattern: String,
        scale: Option<f64>,
        size: Option<[u32; 2]>,
        #[serde(default)]
        format: prepare_texture::Format,
        #[serde(default)]
        dither: prepare_texture::Dither,
        #[serde(default)]
        mipmaps: bool,
        fallback: Option<prepare_texture::Fallback>,
        #[serde(default)]
        power_of_two: bool,
        repack: Option<bool>,
    },
    Atlas {
        #[serde(rename = "match")]
        pattern: String,
        scale: Option<f64>,
        #[serde(default)]
        format: prepare_texture::Format,
        #[serde(default)]
        dither: prepare_texture::Dither,
        page_size: Option<[u32; 2]>,
        fallback: Option<prepare_texture::Fallback>,
        // Explicit false was already accepted for single-level atlas pages.
        #[serde(default)]
        mipmaps: bool,
    },
    Tiles {
        #[serde(rename = "match")]
        pattern: String,
        tile_size: Option<u32>,
        #[serde(default)]
        first_level: u32,
        #[serde(default)]
        format: prepare_texture::Format,
        #[serde(default)]
        power_of_two: bool,
        fallback: Option<prepare_texture::Fallback>,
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
    Webp,
    Qoi,
    Raster,
    Texture {
        scale: f64,
        size: Option<[u32; 2]>,
        format: prepare_texture::Format,
        power_of_two: bool,
        dither: prepare_texture::Dither,
        mipmaps: bool,
        #[serde(skip)]
        repack: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        fallback: Option<prepare_texture::Fallback>,
    },
    Atlas {
        scale: f64,
        format: prepare_texture::Format,
        dither: prepare_texture::Dither,
        page_size: [u32; 2],
        #[serde(skip_serializing_if = "Option::is_none")]
        fallback: Option<prepare_texture::Fallback>,
    },
    Tiles {
        tile_size: u32,
        first_level: u32,
        format: prepare_texture::Format,
        power_of_two: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        fallback: Option<prepare_texture::Fallback>,
    },
    Opus {
        bitrate: u32,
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
    encoded_recipe: Vec<u8>,
}

impl RuleInput {
    fn pattern(&self) -> &str {
        match self {
            Self::Copy { pattern }
            | Self::Webp { pattern }
            | Self::Qoi { pattern }
            | Self::Raster { pattern }
            | Self::Texture { pattern, .. }
            | Self::Atlas { pattern, .. }
            | Self::Tiles { pattern, .. }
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

    fn compile(self, root: &Path, target: &ResourceTarget) -> io::Result<Rule> {
        let matcher = self.matcher()?;
        let vita = target.as_str() == "vita";
        let texture_fallback = |format, explicit: Option<_>| {
            explicit.or_else(|| {
                (vita && matches!(format, prepare_texture::Format::Auto))
                    .then_some(prepare_texture::Fallback::Rgba8)
            })
        };
        let recipe = match self {
            Self::Copy { .. } => Recipe::Copy,
            Self::Webp { .. } => Recipe::Webp,
            Self::Qoi { .. } => Recipe::Qoi,
            Self::Raster { .. } => Recipe::Raster,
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
            Self::Tiles {
                tile_size,
                first_level,
                format,
                power_of_two,
                fallback,
                ..
            } => {
                let tile_size = tile_size.unwrap_or(510);
                if tile_size == 0 || first_level > 31 {
                    return Err(invalid(
                        "tile_size must be positive and first_level must be between 0 and 31",
                    ));
                }
                Recipe::Tiles {
                    tile_size,
                    first_level,
                    format,
                    power_of_two,
                    fallback: texture_fallback(format, fallback),
                }
            }
            Self::Atlas {
                scale,
                format,
                dither,
                page_size,
                fallback,
                mipmaps,
                ..
            } => {
                if mipmaps {
                    return Err(invalid(
                        "atlas pages have one level; mipmaps belongs to texture rules",
                    ));
                }
                let scale = scale.unwrap_or(1.);
                if !scale.is_finite() || scale <= 0. || scale > 1. {
                    return Err(invalid(
                        "atlas scale must be finite and greater than zero up to one",
                    ));
                }
                let page_size = page_size.unwrap_or([1024, 1024]);
                if page_size
                    .iter()
                    .any(|&n| !(8..=4096).contains(&n) || !n.is_multiple_of(4))
                {
                    return Err(invalid(
                        "atlas page dimensions must be multiples of four from 8 to 4096",
                    ));
                }
                prepare_texture::Options {
                    format,
                    dither,
                    ..Default::default()
                }
                .validate()
                .map_err(invalid)?;
                Recipe::Atlas {
                    scale,
                    format,
                    dither,
                    page_size,
                    fallback: texture_fallback(format, fallback),
                }
            }
            Self::Texture {
                scale,
                size,
                format,
                dither,
                mipmaps,
                fallback,
                power_of_two,
                repack,
                ..
            } => {
                if repack.is_some() && !vita {
                    return Err(invalid("repack belongs to Vita texture rules"));
                }
                let repack = repack.unwrap_or(false);
                if repack && (mipmaps || power_of_two) {
                    return Err(invalid(
                        "repack requires a single level and ordinary Vita row alignment",
                    ));
                }
                prepare_texture::Options {
                    format,
                    dither,
                    ..Default::default()
                }
                .validate()
                .map_err(invalid)?;
                if scale.is_some() && size.is_some() {
                    return Err(invalid("texture rules select either scale or size"));
                }
                let scale = scale.unwrap_or(1.);
                if !scale.is_finite() || scale <= 0. || scale > 1. {
                    return Err(invalid(
                        "texture scale must be finite and greater than zero up to one",
                    ));
                }
                if size.is_some_and(|size| size.contains(&0)) {
                    return Err(invalid("texture size must contain two positive dimensions"));
                }
                Recipe::Texture {
                    scale,
                    size,
                    format,
                    dither,
                    mipmaps,
                    repack,
                    fallback: texture_fallback(format, fallback),
                    power_of_two,
                }
            }
            Self::Opus { bitrate, .. } => {
                let bitrate = bitrate.unwrap_or(96_000);
                if !(6_000..=512_000).contains(&bitrate) {
                    return Err(invalid(
                        "opus bitrate must be between 6000 and 512000 bits per second",
                    ));
                }
                Recipe::Opus { bitrate }
            }
        };
        let encoded_recipe = serde_json::to_vec(&recipe).map_err(io::Error::other)?;
        Ok(Rule {
            matcher,
            recipe,
            encoded_recipe,
        })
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
            .compile(root, target)
            .map_err(|error| rule_error(root, name, position, error))?;
        if name == "vita" && matches!(rule.recipe, Recipe::Webp | Recipe::Qoi) {
            return Err(invalid(
                "Vita image rules prepare textures, tiles or atlases instead of WebP or QOI",
            ));
        }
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

/// Prepare a directory only when the selected target has conversion rules.
/// Development callers use `None` to keep ordinary lazy directory resolution;
/// unconfigured targets never enumerate or stat the resource tree.
/// Playback consumes the selected files in memory and does not publish an index.
pub fn prepare_directory_if_configured(
    project_root: &Path,
    resources: &Path,
    target: &ResourceTarget,
) -> io::Result<Option<Prepared>> {
    prepare_directory(project_root, resources, target, false)
}

pub(crate) fn prepare_preview(
    project_root: &Path,
    resources: &Path,
    target: &ResourceTarget,
) -> io::Result<Option<Prepared>> {
    prepare_directory(project_root, resources, target, true)
}

fn prepare_directory(
    project_root: &Path,
    resources: &Path,
    target: &ResourceTarget,
    preview: bool,
) -> io::Result<Option<Prepared>> {
    let rules = rules(project_root, target)?;
    if rules.is_empty() {
        return Ok(None);
    }
    let exact = preview
        .then(|| {
            rules
                .iter()
                .map(exact_preview_path)
                .collect::<Option<BTreeSet<_>>>()
        })
        .flatten();
    let selected = match exact {
        Some(names) if resources.is_dir() => {
            resource_files::selected_exact(&resources.canonicalize()?, target, &names)?
        }
        _ => directory_files(target, resources)?,
    };
    prepare_with_rules(
        project_root,
        target,
        selected,
        MEMORY_BYTES,
        rules,
        converter_identity,
    )
    .map(Some)
}

fn exact_preview_path(rule: &Rule) -> Option<&str> {
    // Multi-file products need the full inventory to detect generated-name
    // conflicts and to preserve atlas membership.
    if matches!(
        rule.recipe,
        Recipe::Atlas { .. } | Recipe::Tiles { .. } | Recipe::Texture { repack: true, .. }
    ) {
        return None;
    }
    let path = rule.matcher.glob().glob();
    (!path.contains(['*', '?', '[', ']', '{', '}'])
        && reel_package::resource_target::validate_logical_path(path).is_ok())
    .then_some(path)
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
        Recipe::Webp => identity::for_kind("webp"),
        Recipe::Qoi => identity::for_kind("qoi"),
        Recipe::Raster => identity::for_kind("raster"),
        Recipe::Texture { .. } => identity::for_kind("texture"),
        Recipe::Atlas { .. } => identity::for_kind("atlas"),
        Recipe::Tiles { .. } => identity::for_kind("tiles"),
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
    let gxm_layout = target.as_str() == "vita";
    let mut prepared = Prepared {
        files: BTreeMap::new(),
        report: Report::default(),
        index: None,
    };
    let mut video_tools = None;
    let mut audio_tools = None;
    let mut groups: BTreeMap<usize, Vec<(String, PathBuf)>> = BTreeMap::new();
    let mut ordinary = Vec::new();
    for (name, source) in selected {
        let selected_rule = rules.iter().position(|rule| rule.matcher.is_match(&name));
        if let Some(index) = selected_rule
            && matches!(rules[index].recipe, Recipe::Atlas { .. })
        {
            groups.entry(index).or_default().push((name, source));
        } else {
            ordinary.push((name, source, selected_rule.map(|index| &rules[index])));
        }
    }
    for (index, members) in groups {
        atlas::prepare(
            &root,
            target,
            &rules[index].recipe,
            members,
            memory_bytes,
            identity(&rules[index].recipe),
            &mut prepared,
        )?;
    }
    for (name, source, rule) in ordinary {
        let source_bytes = fs::metadata(&source)?.len();
        prepared.report.source_bytes += source_bytes;
        let recipe = rule.map(|rule| &rule.recipe);
        if matches!(recipe, None | Some(Recipe::Copy)) && has_mp4_extension(&source) {
            let mut file = io::BufReader::new(File::open(&source)?);
            // Archive validation uses the common MP4 profile outside Vita.
            // Desktop application layout is independent of the codec profile.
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
        let path = match rule {
            Some(Rule {
                recipe:
                    recipe @ (Recipe::Texture { .. }
                    | Recipe::Webp
                    | Recipe::Qoi
                    | Recipe::Raster
                    | Recipe::Tiles { .. }
                    | Recipe::Opus { .. }
                    | Recipe::Video { .. }
                    | Recipe::Font { .. }),
                encoded_recipe,
                ..
            }) => {
                let mut hash = blake3::Hasher::new();
                hash.update(b"Reel resource conversion v1\0");
                hash.update(identity(recipe).as_bytes());
                hash.update(hash_file(&source)?.as_bytes());
                let repack = matches!(recipe, Recipe::Texture { repack: true, .. });
                let objects = root.join("build/resources/objects");
                hash.update(encoded_recipe);
                if matches!(recipe, Recipe::Texture { .. } | Recipe::Tiles { .. }) {
                    hash.update(&[u8::from(gxm_layout)]);
                }
                if matches!(recipe, Recipe::Video { .. }) {
                    if video_tools.is_none() {
                        video_tools = Some(crate::prepare_video::external_tools_identity()?);
                    }
                    hash.update(video_tools.as_ref().unwrap().as_bytes());
                }
                if matches!(recipe, Recipe::Opus { .. })
                    && crate::prepare_audio::uses_external(&source)
                {
                    if audio_tools.is_none() {
                        audio_tools = Some(crate::prepare_audio::external_tools_identity()?);
                    }
                    hash.update(audio_tools.unwrap().as_bytes());
                }
                let ordinary_texture = repack.then(|| {
                    let ordinary_key = hash.finalize().to_hex();
                    objects
                        .join(ordinary_key.as_str())
                        .join("resource.reel-texture")
                });
                if repack {
                    hash.update(crate::conversion_identity::for_kind("repack").as_bytes());
                }
                let key = hash.finalize().to_hex().to_string();
                let object = objects.join(&key);
                let output_name = match recipe {
                    Recipe::Webp => "resource.webp",
                    Recipe::Qoi => "resource.qoi",
                    Recipe::Raster => "resource.reel-raster",
                    Recipe::Texture { .. } => "resource.reel-texture",
                    Recipe::Tiles { .. } => "resource.reel-image",
                    Recipe::Opus { .. } => "resource.opus",
                    Recipe::Video { .. } => "resource.mp4",
                    Recipe::Font { .. } => "resource.ttf",
                    Recipe::Atlas { .. } | Recipe::Copy => unreachable!(),
                };
                let output = object.join(output_name);
                let conversion_error = |error: io::Error| {
                    io::Error::other(format!("resource {name:?} ({}): {error}", source.display()))
                };
                if let Ok(metadata) = fs::metadata(&output)
                    && metadata.is_file()
                {
                    if matches!(recipe, Recipe::Raster) {
                        raster::check_input_len(metadata.len(), gxm_layout)
                            .map_err(conversion_error)?;
                    }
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
                        gxm_layout,
                        ordinary_texture.as_deref(),
                        &key,
                    )
                    .map_err(conversion_error)?;
                    prepared.report.workspace_bytes =
                        prepared.report.workspace_bytes.max(workspace);
                    match fs::rename(staging.path(), &object) {
                        Ok(()) => {}
                        Err(_) if output.is_file() => {}
                        Err(error) => return Err(error),
                    }
                    prepared.report.converted += 1;
                }
                if repack {
                    let page = repack::page_file(&output);
                    let name = repack::page_name(&key);
                    if page.is_file() && prepared.files.get(&name) != Some(&page) {
                        insert_prepared(&mut prepared, name, page)?;
                    }
                }
                output
            }
            _ => {
                prepared.report.unchanged += 1;
                prepared.insert(name, source, source_bytes)?;
                continue;
            }
        };
        if matches!(recipe, Some(Recipe::Tiles { .. })) {
            let manifest = reel_core::prepared_image::PreparedImage::decode(&fs::read(&path)?)
                .map_err(invalid)?;
            let filename = path.file_name().and_then(|name| name.to_str()).unwrap();
            for level in manifest.first_level..manifest.levels() {
                let [width, height] = manifest.dimensions(level);
                for y in 0..height.div_ceil(manifest.tile_edge) {
                    for x in 0..width.div_ceil(manifest.tile_edge) {
                        insert_prepared(
                            &mut prepared,
                            manifest.tile_source(&name, level, x, y),
                            path.parent()
                                .unwrap()
                                .join(manifest.tile_source(filename, level, x, y)),
                        )?;
                    }
                }
            }
        }
        insert_prepared(&mut prepared, name, path)?;
    }
    Ok(prepared)
}

fn insert_prepared(prepared: &mut Prepared, name: String, path: PathBuf) -> io::Result<()> {
    let bytes = fs::metadata(&path)?.len();
    prepared.insert(name, path, bytes)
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
    gxm_layout: bool,
    ordinary_texture: Option<&Path>,
    key: &str,
) -> io::Result<u64> {
    match recipe {
        Recipe::Webp => webp::prepare(source, output, memory_bytes),
        Recipe::Qoi => qoi::prepare(source, output, memory_bytes),
        Recipe::Raster => raster::prepare(source, output, memory_bytes, gxm_layout),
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
        Recipe::Tiles {
            tile_size,
            first_level,
            format,
            power_of_two,
            fallback,
        } => crate::prepare_image::prepare_bounded(
            source,
            output,
            *tile_size,
            crate::prepare_image::Encoding::ReelTexture,
            *first_level,
            prepare_texture::Options {
                max_size: None,
                gxm_layout,
                format: *format,
                power_of_two: *power_of_two,
                fallback: *fallback,
                dither: prepare_texture::Dither::None,
                mipmaps: false,
            },
            memory_bytes,
        )
        .map(|(_, workspace)| workspace)
        .map_err(io::Error::other),
        Recipe::Texture {
            scale,
            size,
            format,
            power_of_two,
            dither,
            mipmaps,
            repack,
            fallback,
        } => {
            if let Some(cached) = ordinary_texture.filter(|path| path.is_file()) {
                return repack::prepare_cached(cached, output, key, memory_bytes);
            }
            let options = prepare_texture::Options {
                max_size: *size,
                gxm_layout,
                power_of_two: *power_of_two,
                format: *format,
                dither: *dither,
                mipmaps: *mipmaps,
                fallback: *fallback,
            };
            if *repack {
                let (header, payload, workspace) =
                    prepare_texture::encode_scaled_bounded(source, options, *scale, memory_bytes)
                        .map_err(io::Error::other)?;
                let repack_workspace =
                    repack::prepare_encoded(output, key, header, &payload, memory_bytes)?;
                Ok(workspace.max(repack_workspace))
            } else {
                prepare_texture::prepare_scaled_bounded(
                    source,
                    output,
                    options,
                    *scale,
                    memory_bytes,
                )
                .map(|(_, workspace)| workspace)
                .map_err(io::Error::other)
            }
        }
        Recipe::Opus { bitrate } => {
            crate::prepare_audio::prepare(source, output, *bitrate, memory_bytes)
        }
        Recipe::Atlas { .. } | Recipe::Copy => {
            unreachable!("atlas groups and copy recipes are handled separately")
        }
    }
}

#[cfg(test)]
mod tests;
