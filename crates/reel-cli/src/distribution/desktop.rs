//! Author metadata and platform shells for standalone desktop releases.
use super::{Exported, read_section, relative_path};
use image::{DynamicImage, ImageFormat, ImageReader};
use reel_package::{
    distribution::{DESKTOP_IDENTITY_FILE, DesktopIdentity, MACOS_EXECUTABLES, MACOS_RESOURCES},
    resource_target::ResourceTarget,
};
use serde::Deserialize;
use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

mod linux;
mod macos;
mod windows;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Target {
    Windows,
    Linux,
    Macos,
}

impl Target {
    pub(super) fn resolve(resource_target: &ResourceTarget) -> Option<Self> {
        if !resource_target.is_desktop() {
            return None;
        }
        match resource_target.as_str() {
            "windows" => Some(Self::Windows),
            "linux" => Some(Self::Linux),
            "macos" => Some(Self::Macos),
            _ => match env::consts::OS {
                "windows" => Some(Self::Windows),
                "linux" => Some(Self::Linux),
                "macos" => Some(Self::Macos),
                _ => None,
            },
        }
    }

    pub(super) fn executable(self) -> &'static str {
        match self {
            Self::Windows => "game.exe",
            Self::Linux | Self::Macos => "game",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DesktopConfig {
    id: String,
    title: String,
    icon: Option<String>,
}

pub(super) struct Release {
    target: Target,
    identity: DesktopIdentity,
    icon: Option<PathBuf>,
}

impl Release {
    pub(super) fn read(project: &Path, target: Target) -> io::Result<Option<Self>> {
        let Some(config) = read_section::<DesktopConfig>(project, "desktop")? else {
            return Ok(None);
        };
        let identity = DesktopIdentity {
            id: config.id,
            title: config.title,
        };
        identity.validate()?;
        let icon = config
            .icon
            .map(|relative| {
                relative_path(&relative)?;
                let path = project.join(relative).canonicalize()?;
                if !path.starts_with(project) {
                    return Err(io::Error::other(
                        "the desktop icon must be inside the project",
                    ));
                }
                Ok(path)
            })
            .transpose()?;
        Ok(Some(Self {
            target,
            identity,
            icon,
        }))
    }

    pub(super) fn output(&self, directory: &Path) -> PathBuf {
        if self.is_bundle() && directory.extension().and_then(|ext| ext.to_str()) != Some("app") {
            // The display name remains verbatim in Info.plist.
            let label = self
                .identity
                .title
                .replace(['/', '\\', ':', '*', '?', '"', '<', '>', '|'], "-");
            return directory.join(format!("{}.app", label.trim()));
        }
        directory.to_owned()
    }

    pub(super) fn data_path(&self) -> &Path {
        Path::new(if self.is_bundle() {
            MACOS_RESOURCES
        } else {
            ""
        })
    }

    pub(super) fn runtime_path(&self) -> &Path {
        Path::new(if self.is_bundle() {
            MACOS_EXECUTABLES
        } else {
            ""
        })
    }

    fn is_bundle(&self) -> bool {
        self.target == Target::Macos
    }

    pub(super) fn load_icon(&self, output: &Path) -> io::Result<Option<DynamicImage>> {
        let Some(path) = &self.icon else {
            return Ok(None);
        };
        if path.starts_with(output) {
            return Err(io::Error::other(
                "export output contains the desktop icon input",
            ));
        }
        let mut reader = ImageReader::open(path)?;
        reader.set_format(ImageFormat::Png);
        let image = reader.decode().map_err(|error| {
            io::Error::other(format!("desktop icon {}: {error}", path.display()))
        })?;
        if image.width() != image.height() {
            return Err(io::Error::other(format!(
                "desktop icon {} must be square",
                path.display()
            )));
        }
        Ok(Some(image))
    }

    pub(super) fn write(
        &self,
        staging: &Path,
        icon: Option<DynamicImage>,
        result: &mut Exported,
    ) -> io::Result<()> {
        let executable = staging
            .join(self.runtime_path())
            .join(self.target.executable());
        if !executable.is_file() {
            return Err(io::Error::other(format!(
                "desktop runtime needs {} at its root",
                self.target.executable()
            )));
        }
        // Collisions with a custom runtime are errors, as with game.asb and resource volumes.
        let identity = toml::to_string(&self.identity).map_err(io::Error::other)?;
        fs::File::create_new(staging.join(self.data_path()).join(DESKTOP_IDENTITY_FILE))?
            .write_all(identity.as_bytes())?;
        result.bytes += identity.len() as u64;
        result.bytes += match self.target {
            Target::Windows => {
                if let Some(icon) = icon {
                    result.bytes -= executable.metadata()?.len();
                    windows::write_icon(&executable, icon)?;
                    executable.metadata()?.len()
                } else {
                    0
                }
            }
            Target::Linux => linux::write_menu(staging, &self.identity, icon)?,
            Target::Macos => macos::write_bundle(staging, &self.identity, icon)?,
        };
        Ok(())
    }
}
