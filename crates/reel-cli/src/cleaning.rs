//! Remove the current project's generated files at the build boundary.
use super::output_label;
use std::{
    fs,
    io::{self, Write},
    path::Path,
};

pub(super) fn run() -> io::Result<()> {
    let project = reel_cli::project::locate(Path::new("."))?;
    let output = project.root.join("build");
    if !output.try_exists()? {
        return writeln!(
            io::stdout().lock(),
            "Already clean: {}",
            output_label(&output)
        );
    }
    // Resolve the destructive boundary before traversing it. A redirected build
    // directory may belong to another project or hold shared source resources.
    if output.canonicalize()? != output {
        return Err(io::Error::other(format!(
            "refusing to clean a redirected build directory: {}",
            output.display()
        )));
    }
    fs::remove_dir_all(&output)?;
    writeln!(io::stdout().lock(), "Removed {}", output_label(&output))
}
