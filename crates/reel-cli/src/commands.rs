//! One command tree owns parsing, validation and generated help.
use clap::{Args, Parser, Subcommand, ValueEnum};
use reel_cli::{
    BuildProfile,
    distribution::{Mount, Runtime},
};
use reel_package::resource_target::ResourceTarget;
use std::{
    ffi::{OsStr, OsString},
    io,
    path::PathBuf,
};

#[derive(Parser)]
#[command(
    name = "reel",
    version,
    about = "Create, check, build, export and play Aside stories"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Create a playable story with a bundled font. Never overwrite existing files.
    Init {
        /// Create the project here, making missing directories as needed.
        #[arg(value_name = "PROJECT_DIR", default_value = ".")]
        project: PathBuf,
    },
    /// Translation tools for projects and distributions.
    #[command(subcommand)]
    Tl(Tl),
    #[command(flatten)]
    Source(SourceCommand),
    /// Play an ASB, including its embedded distribution, without recompiling.
    Run(Run),
    /// Render an entry function headlessly to capture a PNG screenshot and/or UI layout tree.
    Render(Render),
    /// Preview a Web export at a local address. Stop with Ctrl+C.
    Serve {
        /// Exported site. Defaults to dist/web/release in the current project.
        directory: Option<PathBuf>,
        /// Local port. Use 0 to choose a free port automatically.
        #[arg(long, default_value_t = 8080)]
        port: u16,
    },
    /// Remove local build products, keeping packages in dist/.
    Clean,
    /// Format one Aside file or every file in the current project's src directory.
    Fmt(Fmt),
    /// Export the machine-readable Reel host API schema.
    ApiSchema(ApiSchema),
}

