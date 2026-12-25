use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::generator::{
    generate_config, hash_password_for_nixos, installed_flake_lock, render_disko_nix_full,
    FilesystemChoice, GeneratedConfig, InstallPlan, PartitionMode,
};
use crate::probe::{
    detect_disks, detect_network, esp_partition_blocker, missing_offline_input,
    root_partition_blocker, NetworkState, PartitionIdentity, DUALBOOT_GENERATIONS,
    MIN_DUALBOOT_ESP_BYTES, OFFLINE_INPUTS,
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
pub(crate) struct PrivateStagingDir {
    path: PathBuf,
}

impl PrivateStagingDir {
    pub(crate) fn create() -> Result<Self, String> {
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

    pub(crate) fn path(&self) -> &Path {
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
    /// Evaluating the generated configuration, before anything is written to a disk.
    CheckingConfig,
    Partitioning,
    GeneratingHardwareConfig,
    WritingNixConfig,
    InstallingSystem,
    /// The last part of `nixos-install`. From here on the installation is
    /// finished rather than interrupted, see [`CancelToken`].
    InstallingBootloader,
    Finishing,
    Completed,
    Failed,
    Cancelled,
}

impl InstallPhase {
    pub fn progress_fraction(self) -> f32 {
        match self {
            InstallPhase::Preparing => 0.08,
            InstallPhase::CheckingConfig => 0.14,
            InstallPhase::Partitioning => 0.24,
            InstallPhase::GeneratingHardwareConfig => 0.40,
            InstallPhase::WritingNixConfig => 0.52,
            InstallPhase::InstallingSystem => 0.82,
            InstallPhase::InstallingBootloader => 0.90,
            InstallPhase::Finishing => 0.95,
            InstallPhase::Completed => 1.0,
            InstallPhase::Failed => 1.0,
            InstallPhase::Cancelled => 1.0,
        }
    }

    pub fn label(self, german: bool) -> String {
        let fixed = match (self, german) {
            (InstallPhase::InstallingBootloader, _) => {
                return vexel_i18n::t("install.phase.bootloader")
            }
            (InstallPhase::Cancelled, _) => return vexel_i18n::t("install.phase.cancelled"),
            (InstallPhase::CheckingConfig, _) => return vexel_i18n::t("install.phase.checking"),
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
        };
        fixed.to_string()
    }
}

#[derive(Debug, Clone)]
pub enum RunnerEvent {
    Phase(InstallPhase),
    Log(String),
    Finished(Result<(), String>),
    /// Stopped before anything was written: the chosen EFI partition boots another NixOS,
    /// which this installation would replace. Only goes on with
    /// [`InstallPlan::replace_nixos_on_esp`].
    EspHasNixos,
    /// The user cancelled; processes are stopped and the target is released.
    Cancelled {
        /// The target had already been partitioned or formatted.
        disk_touched: bool,
        /// Everything below `/mnt` is unmounted, LUKS and swap are closed.
        released: bool,
    },
}

const RUN_RUNNING: u8 = 0;
const RUN_CANCEL_REQUESTED: u8 = 1;
const RUN_NO_RETURN: u8 = 2;

/// Lets the UI stop a running installation. Cancelling is possible until the
/// boot loader is being installed: interrupting that step can leave a shared EFI
/// partition (dual boot) half written, while letting it finish takes seconds.
/// Whoever gets there first wins: [`CancelToken::request`] and the runner
/// entering the boot loader step exclude each other.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<CancelState>);

#[derive(Debug, Default)]
struct CancelState {
    run: AtomicU8,
    disk_touched: AtomicBool,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// Asks the runner to stop. `false`: too late, the installation is being
    /// finished.
    pub fn request(&self) -> bool {
        match self.0.run.compare_exchange(
            RUN_RUNNING,
            RUN_CANCEL_REQUESTED,
            Ordering::SeqCst,
            Ordering::SeqCst,
        ) {
            Ok(_) => true,
            Err(now) => now == RUN_CANCEL_REQUESTED,
        }
    }

    pub fn is_requested(&self) -> bool {
        self.0.run.load(Ordering::SeqCst) == RUN_CANCEL_REQUESTED
    }

    /// Whether [`CancelToken::request`] can still succeed.
    pub fn can_cancel(&self) -> bool {
        self.0.run.load(Ordering::SeqCst) != RUN_NO_RETURN
    }

    /// The target has been written to: from now on a cancelled installation
    /// leaves it incomplete.
    pub fn disk_touched(&self) -> bool {
        self.0.disk_touched.load(Ordering::SeqCst)
    }

    pub(crate) fn mark_disk_touched(&self) {
        self.0.disk_touched.store(true, Ordering::SeqCst);
    }

    /// `false` when a cancel request came first; it is then carried out.
    pub(crate) fn enter_no_return(&self) -> bool {
        self.0
            .run
            .compare_exchange(
                RUN_RUNNING,
                RUN_NO_RETURN,
                Ordering::SeqCst,
                Ordering::SeqCst,
            )
            .is_ok()
    }
}

/// What a step returns once [`CancelToken::request`] was honoured. Never shown:
/// the UI gets [`RunnerEvent::Cancelled`] instead.
const CANCELLED: &str = "cancelled by the user";

/// Likewise for [`RunnerEvent::EspHasNixos`].
const ESP_HAS_NIXOS: &str = "the EFI partition boots another NixOS";

/// How long a stopped command gets to wind down after SIGTERM before SIGKILL.
const TERM_GRACE: Duration = Duration::from_secs(8);

/// RAII guard for a temporary secret file: written mode 0600, overwritten with zeros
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
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
            .map_err(|e| format!("failed to create {}: {e}", path.display()))?;
        // Even a partial write on a full filesystem must be cleaned up.
        let guard = Self {
            path,
            len: secret.len().max(64),
        };
        file.write_all(secret.as_bytes())
            .and_then(|_| file.flush())
            .map_err(|e| format!("failed to write temporary secret file: {e}"))?;
        Ok(guard)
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

    args.extend(flake_input_args(offline_inputs_dir));

    if plan.offline_mode {
        // nixos-install does not accept `--offline` directly; forward via `--option`.
        args.push("--option".to_string());
        args.push("offline".to_string());
        args.push("true".to_string());
        args.push("--option".to_string());
        // The live medium's own store, and nothing else. Not an empty list: these options
        // come after nixos-install's `--extra-substituters auto?trusted=1` and replace it,
        // which left the new store without any source, building everything from scratch.
        args.push("substituters".to_string());
        args.push("auto?trusted=1".to_string());
        // Without any network connection nix turns substitution off altogether, unless it is
        // asked for by name, and then builds the whole system although it is on the medium.
        args.push("--option".to_string());
        args.push("substitute".to_string());
        args.push("true".to_string());
        // Also copy what nixpkgs marks as "build locally" (unit files, wrappers …).
        // Otherwise it is rebuilt although the finished result is on the medium.
        args.push("--option".to_string());
        args.push("always-allow-substitutes".to_string());
        args.push("true".to_string());
    }

    args
}

/// Where the inputs of the generated flake come from, for `nixos-install` and the check
/// before it.
fn flake_input_args(offline_inputs_dir: &Path) -> Vec<String> {
    let mut args = Vec::new();
    // Always override flake inputs from /etc/vexel-os/offline-inputs when present on the Live-ISO
    // so both offline and online installs reuse the bundled store closure without needing GitHub
    // access for vexel-os / private vexel-de during installation.
    let mut used_local_overrides = false;
    for (input_ref, dir_name) in OFFLINE_INPUTS {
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
    args
}

/// Thrown by the evaluation in [`build_check_args`].
const NVIDIA_NOT_ON_MEDIUM: &str = "vexel-install: the NVIDIA driver is not on the medium";

/// `nix eval` of the system `nixos-install` is going to build from the flake in `dir`.
fn build_check_args(plan: &InstallPlan, dir: &Path, offline_inputs_dir: &Path) -> Vec<String> {
    let mut args: Vec<String> = [
        "--extra-experimental-features",
        "nix-command flakes",
        "eval",
        "--raw",
        // A failure is cached without its reason, a second attempt would not tell it.
        "--option",
        "eval-cache",
        "false",
    ]
    .map(String::from)
    .to_vec();
    args.push(format!(
        "path:{}#nixosConfigurations.\"{}\".config",
        dir.display(),
        plan.host_name.trim()
    ));
    let system = "config.system.build.toplevel.drvPath";
    args.push("--apply".to_string());
    args.push(if plan.offline_mode {
        // Some hardware profiles bring the driver whatever GPU was picked. It evaluates,
        // but could only be downloaded after the disk has been erased.
        format!(
            "config: if config.hardware.nvidia.enabled or false \
             then throw \"{NVIDIA_NOT_ON_MEDIUM}\" else {system}"
        )
    } else {
        format!("config: {system}")
    });
    args.extend(flake_input_args(offline_inputs_dir));
    if plan.offline_mode {
        args.push("--offline".to_string());
    }
    args
}

/// Stands in for the filesystems that `nixos-generate-config` only finds once the
/// partitions are formatted and mounted. With disko the configuration brings its own.
fn placeholder_filesystems(plan: &InstallPlan) -> String {
    let PartitionMode::ExistingPartitions {
        esp_partition,
        root_partition,
    } = &plan.partition_mode
    else {
        return String::new();
    };
    let mut mounts = vec![("/boot", esp_partition.trim(), "vfat")];
    match plan.filesystem {
        FilesystemChoice::Btrfs => {
            for mount_point in ["/", "/home", "/nix", "/var/log"] {
                mounts.push((mount_point, root_partition.trim(), "btrfs"));
            }
            if plan.enable_hibernation {
                mounts.push(("/swap", root_partition.trim(), "btrfs"));
            }
        }
        FilesystemChoice::Ext4 => mounts.push(("/", root_partition.trim(), "ext4")),
    }
    mounts
        .into_iter()
        .map(|(mount_point, device, fs_type)| {
            format!(
                "  fileSystems.\"{mount_point}\" = {{ device = \"{device}\"; fsType = \"{fs_type}\"; }};\n"
            )
        })
        .collect()
}

/// The part of nix's error output that says what is wrong, without the trace.
fn nix_error_reason(stderr: &[String]) -> Option<String> {
    let start = stderr
        .iter()
        .rposition(|l| l.trim_start().starts_with("error:"))?;
    let mut reason = String::new();
    for line in stderr[start..].iter().map(|l| l.trim()) {
        let line = line.strip_prefix("error:").unwrap_or(line).trim();
        // Source excerpts and trace lines.
        let noise = line.is_empty()
            || line.starts_with('…')
            || line.starts_with("at /")
            || line.starts_with('|')
            || line.starts_with(|c: char| c.is_ascii_digit()) && line.contains('|');
        if noise {
            continue;
        }
        if !reason.is_empty() {
            reason.push(' ');
        }
        reason.push_str(line);
        if reason.chars().count() > 400 {
            reason = reason.chars().take(400).collect::<String>() + "…";
            break;
        }
    }
    (!reason.is_empty()).then_some(reason)
}

/// All instances write to /mnt. Hold the underlying directory locked until
/// cleanup finishes. Once something is mounted over it, a new instance would
/// open a different inode, so it must also check the mount table.
fn reserve_install_root(
    tx: &Sender<RunnerEvent>,
    cancel: &CancelToken,
) -> Result<fs::File, String> {
    let root = Path::new("/mnt");
    // Avoid holding somebody else's mount busy while checking it.
    require_free_install_root()?;
    if !root.exists() {
        stream_command(
            tx,
            cancel,
            "mkdir",
            &["-p".into(), "/mnt".into()],
            &[],
            true,
        )?;
    }
    let guard = lock_install_root(root)?;
    require_free_install_root()?;
    Ok(guard)
}

fn lock_install_root(root: &Path) -> Result<fs::File, String> {
    let guard = fs::File::open(root).map_err(|e| format!("Cannot open {}: {e}", root.display()))?;
    guard.try_lock().map_err(|e| {
        format!(
            "Cannot reserve {} for installation. Is another installation running? ({e})",
            root.display()
        )
    })?;
    Ok(guard)
}

/// Do not unmount somebody else's filesystems, even if they look like
/// leftovers. A failed attempt releases its own mounts in release_target.
fn require_free_install_root() -> Result<(), String> {
    let mounts = fs::read_to_string("/proc/self/mounts")
        .map_err(|e| format!("Cannot check the mounts below /mnt: {e}"))?;
    if mounts_at_or_below(&mounts, "/mnt") {
        return Err("A filesystem is already mounted at or below /mnt. Check what is using it before trying again.".into());
    }
    Ok(())
}

struct EspContents {
    has_nixos: bool,
    free_bytes: u64,
    nixos_bytes: u64,
}

/// Estimate for one generation: one fifth of the installer's 500 MiB ESP
/// budget. Actual kernel and initrd sizes depend on hardware and build options.
const BOOT_FILES_BUDGET: u64 = MIN_DUALBOOT_ESP_BYTES / DUALBOOT_GENERATIONS;

impl EspContents {
    fn validate(&self, partition: &str, replace_nixos: bool) -> Result<(), String> {
        if self.has_nixos && !replace_nixos {
            return Err(ESP_HAS_NIXOS.into());
        }
        let reusable = if replace_nixos { self.nixos_bytes } else { 0 };
        let available = self.free_bytes.saturating_add(reusable);
        if available < BOOT_FILES_BUDGET {
            let need = crate::probe::format_bytes(BOOT_FILES_BUDGET);
            let have = available / (1024 * 1024);
            return Err(if vexel_i18n::current_locale().starts_with("de") {
                format!("Auf der EFI-Partition {partition} sind {have} MiB verfügbar. Für die Bootdateien sind schätzungsweise {need} nötig.")
            } else {
                format!("The EFI partition {partition} has {have} MiB available. The estimated space needed for boot files is {need}.")
            });
        }
        Ok(())
    }
}

/// Match only the kernel and initrd names emitted by systemd-boot-builder.py
/// (boot_path and InitrdWithSecretsWriter). Unknown files do not buy us space.
fn nixos_boot_image(name: &str) -> bool {
    let Some((hash, file)) = name.split_once('-') else {
        return false;
    };
    if hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return file == "initrd.efi";
    }
    hash.len() == 32
        && hash
            .bytes()
            .all(|b| b"0123456789abcdfghijklmnpqrsvwxyz".contains(&b))
        && ((file.starts_with("linux-")
            && (file.ends_with("-bzImage.efi") || file.ends_with("-Image.efi")))
            || (file.starts_with("initrd-linux-") && file.ends_with("-initrd.efi")))
}

fn inspect_esp(esp: &Path) -> std::io::Result<EspContents> {
    let dir = fs::File::open(esp)?;
    let mut stat = std::mem::MaybeUninit::uninit();
    // SAFETY: dir stays open and fstatvfs initializes stat on success.
    if unsafe { libc::fstatvfs(dir.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let stat = unsafe { stat.assume_init() };
    let mut contents = EspContents {
        has_nixos: false,
        free_bytes: stat.f_bavail.saturating_mul(stat.f_frsize),
        nixos_bytes: 0,
    };
    // NixOS's systemd-boot builder removes obsolete files in EFI/nixos and
    // nixos-*.conf entries before copying the new generation. Other loaders
    // and nested directories are never counted as reusable space.
    for subdir in ["EFI/nixos", "loader/entries"] {
        let entries = match fs::read_dir(esp.join(subdir)) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if subdir == "loader/entries"
                && !(name.starts_with("nixos-") && name.ends_with(".conf"))
            {
                continue;
            }
            contents.has_nixos = true;
            if subdir != "EFI/nixos" || !nixos_boot_image(&name) {
                continue;
            }
            let metadata = entry.metadata()?;
            if metadata.is_file() {
                contents.nixos_bytes = contents.nixos_bytes.saturating_add(metadata.len());
            }
        }
    }
    Ok(contents)
}

/// Looks for another NixOS on the EFI partition of a dual boot, through a read-only mount.
fn check_esp(
    tx: &Sender<RunnerEvent>,
    cancel: &CancelToken,
    esp_partition: &str,
    replace_nixos: bool,
) -> Result<(), String> {
    require_free_install_root()?;
    if cancel.is_requested() {
        return Err(CANCELLED.into());
    }
    let args = [
        "-o".into(),
        "ro,umask=0022".into(),
        esp_partition.to_string(),
        "/mnt".into(),
    ];
    // Let this short read-only mount finish even when cancelled. Killing
    // mount after its syscall could otherwise leave /mnt busy on retry.
    run_streamed(tx, None, "mount", &args, &[], true)?;
    let contents = inspect_esp(Path::new("/mnt"));
    run_streamed(tx, None, "umount", &["/mnt".into()], &[], true)?;
    if cancel.is_requested() {
        return Err(CANCELLED.into());
    }
    contents
        .map_err(|e| format!("failed to read the EFI partition {esp_partition}: {e}"))?
        .validate(esp_partition, replace_nixos)
}

/// An online installation downloads the system after the disk has been erased, so the
/// package server has to answer before that. The state shown in the UI can be older.
fn require_internet(tx: &Sender<RunnerEvent>, cancel: &CancelToken) -> Result<(), String> {
    let _ = tx.send(RunnerEvent::Log(
        "Checking the connection to cache.nixos.org…".into(),
    ));
    for attempt in 0..3 {
        if attempt > 0 {
            thread::sleep(Duration::from_secs(1));
        }
        if cancel.is_requested() {
            return Err(CANCELLED.into());
        }
        if detect_network(Duration::from_secs(8)) == NetworkState::Online {
            return Ok(());
        }
    }
    Err(vexel_i18n::t("install.net.lost"))
}

/// Evaluates the configuration exactly as `nixos-install` will, on this machine's real
/// hardware, while the disk is still untouched: a hardware profile that asks for a
/// decision or a driver that does not exist must not show after erasing. Returns the
/// flake.lock that was evaluated: the one from the medium, or what nix resolved online.
fn check_configuration(
    tx: &Sender<RunnerEvent>,
    cancel: &CancelToken,
    plan: &InstallPlan,
    generated: &GeneratedConfig,
    staging_dir: &Path,
    offline_inputs_dir: &Path,
) -> Result<Option<String>, String> {
    // A directory of its own: nix copies all of it into the store, which everyone can
    // read, and the staging directory also holds the LUKS key.
    let dir = staging_dir.join("check");
    let lock = installed_flake_lock(plan, offline_inputs_dir)?;
    generated.write_to_dir(&dir, lock.as_deref())?;

    let (res, output) = run_captured(
        tx,
        Some(cancel),
        "nixos-generate-config",
        &["--show-hardware-config".into(), "--no-filesystems".into()],
        &[],
        true,
    );
    res?;
    let hardware = output.stdout.join("\n");
    let wrapper = format!(
        "{{ ... }}:\n{{\n  imports = [ ./detected-hardware.nix ];\n{}}}\n",
        placeholder_filesystems(plan)
    );
    for (name, content) in [
        ("detected-hardware.nix", hardware),
        ("hardware-configuration.nix", wrapper),
    ] {
        let path = dir.join(name);
        fs::write(&path, content)
            .map_err(|e| format!("failed to write {}: {e}", path.display()))?;
    }

    let (res, output) = run_captured(
        tx,
        Some(cancel),
        "nix",
        &build_check_args(plan, &dir, offline_inputs_dir),
        &[],
        false,
    );
    match res {
        Err(err)
            if err != CANCELLED
                && output
                    .stderr
                    .iter()
                    .any(|l| l.contains(NVIDIA_NOT_ON_MEDIUM)) =>
        {
            Err(vexel_i18n::t("install.check.nvidia_offline"))
        }
        Err(err) if err != CANCELLED => Err(vexel_i18n::tf(
            "install.check.failed",
            &[(
                "reason",
                nix_error_reason(&output.stderr).as_deref().unwrap_or(&err),
            )],
        )),
        Err(err) => Err(err),
        Ok(()) => Ok(fs::read_to_string(dir.join("flake.lock")).ok()),
    }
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
    cancel: &CancelToken,
    program: &str,
    args: &[String],
    extra_env: &[(&str, String)],
    privileged: bool,
) -> Result<(), String> {
    run_streamed(tx, Some(cancel), program, args, extra_env, privileged)
}

/// What a command printed, line by line; of a long output only the end.
#[derive(Debug, Default)]
struct CommandOutput {
    stdout: Vec<String>,
    stderr: Vec<String>,
}

const MAX_CAPTURED_LINES: usize = 1000;

/// Runs `program`, forwarding its output line by line. With a [`CancelToken`] the
/// command is not started once a cancel was requested, and stopped when one
/// arrives while it runs.
fn run_streamed(
    tx: &Sender<RunnerEvent>,
    cancel: Option<&CancelToken>,
    program: &str,
    args: &[String],
    extra_env: &[(&str, String)],
    privileged: bool,
) -> Result<(), String> {
    run_captured(tx, cancel, program, args, extra_env, privileged).0
}

/// [`run_streamed`], returning the output as well.
fn run_captured(
    tx: &Sender<RunnerEvent>,
    cancel: Option<&CancelToken>,
    program: &str,
    args: &[String],
    extra_env: &[(&str, String)],
    privileged: bool,
) -> (Result<(), String>, CommandOutput) {
    let output = Arc::new(Mutex::new(CommandOutput::default()));
    let res = run_command(tx, cancel, program, args, extra_env, privileged, &output);
    let output = output
        .lock()
        .map(|mut o| std::mem::take(&mut *o))
        .unwrap_or_default();
    (res, output)
}

fn run_command(
    tx: &Sender<RunnerEvent>,
    cancel: Option<&CancelToken>,
    program: &str,
    args: &[String],
    extra_env: &[(&str, String)],
    privileged: bool,
    output: &Arc<Mutex<CommandOutput>>,
) -> Result<(), String> {
    if cancel.is_some_and(CancelToken::is_requested) {
        return Err(CANCELLED.into());
    }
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
        .stderr(Stdio::piped())
        // A process group of its own, so a cancel reaches the command and what it
        // started, not the installer itself.
        .process_group(0);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to launch {actual_prog}: {e}"))?;

    // nixos-install announces its last step; cancelling ends there.
    let watch_bootloader = (program == "nixos-install")
        .then(|| cancel.cloned())
        .flatten();
    type Lines = fn(&mut CommandOutput) -> &mut Vec<String>;
    let forward = |pipe: Option<Box<dyn std::io::Read + Send>>, lines: Lines| {
        let tx = tx.clone();
        let output = output.clone();
        let watch = watch_bootloader.clone();
        thread::spawn(move || {
            let Some(pipe) = pipe else { return };
            for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                if let Some(cancel) = &watch {
                    if is_bootloader_step_line(&line) && cancel.enter_no_return() {
                        let _ = tx.send(RunnerEvent::Phase(InstallPhase::InstallingBootloader));
                    }
                }
                if let Ok(mut output) = output.lock() {
                    let lines = lines(&mut output);
                    if lines.len() >= MAX_CAPTURED_LINES {
                        lines.drain(..MAX_CAPTURED_LINES / 2);
                    }
                    lines.push(line.clone());
                }
                let _ = tx.send(RunnerEvent::Log(line));
            }
        })
    };
    let t_out = forward(child.stdout.take().map(|p| Box::new(p) as _), |o| {
        &mut o.stdout
    });
    let t_err = forward(child.stderr.take().map(|p| Box::new(p) as _), |o| {
        &mut o.stderr
    });

    let mut term_sent_at: Option<Instant> = None;
    let mut killed = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(e) => return Err(format!("failed waiting for {actual_prog}: {e}")),
        }
        if cancel.is_some_and(CancelToken::is_requested) {
            match term_sent_at {
                None => {
                    let _ = tx.send(RunnerEvent::Log(format!("Cancelling: stopping {program}…")));
                    signal_process_tree(child.id(), libc::SIGTERM);
                    term_sent_at = Some(Instant::now());
                }
                Some(at) if !killed && at.elapsed() >= TERM_GRACE => {
                    let _ = tx.send(RunnerEvent::Log(format!(
                        "{program} did not stop in time, killing it…"
                    )));
                    signal_process_tree(child.id(), libc::SIGKILL);
                    killed = true;
                }
                Some(_) => {}
            }
        }
        thread::sleep(Duration::from_millis(40));
    };

    if term_sent_at.is_none() {
        // (A stopped command's pipes can stay open in a straggler; its output is
        // of no interest any more, so those readers are left to end on their own.)
        let _ = t_out.join();
        let _ = t_err.join();
    }

    if status.success() {
        // Also when the cancel came a moment too late for this command.
        Ok(())
    } else if term_sent_at.is_some() {
        Err(CANCELLED.into())
    } else {
        Err(format!("{program} exited with {status}"))
    }
}

