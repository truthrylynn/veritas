//! Native Pure-Rust GPU Desktop binary (`veritas-desktop`).

use std::path::PathBuf;

use clap::Parser;

#[derive(Debug, Parser)]
#[command(
    name = "veritas-desktop",
    version,
    about = "Veritas Company OS — 100% Pure Rust Native Desktop Application"
)]
struct DesktopCli {
    /// State directory
    #[arg(long, env = "VERITAS_STATE_DIR", default_value = ".veritas")]
    state_dir: PathBuf,
}

fn main() -> eframe::Result<()> {
    let cli = DesktopCli::parse();
    veritas::desktop::run_desktop(cli.state_dir)
}
