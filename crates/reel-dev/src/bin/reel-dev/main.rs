#[cfg(not(target_os = "vita"))]
mod cli;

#[cfg(not(target_os = "vita"))]
fn main() -> anyhow::Result<()> {
    cli::run()
}

#[cfg(target_os = "vita")]
fn main() {
    eprintln!("For Vita, build --bin reel-device-checks --features device-checks");
    std::process::exit(1);
}
