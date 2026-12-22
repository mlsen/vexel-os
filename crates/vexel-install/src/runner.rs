use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::thread;

use crate::generator::{
    generate_config, hash_password_for_nixos, render_disko_nix_full, FilesystemChoice, InstallPlan,
    PartitionMode,
};

static STAGING_NONCE: AtomicU64 = AtomicU64::new(1);

/// RAII wrapper that wipes a secret string with volatile writes on drop, even on early `?` returns.
struct ZeroizingString(String);

impl ZeroizingString {
    fn as_str(&self) -> &str {
        &self.0
    }
}

impl Drop for ZeroizingString {
    fn drop(&mut self) {
        unsafe {
            for b in self.0.as_bytes_mut() {
                std::ptr::write_volatile(b, 0);
            }
        }
        std::sync::atomic::compiler_fence(Ordering::SeqCst);
    }
}

/// Private 0700 per-run staging directory removed automatically on drop.
struct PrivateStagingDir {
    path: PathBuf,
}

impl PrivateStagingDir {
    fn create() -> Result<Self, String> {
        let base = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .unwrap_or_else(std::env::temp_dir);
        let pid = std::process::id();
        for _ in 0..32 {
            let nonce = STAGING_NONCE.fetch_add(1, Ordering::Relaxed);
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let candidate = base.join(format!("vexel-install-{pid}-{nonce}-{ts:x}"));
            match fs::DirBuilder::new().mode(0o700).create(&candidate) {
                Ok(()) => return Ok(Self { path: candidate }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    return Err(format!(
                        "failed to create private staging dir {}: {e}",
                        candidate.display()
                    ));
                }
            }
        }
        Err("failed to allocate unique private staging directory".into())
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for PrivateStagingDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallPhase {
    Preparing,
    Partitioning,
    GeneratingHardwareConfig,
    WritingNixConfig,
    InstallingSystem,
    Finishing,
    Completed,
    Failed,
}

impl InstallPhase {
    pub fn progress_fraction(self) -> f32 {
        match self {
            InstallPhase::Preparing => 0.08,
            InstallPhase::Partitioning => 0.24,
            InstallPhase::GeneratingHardwareConfig => 0.40,
            InstallPhase::WritingNixConfig => 0.52,
            InstallPhase::InstallingSystem => 0.82,
            InstallPhase::Finishing => 0.95,
            InstallPhase::Completed => 1.0,
            InstallPhase::Failed => 1.0,
        }
    }

    pub fn label(self, german: bool) -> &'static str {
        match (self, german) {
            (InstallPhase::Preparing, true) => "Vorbereitung & Passwort-Hash…",
            (InstallPhase::Preparing, false) => "Preparing & hashing credentials…",
            (InstallPhase::Partitioning, true) => {
                "Datenträger partitionieren & formatieren (disko)…"
            }
            (InstallPhase::Partitioning, false) => "Partitioning & formatting target disk (disko)…",
            (InstallPhase::GeneratingHardwareConfig, true) => "Hardware-Konfiguration erzeugen…",
            (InstallPhase::GeneratingHardwareConfig, false) => {
                "Generating hardware-configuration.nix…"
            }
            (InstallPhase::WritingNixConfig, true) => {
                "VEXEL OS Flake nach /mnt/etc/nixos schreiben…"
            }
            (InstallPhase::WritingNixConfig, false) => "Writing VEXEL OS flake to /mnt/etc/nixos…",
            (InstallPhase::InstallingSystem, true) => "VEXEL OS installieren (nixos-install)…",
            (InstallPhase::InstallingSystem, false) => "Installing VEXEL OS (nixos-install)…",
            (InstallPhase::Finishing, true) => "Abschließen & aufräumen…",
            (InstallPhase::Finishing, false) => "Finalizing installation…",
            (InstallPhase::Completed, true) => "Installation erfolgreich abgeschlossen!",
            (InstallPhase::Completed, false) => "Installation completed successfully!",
            (InstallPhase::Failed, true) => "Installation fehlgeschlagen",
            (InstallPhase::Failed, false) => "Installation failed",
        }
    }
}

#[derive(Debug, Clone)]
pub enum RunnerEvent {
    Phase(InstallPhase),
    Log(String),
    Finished(Result<(), String>),
}

/// RAII guard for temporary LUKS passphrase keyfile: written mode 0600, overwritten with zeros
/// and unlinked automatically on drop (whether install succeeds or fails).
pub struct SecretKeyFile {
    path: PathBuf,
    len: usize,
}

impl SecretKeyFile {
    pub fn write_secure(path: impl Into<PathBuf>, secret: &str) -> Result<Self, String> {
        let path = path.into();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::remove_file(&path);
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
            .map_err(|e| format!("failed to create {}: {e}", path.display()))?;
        file.write_all(secret.as_bytes())
            .map_err(|e| format!("failed to write LUKS keyfile: {e}"))?;
        file.flush()
            .map_err(|e| format!("failed to flush LUKS keyfile: {e}"))?;
        Ok(Self {
            path,
            len: secret.len().max(64),
        })
    }
}

impl Drop for SecretKeyFile {
    fn drop(&mut self) {
        if let Ok(mut file) = fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&self.path)
        {
            let zeros = vec![0u8; self.len];
            let _ = file.write_all(&zeros);
            let _ = file.flush();
        }
        let _ = fs::remove_file(&self.path);
    }
}