/// `nixos-install` prints this right before it runs the boot loader installer.
fn is_bootloader_step_line(line: &str) -> bool {
    line.to_ascii_lowercase()
        .contains("installing the boot loader")
}

/// `(pid, parent pid)` of every process, from `/proc/<pid>/stat`.
fn read_process_table() -> Vec<(u32, u32)> {
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|e| {
            let pid: u32 = e.file_name().to_str()?.parse().ok()?;
            let stat = fs::read_to_string(e.path().join("stat")).ok()?;
            Some((pid, parse_stat_ppid(&stat)?))
        })
        .collect()
}

/// The parent pid in a `/proc/<pid>/stat` line. The command name before it is in
/// parentheses and may itself contain spaces and parentheses.
fn parse_stat_ppid(stat: &str) -> Option<u32> {
    let after_comm = &stat[stat.rfind(')')? + 1..];
    after_comm.split_whitespace().nth(1)?.parse().ok()
}

/// `root` and everything below it, parents before children.
fn process_tree(table: &[(u32, u32)], root: u32) -> Vec<u32> {
    let mut tree = vec![root];
    let mut i = 0;
    while i < tree.len() {
        let parent = tree[i];
        for &(pid, ppid) in table {
            if ppid == parent && !tree.contains(&pid) {
                tree.push(pid);
            }
        }
        i += 1;
    }
    tree
}

