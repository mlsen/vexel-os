use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::probe::{
    DiskIdentity, GpuVendor, NvidiaDriver, PartitionIdentity, PrimeOffload, DUALBOOT_GENERATIONS,
};

pub const DEFAULT_STATE_VERSION: &str = "26.11";
pub const DEFAULT_LUKS_KEYFILE: &str = "/tmp/vexel-luks.key";
/// Btrfs mount options of the dual-boot layout, as Nix list items (same as the runner uses).
const BTRFS_MOUNT_OPTS: &str = "\"compress=zstd\" \"noatime\"";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileTag {
    Dev,
    Gaming,
}

impl ProfileTag {
    pub fn label(self, de: bool) -> &'static str {
        match (self, de) {
            (ProfileTag::Dev, true) => "Entwicklung",
            (ProfileTag::Dev, false) => "Dev",
            (ProfileTag::Gaming, _) => "Gaming",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OptionalApp {
    pub attr: &'static str,
    pub label: &'static str,
    pub desc_de: &'static str,
    pub desc_en: &'static str,
    pub unfree: bool,
    pub included_in: Option<ProfileTag>,
    pub recommended_with: Option<ProfileTag>,
}

impl OptionalApp {
    pub fn desc(self, de: bool) -> &'static str {
        if de {
            self.desc_de
        } else {
            self.desc_en
        }
    }

    pub fn is_included_in_plan(self, plan: &InstallPlan) -> bool {
        match self.included_in {
            Some(ProfileTag::Dev) => plan.profile_dev,
            Some(ProfileTag::Gaming) => plan.profile_gaming,
            None => false,
        }
    }

    pub fn is_recommended_for_plan(self, plan: &InstallPlan) -> bool {
        match self.recommended_with {
            Some(ProfileTag::Dev) => plan.profile_dev,
            Some(ProfileTag::Gaming) => plan.profile_gaming,
            None => false,
        }
    }
}

/// Curated optional apps selectable individually in Step 5 (scrollable list with descriptions).
pub const OPTIONAL_APPS: &[OptionalApp] = &[
    OptionalApp {
        attr: "lutris",
        label: "Lutris",
        desc_de: "Spiele-Launcher für Battle.net (WoW), GOG & Wine-Titel",
        desc_en: "Game launcher for Battle.net (WoW), GOG & Wine titles",
        unfree: false,
        included_in: Some(ProfileTag::Gaming),
        recommended_with: None,
    },
    OptionalApp {
        attr: "protonup-qt",
        label: "ProtonUp-Qt",
        desc_de: "GE-Proton & Wine-GE Runner per Klick installieren/updaten",
        desc_en: "Install & update GE-Proton / Wine-GE runners with one click",
        unfree: false,
        included_in: Some(ProfileTag::Gaming),
        recommended_with: None,
    },
    OptionalApp {
        attr: "heroic",
        label: "Heroic",
        desc_de: "Launcher für Epic Games, GOG & Amazon Games",
        desc_en: "Launcher for Epic Games, GOG & Amazon Games",
        unfree: false,
        included_in: None,
        recommended_with: Some(ProfileTag::Gaming),
    },
    OptionalApp {
        attr: "bottles",
        label: "Bottles",
        desc_de: "Windows-Programme & Launcher in isolierten Wine-Prefixes",
        desc_en: "Run Windows apps & launchers in isolated Wine prefixes",
        unfree: false,
        included_in: None,
        recommended_with: Some(ProfileTag::Gaming),
    },
    OptionalApp {
        attr: "vesktop",
        label: "Vesktop",
        desc_de: "Wayland-nativer Discord-Client mit Screenshare-Audio",
        desc_en: "Wayland-native Discord client with screenshare audio",
        unfree: false,
        included_in: None,
        recommended_with: Some(ProfileTag::Gaming),
    },
    OptionalApp {
        attr: "discord",
        label: "Discord",
        desc_de: "Offizieller Discord-Client für Voice, Chat & Gaming",
        desc_en: "Official Discord client for voice, chat & gaming",
        unfree: true,
        included_in: None,
        recommended_with: Some(ProfileTag::Gaming),
    },
    OptionalApp {
        attr: "obs-studio",
        label: "OBS Studio",
        desc_de: "Aufnahme & Streaming (Wayland PipeWire-Screencast)",
        desc_en: "Recording & streaming (Wayland PipeWire screencast)",
        unfree: false,
        included_in: None,
        recommended_with: Some(ProfileTag::Gaming),
    },
    OptionalApp {
        attr: "vscode",
        label: "VS Code",
        desc_de: "Code-Editor mit großem Extension-Ökosystem",
        desc_en: "Code editor with rich extension ecosystem",
        unfree: true,
        included_in: None,
        recommended_with: Some(ProfileTag::Dev),
    },
    OptionalApp {
        attr: "zed-editor",
        label: "Zed",
        desc_de: "Ultraschneller GPU-beschleunigter Rust-Code-Editor",
        desc_en: "Blazing-fast GPU-accelerated Rust code editor",
        unfree: false,
        included_in: None,
        recommended_with: Some(ProfileTag::Dev),
    },
    OptionalApp {
        attr: "chromium",
        label: "Chromium",
        desc_de: "Zweitbrowser auf Chromium-Basis neben Firefox",
        desc_en: "Secondary Chromium-based browser alongside Firefox",
        unfree: false,
        included_in: None,
        recommended_with: None,
    },
    OptionalApp {
        attr: "libreoffice-fresh",
        label: "LibreOffice",
        desc_de: "Komplette Office-Suite (Texte, Tabellen, Präsentationen)",
        desc_en: "Full office suite (documents, spreadsheets, slides)",
        unfree: false,
        included_in: None,
        recommended_with: None,
    },
    OptionalApp {
        attr: "thunderbird",
        label: "Thunderbird",
        desc_de: "E-Mail-, Kalender- und Adressbuch-Client",
        desc_en: "Email, calendar and contacts client",
        unfree: false,
        included_in: None,
        recommended_with: None,
    },
    OptionalApp {
        attr: "obsidian",
        label: "Obsidian",
        desc_de: "Lokale Markdown-Wissensdatenbank & Notizen",
        desc_en: "Local-first Markdown knowledge base & notes",
        unfree: true,
        included_in: None,
        recommended_with: None,
    },
    OptionalApp {
        attr: "spotify",
        label: "Spotify",
        desc_de: "Musik- & Podcast-Streaming-Client",
        desc_en: "Music & podcast streaming client",
        unfree: true,
        included_in: None,
        recommended_with: None,
    },
    OptionalApp {
        attr: "keepassxc",
        label: "KeePassXC",
        desc_de: "Lokaler Offline-Passwortmanager (.kdbx)",
        desc_en: "Local offline password manager (.kdbx)",
        unfree: false,
        included_in: None,
        recommended_with: None,
    },
    OptionalApp {
        attr: "bitwarden-desktop",
        label: "Bitwarden",
        desc_de: "Cloud- & Self-Host-Passwortmanager (Desktop-App)",
        desc_en: "Cloud & self-hosted password manager desktop app",
        unfree: false,
        included_in: None,
        recommended_with: None,
    },
];

pub fn validate_pkg_attr(attr: &str) -> Result<(), String> {
    let s = attr.trim();
    if s.is_empty()
        || !s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(format!("Invalid nixpkgs attribute name: '{s}'"));
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilesystemChoice {
    Btrfs,
    Ext4,
}

impl FilesystemChoice {
    pub fn label(self) -> &'static str {
        match self {
            FilesystemChoice::Btrfs => "Btrfs (zstd + Subvolumes)",
            FilesystemChoice::Ext4 => "ext4 (Classic)",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PartitionMode {
    EraseDisk,
    ExistingPartitions {
        esp_partition: String,
        root_partition: String,
    },
}

#[derive(Debug, Clone)]
pub struct InstallPlan {
    pub host_name: String,
    pub time_zone: String,
    pub locale: String,
    pub kb_layout: String,
    pub kb_variant: String,
    pub kb_options: String,
    pub theme: String,

    pub disk_device: String,
    /// What the user saw when picking `disk_device` (size, model, serial). The runner
    /// compares it with the kernel's view right before anything is erased.
    pub disk_identity: Option<DiskIdentity>,
    pub partition_mode: PartitionMode,
    /// What each dual-boot path referred to when the user confirmed it.
    pub esp_identity: Option<PartitionIdentity>,
    pub root_identity: Option<PartitionIdentity>,
    pub filesystem: FilesystemChoice,
    pub encrypt_luks: bool,
    pub enable_snapshots: bool,
    pub enable_hibernation: bool,
    pub swap_size_mb: u32,
    pub enable_tpm2: bool,

    pub username: String,
    pub full_name: String,
    pub password_hash: String,
    pub auto_login: bool,

    pub gpu: GpuVendor,
    /// What the probe found for PRIME render offload; only written out while
    /// `gpu` is NVIDIA (see [`InstallPlan::prime_offload`]).
    pub gpu_prime: Option<PrimeOffload>,
    /// The driver the NVIDIA GPU of this machine needs, while `gpu` is NVIDIA.
    pub nvidia_driver: NvidiaDriver,
    /// The EFI partition on which the user agreed to replace another NixOS's boot loader.
    pub replace_nixos_on_esp: Option<PartitionIdentity>,
    pub laptop: bool,
    pub enable_fingerprint: bool,
    pub nixos_hardware_profile: Option<String>,
    pub profile_desktop: bool,
    pub profile_dev: bool,
    pub profile_gaming: bool,
    pub extra_packages: Vec<String>,

    pub offline_mode: bool,
    pub state_version: String,
}

impl InstallPlan {
    /// The value for `vexelOs.hardware.gpu`.
    pub fn gpu_preset(&self) -> &'static str {
        match self.gpu {
            GpuVendor::Nvidia => self.nvidia_driver.as_nix_str(),
            other => other.as_nix_str(),
        }
    }

    /// PRIME render offload applies to the NVIDIA preset only: once the user has
    /// switched to another driver there is nothing to offload to.
    pub fn prime_offload(&self) -> Option<&PrimeOffload> {
        self.gpu_prime
            .as_ref()
            .filter(|_| self.gpu == GpuVendor::Nvidia)
    }
}

impl Default for InstallPlan {
    fn default() -> Self {
        Self {
            host_name: "vexel".into(),
            time_zone: "Europe/Berlin".into(),
            locale: "de_DE.UTF-8".into(),
            kb_layout: "us,de".into(),
            kb_variant: "altgr-intl,".into(),
            kb_options: "caps:escape,terminate:ctrl_alt_bksp".into(),
            theme: "catppuccin-frappe".into(),

            disk_device: "/dev/nvme0n1".into(),
            disk_identity: None,
            partition_mode: PartitionMode::EraseDisk,
            esp_identity: None,
            root_identity: None,
            filesystem: FilesystemChoice::Btrfs,
            encrypt_luks: false,
            enable_snapshots: true,
            enable_hibernation: false,
            swap_size_mb: 16384,
            enable_tpm2: false,

            username: "user".into(),
            full_name: "VEXEL User".into(),
            password_hash: String::new(),
            auto_login: false,

            gpu: GpuVendor::Auto,
            gpu_prime: None,
            nvidia_driver: NvidiaDriver::Current,
            replace_nixos_on_esp: None,
            laptop: false,
            enable_fingerprint: false,
            nixos_hardware_profile: None,
            profile_desktop: true,
            profile_dev: false,
            profile_gaming: false,
            extra_packages: Vec::new(),

            offline_mode: false,
            state_version: DEFAULT_STATE_VERSION.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedConfig {
    pub flake_nix: String,
    pub configuration_nix: String,
    pub disko_nix: String,
    pub vexel_managed_nix: String,
}

impl GeneratedConfig {
    /// `flake_lock`: see [`installed_flake_lock`].
    pub fn write_to_dir(&self, dir: &Path, flake_lock: Option<&str>) -> Result<(), String> {
        fs::create_dir_all(dir).map_err(|e| format!("failed to create {}: {e}", dir.display()))?;

        let mut files = vec![
            ("flake.nix", self.flake_nix.as_str()),
            ("configuration.nix", &self.configuration_nix),
            ("disko.nix", &self.disko_nix),
            ("vexel-managed.nix", &self.vexel_managed_nix),
        ];
        files.extend(flake_lock.map(|lock| ("flake.lock", lock)));
        for (name, content) in files {
            let target = dir.join(name);
            fs::write(&target, content)
                .map_err(|e| format!("failed to write {}: {e}", target.display()))?;
        }
        Ok(())
    }

    pub fn combined_preview(&self) -> String {
        format!(
            "# ═══════════════════════════════════════════════════════\n\
             # /etc/nixos/flake.nix\n\
             # ═══════════════════════════════════════════════════════\n\
             {}\n\
             # ═══════════════════════════════════════════════════════\n\
             # /etc/nixos/configuration.nix\n\
             # ═══════════════════════════════════════════════════════\n\
             {}\n\
             # ═══════════════════════════════════════════════════════\n\
             # /etc/nixos/disko.nix\n\
             # ═══════════════════════════════════════════════════════\n\
             {}\n",
            self.flake_nix, self.configuration_nix, self.disko_nix
        )
    }
}

fn msg(de: bool, german: &str, english: &str) -> String {
    if de { german } else { english }.to_string()
}

pub fn validate_hostname(raw: &str, de: bool) -> Result<(), String> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 63 {
        return Err(msg(
            de,
            "Der Computername muss 1–63 Zeichen lang sein.",
            "Hostname must be 1–63 characters.",
        ));
    }
    if s.starts_with('-') || s.ends_with('-') {
        return Err(msg(
            de,
            "Der Computername darf nicht mit „-“ beginnen oder enden.",
            "Hostname cannot start or end with '-'.",
        ));
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(msg(
            de,
            "Der Computername darf nur Kleinbuchstaben (a–z), Ziffern (0–9) und „-“ enthalten.",
            "Hostname may only contain lowercase letters (a-z), digits (0-9), and '-'.",
        ));
    }
    Ok(())
}

/// Accounts and groups NixOS creates itself on a VEXEL OS system (all profiles and
/// optional services). A login of the same name makes the system configuration fail
/// to evaluate, which the user would only learn after the disk has been erased.
const RESERVED_USERNAMES: &[&str] = &[
    "root",
    "greeter",
    "nobody",
    "nixos",
    "daemon",
    "adm",
    "audio",
    "avahi",
    "cdrom",
    "clock",
    "colord",
    "cups",
    "dialout",
    "disk",
    "flatpak",
    "floppy",
    "fwupd-refresh",
    "gamemode",
    "input",
    "keys",
    "kmem",
    "kvm",
    "lp",
    "lpadmin",
    "mandb",
    "messagebus",
    "networkmanager",
    "nixbld",
    "nm-iodine",
    "nm-openvpn",
    "nogroup",
    "nscd",
    "pipewire",
    "podman",
    "polkituser",
    "render",
    "resolvconf",
    "rpc",
    "rtkit",
    "sgx",
    "shadow",
    "sshd",
    "tape",
    "tss",
    "tty",
    "users",
    "utmp",
    "uucp",
    "video",
    "wheel",
    "wpa_supplicant",
];

pub fn validate_username(raw: &str, de: bool) -> Result<(), String> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 32 {
        return Err(msg(
            de,
            "Der Benutzername muss 1–32 Zeichen lang sein.",
            "Username must be 1–32 characters.",
        ));
    }
    let bytes = s.as_bytes();
    if !(bytes[0].is_ascii_lowercase() || bytes[0] == b'_') {
        return Err(msg(
            de,
            "Der Benutzername muss mit einem Kleinbuchstaben (a–z) oder „_“ beginnen.",
            "Username must start with a lowercase letter (a-z) or '_'.",
        ));
    }
    if !bytes
        .iter()
        .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    {
        return Err(msg(
            de,
            "Der Benutzername darf nur a–z, 0–9, „_“ und „-“ enthalten.",
            "Username may only contain a-z, 0-9, '_', and '-'.",
        ));
    }
    if RESERVED_USERNAMES.contains(&s) || s.starts_with("nixbld") || s.starts_with("systemd-") {
        return Err(if de {
            format!("Der Benutzername „{s}“ ist vom System reserviert.")
        } else {
            format!("Username '{s}' is reserved by the system.")
        });
    }
    Ok(())
}

/// The full name becomes the account's GECOS field: NixOS rejects ':' and line
/// breaks there, and the configuration would fail to build after the disk was erased.
pub fn validate_full_name(raw: &str, de: bool) -> Result<(), String> {
    let s = raw.trim();
    if s.chars().count() > 100 {
        return Err(msg(
            de,
            "Der vollständige Name darf höchstens 100 Zeichen lang sein.",
            "Full name must be at most 100 characters.",
        ));
    }
    if s.contains(':') || s.chars().any(char::is_control) {
        return Err(msg(
            de,
            "Der vollständige Name darf keinen Doppelpunkt und keine Steuerzeichen enthalten.",
            "Full name must not contain a colon or control characters.",
        ));
    }
    Ok(())
}

pub fn validate_password_pair(password: &str, confirm: &str, de: bool) -> Result<(), String> {
    if password.chars().count() < 4 {
        return Err(msg(
            de,
            "Das Passwort muss mindestens 4 Zeichen lang sein.",
            "Password must be at least 4 characters.",
        ));
    }
    if password != confirm {
        return Err(msg(
            de,
            "Die Passwörter stimmen nicht überein.",
            "Passwords do not match.",
        ));
    }
    Ok(())
}

pub fn validate_device_path(device: &str) -> Result<(), String> {
    let s = device.trim();
    if !s.starts_with("/dev/") || s.len() <= 5 {
        return Err("Target device must be a valid /dev/... path.".into());
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.'))
    {
        return Err("Target device path contains invalid characters.".into());
    }
    Ok(())
}

/// Escapes a string literal safely for double-quoted Nix strings (`"..."`).
pub fn escape_nix_str(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 4);
    let mut chars = raw.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '$' if chars.peek() == Some(&'{') => out.push_str("\\$"),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

/// Hashes a user password locally via `mkpasswd -m yescrypt` (preferred) or `openssl passwd -6`
/// so plaintext passwords are NEVER written into `/etc/nixos/configuration.nix`.
pub fn hash_password_for_nixos(password: &str) -> Result<String, String> {
    if password.is_empty() {
        return Err("Password cannot be empty".into());
    }
    if let Ok(hash) = run_hasher("mkpasswd", &["-m", "yescrypt", "-s"], password) {
        return Ok(hash);
    }
    if let Ok(hash) = run_hasher("mkpasswd", &["-m", "sha-512", "-s"], password) {
        return Ok(hash);
    }
    run_hasher("openssl", &["passwd", "-6", "-stdin"], password)
        .map_err(|e| format!("Failed to hash password (need mkpasswd or openssl): {e}"))
}

fn run_hasher(program: &str, args: &[&str], secret: &str) -> Result<String, String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{program}: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(secret.as_bytes())
            .and_then(|()| stdin.write_all(b"\n"))
            .map_err(|e| format!("{program} stdin write failed: {e}"))?;
    }

    let out = child
        .wait_with_output()
        .map_err(|e| format!("{program} wait failed: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    let hash = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !hash.starts_with('$') {
        return Err(format!("{program} returned unexpected hash format"));
    }
    Ok(hash)
}

/// The lock file for the flake [`generate_config`] writes, from the one on the medium
/// (iso/installed-flake-lock.nix): it pins the installed system to the released revisions
/// the medium was built from. `None`: the medium has none, nix locks the newest ones.
pub fn installed_flake_lock(
    plan: &InstallPlan,
    offline_inputs_dir: &Path,
) -> Result<Option<String>, String> {
    let path = offline_inputs_dir.join("flake.lock");
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    let mut lock: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| format!("{}: {e}", path.display()))?;
    let uses_hardware_profile = plan
        .nixos_hardware_profile
        .as_deref()
        .is_some_and(|p| !p.trim().is_empty());
    if uses_hardware_profile {
        let inputs = lock
            .pointer_mut("/nodes/root/inputs")
            .and_then(|v| v.as_object_mut())
            .ok_or_else(|| format!("{}: no root inputs", path.display()))?;
        inputs.insert(
            "nixos-hardware".into(),
            serde_json::json!(["vexel-os", "nixos-hardware"]),
        );
    }
    serde_json::to_string_pretty(&lock)
        .map(|text| Some(text + "\n"))
        .map_err(|e| e.to_string())
}

pub fn generate_config(plan: &InstallPlan) -> Result<GeneratedConfig, String> {
    validate_hostname(&plan.host_name, false)?;
    validate_username(&plan.username, false)?;
    validate_full_name(&plan.full_name, false)?;
    match &plan.partition_mode {
        PartitionMode::EraseDisk => validate_device_path(&plan.disk_device)?,
        PartitionMode::ExistingPartitions {
            esp_partition,
            root_partition,
        } => {
            validate_device_path(esp_partition)?;
            validate_device_path(root_partition)?;
            if esp_partition.trim() == root_partition.trim() {
                return Err("ESP and root partitions must be different devices".into());
            }
        }
    }

    let host = plan.host_name.trim();
    let user = plan.username.trim();
    let full_name = if plan.full_name.trim().is_empty() {
        user
    } else {
        plan.full_name.trim()
    };

    let target_system = if cfg!(target_arch = "aarch64") {
        "aarch64-linux"
    } else {
        "x86_64-linux"
    };

    let hw_profile = plan
        .nixos_hardware_profile
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(prof) = hw_profile {
        validate_pkg_attr(prof)?;
    }

    let use_disko = matches!(plan.partition_mode, PartitionMode::EraseDisk);
    let hw_input_line = if hw_profile.is_some() {
        "\n    nixos-hardware.follows = \"vexel-os/nixos-hardware\";"
    } else {
        ""
    };
    let hw_output_arg = if hw_profile.is_some() {
        ", nixos-hardware"
    } else {
        ""
    };
    let disko_module_line = if use_disko {
        "\n        disko.nixosModules.disko"
    } else {
        ""
    };
    let hw_module_line = hw_profile
        .map(|p| {
            format!(
                "\n        nixos-hardware.nixosModules.\"{}\"",
                escape_nix_str(p)
            )
        })
        .unwrap_or_default();

    let flake_nix = format!(
        r#"{{
  description = "VEXEL OS system configuration for {host}";

  inputs = {{
    # Released systems follow the `stable` branch; `main` carries unreleased development.
    vexel-os.url = "github:mlsen/vexel-os/stable";
    # Follow vexel-os's tested nixpkgs & disko revisions so prebuilt binaries from
    # https://vexel-os.cachix.org always match without local Rust recompilation.
    nixpkgs.follows = "vexel-os/nixpkgs";
    disko.follows = "vexel-os/disko";{hw_input_line}
  }};

  outputs = {{ self, nixpkgs, vexel-os, disko{hw_output_arg}, ... }}: {{
    nixosConfigurations."{host_esc}" = nixpkgs.lib.nixosSystem {{
      system = "{target_system}";
      modules = [
        vexel-os.nixosModules.vexel-os{disko_module_line}{hw_module_line}
        ./configuration.nix
      ];
    }};
  }};
}}
"#,
        host = host,
        host_esc = escape_nix_str(host),
        target_system = target_system,
        hw_input_line = hw_input_line,
        hw_output_arg = hw_output_arg,
        disko_module_line = disko_module_line,
        hw_module_line = hw_module_line,
    );

    let auto_login_nix = if plan.auto_login {
        format!("\"{}\"", escape_nix_str(user))
    } else {
        "null".to_string()
    };

    let pw_line = if plan.password_hash.trim().is_empty() {
        "    # Run `sudo passwd` after first login or set initialHashedPassword here".to_string()
    } else {
        format!(
            "    initialHashedPassword = \"{}\";",
            escape_nix_str(plan.password_hash.trim())
        )
    };

    for pkg in &plan.extra_packages {
        validate_pkg_attr(pkg)?;
    }
    let mut extra_pkgs: Vec<&str> = plan
        .extra_packages
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .filter(|attr| {
            !OPTIONAL_APPS
                .iter()
                .find(|a| a.attr == *attr)
                .is_some_and(|a| a.is_included_in_plan(plan))
        })
        .collect();
    extra_pkgs.sort_unstable();
    extra_pkgs.dedup();

    let needs_unfree = !plan.profile_gaming
        && extra_pkgs.iter().any(|attr| {
            OPTIONAL_APPS
                .iter()
                .find(|a| a.attr == *attr)
                .is_some_and(|a| a.unfree)
        });
    let unfree_block = if needs_unfree {
        "\n  nixpkgs.config.allowUnfree = true;\n"
    } else {
        ""
    };
    let extra_pkgs_block = if extra_pkgs.is_empty() {
        String::new()
    } else {
        let items = extra_pkgs
            .iter()
            .map(|p| format!("    {p}"))
            .collect::<Vec<_>>()
            .join("\n");
        format!("\n  environment.systemPackages = with pkgs; [\n{items}\n  ];\n")
    };
    let header_args = if extra_pkgs.is_empty() {
        "{ ... }:"
    } else {
        "{ pkgs, ... }:"
    };

    let disko_import_line = if use_disko { "\n    ./disko.nix" } else { "" };
    let hw_fp_line = if plan.enable_fingerprint {
        "\n      fingerprint = true;"
    } else {
        ""
    };
    let hw_prime_block = plan
        .prime_offload()
        .map(|prime| {
            format!(
                "\n      prime = {{\n        enable = true;\n        integratedGpu = \"{}\";\n        integratedBusId = \"{}\";\n        nvidiaBusId = \"{}\";\n      }};",
                prime.integrated.as_nix_str(),
                escape_nix_str(&prime.integrated_bus_id),
                escape_nix_str(&prime.nvidia_bus_id)
            )
        })
        .unwrap_or_default();
    let hw_profile_line = hw_profile
        .map(|p| format!("\n      nixosHardwareProfile = \"{}\";", escape_nix_str(p)))
        .unwrap_or_default();
    let snapshots_block = if plan.enable_snapshots && plan.filesystem == FilesystemChoice::Btrfs {
        "\n\n    snapshots.enable = true;"
    } else {
        ""
    };
    // The LUKS device name is always recorded so TPM2 can also be switched on
    // later from Settings; enrolling happens after install (vexel-tpm2-enroll).
    let tpm2_block = match (plan.encrypt_luks && use_disko, plan.enable_tpm2) {
        (true, true) => "\n    security.tpm2 = {\n      enable = true;\n      luksDevice = \"cryptroot\";\n    };",
        (true, false) => "\n    security.tpm2.luksDevice = \"cryptroot\";",
        (false, _) => "",
    };
    let hibernation_block = if plan.enable_hibernation {
        format!(
            "\n    hibernation = {{\n      enable = true;\n      swapSizeMb = {};\n    }};",
            plan.swap_size_mb.max(2048)
        )
    } else {
        String::new()
    };

    // Dual-boot: show the systemd-boot menu so Windows can be picked, and keep few
    // generations because the ESP is shared with Windows.
    let dual_boot_block = if use_disko {
        String::new()
    } else {
        // nixos-generate-config records the device and subvolume of each mount but not
        // its options, so compression and noatime (which disko.nix carries in the
        // whole-disk layout) have to be stated here.
        let mounts: &[(&str, &str)] = match (plan.filesystem, plan.enable_hibernation) {
            (FilesystemChoice::Btrfs, true) => &[
                ("/", BTRFS_MOUNT_OPTS),
                ("/home", BTRFS_MOUNT_OPTS),
                ("/nix", BTRFS_MOUNT_OPTS),
                ("/var/log", BTRFS_MOUNT_OPTS),
                ("/swap", "\"noatime\""),
            ],
            (FilesystemChoice::Btrfs, false) => &[
                ("/", BTRFS_MOUNT_OPTS),
                ("/home", BTRFS_MOUNT_OPTS),
                ("/nix", BTRFS_MOUNT_OPTS),
                ("/var/log", BTRFS_MOUNT_OPTS),
            ],
            (FilesystemChoice::Ext4, _) => &[("/", "\"noatime\"")],
        };
        let fs_opts = mounts
            .iter()
            .map(|(mp, opts)| format!("  fileSystems.\"{mp}\".options = [ {opts} ];\n"))
            .collect::<String>();
        format!(
            "\n  boot.loader.timeout = 5;\n  boot.loader.systemd-boot.configurationLimit = {DUALBOOT_GENERATIONS};\n\n  \
             # Mount options (hardware-configuration.nix only knows device and subvolume).\n{fs_opts}"
        )
    };

    let configuration_nix = format!(
        r#"# /etc/nixos/configuration.nix — Generated by vexel-install
{header_args}
{{
  imports = [
    ./hardware-configuration.nix{disko_import_line}
    ./vexel-managed.nix
  ];

  vexelOs = {{
    enable = true;
    hostName = "{host}";
    timeZone = "{tz}";
    locale = "{locale}";
    keyboard = {{
      layout = "{kb_layout}";
      variant = "{kb_variant}";
      options = "{kb_options}";
    }};
    theme = "{theme}";

    hardware = {{
      gpu = "{gpu}";{hw_prime_block}
      laptop = {laptop};{hw_fp_line}{hw_profile_line}
    }};

    profiles = {{
      desktop.enable = {p_desktop};
      dev.enable = {p_dev};
      gaming.enable = {p_gaming};
    }};

    greeter = {{
      enable = true;
      autoLoginUser = {auto_login};
    }};{snapshots_block}{tpm2_block}{hibernation_block}
  }};
{dual_boot_block}{unfree_block}{extra_pkgs_block}
  users.users."{user}" = {{
    isNormalUser = true;
    description = "{full_name}";
    extraGroups = [ "wheel" "video" "render" "input" "audio" "networkmanager" ];
{pw_line}
  }};

  system.stateVersion = "{sv}";
}}
"#,
        header_args = header_args,
        disko_import_line = disko_import_line,
        host = escape_nix_str(host),
        tz = escape_nix_str(&plan.time_zone),
        locale = escape_nix_str(&plan.locale),
        kb_layout = escape_nix_str(&plan.kb_layout),
        kb_variant = escape_nix_str(&plan.kb_variant),
        kb_options = escape_nix_str(&plan.kb_options),
        theme = escape_nix_str(&plan.theme),
        gpu = plan.gpu_preset(),
        hw_prime_block = hw_prime_block,
        laptop = plan.laptop,
        hw_fp_line = hw_fp_line,
        hw_profile_line = hw_profile_line,
        p_desktop = plan.profile_desktop,
        p_dev = plan.profile_dev,
        p_gaming = plan.profile_gaming,
        auto_login = auto_login_nix,
        snapshots_block = snapshots_block,
        tpm2_block = tpm2_block,
        hibernation_block = hibernation_block,
        dual_boot_block = dual_boot_block,
        unfree_block = unfree_block,
        extra_pkgs_block = extra_pkgs_block,
        user = escape_nix_str(user),
        full_name = escape_nix_str(full_name),
        pw_line = pw_line,
        sv = escape_nix_str(&plan.state_version),
    );

    let disko_nix = if use_disko {
        render_disko_nix_full(
            &plan.disk_device,
            plan.filesystem,
            plan.encrypt_luks,
            plan.enable_hibernation,
            DEFAULT_LUKS_KEYFILE,
        )
    } else {
        "# Dual-boot / existing partitions mode — filesystems managed by hardware-configuration.nix\n{ ... }: {}\n".to_string()
    };

    let vexel_managed_nix = "\
# Reserved for declarative GUI overrides from vexel-settings and vexel-store.
{ ... }:
{
}
"
    .to_string();

    Ok(GeneratedConfig {
        flake_nix,
        configuration_nix,
        disko_nix,
        vexel_managed_nix,
    })
}

#[allow(dead_code)]
pub fn render_disko_nix(device: &str, fs_choice: FilesystemChoice, encrypt_luks: bool) -> String {
    render_disko_nix_with_keyfile(device, fs_choice, encrypt_luks, DEFAULT_LUKS_KEYFILE)
}

#[allow(dead_code)]
pub fn render_disko_nix_with_keyfile(
    device: &str,
    fs_choice: FilesystemChoice,
    encrypt_luks: bool,
    keyfile_path: &str,
) -> String {
    render_disko_nix_full(device, fs_choice, encrypt_luks, false, keyfile_path)
}

pub fn render_disko_nix_full(
    device: &str,
    fs_choice: FilesystemChoice,
    encrypt_luks: bool,
    hibernation: bool,
    keyfile_path: &str,
) -> String {
    let dev = escape_nix_str(device.trim());
    let keyfile = escape_nix_str(keyfile_path.trim());
    let swap_subvol = if hibernation {
        r#"
                "/@swap" = {
                  mountpoint = "/swap";
                  mountOptions = [ "noatime" ];
                };"#
    } else {
        ""
    };
    let btrfs_block = format!(
        r#"{{
              type = "btrfs";
              extraArgs = [ "-f" ];
              subvolumes = {{
                "/@" = {{
                  mountpoint = "/";
                  mountOptions = [ "compress=zstd" "noatime" "space_cache=v2" ];
                }};
                "/@home" = {{
                  mountpoint = "/home";
                  mountOptions = [ "compress=zstd" "noatime" "space_cache=v2" ];
                }};
                "/@nix" = {{
                  mountpoint = "/nix";
                  mountOptions = [ "compress=zstd" "noatime" "space_cache=v2" ];
                }};
                "/@log" = {{
                  mountpoint = "/var/log";
                  mountOptions = [ "compress=zstd" "noatime" "space_cache=v2" ];
                }};{swap_subvol}
              }};
            }}"#
    );
    let fs_block = match fs_choice {
        FilesystemChoice::Btrfs => btrfs_block.as_str(),
        FilesystemChoice::Ext4 => {
            r#"{
              type = "filesystem";
              format = "ext4";
              mountpoint = "/";
              mountOptions = [ "noatime" ];
            }"#
        }
    };

    let root_partition = if encrypt_luks {
        format!(
            r#"          luks = {{
            size = "100%";
            content = {{
              type = "luks";
              name = "cryptroot";
              passwordFile = "{keyfile}";
              settings = {{
                allowDiscards = true;
              }};
              content = {fs_block};
            }};
          }};"#
        )
    } else {
        format!(
            r#"          root = {{
            size = "100%";
            content = {fs_block};
          }};"#
        )
    };

    format!(
        r#"# /etc/nixos/disko.nix — Generated by vexel-install
{{ ... }}:
{{
  disko.devices = {{
    disk.main = {{
      type = "disk";
      device = "{dev}";
      content = {{
        type = "gpt";
        partitions = {{
          ESP = {{
            priority = 1;
            name = "ESP";
            start = "1M";
            end = "1G";
            type = "EF00";
            content = {{
              type = "filesystem";
              format = "vfat";
              mountpoint = "/boot";
              mountOptions = [ "umask=0077" ];
            }};
          }};
{root_partition}
        }};
      }};
    }};
  }};
}}
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_hostnames_usernames_and_devices() {
        assert!(validate_hostname("thinkpad-t590", false).is_ok());
        assert!(validate_hostname("-bad", false).is_err());
        assert!(validate_hostname("BadUpper", false).is_err());

        assert!(validate_username("ml", false).is_ok());
        assert!(validate_username("dev_01", false).is_ok());
        assert!(validate_username("root", false).is_err());
        assert!(validate_username("greeter", false).is_err());
        assert!(validate_username("1bad", false).is_err());
        // Names NixOS already uses for its own accounts and groups
        for taken in [
            "avahi",
            "cups",
            "wheel",
            "users",
            "nixbld7",
            "systemd-oom",
            "tss",
        ] {
            assert!(validate_username(taken, false).is_err(), "{taken}");
        }
        assert!(validate_username("admin", false).is_ok());
        // German is the primary UI language
        assert!(validate_username("root", true)
            .unwrap_err()
            .contains("reserviert"));
        assert!(validate_password_pair("abc", "abc", true)
            .unwrap_err()
            .contains("mindestens"));
        assert!(validate_password_pair("äöü", "äöü", true).is_err());
        assert_eq!(validate_password_pair("äöüß", "äöüß", true), Ok(()));

        assert!(validate_device_path("/dev/nvme0n1").is_ok());
        assert!(validate_device_path("/dev/sda; rm -rf /").is_err());
        assert!(validate_device_path("/tmp/foo").is_err());
    }

    #[test]
    fn escapes_nix_string_interpolation_and_quotes() {
        assert_eq!(
            escape_nix_str(r#"foo "bar" ${baz} \qux"#),
            r#"foo \"bar\" \${baz} \\qux"#
        );
    }

    #[test]
    fn user_input_cannot_break_out_of_nix_strings() {
        // Free text reaches the configuration only through the full name.
        let hostile = r#"Eve "${builtins.abort "x"}" \ ''${y}"#;
        let plan = InstallPlan {
            username: "eve".into(),
            full_name: hostile.into(),
            ..Default::default()
        };
        let cfg = generate_config(&plan).unwrap();
        assert!(cfg
            .configuration_nix
            .contains(r#"description = "Eve \"\${builtins.abort \"x\"}\" \\ ''\${y}";"#));

        // ':' and line breaks are not valid in a GECOS field: NixOS refuses to evaluate.
        for bad in ["Max: Admin", "Max\nMustermann", "Max\tM"] {
            let plan = InstallPlan {
                username: "max".into(),
                full_name: bad.into(),
                ..Default::default()
            };
            assert!(generate_config(&plan).is_err(), "{bad:?}");
        }
        assert!(validate_full_name("Zoë Müller-Lüdenscheidt, Dr.", true).is_ok());

        // Host and user names are restricted to characters that need no escaping.
        for bad in ["a\"b", "a${b}", "a\\b", "a\nb", "a b"] {
            assert!(validate_hostname(bad, false).is_err(), "{bad:?}");
            assert!(validate_username(bad, false).is_err(), "{bad:?}");
        }
        assert_eq!(escape_nix_str("a\nb\rc\td"), "a\\nbc\\td");
        assert_eq!(escape_nix_str("$${x} $x"), "$\\${x} $x");
    }

    #[test]
    fn dual_boot_states_the_mount_options_generate_config_drops() {
        let dual = |fs, hib| InstallPlan {
            username: "ml".into(),
            filesystem: fs,
            enable_hibernation: hib,
            partition_mode: PartitionMode::ExistingPartitions {
                esp_partition: "/dev/nvme0n1p1".into(),
                root_partition: "/dev/nvme0n1p5".into(),
            },
            ..Default::default()
        };
        let cfg = generate_config(&dual(FilesystemChoice::Btrfs, true)).unwrap();
        for mp in ["/", "/home", "/nix", "/var/log"] {
            assert!(cfg.configuration_nix.contains(&format!(
                "fileSystems.\"{mp}\".options = [ \"compress=zstd\" \"noatime\" ];"
            )));
        }
        assert!(cfg
            .configuration_nix
            .contains("fileSystems.\"/swap\".options = [ \"noatime\" ];"));

        let ext4 = generate_config(&dual(FilesystemChoice::Ext4, true)).unwrap();
        assert!(ext4
            .configuration_nix
            .contains("fileSystems.\"/\".options = [ \"noatime\" ];"));
        assert!(!ext4.configuration_nix.contains("fileSystems.\"/home\""));

        // The whole-disk layout gets its options from disko.nix.
        let erase = generate_config(&InstallPlan {
            username: "ml".into(),
            ..Default::default()
        })
        .unwrap();
        assert!(!erase.configuration_nix.contains("fileSystems."));
    }

    #[test]
    fn generates_btrfs_luks_and_ext4_layouts_cleanly() {
        let mut plan = InstallPlan {
            host_name: "thinkpad".into(),
            username: "ml".into(),
            full_name: "M. L.".into(),
            password_hash: "$y$j9T$testsalt$testhash".into(),
            disk_device: "/dev/nvme0n1".into(),
            filesystem: FilesystemChoice::Btrfs,
            encrypt_luks: true,
            gpu: GpuVendor::Intel,
            laptop: true,
            ..Default::default()
        };

        let cfg = generate_config(&plan).unwrap();
        assert!(cfg.flake_nix.contains("nixosConfigurations.\"thinkpad\""));
        assert!(cfg
            .flake_nix
            .contains("vexel-os.url = \"github:mlsen/vexel-os/stable\";"));
        assert!(cfg.configuration_nix.contains("vexelOs = {"));
        assert!(cfg.configuration_nix.contains("gpu = \"intel\";"));
        assert!(
            cfg.configuration_nix
                .contains("initialHashedPassword = \"\\$y\\$j9T\\$testsalt\\$testhash\";")
                || cfg
                    .configuration_nix
                    .contains("initialHashedPassword = \"$y$j9T$testsalt$testhash\";")
        );
        assert!(cfg.disko_nix.contains("type = \"luks\";"));
        assert!(cfg.disko_nix.contains("\"/@nix\""));

        plan.filesystem = FilesystemChoice::Ext4;
        plan.encrypt_luks = false;
        let ext4_cfg = generate_config(&plan).unwrap();
        assert!(ext4_cfg.disko_nix.contains("format = \"ext4\";"));
        assert!(!ext4_cfg.disko_nix.contains("type = \"luks\";"));
    }

    #[test]
    fn write_to_dir_emits_all_four_files() {
        let dir =
            std::env::temp_dir().join(format!("vexel-install-gen-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        let plan = InstallPlan {
            password_hash: "$6$salt$hash".into(),
            ..Default::default()
        };
        let cfg = generate_config(&plan).unwrap();
        cfg.write_to_dir(&dir, None).unwrap();

        assert!(dir.join("flake.nix").is_file());
        assert!(dir.join("configuration.nix").is_file());
        assert!(dir.join("disko.nix").is_file());
        assert!(dir.join("vexel-managed.nix").is_file());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn emits_extra_packages_and_allow_unfree_when_selected() {
        let plan = InstallPlan {
            extra_packages: vec!["lutris".into(), "discord".into(), "lutris".into()],
            ..Default::default()
        };
        let cfg = generate_config(&plan).unwrap();
        assert!(cfg.configuration_nix.contains("{ pkgs, ... }:"));
        assert!(cfg
            .configuration_nix
            .contains("nixpkgs.config.allowUnfree = true;"));
        assert!(cfg
            .configuration_nix
            .contains("environment.systemPackages = with pkgs; ["));
        assert!(cfg.configuration_nix.contains("    discord\n"));
        assert!(cfg.configuration_nix.contains("    lutris\n"));
        assert_eq!(cfg.configuration_nix.matches("    lutris\n").count(), 1);

        // When Gaming profile is active, lutris is already provided by gaming.nix and omitted here
        let gaming_plan = InstallPlan {
            profile_gaming: true,
            extra_packages: vec!["lutris".into(), "vesktop".into()],
            ..Default::default()
        };
        let gcfg = generate_config(&gaming_plan).unwrap();
        assert!(!gcfg.configuration_nix.contains("    lutris\n"));
        assert!(gcfg.configuration_nix.contains("    vesktop\n"));

        let bad = InstallPlan {
            extra_packages: vec!["lutris; rm -rf /".into()],
            ..Default::default()
        };
        assert!(generate_config(&bad).is_err());
    }

    #[test]
    fn emits_nixos_hardware_snapshots_tpm2_hibernation_and_dual_boot() {
        let plan = InstallPlan {
            nixos_hardware_profile: Some("lenovo-thinkpad-t14-amd-gen4".into()),
            enable_snapshots: true,
            enable_hibernation: true,
            swap_size_mb: 16384,
            enable_tpm2: true,
            enable_fingerprint: true,
            encrypt_luks: true,
            ..Default::default()
        };
        let cfg = generate_config(&plan).unwrap();
        assert!(cfg
            .flake_nix
            .contains("nixos-hardware.follows = \"vexel-os/nixos-hardware\";"));
        assert!(cfg
            .flake_nix
            .contains("nixos-hardware.nixosModules.\"lenovo-thinkpad-t14-amd-gen4\""));
        assert!(cfg.configuration_nix.contains("snapshots.enable = true;"));
        assert!(cfg.configuration_nix.contains(
            "security.tpm2 = {\n      enable = true;\n      luksDevice = \"cryptroot\";"
        ));
        assert!(cfg.configuration_nix.contains("fingerprint = true;"));
        assert!(cfg.configuration_nix.contains("hibernation = {"));
        assert!(cfg.disko_nix.contains("\"/@swap\""));

        // Dual-boot existing partitions mode omits disko import
        let dual = InstallPlan {
            partition_mode: PartitionMode::ExistingPartitions {
                esp_partition: "/dev/nvme0n1p1".into(),
                root_partition: "/dev/nvme0n1p5".into(),
            },
            ..Default::default()
        };
        let dcfg = generate_config(&dual).unwrap();
        assert!(!dcfg.flake_nix.contains("disko.nixosModules.disko"));
        assert!(!dcfg.configuration_nix.contains("./disko.nix"));
        assert!(dcfg.configuration_nix.contains("boot.loader.timeout = 5;"));
        assert!(!cfg.configuration_nix.contains("boot.loader.timeout"));

        // Reject identical ESP and root partition
        let bad_dual = InstallPlan {
            partition_mode: PartitionMode::ExistingPartitions {
                esp_partition: "/dev/nvme0n1p1".into(),
                root_partition: "/dev/nvme0n1p1".into(),
            },
            ..Default::default()
        };
        assert!(generate_config(&bad_dual).is_err());
    }
    #[test]
    fn hybrid_nvidia_plan_writes_prime_offload_and_other_presets_do_not() {
        let mut plan = InstallPlan {
            username: "ml".into(),
            password_hash: "$y$j9T$testsalt$testhash".into(),
            gpu: GpuVendor::Nvidia,
            gpu_prime: Some(PrimeOffload {
                integrated: GpuVendor::Amd,
                integrated_bus_id: "PCI:6:0:0".into(),
                nvidia_bus_id: "PCI:1:0:0".into(),
            }),
            ..Default::default()
        };
        let cfg = generate_config(&plan).unwrap().configuration_nix;
        assert!(cfg.contains("gpu = \"nvidia\";"), "{cfg}");
        assert!(cfg.contains("prime = {"), "{cfg}");
        assert!(cfg.contains("integratedGpu = \"amd\";"), "{cfg}");
        assert!(cfg.contains("integratedBusId = \"PCI:6:0:0\";"), "{cfg}");
        assert!(cfg.contains("nvidiaBusId = \"PCI:1:0:0\";"), "{cfg}");

        for (driver, preset) in [
            (NvidiaDriver::Open, "gpu = \"nvidia-open\";"),
            (NvidiaDriver::Legacy580, "gpu = \"nvidia-legacy-580\";"),
        ] {
            plan.nvidia_driver = driver;
            let cfg = generate_config(&plan).unwrap().configuration_nix;
            assert!(cfg.contains(preset), "{cfg}");
            assert!(cfg.contains("prime = {"), "{cfg}");
        }

        // The user picked the integrated GPU's driver instead: no PRIME block.
        plan.gpu = GpuVendor::Amd;
        let cfg = generate_config(&plan).unwrap().configuration_nix;
        assert!(cfg.contains("gpu = \"amd\";"), "{cfg}");
        assert!(!cfg.contains("prime"), "{cfg}");

        // NVIDIA alone: the driver, no PRIME block.
        plan.gpu = GpuVendor::Nvidia;
        plan.nvidia_driver = NvidiaDriver::Current;
        plan.gpu_prime = None;
        let cfg = generate_config(&plan).unwrap().configuration_nix;
        assert!(!cfg.contains("prime"), "{cfg}");
    }

    #[test]
    fn the_installed_system_is_pinned_to_what_the_medium_was_built_from() {
        let dir = std::env::temp_dir().join(format!("vexel-lock-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut plan = InstallPlan::default();
        assert_eq!(installed_flake_lock(&plan, &dir), Ok(None), "no lock there");

        let lock = r#"{"nodes":{"root":{"inputs":{"vexel-os":"vexel-os",
            "nixpkgs":["vexel-os","nixpkgs"]}},"vexel-os":{}},"root":"root","version":7}"#;
        fs::write(dir.join("flake.lock"), lock).unwrap();
        let read = |plan: &InstallPlan| -> serde_json::Value {
            serde_json::from_str(&installed_flake_lock(plan, &dir).unwrap().unwrap()).unwrap()
        };
        assert_eq!(
            read(&plan),
            serde_json::from_str::<serde_json::Value>(lock).unwrap()
        );
        // flake.nix has one input more with a hardware profile; the lock has to match it,
        // or the first rebuild without root fails on writing it.
        plan.nixos_hardware_profile = Some("lenovo-thinkpad-t14".into());
        assert!(generate_config(&InstallPlan {
            username: "alex".into(),
            disk_device: "/dev/sda".into(),
            ..plan.clone()
        })
        .unwrap()
        .flake_nix
        .contains("nixos-hardware.follows"));
        assert_eq!(
            read(&plan)["nodes"]["root"]["inputs"]["nixos-hardware"],
            serde_json::json!(["vexel-os", "nixos-hardware"])
        );

        fs::write(dir.join("flake.lock"), "{").unwrap();
        assert!(installed_flake_lock(&plan, &dir).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