pub fn build_nixos_install_args(plan: &InstallPlan, offline_inputs_dir: &Path) -> Vec<String> {
    let mut args = vec![
        "--root".to_string(),
        "/mnt".to_string(),
        "--no-root-passwd".to_string(),
        "--no-channel-copy".to_string(),
        "--flake".to_string(),
        format!("/mnt/etc/nixos#{}", plan.host_name.trim()),
    ];

    // Always override flake inputs from /etc/vexel-os/offline-inputs when present on the Live-ISO
    // so both offline and online installs reuse the bundled store closure without needing GitHub
    // access for vexel-os / private vexel-de during installation.
    let input_overrides = [
        ("vexel-os", "vexel-os"),
        ("vexel-os/nixpkgs", "nixpkgs"),
        ("vexel-os/vexel-de", "vexel-de"),
        ("vexel-os/vexel-de/crane", "crane"),
        ("vexel-os/disko", "disko"),
        ("vexel-os/nixos-hardware", "nixos-hardware"),
    ];
    let mut used_local_overrides = false;
    for (input_ref, dir_name) in input_overrides {
        let p = offline_inputs_dir.join(dir_name);
        if p.exists() {
            let resolved = fs::canonicalize(&p).unwrap_or(p);
            used_local_overrides = true;
            args.push("--override-input".to_string());
            args.push(input_ref.to_string());
            args.push(format!("path:{}", resolved.display()));
        }
    }
    if used_local_overrides {
        // Keep /mnt/etc/nixos free of ephemeral Live-ISO /etc/vexel-os/offline-inputs lock paths
        args.push("--no-write-lock-file".to_string());
    }

    if plan.offline_mode {
        // nixos-install does not accept `--offline` directly; forward via `--option`.
        args.push("--option".to_string());
        args.push("offline".to_string());
        args.push("true".to_string());
        args.push("--option".to_string());
        args.push("substituters".to_string());
        args.push(String::new());
    }

    args
}

pub fn build_disko_args_and_env(
    plan: &InstallPlan,
    disko_nix_path: &Path,
    offline_inputs_dir: &Path,
) -> (Vec<String>, Vec<(&'static str, String)>) {
    let args = vec![
        "--mode".to_string(),
        "destroy,format,mount".to_string(),
        "--yes-wipe-all-disks".to_string(),
        disko_nix_path.display().to_string(),
    ];
    let mut extra_env: Vec<(&'static str, String)> = Vec::new();
    let offline_nixpkgs = offline_inputs_dir.join("nixpkgs");
    if offline_nixpkgs.exists() {
        let resolved = fs::canonicalize(&offline_nixpkgs).unwrap_or(offline_nixpkgs);
        extra_env.push(("NIX_PATH", format!("nixpkgs={}", resolved.display())));
    }
    if plan.offline_mode {
        extra_env.push(("NIX_CONFIG", "offline = true\nsubstituters = ".to_string()));
    }
    (args, extra_env)
}

/// Whether `/proc/self/mounts` lists a mount at `dir` or anywhere below it.
fn mounted_at_or_below(dir: &str) -> bool {
    fs::read_to_string("/proc/self/mounts")
        .map(|mounts| mounts_at_or_below(&mounts, dir))
        .unwrap_or(false)
}

fn mounts_at_or_below(proc_mounts: &str, dir: &str) -> bool {
    let below = format!("{}/", dir.trim_end_matches('/'));
    proc_mounts
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1))
        .any(|mp| mp == dir || mp.starts_with(&below))
}