/// Signals the command started as `root_pid` (the leader of its own process
/// group) and everything it started. sudo with a pty puts the command into
/// another session, hence the walk down the process tree on top of the process
/// group. The commands run as root through sudo or pkexec, and those processes
/// only take a signal from root: what the kernel refuses is sent again the way
/// the commands themselves were started.
fn signal_process_tree(root_pid: u32, signal: libc::c_int) {
    let tree = process_tree(&read_process_table(), root_pid);
    let mut targets: Vec<i64> = vec![-i64::from(root_pid)];
    targets.extend(tree.iter().map(|&pid| i64::from(pid)));

    let mut denied = false;
    for &target in &targets {
        let Ok(target) = libc::pid_t::try_from(target) else {
            continue;
        };
        if unsafe { libc::kill(target, signal) } != 0
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
        {
            denied = true;
        }
    }
    if !denied || running_as_root() {
        return;
    }
    let mut args = vec!["-s".to_string(), signal.to_string(), "--".to_string()];
    args.extend(targets.iter().map(i64::to_string));
    let (prog, args) = build_privileged_invocation("kill", &args, &[]);
    // Fails for every process that is gone already: nothing to do about that.
    let _ = Command::new(prog)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[derive(Debug, Deserialize)]
struct LsblkTree {
    #[serde(default)]
    blockdevices: Vec<LsblkNode>,
}

#[derive(Debug, Deserialize)]
struct LsblkNode {
    name: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default, rename = "type")]
    dev_type: Option<String>,
    #[serde(default)]
    children: Vec<LsblkNode>,
}

