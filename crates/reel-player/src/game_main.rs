#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use std::process::ExitCode;

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
fn main() -> ExitCode {
    use clap::Parser;
    use reel_player::platform::desktop::run_release;
    use std::path::PathBuf;

    #[derive(Parser)]
    #[command(about = "Play the game in this release")]
    struct Options {
        /// Override the release's default save directory.
        #[arg(long, value_name = "DIRECTORY")]
        save_directory: Option<PathBuf>,
    }

    let options = Options::parse();
    let result = std::env::current_exe()
        .map_err(Into::into)
        .and_then(|executable| run_release(&executable, options.save_directory));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("game: {error}");
            #[cfg(windows)]
            if let Ok(executable) = std::env::current_exe() {
                use std::fmt::Write;
                let mut report = format!("game: {error}\n");
                let mut cause = error.source();
                while let Some(source) = cause {
                    let _ = writeln!(report, "Caused by: {source}");
                    cause = source.source();
                }
                let _ = std::fs::write(executable.with_file_name("last-error.log"), report);
            }
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
fn main() -> ExitCode {
    eprintln!("reel-game requires a Windows, Linux or macOS target");
    ExitCode::FAILURE
}