fn running_as_root() -> bool {
    unsafe { libc::geteuid() == 0 }
}

fn find_wrapper_bin(name: &str) -> String {
    let wrapper = PathBuf::from("/run/wrappers/bin").join(name);
    if wrapper.is_file() {
        wrapper.display().to_string()
    } else {
        name.to_string()
    }
}

fn can_passwordless_sudo(sudo_bin: &str) -> bool {
    Command::new(sudo_bin)
        .args(["-n", "true"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn build_privileged_invocation(
    program: &str,
    args: &[String],
    extra_env: &[(&str, String)],
) -> (String, Vec<String>) {
    let sudo_bin = find_wrapper_bin("sudo");
    if can_passwordless_sudo(&sudo_bin) {
        let mut preserve = vec![
            "PATH".to_string(),
            "NIX_PATH".to_string(),
            "NIX_REMOTE".to_string(),
            "NIX_CONFIG".to_string(),
        ];
        for (k, _) in extra_env {
            if !preserve.iter().any(|p| p == k) {
                preserve.push((*k).to_string());
            }
        }
        let mut full = Vec::with_capacity(args.len() + 3);
        full.push("-n".to_string());
        full.push(format!("--preserve-env={}", preserve.join(",")));
        full.push(program.to_string());
        full.extend(args.iter().cloned());
        return (sudo_bin, full);
    }

    let pkexec_bin = find_wrapper_bin("pkexec");
    let env_bin = if Path::new("/run/current-system/sw/bin/env").is_file() {
        "/run/current-system/sw/bin/env"
    } else {
        "/usr/bin/env"
    };
    let sys_path = std::env::var("PATH").unwrap_or_else(|_| {
        "/run/wrappers/bin:/run/current-system/sw/bin:/nix/var/nix/profiles/default/bin:/usr/bin:/bin".into()
    });
    let mut full = Vec::with_capacity(args.len() + extra_env.len() + 3);
    full.push(env_bin.to_string());
    full.push(format!(
        "PATH=/run/wrappers/bin:/run/current-system/sw/bin:{sys_path}"
    ));
    for (k, v) in extra_env {
        full.push(format!("{k}={v}"));
    }
    full.push(program.to_string());
    full.extend(args.iter().cloned());
    (pkexec_bin, full)
}

fn stream_command(
    tx: &Sender<RunnerEvent>,
    program: &str,
    args: &[String],
    extra_env: &[(&str, String)],
    privileged: bool,
) -> Result<(), String> {
    let (actual_prog, actual_args): (String, Vec<String>) = if privileged && !running_as_root() {
        build_privileged_invocation(program, args, extra_env)
    } else {
        (program.to_string(), args.to_vec())
    };

    let _ = tx.send(RunnerEvent::Log(format!(
        "$ {} {}",
        actual_prog,
        actual_args.join(" ")
    )));

    let mut cmd = Command::new(&actual_prog);
    cmd.args(&actual_args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to launch {actual_prog}: {e}"))?;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let tx_out = tx.clone();
    let t_out = thread::spawn(move || {
        if let Some(out) = stdout {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                let _ = tx_out.send(RunnerEvent::Log(line));
            }
        }
    });

    let tx_err = tx.clone();
    let t_err = thread::spawn(move || {
        if let Some(err) = stderr {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                let _ = tx_err.send(RunnerEvent::Log(line));
            }
        }
    });

    let status = child
        .wait()
        .map_err(|e| format!("failed waiting for {actual_prog}: {e}"))?;
    let _ = t_out.join();
    let _ = t_err.join();

    if status.success() {
        Ok(())
    } else {
        Err(format!("{program} exited with {status}"))
    }
}

pub fn spawn_installation(
    mut plan: InstallPlan,
    user_password: String,
    luks_passphrase: String,
    offline_inputs_dir: PathBuf,
    dry_run_dir: Option<PathBuf>,
    tx: Sender<RunnerEvent>,
) {
    let user_password = ZeroizingString(user_password);
    let luks_passphrase = ZeroizingString(luks_passphrase);
    let tx_err = tx.clone();
    if let Err(e) = thread::Builder::new()
        .name("vexel-install-runner".into())
        .spawn(move || {
            let res = run_installation_blocking(
                &mut plan,
                user_password,
                luks_passphrase,
                &offline_inputs_dir,
                dry_run_dir.as_deref(),
                &tx,
            );
            match res {
                Ok(()) => {
                    let _ = tx.send(RunnerEvent::Phase(InstallPhase::Completed));
                    let _ = tx.send(RunnerEvent::Finished(Ok(())));
                }
                Err(err) => {
                    let _ = tx.send(RunnerEvent::Log(format!("ERROR: {err}")));
                    let _ = tx.send(RunnerEvent::Phase(InstallPhase::Failed));
                    let _ = tx.send(RunnerEvent::Finished(Err(err)));
                }
            }
        })
    {
        let msg = format!("failed to spawn installer thread: {e}");
        let _ = tx_err.send(RunnerEvent::Log(format!("ERROR: {msg}")));
        let _ = tx_err.send(RunnerEvent::Phase(InstallPhase::Failed));
        let _ = tx_err.send(RunnerEvent::Finished(Err(msg)));
    }
}

fn run_installation_blocking(
    plan: &mut InstallPlan,
    user_password: ZeroizingString,
    luks_passphrase: ZeroizingString,
    offline_inputs_dir: &Path,
    dry_run_dir: Option<&Path>,
    tx: &Sender<RunnerEvent>,
) -> Result<(), String> {
    let _ = tx.send(RunnerEvent::Phase(InstallPhase::Preparing));

    if plan.password_hash.trim().is_empty() && !user_password.as_str().is_empty() {
        let _ = tx.send(RunnerEvent::Log(
            "Hashing user password locally (yescrypt/SHA-512)…".into(),
        ));
        plan.password_hash = hash_password_for_nixos(user_password.as_str())?;
    }
    drop(user_password);

    let generated = generate_config(plan)?;

    // Dry-run mode: emit flake + config + disko into dry_run_dir without touching block devices
    if let Some(dir) = dry_run_dir {
        drop(luks_passphrase);
        let _ = tx.send(RunnerEvent::Phase(InstallPhase::WritingNixConfig));
        let _ = tx.send(RunnerEvent::Log(format!(
            "Dry-run mode: writing generated NixOS flake to {}",
            dir.display()
        )));
        let lock_src = offline_inputs_dir.join("flake.lock");
        generated.write_to_dir(dir, lock_src.is_file().then_some(lock_src.as_path()))?;
        let install_args = build_nixos_install_args(plan, offline_inputs_dir);
        let _ = tx.send(RunnerEvent::Log(format!(
            "Planned command: nixos-install {}",
            install_args.join(" ")
        )));
        let _ = tx.send(RunnerEvent::Phase(InstallPhase::Finishing));
        return Ok(());
    }

    // Real installation path: use a private 0700 per-run staging dir cleaned up on drop
    let staging = PrivateStagingDir::create()?;
    let staging_dir = staging.path();

    let use_disko = matches!(plan.partition_mode, PartitionMode::EraseDisk);
    let _luks_guard = match &plan.partition_mode {
        PartitionMode::EraseDisk => {
            let (staging_disko_content, guard) = if plan.encrypt_luks {
                let key_path = staging_dir.join("luks.key");
                let guard = SecretKeyFile::write_secure(&key_path, luks_passphrase.as_str())?;
                drop(luks_passphrase);
                let disko_content = render_disko_nix_full(
                    &plan.disk_device,
                    plan.filesystem,
                    true,
                    plan.enable_hibernation,
                    &key_path.display().to_string(),
                );
                (disko_content, Some(guard))
            } else {
                drop(luks_passphrase);
                (generated.disko_nix.clone(), None)
            };

            let staging_disko = staging_dir.join("disko-run.nix");
            fs::write(&staging_disko, &staging_disko_content)
                .map_err(|e| format!("failed to write {}: {e}", staging_disko.display()))?;

            // Last-moment safety net: /dev names are handed out in detection order, so
            // make sure the path still is the disk the user confirmed and not the
            // medium the live system runs from.
            let disks_now = crate::probe::detect_disks()?;
            crate::probe::verify_target_disk(
                &disks_now,
                plan.disk_device.trim(),
                plan.disk_identity.as_ref(),
            )?;

            // Step 1: Partition, format & mount target disk with disko
            let _ = tx.send(RunnerEvent::Phase(InstallPhase::Partitioning));
            let (disko_args, disko_env) =
                build_disko_args_and_env(plan, &staging_disko, offline_inputs_dir);
            stream_command(tx, "disko", &disko_args, &disko_env, true)?;

            // Step 2: Generate hardware-configuration.nix without filesystems (disko owns mounts)
            let _ = tx.send(RunnerEvent::Phase(InstallPhase::GeneratingHardwareConfig));
            stream_command(
                tx,
                "nixos-generate-config",
                &["--no-filesystems".into(), "--root".into(), "/mnt".into()],
                &[],
                true,
            )?;
            guard
        }
        PartitionMode::ExistingPartitions {
            esp_partition,
            root_partition,
        } => {
            drop(luks_passphrase);
            let _ = tx.send(RunnerEvent::Phase(InstallPhase::Partitioning));
            // A previous attempt that failed half-way leaves the target mounted below
            // /mnt; the safety check below would then refuse every retry.
            if mounted_at_or_below("/mnt") {
                let _ = tx.send(RunnerEvent::Log(
                    "Unmounting what an earlier attempt left below /mnt…".into(),
                ));
                let _ = stream_command(tx, "umount", &["-R".into(), "/mnt".into()], &[], true);
            }
            // Last-moment safety net: re-read both partitions from the kernel and refuse
            // anything that looks like Windows, BitLocker, LUKS or a mounted filesystem,
            // even if the UI state was stale.
            let root_now = crate::probe::probe_partition(root_partition)?;
            if let Some(b) = crate::probe::root_partition_blocker(&root_now) {
                return Err(format!(
                    "Refusing to format {root_partition}: {}",
                    b.label(false)
                ));
            }
            let esp_now = crate::probe::probe_partition(esp_partition)?;
            if let Some(b) = crate::probe::esp_partition_blocker(&esp_now) {
                return Err(format!(
                    "Refusing to use {esp_partition} as EFI partition: {}",
                    b.label(false)
                ));
            }
            let _ = tx.send(RunnerEvent::Log(format!(
                "Dual-boot mode: formatting {} ({}) and preserving ESP {}",
                root_partition,
                plan.filesystem.label(),
                esp_partition
            )));
            match plan.filesystem {
                FilesystemChoice::Btrfs => {
                    stream_command(
                        tx,
                        "mkfs.btrfs",
                        &[
                            "-f".into(),
                            "-L".into(),
                            "vexel-root".into(),
                            root_partition.clone(),
                        ],
                        &[],
                        true,
                    )?;
                    stream_command(
                        tx,
                        "mount",
                        &[root_partition.clone(), "/mnt".into()],
                        &[],
                        true,
                    )?;
                    let mut subvols = vec!["/@", "/@home", "/@nix", "/@log"];
                    if plan.enable_hibernation {
                        subvols.push("/@swap");
                    }
                    for sv in &subvols {
                        stream_command(
                            tx,
                            "btrfs",
                            &["subvolume".into(), "create".into(), format!("/mnt{sv}")],
                            &[],
                            true,
                        )?;
                    }
                    stream_command(tx, "umount", &["/mnt".into()], &[], true)?;
                    stream_command(
                        tx,
                        "mount",
                        &[
                            "-o".into(),
                            "subvol=@,compress=zstd,noatime".into(),
                            root_partition.clone(),
                            "/mnt".into(),
                        ],
                        &[],
                        true,
                    )?;
                    for (mp, opts) in [
                        ("/mnt/home", "subvol=@home,compress=zstd,noatime"),
                        ("/mnt/nix", "subvol=@nix,compress=zstd,noatime"),
                        ("/mnt/var/log", "subvol=@log,compress=zstd,noatime"),
                    ] {
                        stream_command(tx, "mkdir", &["-p".into(), mp.into()], &[], true)?;
                        stream_command(
                            tx,
                            "mount",
                            &["-o".into(), opts.into(), root_partition.clone(), mp.into()],
                            &[],
                            true,
                        )?;
                    }
                    if plan.enable_hibernation {
                        stream_command(tx, "mkdir", &["-p".into(), "/mnt/swap".into()], &[], true)?;
                        stream_command(
                            tx,
                            "mount",
                            &[
                                "-o".into(),
                                "subvol=@swap,noatime".into(),
                                root_partition.clone(),
                                "/mnt/swap".into(),
                            ],
                            &[],
                            true,
                        )?;
                    }
                }
                FilesystemChoice::Ext4 => {
                    stream_command(
                        tx,
                        "mkfs.ext4",
                        &[
                            "-F".into(),
                            "-L".into(),
                            "vexel-root".into(),
                            root_partition.clone(),
                        ],
                        &[],
                        true,
                    )?;
                    stream_command(
                        tx,
                        "mount",
                        &[root_partition.clone(), "/mnt".into()],
                        &[],
                        true,
                    )?;
                }
            }
            stream_command(tx, "mkdir", &["-p".into(), "/mnt/boot".into()], &[], true)?;
            // umask=0077 as in the whole-disk layout: nixos-generate-config carries the
            // mask over, so the boot loader's random seed is not world-readable.
            stream_command(
                tx,
                "mount",
                &[
                    "-o".into(),
                    "umask=0077".into(),
                    esp_partition.clone(),
                    "/mnt/boot".into(),
                ],
                &[],
                true,
            )?;

            // Generate hardware-configuration.nix WITH filesystems for existing partitions
            let _ = tx.send(RunnerEvent::Phase(InstallPhase::GeneratingHardwareConfig));
            stream_command(
                tx,
                "nixos-generate-config",
                &["--root".into(), "/mnt".into()],
                &[],
                true,
            )?;
            None
        }
    };

    // Step 3: Stage /mnt/etc/nixos/{flake.nix,configuration.nix,disko.nix,vexel-managed.nix}
    let _ = tx.send(RunnerEvent::Phase(InstallPhase::WritingNixConfig));
    generated.write_to_dir(staging_dir, None)?;

    let install_files: Vec<&str> = if use_disko {
        vec![
            "flake.nix",
            "configuration.nix",
            "disko.nix",
            "vexel-managed.nix",
        ]
    } else {
        vec!["flake.nix", "configuration.nix", "vexel-managed.nix"]
    };
    for name in install_files {
        stream_command(
            tx,
            "install",
            &[
                "-m".into(),
                "0644".into(),
                staging_dir.join(name).display().to_string(),
                format!("/mnt/etc/nixos/{name}"),
            ],
            &[],
            true,
        )?;
    }

    // Step 4: Run nixos-install (with --offline + local store overrides when offline_mode is active)
    let _ = tx.send(RunnerEvent::Phase(InstallPhase::InstallingSystem));
    let nixos_install_args = build_nixos_install_args(plan, offline_inputs_dir);
    stream_command(tx, "nixos-install", &nixos_install_args, &[], true)?;

    // Step 5: Sync filesystems & clean up keyfile + staging dir via drop guards
    let _ = tx.send(RunnerEvent::Phase(InstallPhase::Finishing));
    let _ = tx.send(RunnerEvent::Log("Syncing mounted filesystems…".into()));
    let _ = Command::new("sync").status();

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_install_args_include_all_present_override_inputs() {
        let fake_inputs =
            std::env::temp_dir().join(format!("vexel-offline-inputs-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&fake_inputs);
        fs::create_dir_all(fake_inputs.join("nixpkgs")).unwrap();
        fs::create_dir_all(fake_inputs.join("vexel-os")).unwrap();
        fs::create_dir_all(fake_inputs.join("disko")).unwrap();
        fs::create_dir_all(fake_inputs.join("vexel-de")).unwrap();
        fs::create_dir_all(fake_inputs.join("crane")).unwrap();

        let plan = InstallPlan {
            host_name: "thinkpad".into(),
            offline_mode: true,
            ..Default::default()
        };

        let args = build_nixos_install_args(&plan, &fake_inputs);
        assert!(args.contains(&"--no-write-lock-file".to_string()));
        assert!(args.contains(&"offline".to_string()));
        assert!(args.contains(&"/mnt/etc/nixos#thinkpad".to_string()));
        assert!(args.contains(&"vexel-os".to_string()));
        assert!(args.contains(&"vexel-os/nixpkgs".to_string()));
        assert!(args.contains(&"vexel-os/disko".to_string()));
        assert!(args.contains(&"vexel-os/vexel-de".to_string()));
        assert!(args.contains(&"vexel-os/vexel-de/crane".to_string()));
        assert!(!args.contains(&"vexel-os/nixos-hardware".to_string()));

        let _ = fs::remove_dir_all(&fake_inputs);
    }

    #[test]
    fn offline_install_args_canonicalize_symlink_inputs() {
        let base =
            std::env::temp_dir().join(format!("vexel-offline-symlink-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let real_store = base.join("store");
        let etc_links = base.join("etc-links");
        fs::create_dir_all(real_store.join("disko-src")).unwrap();
        fs::create_dir_all(&etc_links).unwrap();
        std::os::unix::fs::symlink(real_store.join("disko-src"), etc_links.join("disko")).unwrap();

        let plan = InstallPlan {
            host_name: "vexel".into(),
            offline_mode: false,
            ..Default::default()
        };

        let args = build_nixos_install_args(&plan, &etc_links);
        let expected = format!(
            "path:{}",
            fs::canonicalize(real_store.join("disko-src"))
                .unwrap()
                .display()
        );
        assert!(args.contains(&expected), "args were: {args:?}");
        assert!(
            !args
                .iter()
                .any(|a| a.contains(&etc_links.join("disko").display().to_string())),
            "symlink path must not be passed to --override-input: {args:?}"
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn detects_leftover_mounts_of_a_failed_attempt() {
        let mounts = "\
/dev/nvme0n1p5 /mnt btrfs rw,noatime,subvol=/@ 0 0
/dev/nvme0n1p1 /mnt/boot vfat rw 0 0
tmpfs /mnt2 tmpfs rw 0 0
";
        assert!(mounts_at_or_below(mounts, "/mnt"));
        assert!(mounts_at_or_below(
            "/dev/sda1 /mnt/boot vfat rw 0 0\n",
            "/mnt"
        ));
        assert!(!mounts_at_or_below("tmpfs /mnt2 tmpfs rw 0 0\n", "/mnt"));
        assert!(!mounts_at_or_below("", "/mnt"));
    }

    #[test]
    fn secret_key_file_is_removed_on_drop() {
        let key_path =
            std::env::temp_dir().join(format!("vexel-luks-key-test-{}", std::process::id()));
        {
            let _guard = SecretKeyFile::write_secure(&key_path, "super-secret").unwrap();
            assert!(key_path.exists());
            assert_eq!(fs::read_to_string(&key_path).unwrap(), "super-secret");
        }
        assert!(!key_path.exists());
    }

    #[test]
    fn disko_offline_passes_nix_config_via_env_not_invalid_cli_flag() {
        let base =
            std::env::temp_dir().join(format!("vexel-disko-env-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("nixpkgs")).unwrap();

        let plan = InstallPlan {
            offline_mode: true,
            ..Default::default()
        };
        let (args, env) = build_disko_args_and_env(&plan, Path::new("/tmp/disko.nix"), &base);
        assert!(
            !args.iter().any(|a| a == "--nix-config"),
            "disko does not support --nix-config CLI flag: {args:?}"
        );
        assert!(
            env.iter()
                .any(|(k, v)| *k == "NIX_CONFIG" && v.contains("offline = true")),
            "expected offline NIX_CONFIG in env: {env:?}"
        );
        assert!(
            env.iter()
                .any(|(k, v)| *k == "NIX_PATH" && v.starts_with("nixpkgs=")),
            "expected NIX_PATH in env: {env:?}"
        );

        let _ = fs::remove_dir_all(&base);
    }
}