/// What `lsblk -J -o NAME,PATH,TYPE <device>` lists: the device paths of the whole
/// tree and the names of the opened LUKS mappings in it, innermost first.
fn parse_target_tree(lsblk_json: &str) -> (Vec<String>, Vec<String>) {
    fn walk(node: &LsblkNode, paths: &mut Vec<String>, crypt: &mut Vec<String>) {
        for child in &node.children {
            walk(child, paths, crypt);
        }
        paths.push(
            node.path
                .clone()
                .unwrap_or_else(|| format!("/dev/{}", node.name)),
        );
        if node.dev_type.as_deref() == Some("crypt") {
            crypt.push(node.name.clone());
        }
    }
    let mut paths = Vec::new();
    let mut crypt = Vec::new();
    if let Ok(tree) = serde_json::from_str::<LsblkTree>(lsblk_json) {
        for dev in &tree.blockdevices {
            walk(dev, &mut paths, &mut crypt);
        }
    }
    (paths, crypt)
}

/// Active swap areas (`/proc/swaps`) that belong to the target: swap files below
/// `/mnt` and swap devices in the target's device tree.
fn target_swaps(proc_swaps: &str, target_paths: &[String]) -> Vec<String> {
    proc_swaps
        .lines()
        .skip(1)
        .filter_map(|line| line.split_whitespace().next())
        // The kernel escapes blanks in /proc/swaps as \040.
        .map(|path| path.replace("\\040", " "))
        .filter(|path| path.starts_with("/mnt/") || target_paths.iter().any(|t| t == path))
        .collect()
}

