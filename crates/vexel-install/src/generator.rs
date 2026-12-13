use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use crate::probe::GpuVendor;

pub const DEFAULT_STATE_VERSION: &str = "26.11";
pub const DEFAULT_LUKS_KEYFILE: &str = "/tmp/vexel-luks.key";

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
    pub filesystem: FilesystemChoice,
    pub encrypt_luks: bool,

    pub username: String,
    pub full_name: String,
    pub password_hash: String,
    pub auto_login: bool,

    pub gpu: GpuVendor,
    pub laptop: bool,
    pub profile_desktop: bool,
    pub profile_dev: bool,
    pub profile_gaming: bool,
    pub extra_packages: Vec<String>,

    pub offline_mode: bool,
    pub state_version: String,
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
            filesystem: FilesystemChoice::Btrfs,
            encrypt_luks: false,

            username: "ml".into(),
            full_name: "VEXEL User".into(),
            password_hash: String::new(),
            auto_login: false,

            gpu: GpuVendor::Auto,
            laptop: false,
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
    pub fn write_to_dir(&self, dir: &Path, offline_lock_src: Option<&Path>) -> Result<(), String> {
        fs::create_dir_all(dir)
            .map_err(|e| format!("failed to create {}: {e}", dir.display()))?;

        let files = [
            ("flake.nix", &self.flake_nix),
            ("configuration.nix", &self.configuration_nix),
            ("disko.nix", &self.disko_nix),
            ("vexel-managed.nix", &self.vexel_managed_nix),
        ];
        for (name, content) in files {
            let target = dir.join(name);
            fs::write(&target, content)
                .map_err(|e| format!("failed to write {}: {e}", target.display()))?;
        }

        if let Some(lock_src) = offline_lock_src {
            if lock_src.is_file() {
                let lock_dst = dir.join("flake.lock");
                fs::copy(lock_src, &lock_dst).map_err(|e| {
                    format!(
                        "failed to copy {} -> {}: {e}",
                        lock_src.display(),
                        lock_dst.display()
                    )
                })?;
            }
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

pub fn validate_hostname(raw: &str) -> Result<(), String> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 63 {
        return Err("Hostname must be 1–63 characters.".into());
    }
    if s.starts_with('-') || s.ends_with('-') {
        return Err("Hostname cannot start or end with '-'.".into());
    }
    if !s
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err("Hostname may only contain lowercase letters (a-z), digits (0-9), and '-'.".into());
    }
    Ok(())
}

pub fn validate_username(raw: &str) -> Result<(), String> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 32 {
        return Err("Username must be 1–32 characters.".into());
    }
    let bytes = s.as_bytes();
    if !(bytes[0].is_ascii_lowercase() || bytes[0] == b'_') {
        return Err("Username must start with a lowercase letter (a-z) or '_'.".into());
    }
    if !bytes
        .iter()
        .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
    {
        return Err("Username may only contain a-z, 0-9, '_', and '-'.".into());
    }
    if matches!(s, "root" | "greeter" | "nobody" | "nixos" | "daemon") {
        return Err(format!("Username '{s}' is reserved by the system."));
    }
    Ok(())
}

