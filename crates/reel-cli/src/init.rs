//! Create a small offline project with its font and the accompanying license.
use std::{
    fs,
    io::{self, Write},
    path::Path,
};

// Publish the entry last so project discovery can't pick up an incomplete story.
const FILES: &[(&str, &[u8])] = &[
    (
        "resources/fonts/OFL.txt",
        include_bytes!("../../../tests/fixtures/fonts/atkinson-hyperlegible/OFL.txt"),
    ),
    (
        "resources/fonts/AtkinsonHyperlegible-Regular.ttf",
        include_bytes!(
            "../../../tests/fixtures/fonts/atkinson-hyperlegible/AtkinsonHyperlegible-Regular.ttf"
        ),
    ),
    ("src/main.aside", include_bytes!("starter.aside")),
];

pub(super) fn run(project: &Path) -> io::Result<u8> {
    if let Err(error) = create(project) {
        super::failure(false, "init", project.to_str(), &error.to_string())?;
        return Ok(2);
    }
    let mut output = io::stdout().lock();
    writeln!(
        output,
        "Created {}",
        project.join("src/main.aside").display()
    )?;
    writeln!(
        output,
        "In {}, run 'reel build --pack' and then 'reel run' to play.",
        project.display()
    )?;
    Ok(0)
}

fn create(project: &Path) -> io::Result<()> {
    // Check all destinations before writing anything, including a project's
    // existing entry when its resource directory is still empty.
    for &(relative, _) in FILES.iter().rev() {
        if project.join(relative).try_exists()? {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("{relative} already exists. Choose a different project directory."),
            ));
        }
    }
    fs::create_dir_all(project)?;
    for relative in ["src", "resources", "resources/fonts"] {
        let directory = project.join(relative);
        match fs::create_dir(&directory) {
            Ok(()) => {}
            Err(error)
                if error.kind() == io::ErrorKind::AlreadyExists
                    && directory.symlink_metadata()?.is_dir() => {}
            Err(error) => return Err(io::Error::new(error.kind(), format!("{relative}: {error}"))),
        }
    }
    let config = project.join("distribution.toml");
    if !config.try_exists()? {
        let id = reel_cli::distribution::game_id(&project.canonicalize()?)?;
        let value = toml::Value::String(id);
        reel_storage::publish(&config, false, |file| writeln!(file, "game_id = {value}"))
            .map_err(|error| io::Error::new(error.kind(), error.to_string()))?;
    }
    for &(relative, bytes) in FILES {
        let published =
            reel_storage::publish(&project.join(relative), false, |file| file.write_all(bytes))
                .map_err(|error| io::Error::new(error.kind(), format!("{relative}: {error}")))?;
        if let Some(warning) = published.cleanup_warning {
            writeln!(io::stderr().lock(), "warning: {warning}")?;
        }
    }
    Ok(())
}