/// After a cancel or a failure: gives the target back, so the disk can be removed and a new
/// attempt finds nothing in its way. Swap first (it would keep the filesystem
/// busy), then the mounts, then the LUKS mappings below them. `true` when
/// nothing is left.
fn release_target(tx: &Sender<RunnerEvent>, plan: &InstallPlan) -> bool {
    let log = |msg: &str| {
        let _ = tx.send(RunnerEvent::Log(msg.to_string()));
    };
    let targets: Vec<String> = match &plan.partition_mode {
        PartitionMode::EraseDisk => vec![plan.disk_device.trim().to_string()],
        PartitionMode::ExistingPartitions {
            esp_partition,
            root_partition,
        } => vec![root_partition.clone(), esp_partition.clone()],
    };
    let read_tree = || {
        let mut paths = Vec::new();
        let mut crypt = Vec::new();
        for dev in targets.iter().filter(|d| !d.is_empty()) {
            if let Ok(out) = Command::new("lsblk")
                .args(["-J", "-o", "NAME,PATH,TYPE", dev])
                .output()
            {
                let (p, c) = parse_target_tree(&String::from_utf8_lossy(&out.stdout));
                paths.extend(p);
                crypt.extend(c);
            }
        }
        (paths, crypt)
    };

    log("Releasing the target: swap, mounts, encrypted volumes…");
    let (paths, _) = read_tree();
    let swaps = fs::read_to_string("/proc/swaps").unwrap_or_default();
    for swap in target_swaps(&swaps, &paths) {
        let _ = run_streamed(tx, None, "swapoff", &[swap], &[], true);
    }

    // A process that was just killed can hold the filesystem for a moment longer.
    for attempt in 0..3 {
        if !mounted_at_or_below("/mnt") {
            break;
        }
        if attempt > 0 {
            thread::sleep(Duration::from_secs(1));
        }
        let _ = run_streamed(tx, None, "umount", &["-R".into(), "/mnt".into()], &[], true);
    }
    let mounts_left = mounted_at_or_below("/mnt");
    if mounts_left {
        log("ERROR: could not unmount everything below /mnt");
    }

    // Re-read: the mappings only show up once disko has opened them.
    let (_, crypt) = read_tree();
    for name in &crypt {
        let _ = run_streamed(
            tx,
            None,
            "cryptsetup",
            &["close".into(), name.clone()],
            &[],
            true,
        );
    }
    let crypt_left = !read_tree().1.is_empty();
    if crypt_left {
        log("ERROR: an encrypted volume of the target is still open");
    }
    let _ = Command::new("sync").status();
    !mounts_left && !crypt_left
}