#[derive(Args)]
pub struct ApiSchema {
    /// Output format for the exported API schema.
    #[arg(long, value_enum, default_value = "json")]
    pub format: ApiSchemaFormat,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum ApiSchemaFormat {
    #[default]
    Json,
}

#[derive(Subcommand)]
pub enum Tl {
    /// Write static strings as UTF-8 JSON lines. Fill in each second field.
    Extract {
        /// Project, game.asb or distribution directory.
        #[arg(default_value = ".")]
        input: PathBuf,
        /// Create this file instead of writing to standard output.
        #[arg(long, short)]
        output: Option<PathBuf>,
        /// Select source branches for the project target.
        #[arg(long, short = 't', default_value = std::env::consts::OS, value_parser = resource_target)]
        target: ResourceTarget,
    },
}

#[derive(Args)]
pub struct Fmt {
    /// Format this file instead of discovering a project.
    #[arg(value_name = "FILE")]
    pub file: Option<PathBuf>,
    /// Report formatting differences without writing files.
    #[arg(long)]
    pub check: bool,
}

#[derive(Subcommand)]
pub enum SourceCommand {
    /// Compile and diagnose source without running the story.
    Check(Check),
    /// Build a movable ASB. Debug includes source; Release strips debug data.
    Build(Build),
    /// Export a complete project; Release packages code, text and resources.
    Export(Export),
}
impl SourceCommand {
    pub fn format(&self) -> Format {
        match self {
            Self::Check(v) => v.format,
            Self::Build(v) => v.format,
            Self::Export(v) => v.format,
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, ValueEnum)]
pub enum Format {
    #[default]
    Human,
    Json,
}
impl Format {
    pub fn json(self) -> bool {
        self == Self::Json
    }
}

#[derive(Args)]
pub struct Project {
    /// Search for the project starting in this directory.
    #[arg(value_name = "PROJECT_DIR", default_value = ".")]
    pub project: PathBuf,
    /// Select a module-level function callable without arguments.
    #[arg(long, value_name = "MODULE::FUNCTION", default_value = reel_cli::project::ENTRY)]
    pub entry: String,
}

#[derive(Args)]
pub struct Check {
    #[command(flatten)]
    pub project: Project,
    /// Select the compile-time build target.
    #[arg(long, short = 't', visible_alias = "target", value_name = "NAME", default_value = std::env::consts::OS, value_parser = resource_target)]
    pub resource_target: ResourceTarget,
    /// Apply safe automatic fixes for fixable diagnostics before re-checking.
    #[arg(long)]
    pub fix: bool,
    #[arg(long, value_enum, default_value = "human")]
    pub format: Format,
}
#[derive(Args)]
pub struct BuildSettings {
    /// Omit source and debug mappings from the compiled program.
    #[arg(long)]
    pub release: bool,
    /// Replace an existing --output destination after successful compilation.
    #[arg(long)]
    pub overwrite: bool,
}
impl BuildSettings {
    pub fn profile(&self) -> BuildProfile {
        if self.release {
            BuildProfile::Release
        } else {
            BuildProfile::Debug
        }
    }
}
#[derive(Args)]
pub struct Build {
    #[command(flatten)]
    pub project: Project,
    /// Pack assets now. Otherwise reuse this target and profile's last packed volumes.
    #[arg(long, conflicts_with = "output")]
    pub pack: bool,
    /// Select the compile-time build target and effect program format.
    #[arg(long, short = 't', visible_alias = "target", value_name = "NAME", default_value = std::env::consts::OS, value_parser = resource_target)]
    pub resource_target: ResourceTarget,
    #[command(flatten)]
    pub settings: BuildSettings,
    /// Write standalone code and effects here instead of updating the project build.
    #[arg(long, value_name = "FILE.asb", value_parser = asb_output)]
    pub output: Option<PathBuf>,
    #[arg(long, value_enum, default_value = "human")]
    pub format: Format,
}
fn asb_output(value: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(value);
    if path.extension().is_none_or(|extension| extension != "asb") {
        Err("expected a UTF-8 .asb output path".into())
    } else {
        Ok(path)
    }
}
#[derive(Args)]
pub struct Export {
    #[command(flatten)]
    pub settings: BuildSettings,
    /// Destination directory or macOS .app path. Defaults under dist/TARGET.
    #[arg(long, value_name = "DIRECTORY")]
    pub output: Option<PathBuf>,
    /// Package a resource directory under its logical prefix; use . for the resource root.
    #[arg(long = "resource", value_name = "PREFIX=DIRECTORY", value_parser = Mount::parse)]
    pub resources: Vec<Mount>,
    /// Package additional raw text entries under their logical prefix.
    #[arg(long, value_name = "PREFIX=DIRECTORY", value_parser = Mount::parse)]
    pub text: Vec<Mount>,
    /// Select @NAME resource variants, conversion rules and the release destination.
    #[arg(long, short = 't', visible_alias = "target", value_name = "NAME", default_value = std::env::consts::OS, value_parser = resource_target)]
    pub resource_target: ResourceTarget,
    /// Player file or directory. Web uses a WASM bundle, Android a native .so
    /// or ABI folders, Vita a SELF or a directory containing eboot.bin.
    #[arg(long, value_name = "PATH", requires = "release")]
    pub runtime: Option<PathBuf>,
    /// Export code, text and resources without a player or install package.
    #[arg(long, requires = "release", conflicts_with = "runtime")]
    pub data_only: bool,
    #[arg(long, value_enum, default_value = "human")]
    pub format: Format,
}
impl Export {
    /// Resolve runtime inputs before project discovery or compilation starts.
    pub fn resolve_runtime(&self) -> io::Result<Option<Runtime>> {
        if !self.settings.release || self.data_only {
            return Ok(None);
        }
        Runtime::resolve(&self.resource_target, self.runtime.as_deref()).map(Some)
    }
}
fn resource_target(value: &str) -> Result<ResourceTarget, String> {
    ResourceTarget::parse(value).map_err(|error| error.to_string())
}
#[derive(Args)]
#[command(
    after_help = "Playback requires the complete Reel tool package, including its platform player."
)]
pub struct Run {
    /// ASB to run. Defaults to build/<target>/debug/game.asb in the project.
    #[arg(value_name = "ASB")]
    pub source: Option<PathBuf>,
    /// Use the release build for this target.
    #[arg(long, conflicts_with = "source")]
    pub release: bool,
    /// Directory of runtime-ready loose overrides. No conversion is performed.
    #[arg(long, value_name = "DIRECTORY")]
    pub assets: Option<PathBuf>,
    /// Select a built target and its ready loose-file variants.
    #[arg(long, short = 't', visible_alias = "target", value_name = "NAME", default_value = std::env::consts::OS, value_parser = resource_target)]
    pub resource_target: ResourceTarget,
    /// Override the player's save directory.
    #[arg(long, value_name = "DIRECTORY")]
    pub save_directory: Option<PathBuf>,
    /// Watch project scripts and resources and live-reload the running player on changes.
    #[arg(long, conflicts_with = "source")]
    pub watch: bool,
}