pub fn validate_password_pair(password: &str, confirm: &str) -> Result<(), String> {
    if password.len() < 4 {
        return Err("Password must be at least 4 characters.".into());
    }
    if password != confirm {
        return Err("Passwords do not match.".into());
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

pub fn generate_config(plan: &InstallPlan) -> Result<GeneratedConfig, String> {
    validate_hostname(&plan.host_name)?;
    validate_username(&plan.username)?;
    validate_device_path(&plan.disk_device)?;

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

    let flake_nix = format!(
        r#"{{
  description = "VEXEL OS system configuration for {host}";

  inputs = {{
    vexel-os.url = "github:mlsen/vexel-os";
    # Follow vexel-os's tested nixpkgs & disko revisions so prebuilt binaries from
    # https://vexel-os.cachix.org always match without local Rust recompilation.
    nixpkgs.follows = "vexel-os/nixpkgs";
    disko.follows = "vexel-os/disko";
  }};

  outputs = {{ self, nixpkgs, vexel-os, disko, ... }}: {{
    nixosConfigurations."{host_esc}" = nixpkgs.lib.nixosSystem {{
      system = "{target_system}";
      modules = [
        vexel-os.nixosModules.vexel-os
        disko.nixosModules.disko
        ./configuration.nix
      ];
    }};
  }};
}}
"#,
        host = host,
        host_esc = escape_nix_str(host),
        target_system = target_system,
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

    let configuration_nix = format!(
        r#"# /etc/nixos/configuration.nix — Generated by vexel-install
{header_args}
{{
  imports = [
    ./hardware-configuration.nix
    ./disko.nix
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
      gpu = "{gpu}";
      laptop = {laptop};
    }};

    profiles = {{
      desktop.enable = {p_desktop};
      dev.enable = {p_dev};
      gaming.enable = {p_gaming};
    }};

    greeter = {{
      enable = true;
      autoLoginUser = {auto_login};
    }};
  }};
{unfree_block}{extra_pkgs_block}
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
        host = escape_nix_str(host),
        tz = escape_nix_str(&plan.time_zone),
        locale = escape_nix_str(&plan.locale),
        kb_layout = escape_nix_str(&plan.kb_layout),
        kb_variant = escape_nix_str(&plan.kb_variant),
        kb_options = escape_nix_str(&plan.kb_options),
        theme = escape_nix_str(&plan.theme),
        gpu = plan.gpu.as_nix_str(),
        laptop = plan.laptop,
        p_desktop = plan.profile_desktop,
        p_dev = plan.profile_dev,
        p_gaming = plan.profile_gaming,
        auto_login = auto_login_nix,
        unfree_block = unfree_block,
        extra_pkgs_block = extra_pkgs_block,
        user = escape_nix_str(user),
        full_name = escape_nix_str(full_name),
        pw_line = pw_line,
        sv = escape_nix_str(&plan.state_version),
    );

    let disko_nix = render_disko_nix(&plan.disk_device, plan.filesystem, plan.encrypt_luks);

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

pub fn render_disko_nix(
    device: &str,
    fs_choice: FilesystemChoice,
    encrypt_luks: bool,
) -> String {
    render_disko_nix_with_keyfile(device, fs_choice, encrypt_luks, DEFAULT_LUKS_KEYFILE)
}

pub fn render_disko_nix_with_keyfile(
    device: &str,
    fs_choice: FilesystemChoice,
    encrypt_luks: bool,
    keyfile_path: &str,
) -> String {
    let dev = escape_nix_str(device.trim());
    let keyfile = escape_nix_str(keyfile_path.trim());
    let fs_block = match fs_choice {
        FilesystemChoice::Btrfs => r#"{
              type = "btrfs";
              extraArgs = [ "-f" ];
              subvolumes = {
                "/@" = {
                  mountpoint = "/";
                  mountOptions = [ "compress=zstd" "noatime" "space_cache=v2" ];
                };
                "/@home" = {
                  mountpoint = "/home";
                  mountOptions = [ "compress=zstd" "noatime" "space_cache=v2" ];
                };
                "/@nix" = {
                  mountpoint = "/nix";
                  mountOptions = [ "compress=zstd" "noatime" "space_cache=v2" ];
                };
                "/@log" = {
                  mountpoint = "/var/log";
                  mountOptions = [ "compress=zstd" "noatime" "space_cache=v2" ];
                };
              };
            }"#,
        FilesystemChoice::Ext4 => r#"{
              type = "filesystem";
              format = "ext4";
              mountpoint = "/";
              mountOptions = [ "noatime" ];
            }"#,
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
        assert!(validate_hostname("thinkpad-t590").is_ok());
        assert!(validate_hostname("-bad").is_err());
        assert!(validate_hostname("BadUpper").is_err());

        assert!(validate_username("ml").is_ok());
        assert!(validate_username("dev_01").is_ok());
        assert!(validate_username("root").is_err());
        assert!(validate_username("greeter").is_err());
        assert!(validate_username("1bad").is_err());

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
        assert!(cfg.configuration_nix.contains("vexelOs = {"));
        assert!(cfg.configuration_nix.contains("gpu = \"intel\";"));
        assert!(cfg
            .configuration_nix
            .contains("initialHashedPassword = \"\\$y\\$j9T\\$testsalt\\$testhash\";")
            || cfg
                .configuration_nix
                .contains("initialHashedPassword = \"$y$j9T$testsalt$testhash\";"));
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
        let dir = std::env::temp_dir().join(format!(
            "vexel-install-gen-test-{}",
            std::process::id()
        ));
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
        assert!(cfg.configuration_nix.contains("nixpkgs.config.allowUnfree = true;"));
        assert!(cfg.configuration_nix.contains("environment.systemPackages = with pkgs; ["));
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
}
