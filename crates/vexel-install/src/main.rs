use std::path::PathBuf;

use clap::Parser;
use tracing::info;
use tracing_subscriber::EnvFilter;
use vexel_protocol::VexelConfig;
use vexel_ui::Canvas;

#[derive(Debug, Parser)]
#[command(
    name = "vexel-install",
    version,
    about = "Native Wayland NixOS installer for VEXEL OS"
)]
struct Cli {
    /// Override theme name (e.g. slate-carbon, frosted-fluent, crisp-daylight)
    #[arg(long)]
    theme: Option<String>,

    /// Optional dry-run target directory to emit generated NixOS flake files without partitioning
    #[arg(long)]
    dry_run_dir: Option<PathBuf>,

    /// Force offline installation mode using pre-bundled store closure & flake inputs
    #[arg(long, default_value_t = false)]
    offline: bool,
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    let cfg = VexelConfig::default();
    vexel_i18n::init_with_config(cfg.locale.as_deref());
    let theme = cli.theme.unwrap_or(cfg.theme);
    let _smoke_canvas = Canvas::new(1, 1);

    info!(
        theme = %theme,
        locale = %vexel_i18n::current_locale(),
        offline = cli.offline,
        dry_run_dir = ?cli.dry_run_dir,
        "vexel-install bootstrap ready (GUI wizard arrives in M4/M5)"
    );
}
