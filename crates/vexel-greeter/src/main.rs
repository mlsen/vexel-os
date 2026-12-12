use clap::Parser;
use tracing::info;
use tracing_subscriber::EnvFilter;
use vexel_protocol::VexelConfig;
use vexel_ui::Canvas;

#[derive(Debug, Parser)]
#[command(
    name = "vexel-greeter",
    version,
    about = "Native Wayland greetd login greeter for VEXEL OS"
)]
struct Cli {
    /// Override theme name (e.g. slate-carbon, frosted-fluent, crisp-daylight)
    #[arg(long)]
    theme: Option<String>,

    /// Session command to launch on successful greetd authentication
    #[arg(long, default_value = "vexel-wm")]
    session_cmd: String,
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
        session_cmd = %cli.session_cmd,
        greetd_sock = ?std::env::var_os("GREETD_SOCK"),
        "vexel-greeter bootstrap ready (layer-shell UI & greetd IPC arrive in M2)"
    );
}
