//! Standalone desktop playback, rooted at the installed executable.
use super::{Error, run_story};
use reel_package::distribution::{
    DESKTOP_IDENTITY_FILE, DesktopIdentity, MACOS_EXECUTABLES, MACOS_RESOURCES, MAIN_PACKAGE,
};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

/// Launch an exported desktop game using its executable path. The player reads
/// `game.asb` and the optional `game.release.toml` next to that executable, or
/// in `Contents/Resources` for a macOS application bundle. Loose resources
/// resolve relative to the ASB without searching for a surrounding project.
///
/// An explicit save directory takes precedence. Otherwise an application ID
/// selects `<user data>/<id>/saves`, and games without an identity use `saves`
/// beside the ASB.
pub fn run_release(executable: &Path, saves: Option<PathBuf>) -> Result<(), Error> {
    let root = data_directory(executable)?;
    let identity = read_identity(&root)?;
    let saves = match (saves, &identity) {
        (Some(saves), _) => saves,
        (None, Some(identity)) => saves_path(&identity.id)?,
        (None, None) => root.join("saves"),
    };
    let mut launch = crate::distribution::load(&root.join(MAIN_PACKAGE), None)?
        .into_file_story(Default::default(), None)?;
    launch.options.save_directory = Some(saves);
    if let Some(identity) = identity {
        launch.options.title = identity.title;
        launch.options.desktop_id = Some(identity.id);
    }
    run_story(launch)
}

fn data_directory(executable: &Path) -> io::Result<PathBuf> {
    let directory = executable
        .parent()
        .ok_or_else(|| io::Error::other("player executable has no parent directory"))?;
    if cfg!(target_os = "macos")
        && let Some(bundle) = directory.parent().and_then(Path::parent)
        && directory == bundle.join(MACOS_EXECUTABLES)
    {
        return Ok(bundle.join(MACOS_RESOURCES));
    }
    Ok(directory.to_path_buf())
}

fn read_identity(root: &Path) -> io::Result<Option<DesktopIdentity>> {
    let path = root.join(DESKTOP_IDENTITY_FILE);
    let source = match fs::read_to_string(&path) {
        Ok(source) => source,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(io::Error::new(
                error.kind(),
                format!("{}: {error}", path.display()),
            ));
        }
    };
    let identity: DesktopIdentity = toml::from_str(&source).map_err(io::Error::other)?;
    identity.validate()?;
    Ok(Some(identity))
}

fn saves_path(id: &str) -> io::Result<PathBuf> {
    let absolute_env = |name| {
        env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    let home = || absolute_env("HOME");
    let base = match env::consts::OS {
        "windows" => absolute_env("LOCALAPPDATA"),
        "macos" => home().map(|path| path.join("Library/Application Support")),
        _ => absolute_env("XDG_DATA_HOME").or_else(|| home().map(|path| path.join(".local/share"))),
    }
    .ok_or_else(|| {
        io::Error::other(
            "could not find this user's application data directory; pass --save-directory",
        )
    })?;
    Ok(base.join(id).join("saves"))
}
