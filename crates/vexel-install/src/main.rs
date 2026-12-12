mod generator;
mod probe;
mod runner;

use std::path::PathBuf;

use clap::Parser;
use tracing::{error, info};
use tracing_subscriber::EnvFilter;
use vexel_protocol::VexelConfig;

use crate::generator::{generate_config, FilesystemChoice, InstallPlan};
use crate::probe::SystemProbe;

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

    /// Show Live-ISO welcome choice ("Try VEXEL OS" vs "Install VEXEL OS") before the wizard
    #[arg(long, default_value_t = false)]
    welcome: bool,

    /// Emit generated NixOS flake files to DIR and exit without touching disks (CLI dry-run)
    #[arg(long)]
    dry_run_dir: Option<PathBuf>,

    /// Force offline installation mode using pre-bundled store closure & flake inputs
    #[arg(long, default_value_t = false)]
    offline: bool,

    /// Target hostname override (for CLI dry-run)
    #[arg(long, default_value = "vexel")]
    hostname: String,

    /// Target username override (for CLI dry-run)
    #[arg(long, default_value = "ml")]
    username: String,

    /// Target disk device override (for CLI dry-run)
    #[arg(long)]
    disk: Option<String>,

    /// Enable LUKS2 encryption (for CLI dry-run)
    #[arg(long, default_value_t = false)]
    encrypt: bool,

    /// Filesystem choice: btrfs or ext4 (for CLI dry-run)
    #[arg(long, default_value = "btrfs")]
    fs: String,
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

    let probe = SystemProbe::detect();
    info!(
        uefi = probe.is_uefi,
        laptop = probe.is_laptop,
        online = probe.network_online,
        offline_ready = probe.offline_ready,
        gpu = ?probe.gpu_vendor,
        disks = probe.disks.len(),
        "system probe completed"
    );

    if let Some(ref dry_dir) = cli.dry_run_dir {
        let mut plan = InstallPlan::default();
        plan.host_name = cli.hostname;
        plan.username = cli.username;
        plan.theme = theme;
        plan.gpu = probe.gpu_vendor;
        plan.laptop = probe.is_laptop;
        plan.encrypt_luks = cli.encrypt;
        plan.offline_mode = cli.offline || (probe.offline_ready && !probe.network_online);
        plan.filesystem = if cli.fs.eq_ignore_ascii_case("ext4") {
            FilesystemChoice::Ext4
        } else {
            FilesystemChoice::Btrfs
        };
        if let Some(disk) = cli
            .disk
            .or_else(|| probe.first_installable_disk().map(|d| d.path.clone()))
        {
            plan.disk_device = disk;
        }
        plan.password_hash = "$y$j9T$dryrunplaceholder$dryrunhash".into();

        match generate_config(&plan) {
            Ok(generated) => {
                let lock_src = probe.offline_inputs_dir.join("flake.lock");
                if let Err(err) = generated.write_to_dir(
                    dry_dir,
                    lock_src.is_file().then_some(lock_src.as_path()),
                ) {
                    error!(error = %err, "dry-run failed to write config");
                    std::process::exit(1);
                }
                let args = runner::build_nixos_install_args(&plan, &probe.offline_inputs_dir);
                println!("Generated VEXEL OS flake in {}", dry_dir.display());
                println!("Planned nixos-install args: {}", args.join(" "));
            }
            Err(err) => {
                error!(error = %err, "invalid install plan");
                std::process::exit(1);
            }
        }
        return;
    }

    info!(
        theme = %theme,
        welcome = cli.welcome,
        "vexel-install backend ready (GUI wizard arrives in M5)"
    );
}