pub fn spawn_installation(
    mut plan: InstallPlan,
    user_password: String,
    luks_passphrase: String,
    offline_inputs_dir: PathBuf,
    dry_run_dir: Option<PathBuf>,
    cancel: CancelToken,
    tx: Sender<RunnerEvent>,
) {
    let user_password = ZeroizingString(user_password);
    let luks_passphrase = ZeroizingString(luks_passphrase);
    let tx_err = tx.clone();
    if let Err(e) = thread::Builder::new()
        .name("vexel-install-runner".into())
        .spawn(move || {
            let reservation = dry_run_dir
                .is_none()
                .then(|| reserve_install_root(&tx, &cancel))
                .transpose();
            let res = reservation.as_ref().map_err(Clone::clone).and_then(|_| {
                run_installation_blocking(
                    &mut plan,
                    user_password,
                    luks_passphrase,
                    &offline_inputs_dir,
                    dry_run_dir.as_deref(),
                    &cancel,
                    &tx,
                )
            });
            if let Some(err) = res
                .as_ref()
                .err()
                .filter(|e| ![CANCELLED, ESP_HAS_NIXOS].contains(&e.as_str()))
            {
                let _ = tx.send(RunnerEvent::Log(format!("ERROR: {err}")));
            }
            // Nothing of ours is mounted before the target is written to (and never in a
            // dry run): whatever else sits below /mnt then is the user's and stays.
            let release = res.is_err() && dry_run_dir.is_none() && cancel.disk_touched();
            let released = !release || release_target(&tx, &plan);
            drop(reservation);
            match res {
                Ok(()) => {
                    let _ = tx.send(RunnerEvent::Phase(InstallPhase::Completed));
                    let _ = tx.send(RunnerEvent::Finished(Ok(())));
                }
                // Only what the cancel itself stopped counts as cancelled; a step
                // that failed on its own right before is still a failure.
                Err(err) if err == CANCELLED && cancel.is_requested() => {
                    let _ = tx.send(RunnerEvent::Log("Installation cancelled.".into()));
                    let _ = tx.send(RunnerEvent::Phase(InstallPhase::Cancelled));
                    let _ = tx.send(RunnerEvent::Cancelled {
                        disk_touched: cancel.disk_touched(),
                        released,
                    });
                }
                Err(err) if err == ESP_HAS_NIXOS => {
                    let _ = tx.send(RunnerEvent::Log(format!("Stopped: {err}")));
                    let _ = tx.send(RunnerEvent::EspHasNixos);
                }
                Err(mut err) => {
                    if !released {
                        err.push_str(if err.ends_with('.') { " " } else { ". " });
                        err.push_str(&vexel_i18n::t("install.cancel.not_released"));
                    }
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
    cancel: &CancelToken,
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
        let lock = installed_flake_lock(plan, offline_inputs_dir)?;
        generated.write_to_dir(dir, lock.as_deref())?;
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

    let _ = tx.send(RunnerEvent::Phase(InstallPhase::CheckingConfig));
    if plan.offline_mode {
        if let Some(name) = missing_offline_input(offline_inputs_dir) {
            return Err(format!(
                "Offline installation requires {name} on the installation medium."
            ));
        }
    }
    if let PartitionMode::ExistingPartitions { esp_partition, .. } = &plan.partition_mode {
        let disks = detect_disks()?;
        PartitionIdentity::verify(
            &disks,
            esp_partition,
            plan.esp_identity.as_ref(),
            esp_partition_blocker,
        )?;
        check_esp(
            tx,
            cancel,
            esp_partition,
            plan.replace_nixos_on_esp == plan.esp_identity,
        )?;
    }
    if !plan.offline_mode {
        require_internet(tx, cancel)?;
    }
    let flake_lock = check_configuration(
        tx,
        cancel,
        plan,
        &generated,
        staging_dir,
        offline_inputs_dir,
    )?;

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
            require_free_install_root()?;
            let disks_now = detect_disks()?;
            crate::probe::verify_target_disk(
                &disks_now,
                plan.disk_device.trim(),
                plan.disk_identity.as_ref(),
            )?;

            // Step 1: Partition, format & mount target disk with disko
            if cancel.is_requested() {
                return Err(CANCELLED.into());
            }
            cancel.mark_disk_touched();
            let _ = tx.send(RunnerEvent::Phase(InstallPhase::Partitioning));
            let (disko_args, disko_env) =
                build_disko_args_and_env(plan, &staging_disko, offline_inputs_dir);
            stream_command(tx, cancel, "disko", &disko_args, &disko_env, true)?;

            // Step 2: Generate hardware-configuration.nix without filesystems (disko owns mounts)
            let _ = tx.send(RunnerEvent::Phase(InstallPhase::GeneratingHardwareConfig));
            stream_command(
                tx,
                cancel,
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
            require_free_install_root()?;
            // Last-moment safety net: re-read both partitions from the kernel and refuse
            // anything that looks like Windows, BitLocker, LUKS or a mounted filesystem,
            // even if the UI state was stale.
            let disks = detect_disks()?;
            PartitionIdentity::verify(
                &disks,
                root_partition,
                plan.root_identity.as_ref(),
                root_partition_blocker,
            )?;
            PartitionIdentity::verify(
                &disks,
                esp_partition,
                plan.esp_identity.as_ref(),
                esp_partition_blocker,
            )?;
            if cancel.is_requested() {
                return Err(CANCELLED.into());
            }
            cancel.mark_disk_touched();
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
                        cancel,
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
                        cancel,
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
                            cancel,
                            "btrfs",
                            &["subvolume".into(), "create".into(), format!("/mnt{sv}")],
                            &[],
                            true,
                        )?;
                    }
                    stream_command(tx, cancel, "umount", &["/mnt".into()], &[], true)?;
                    stream_command(
                        tx,
                        cancel,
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
                        stream_command(tx, cancel, "mkdir", &["-p".into(), mp.into()], &[], true)?;
                        stream_command(
                            tx,
                            cancel,
                            "mount",
                            &["-o".into(), opts.into(), root_partition.clone(), mp.into()],
                            &[],
                            true,
                        )?;
                    }
                    if plan.enable_hibernation {
                        stream_command(
                            tx,
                            cancel,
                            "mkdir",
                            &["-p".into(), "/mnt/swap".into()],
                            &[],
                            true,
                        )?;
                        stream_command(
                            tx,
                            cancel,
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
                        cancel,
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
                        cancel,
                        "mount",
                        &[root_partition.clone(), "/mnt".into()],
                        &[],
                        true,
                    )?;
                }
            }
            stream_command(
                tx,
                cancel,
                "mkdir",
                &["-p".into(), "/mnt/boot".into()],
                &[],
                true,
            )?;
            // umask=0077 as in the whole-disk layout: nixos-generate-config carries the
            // mask over, so the boot loader's random seed is not world-readable.
            stream_command(
                tx,
                cancel,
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
                cancel,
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
    generated.write_to_dir(staging_dir, flake_lock.as_deref())?;

    let mut install_files = vec!["flake.nix", "configuration.nix", "vexel-managed.nix"];
    if use_disko {
        install_files.push("disko.nix");
    }
    if flake_lock.is_some() {
        install_files.push("flake.lock");
    }
    for name in install_files {
        stream_command(
            tx,
            cancel,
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
    stream_command(tx, cancel, "nixos-install", &nixos_install_args, &[], true)?;

    // Step 5: Sync filesystems & clean up keyfile + staging dir via drop guards.
    // nixos-install went through: the system is installed, whatever a cancel
    // request that came in during its last moments says.
    cancel.enter_no_return();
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
        fs::create_dir_all(fake_inputs.join("vexel-mail")).unwrap();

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
        assert!(args.contains(&"vexel-os/vexel-mail".to_string()));
        assert!(!args.contains(&"vexel-os/nixos-hardware".to_string()));

        let _ = fs::remove_dir_all(&fake_inputs);
    }

    #[test]
    fn offline_readiness_requires_each_bundled_flake() {
        let base = PrivateStagingDir::create().unwrap();
        for (_, name) in OFFLINE_INPUTS {
            let dir = base.path().join(name);
            fs::create_dir(&dir).unwrap();
            assert_eq!(missing_offline_input(base.path()), Some(name));
            fs::write(dir.join("flake.nix"), "{}").unwrap();
        }
        assert_eq!(missing_offline_input(base.path()), None);
        fs::remove_dir_all(base.path().join("vexel-mail")).unwrap();
        assert_eq!(missing_offline_input(base.path()), Some("vexel-mail"));
    }

    #[test]
    fn the_check_looks_at_the_same_flake_as_nixos_install() {
        let base = std::env::temp_dir().join(format!("vexel-check-args-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("nixpkgs")).unwrap();
        fs::create_dir_all(base.join("vexel-os")).unwrap();
        let mut plan = InstallPlan {
            host_name: "thinkpad".into(),
            offline_mode: true,
            ..Default::default()
        };
        let check = build_check_args(&plan, Path::new("/run/x/check"), &base);
        assert!(check
            .iter()
            .any(|a| a == "path:/run/x/check#nixosConfigurations.\"thinkpad\".config"));
        let applied = |args: &[String]| {
            let at = args.iter().position(|a| a == "--apply").unwrap();
            args[at + 1].clone()
        };
        assert!(applied(&check).ends_with("config.system.build.toplevel.drvPath"));
        assert!(applied(&check).contains(NVIDIA_NOT_ON_MEDIUM));
        assert!(check.contains(&"--offline".to_string()));
        let inputs = flake_input_args(&base);
        assert!(inputs.contains(&"--no-write-lock-file".to_string()));
        for args in [&check, &build_nixos_install_args(&plan, &base)] {
            assert!(
                args.windows(inputs.len()).any(|w| w == inputs),
                "{args:?} lacks {inputs:?}"
            );
        }
        plan.offline_mode = false;
        let check = build_check_args(&plan, Path::new("/run/x/check"), &base);
        assert!(!check.contains(&"--offline".to_string()));
        assert_eq!(
            applied(&check),
            "config: config.system.build.toplevel.drvPath"
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn only_a_dual_boot_needs_placeholder_filesystems() {
        let mut plan = InstallPlan::default();
        assert_eq!(placeholder_filesystems(&plan), "");
        plan.partition_mode = PartitionMode::ExistingPartitions {
            esp_partition: "/dev/sda1".into(),
            root_partition: "/dev/sda2".into(),
        };
        plan.filesystem = FilesystemChoice::Ext4;
        let ext4 = placeholder_filesystems(&plan);
        assert!(ext4.contains(r#"fileSystems."/" = { device = "/dev/sda2"; fsType = "ext4"; };"#));
        assert!(
            ext4.contains(r#"fileSystems."/boot" = { device = "/dev/sda1"; fsType = "vfat"; };"#)
        );
        assert!(!ext4.contains("/home"));
        plan.filesystem = FilesystemChoice::Btrfs;
        plan.enable_hibernation = true;
        for mount_point in ["/", "/boot", "/home", "/nix", "/var/log", "/swap"] {
            let line = format!("fileSystems.\"{mount_point}\" = ");
            assert!(placeholder_filesystems(&plan).contains(&line), "{line}");
        }
    }

    #[test]
    fn the_reason_of_a_nix_error_comes_without_its_trace() {
        let lines = |s: &str| s.lines().map(String::from).collect::<Vec<_>>();
        let stderr = lines(
            "warning: Git tree is dirty\n\
             error:\n\
             \u{20}      … while calling the 'head' builtin\n\
             \u{20}        at /nix/store/x-source/lib/attrsets.nix:1696:13:\n\
             \u{20}         1695|         if pred here then\n\
             \u{20}             |             ^\n\
             \n\
             \u{20}      error:\n\
             \u{20}      Failed assertions:\n\
             \u{20}      - Pick a model of this laptop.",
        );
        assert_eq!(
            nix_error_reason(&stderr).as_deref(),
            Some("Failed assertions: - Pick a model of this laptop.")
        );
        assert_eq!(
            nix_error_reason(&lines(
                "error: attribute 'foo' missing\n  at /nix/store/x:1:2:"
            )),
            Some("attribute 'foo' missing".into())
        );
        assert_eq!(nix_error_reason(&lines("killed")), None);
    }

    #[test]
    fn another_nixos_on_the_efi_partition_is_found() {
        let staging = PrivateStagingDir::create().unwrap();
        let esp = staging.path();
        assert!(!inspect_esp(esp).unwrap().has_nixos, "empty");

        // Windows, and another Linux with systemd-boot.
        fs::create_dir_all(esp.join("EFI/Microsoft/Boot")).unwrap();
        fs::write(esp.join("EFI/Microsoft/Boot/bootmgfw.efi"), "Windows").unwrap();
        fs::create_dir_all(esp.join("loader/entries")).unwrap();
        fs::write(esp.join("loader/entries/arch.conf"), "other loader").unwrap();
        fs::create_dir_all(esp.join("EFI/nixos")).unwrap();
        let contents = inspect_esp(esp).unwrap();
        assert!(!contents.has_nixos);
        assert_eq!(contents.nixos_bytes, 0);

        let entry = esp.join("loader/entries/nixos-generation-12.conf");
        fs::write(&entry, "entry").unwrap();
        let contents = inspect_esp(esp).unwrap();
        assert!(contents.has_nixos);
        assert_eq!(contents.nixos_bytes, 0);
        fs::remove_file(&entry).unwrap();
        let dir = esp.join("EFI/nixos");
        fs::write(dir.join("other-loader.efi"), "foreign").unwrap();
        fs::write(dir.join("abc-linux-6.18-bzImage.efi"), "unknown").unwrap();
        fs::write(
            dir.join("11lfb72yd5l6kwdsab5v761yh2rvlf8f-linux-6.18.67-bzImage.efi"),
            "kernel",
        )
        .unwrap();
        fs::write(
            dir.join("58ar8gfvy8kxpm333brx9zrcrk9r48kf-initrd-linux-6.18.67-initrd.efi"),
            "initrd",
        )
        .unwrap();
        let contents = inspect_esp(esp).unwrap();
        assert!(contents.has_nixos);
        assert_eq!(contents.nixos_bytes, 12);
    }

    #[test]
    fn a_full_esp_only_counts_boot_files_the_user_agreed_to_replace() {
        let mut esp = EspContents {
            has_nixos: false,
            free_bytes: 0,
            nixos_bytes: 0,
        };
        assert!(esp
            .validate("/dev/sda1", false)
            .unwrap_err()
            .contains("100 MiB"));
        esp.free_bytes = BOOT_FILES_BUDGET;
        assert_eq!(esp.validate("/dev/sda1", false), Ok(()));
        esp.free_bytes -= 1;
        assert!(esp.validate("/dev/sda1", false).is_err());
        esp.has_nixos = true;
        esp.nixos_bytes = 1;
        assert_eq!(esp.validate("/dev/sda1", false), Err(ESP_HAS_NIXOS.into()));
        assert_eq!(esp.validate("/dev/sda1", true), Ok(()));
        esp.free_bytes = 0;
        assert!(esp.validate("/dev/sda1", true).is_err());
    }

    #[test]
    fn captured_output_is_split_by_stream() {
        let (tx, rx) = std::sync::mpsc::channel();
        let (res, output) = run_captured(
            &tx,
            None,
            "sh",
            &["-c".into(), "echo out; echo err >&2; exit 3".into()],
            &[],
            false,
        );
        assert!(res.is_err());
        assert_eq!(output.stdout, ["out"]);
        assert_eq!(output.stderr, ["err"]);
        drop(tx);
        assert_eq!(
            rx.iter().count(),
            3,
            "the command and both lines are logged"
        );
    }

    #[test]
    fn offline_install_copies_from_the_live_store_only() {
        let option = |args: &[String], name: &str| {
            args.windows(3)
                .find(|w| w[0] == "--option" && w[1] == name)
                .map(|w| w[2].clone())
        };
        let mut plan = InstallPlan {
            offline_mode: true,
            ..Default::default()
        };
        let args = build_nixos_install_args(&plan, Path::new("/nonexistent"));
        assert_eq!(
            option(&args, "substituters").as_deref(),
            Some("auto?trusted=1")
        );
        assert_eq!(
            option(&args, "always-allow-substitutes").as_deref(),
            Some("true")
        );
        assert_eq!(
            option(&args, "substitute").as_deref(),
            Some("true"),
            "nix copies nothing on a machine without a network connection"
        );
        plan.offline_mode = false;
        let args = build_nixos_install_args(&plan, Path::new("/nonexistent"));
        assert_eq!(option(&args, "substituters"), None);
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
    fn two_installers_cannot_use_the_same_mount_root() {
        let dir = PrivateStagingDir::create().unwrap();
        let lock = lock_install_root(dir.path()).unwrap();
        assert!(lock_install_root(dir.path()).is_err());
        drop(lock);
        assert!(lock_install_root(dir.path()).is_ok());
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
        let staging = PrivateStagingDir::create().unwrap();
        let key_path = staging.path().join("key");
        {
            let _guard = SecretKeyFile::write_secure(&key_path, "super-secret").unwrap();
            assert!(key_path.exists());
            assert!(SecretKeyFile::write_secure(&key_path, "unrelated").is_err());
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
    #[test]
    fn cancel_and_the_boot_loader_step_exclude_each_other() {
        // Cancel first: the boot loader step is not entered, the cancel stands.
        let cancel = CancelToken::new();
        assert!(cancel.can_cancel());
        assert!(cancel.request());
        assert!(cancel.is_requested());
        assert!(!cancel.enter_no_return());
        assert!(cancel.is_requested());
        // Asking twice is fine.
        assert!(cancel.request());

        // Boot loader first: a cancel is refused from then on.
        let cancel = CancelToken::new();
        assert!(cancel.enter_no_return());
        assert!(!cancel.can_cancel());
        assert!(!cancel.request());
        assert!(!cancel.is_requested());
    }

    #[test]
    fn recognises_the_boot_loader_step_of_nixos_install() {
        assert!(is_bootloader_step_line("installing the boot loader..."));
        assert!(!is_bootloader_step_line(
            "copying path '/nix/store/abc-systemd-boot' from 'file:///iso'..."
        ));
        assert!(!is_bootloader_step_line(
            "building the flake in path:/mnt/etc/nixos..."
        ));
    }

    #[test]
    fn process_tree_follows_children_through_sudo_and_shells() {
        // sudo (100) -> sudo monitor (101) -> disko (102) -> mkfs (103), sgdisk (104);
        // 200/201 belong to something else, 1 is init.
        let table = [
            (1, 0),
            (100, 50),
            (101, 100),
            (102, 101),
            (103, 102),
            (104, 102),
            (200, 1),
            (201, 200),
        ];
        assert_eq!(process_tree(&table, 100), vec![100, 101, 102, 103, 104]);
        assert_eq!(process_tree(&table, 103), vec![103]);
        // A pid that is gone still yields itself: the group signal covers the rest.
        assert_eq!(process_tree(&table, 999), vec![999]);
    }

    #[test]
    fn stat_ppid_survives_odd_command_names() {
        assert_eq!(
            parse_stat_ppid("4242 (nixos-install) S 4100 4242 4242 0 -1 4194304"),
            Some(4100)
        );
        assert_eq!(
            parse_stat_ppid("77 (tmux: server (1) x) S 1 77 77 0 -1 4194304"),
            Some(1)
        );
        assert_eq!(parse_stat_ppid("garbage"), None);
    }

    #[test]
    fn target_tree_lists_devices_and_luks_mappings_innermost_first() {
        let json = r#"{"blockdevices": [
          {"name": "nvme0n1", "path": "/dev/nvme0n1", "type": "disk", "children": [
            {"name": "nvme0n1p1", "path": "/dev/nvme0n1p1", "type": "part"},
            {"name": "nvme0n1p2", "path": "/dev/nvme0n1p2", "type": "part", "children": [
              {"name": "cryptroot", "path": "/dev/mapper/cryptroot", "type": "crypt"}
            ]}
          ]}
        ]}"#;
        let (paths, crypt) = parse_target_tree(json);
        assert_eq!(crypt, vec!["cryptroot"]);
        assert!(paths.contains(&"/dev/nvme0n1p2".to_string()));
        assert!(paths.contains(&"/dev/mapper/cryptroot".to_string()));
        // Unencrypted target, or lsblk failed: nothing to close.
        let plain = r#"{"blockdevices": [{"name": "sda", "type": "disk"}]}"#;
        assert_eq!(
            parse_target_tree(plain),
            (vec!["/dev/sda".to_string()], vec![])
        );
        assert_eq!(parse_target_tree(""), (vec![], vec![]));
    }

    #[test]
    fn only_swap_of_the_target_is_switched_off() {
        let swaps = "\
Filename\t\t\t\tType\t\tSize\t\tUsed\t\tPriority
/dev/zram0                              partition\t8388604\t\t0\t\t100
/mnt/swap/swapfile                      file\t\t16777212\t0\t\t-2
/dev/nvme0n1p3                          partition\t4194300\t\t0\t\t-3
/dev/sdb2                               partition\t4194300\t\t0\t\t-4
";
        let target = vec!["/dev/nvme0n1".to_string(), "/dev/nvme0n1p3".to_string()];
        assert_eq!(
            target_swaps(swaps, &target),
            vec![
                "/mnt/swap/swapfile".to_string(),
                "/dev/nvme0n1p3".to_string()
            ]
        );
        assert!(target_swaps("", &target).is_empty());
    }

    /// Runs a real (harmless, unprivileged) command tree and cancels it: the
    /// command and the child it started are gone, and the step reports a cancel.
    #[test]
    fn cancel_stops_a_running_command_and_its_children() {
        let (tx, rx) = std::sync::mpsc::channel();
        let cancel = CancelToken::new();
        // The shell reports the pid of the child it leaves running in the background.
        let script = "sleep 300 & echo child-pid=$!; wait".to_string();
        let worker = {
            let cancel = cancel.clone();
            thread::spawn(move || {
                stream_command(&tx, &cancel, "sh", &["-c".into(), script], &[], false)
            })
        };
        let started = Instant::now();
        let child_pid: u32 = loop {
            match rx.recv_timeout(Duration::from_secs(10)) {
                Ok(RunnerEvent::Log(line)) => {
                    if let Some(pid) = line.strip_prefix("child-pid=") {
                        break pid.trim().parse().expect("pid");
                    }
                }
                Ok(_) => {}
                Err(e) => panic!("command did not start: {e}"),
            }
        };
        let alive = |pid: u32| {
            // Gone, or a zombie waiting to be reaped: either way it runs no more.
            fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|stat| {
                    let state = stat[stat.rfind(')')? + 1..].split_whitespace().next()?;
                    Some(state != "Z" && state != "X")
                })
                .unwrap_or(false)
        };
        assert!(alive(child_pid));

        assert!(cancel.request());
        let res = worker.join().unwrap();
        assert_eq!(res, Err(CANCELLED.to_string()));
        assert!(
            started.elapsed() < TERM_GRACE,
            "SIGTERM should have been enough"
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        while alive(child_pid) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(!alive(child_pid), "the command's child survived the cancel");

        // No further command is started once cancelled.
        let (tx, _rx) = std::sync::mpsc::channel();
        assert_eq!(
            stream_command(&tx, &cancel, "true", &[], &[], false),
            Err(CANCELLED.to_string())
        );
    }

    #[test]
    fn a_command_that_fails_on_its_own_is_not_a_cancel() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let cancel = CancelToken::new();
        let err = stream_command(&tx, &cancel, "false", &[], &[], false).unwrap_err();
        assert!(err.contains("exited with"), "{err}");
        assert!(!cancel.is_requested());
    }
}
