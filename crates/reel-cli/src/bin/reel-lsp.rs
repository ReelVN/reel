//! Reel's registered author environment over the Aside stdio language server.
use clap::Parser;

#[derive(Parser)]
#[command(
    version,
    about = "Aside language server with Reel's registered author API"
)]
struct Arguments {
    /// Select compile-time branches and resource overlays for this editor session.
    #[arg(long, short = 't', visible_alias = "target", default_value = std::env::consts::OS, value_parser = reel_package::resource_target::ResourceTarget::parse)]
    resource_target: reel_package::resource_target::ResourceTarget,
}

fn main() {
    let arguments = Arguments::parse();
    if let Err(error) = aside_lsp::run_stdio(reel_cli::editor::options_for_target(
        arguments.resource_target,
    )) {
        eprintln!("reel-lsp: {error}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_flags_select_the_same_editor_resources() {
        for flag in ["--resource-target", "--target", "-t"] {
            let args = Arguments::try_parse_from(["reel-lsp", flag, "vita"]).unwrap();
            assert_eq!(args.resource_target.as_str(), "vita");
        }
    }
}