#[derive(Args)]
pub struct Render {
    /// Search for the project starting in this directory.
    #[arg(value_name = "PROJECT_DIR", default_value = ".")]
    pub project: PathBuf,
    /// Run without creating a desktop window (default for `reel render`).
    #[arg(long)]
    pub headless: bool,
    /// Entry function name (e.g. `main`, `cg_gallery`, or `ui::cg_gallery`).
    #[arg(long, value_name = "FUNCTION")]
    pub entry: Option<String>,
    /// Viewport size in logical pixels (e.g. `1280x720`). Defaults to project config or `1280x720`.
    #[arg(long, value_name = "WxH", value_parser = viewport_size)]
    pub size: Option<[u32; 2]>,
    /// Number of frames to advance so layout and animations settle.
    #[arg(
        long,
        visible_alias = "settle-frames",
        value_name = "N",
        default_value_t = reel_player::headless::DEFAULT_SETTLE_FRAMES,
        value_parser = settle_frames
    )]
    pub frames: u32,
    /// Write the rendered PNG screenshot to this path.
    #[arg(long, value_name = "PATH.png")]
    pub screenshot: Option<PathBuf>,
    /// Write the laid-out UI/stage tree as JSON to this path (or `-` for stdout).
    #[arg(long, value_name = "PATH.json")]
    pub dump_tree: Option<PathBuf>,
    /// Select the compile-time build target and resource overlays.
    #[arg(
        long,
        short = 't',
        visible_alias = "target",
        value_name = "NAME",
        default_value = std::env::consts::OS,
        value_parser = resource_target
    )]
    pub resource_target: ResourceTarget,
    /// Summary output format.
    #[arg(long, value_enum, default_value = "human")]
    pub format: Format,
}

fn viewport_size(value: &str) -> Result<[u32; 2], String> {
    let (w, h) = value
        .split_once(['x', 'X'])
        .ok_or_else(|| format!("invalid size '{value}': expected WIDTHxHEIGHT (e.g. 1280x720)"))?;
    let width: u32 = w
        .parse()
        .map_err(|_| format!("invalid width '{w}' in size '{value}'"))?;
    let height: u32 = h
        .parse()
        .map_err(|_| format!("invalid height '{h}' in size '{value}'"))?;
    let max = reel_player::headless::MAX_VIEWPORT_DIMENSION;
    if width == 0 || height == 0 {
        return Err(format!(
            "invalid size '{value}': width and height must be greater than 0"
        ));
    }
    if width > max || height > max {
        return Err(format!(
            "invalid size '{value}': dimensions must be at most {max}"
        ));
    }
    Ok([width, height])
}

fn settle_frames(value: &str) -> Result<u32, String> {
    let frames: u32 = value
        .parse()
        .map_err(|_| format!("invalid frame count '{value}': expected positive integer"))?;
    let max = reel_player::headless::MAX_SETTLE_FRAMES;
    if frames == 0 || frames > max {
        return Err(format!(
            "invalid frame count '{value}': expected value in 1..={max}"
        ));
    }
    Ok(frames)
}

/// Invalid commands still honor machine-readable diagnostics. This only selects
/// their renderer; clap remains the sole parser/validator of command arguments.
pub fn requested_json(raw: &[OsString]) -> bool {
    let mut previous = None;
    raw.iter().take_while(|arg| *arg != "--").any(|arg| {
        let requested =
            arg == "--format=json" || (previous == Some(OsStr::new("--format")) && arg == "json");
        previous = Some(arg.as_os_str());
        requested
    })
}
