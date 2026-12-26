use std::time::Instant;

use vexel_protocol::Theme;
use vexel_ui::{
    draw_confirm_modal, draw_spinner, render_theme_wallpaper, Canvas, Color, TextAlign, TextEngine,
    TextInput, TextStyle, UiRect,
};

use crate::generator::{
    generate_config, validate_device_path, validate_full_name, validate_hostname,
    validate_password_pair, validate_username, FilesystemChoice, InstallPlan, PartitionMode,
    OPTIONAL_APPS,
};
use crate::probe::{
    esp_partition_blocker, format_bytes, root_partition_blocker, DiskInfo, GpuVendor, NetworkState,
    PartitionBlocker, PartitionIdentity, PartitionInfo, SystemProbe, WifiNetwork,
    MIN_DUALBOOT_ROOT_BYTES,
};
use crate::runner::{CancelToken, InstallPhase};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WizardStep {
    Welcome,
    Region,
    SystemCheck,
    Disk,
    User,
    HardwareProfiles,
    Summary,
}

impl WizardStep {
    pub const ORDERED: [WizardStep; 6] = [
        WizardStep::Region,
        WizardStep::SystemCheck,
        WizardStep::Disk,
        WizardStep::User,
        WizardStep::HardwareProfiles,
        WizardStep::Summary,
    ];

    pub fn index(self) -> Option<usize> {
        Self::ORDERED.iter().position(|&s| s == self)
    }

    pub fn label(self, de: bool) -> &'static str {
        match (self, de) {
            (WizardStep::Welcome, true) => "Willkommen",
            (WizardStep::Welcome, false) => "Welcome",
            (WizardStep::Region, true) => "Region & Tastatur",
            (WizardStep::Region, false) => "Region & Keyboard",
            (WizardStep::SystemCheck, true) => "System-Check",
            (WizardStep::SystemCheck, false) => "System Check",
            (WizardStep::Disk, true) => "Datenträger",
            (WizardStep::Disk, false) => "Storage & Disk",
            (WizardStep::User, true) => "Benutzer",
            (WizardStep::User, false) => "User & Host",
            (WizardStep::HardwareProfiles, true) => "Hardware & Profile",
            (WizardStep::HardwareProfiles, false) => "Hardware & Profiles",
            (WizardStep::Summary, true) => "Installation",
            (WizardStep::Summary, false) => "Summary & Install",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropdownKind {
    Locale,
    Timezone,
    Keyboard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveField {
    DropdownFilter,
    KbTest,
    WifiPass,
    LuksPass,
    LuksConfirm,
    DualConfirm,
    Hostname,
    Username,
    FullName,
    UserPass,
    UserPassConfirm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitAction {
    WelcomeTry,
    WelcomeInstall,
    SelectStep(WizardStep),
    Back,
    Next,
    StartInstall,
    Reboot,
    CloseApp,
    RescanHardware,

    // Leaving: before the installation (quit) and while it runs (cancel), both
    // behind a confirmation dialog.
    QuitInstaller,
    CancelInstall,
    DialogConfirm,
    DialogDismiss,
    /// The scrim behind a dialog: swallows clicks meant for what lies below.
    DialogBackdrop,

    // Step 1: Region & Keyboard (searchable dropdowns + theme preview cards)
    ToggleDropdown(DropdownKind),
    SelectDropdownItem(DropdownKind, usize),
    CloseDropdown,
    SwitchLiveKbLayout,
    SetTheme(usize),

    // Step 2: System check
    ToggleOfflineMode,
    /// The next networks / disks of a list that does not fit.
    MoreWifi,
    MoreDisks,
    RescanWifi,
    SelectWifi(usize),
    ConnectWifi,

    // Step 3: Disk
    SetPartModeErase,
    SetPartModeDualBoot,
    MoreEsp,
    MoreRoot,
    SelectDisk(usize),
    SelectEspPart(usize),
    SelectRootPart(usize),
    SetFsBtrfs,
    SetFsExt4,
    ToggleEncrypt,
    ToggleSnapshots,
    ToggleHibernation,
    ToggleTpm2,

    // Step 4: User
    ToggleAutoLogin,

    // Step 5: Hardware & Profiles
    SetGpu(GpuVendor),
    ToggleLaptop,
    ToggleFingerprint,
    ToggleNixosHwProfile,
    ToggleProfileDev,
    ToggleProfileGaming,
    ToggleExtraApp(usize),

    // Step 6: Summary / Install
    ToggleConfigPreview,
    ToggleLiveLog,

    // Text inputs
    FocusField(ActiveField),
    TogglePasswordEye(ActiveField),
}

/// Extensible locale list: (NixOS locale code, native display label, UI uses German).
pub const LOCALE_OPTIONS: &[(&str, &str, bool)] = &[
    ("de_DE.UTF-8", "Deutsch (Deutschland)", true),
    ("de_AT.UTF-8", "Deutsch (Österreich)", true),
    ("de_CH.UTF-8", "Deutsch (Schweiz)", true),
    ("en_US.UTF-8", "English (United States)", false),
    ("en_GB.UTF-8", "English (United Kingdom)", false),
    ("fr_FR.UTF-8", "Français (France)", false),
    ("es_ES.UTF-8", "Español (España)", false),
    ("nl_NL.UTF-8", "Nederlands (Nederland)", false),
    ("it_IT.UTF-8", "Italiano (Italia)", false),
    ("pl_PL.UTF-8", "Polski (Polska)", false),
    ("pt_PT.UTF-8", "Português (Portugal)", false),
    ("sv_SE.UTF-8", "Svenska (Sverige)", false),
];

const FALLBACK_TIMEZONES: &[&str] = &[
    "Europe/Berlin",
    "Europe/Vienna",
    "Europe/Zurich",
    "Europe/London",
    "Europe/Paris",
    "Europe/Amsterdam",
    "Europe/Brussels",
    "Europe/Madrid",
    "Europe/Rome",
    "Europe/Warsaw",
    "Europe/Prague",
    "Europe/Stockholm",
    "Europe/Oslo",
    "Europe/Copenhagen",
    "Europe/Helsinki",
    "Europe/Dublin",
    "Europe/Lisbon",
    "Europe/Athens",
    "UTC",
    "America/New_York",
    "America/Chicago",
    "America/Denver",
    "America/Los_Angeles",
    "America/Toronto",
    "America/Sao_Paulo",
    "Asia/Tokyo",
    "Asia/Seoul",
    "Asia/Shanghai",
    "Asia/Singapore",
    "Asia/Dubai",
    "Asia/Kolkata",
    "Australia/Sydney",
    "Pacific/Auckland",
];

pub fn load_system_timezones() -> Vec<String> {
    let mut zones: Vec<String> = Vec::new();
    for path in [
        "/usr/share/zoneinfo/zone1970.tab",
        "/etc/zoneinfo/zone1970.tab",
    ] {
        if let Ok(text) = std::fs::read_to_string(path) {
            for line in text.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let mut cols = line.split('\t');
                let _cc = cols.next();
                let _coords = cols.next();
                if let Some(tz) = cols.next() {
                    let tz = tz.trim();
                    if !tz.is_empty() {
                        zones.push(tz.to_string());
                    }
                }
            }
            if !zones.is_empty() {
                break;
            }
        }
    }
    if zones.is_empty() {
        zones.extend(FALLBACK_TIMEZONES.iter().map(|s| (*s).to_string()));
    } else if !zones.iter().any(|z| z == "UTC") {
        zones.push("UTC".to_string());
    }
    zones.sort();
    zones.dedup();
    zones
}

pub const KB_PRESETS: &[(&str, &str, &str)] = &[
    ("US AltGr-Intl + DE (Super+K)", "us,de", "altgr-intl,"),
    ("Deutsch (DE) + US", "de,us", ",altgr-intl"),
    ("Deutsch (DE — QWERTZ)", "de", ""),
    ("Deutsch (Österreich)", "at", ""),
    ("Deutsch (Schweiz — CH)", "ch", "de_nodeadkeys"),
    ("English (US)", "us", ""),
    ("English (US International)", "us", "altgr-intl"),
    ("English (UK)", "gb", ""),
    ("Français (AZERTY)", "fr", ""),
    ("Español (ES)", "es", ""),
    ("Italiano (IT)", "it", ""),
    ("Nederlands (NL)", "nl", ""),
    ("Polski (PL)", "pl", ""),
    ("US Colemak", "us", "colemak"),
    ("US Dvorak", "us", "dvorak"),
];

/// Wi-Fi networks next to each other on the system page.
const WIFI_CHIPS: usize = 4;

/// Wayland minimum in logical pixels. A scaled 720p display can leave just
/// 403 pixels of height after the title bar and taskbar.
pub const MIN_WINDOW: (u32, u32) = (600, 400);

/// Space the wizard needs at unit density, before scaling to fit the window.
const BASE_LAYOUT: (u32, u32) = (820, 580);

/// Logical height of what follows the disks on the storage page: filesystem, options and the
/// passphrase with its note.
const DISK_PAGE_REST: f32 = 264.0;

/// Label of the button that pages through a list of which `hidden` entries do not fit.
fn more_label(hidden: usize) -> String {
    vexel_i18n::tf("install.list.more", &[("count", &hidden.to_string())])
}

/// `us` -> `US`: how the compositor names a layout, see `KeyboardLayoutInfo`.
fn layout_short(layout: &str) -> String {
    layout
        .chars()
        .filter(char::is_ascii_alphabetic)
        .take(2)
        .collect::<String>()
        .to_ascii_uppercase()
}

/// A question the user has to answer before anything else happens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialog {
    /// Leave the installer; nothing is running.
    Quit,
    /// Stop the running installation.
    CancelInstall,
    /// Install although the EFI partition holds the boot entries of another NixOS.
    ReplaceNixosBoot,
}

/// How a cancelled installation ended, see `RunnerEvent::Cancelled`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CancelOutcome {
    pub disk_touched: bool,
    pub released: bool,
}

/// What happened when the layout picked for the installation was handed to the
/// running session. The passwords are typed in this session, so a layout that
/// only applies to the installed system would make them differ from what the
/// user believes to have typed (y/z, special characters).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KbSessionState {
    /// Nothing picked yet: the session still has the layout it started with.
    Untouched,
    Applied,
    /// Not the live medium: the session's own configuration is left alone.
    NotLive,
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WifiJob {
    Scanning,
    Connecting,
}

pub struct ThemeSwatch {
    pub id: &'static str,
    pub label: &'static str,
    pub base: &'static str,
    pub mantle: &'static str,
    pub surface: &'static str,
    pub accent: &'static str,
    pub text: &'static str,
}

pub const THEME_PRESETS: &[ThemeSwatch] = &[
    ThemeSwatch {
        id: "catppuccin-frappe",
        label: "Frappé",
        base: "#303446",
        mantle: "#292c3c",
        surface: "#414559",
        accent: "#ca9ee6",
        text: "#c6d0f5",
    },
    ThemeSwatch {
        id: "catppuccin-macchiato",
        label: "Macchiato",
        base: "#24273a",
        mantle: "#1e2030",
        surface: "#363a4f",
        accent: "#c6a0f6",
        text: "#cad3f5",
    },
    ThemeSwatch {
        id: "catppuccin-mocha",
        label: "Mocha",
        base: "#1e1e2e",
        mantle: "#181825",
        surface: "#313244",
        accent: "#cba6f7",
        text: "#cdd6f4",
    },
    ThemeSwatch {
        id: "catppuccin-latte",
        label: "Latte",
        base: "#eff1f5",
        mantle: "#e6e9ef",
        surface: "#ccd0da",
        accent: "#8839ef",
        text: "#4c4f69",
    },
];

pub struct WizardState {
    pub step: WizardStep,
    pub german: bool,
    pub probe: SystemProbe,
    pub plan: InstallPlan,

    pub timezones: Vec<String>,
    pub selected_disk_idx: Option<usize>,
    pub selected_kb_preset: usize,
    pub live_kb_short: String,
    /// `live_kb_short` comes from the compositor and is not just the default.
    pub live_kb_known: bool,
    /// The layouts the text now in the passphrase field and in its confirmation was typed with.
    pub luks_typed_with: [Vec<String>; 2],
    /// Whether the running session types with the layout picked above.
    pub kb_session: KbSessionState,

    pub open_dropdown: Option<DropdownKind>,
    pub dropdown_filter: TextInput,
    pub dropdown_scroll: usize,
    pub dropdown_highlight: usize,

    pub active_field: Option<ActiveField>,
    pub kb_test_input: TextInput,
    pub selected_wifi_ssid: Option<String>,
    pub wifi_job: Option<WifiJob>,
    pub wifi_pass_input: TextInput,
    pub wifi_status: Option<String>,
    /// Dual-boot selections are kept as device paths, never as list indices, so a
    /// rescan can never silently retarget them to another partition.
    pub selected_esp_path: Option<String>,
    pub selected_root_path: Option<String>,
    /// The user must type the root partition's name before it can be formatted.
    pub dual_confirm_input: TextInput,
    pub luks_pass_input: TextInput,
    pub luks_confirm_input: TextInput,
    pub hostname_input: TextInput,
    pub username_input: TextInput,
    pub fullname_input: TextInput,
    pub user_pass_input: TextInput,
    pub user_pass_confirm_input: TextInput,

    pub show_config_preview: bool,
    pub preview_scroll: usize,
    pub app_list_scroll: usize,
    pub show_live_log: bool,
    pub log_scroll: usize,

    pub installing: bool,
    pub install_started_at: Option<Instant>,
    pub phase: Option<InstallPhase>,
    pub install_logs: Vec<String>,
    /// The user chose online or offline; the connection no longer decides it.
    pub offline_by_hand: bool,
    /// "Re-scan" was pressed and has not answered yet.
    pub rescanning: bool,
    /// First disk shown when there are more than fit; `None` follows the selection.
    pub disk_scroll: Option<usize>,
    /// What the last frame showed of the disks: the first one and how many.
    pub disk_window: (usize, usize),
    /// Both dual-boot lists have the same height and scroll independently.
    esp_scroll: usize,
    root_scroll: usize,
    partition_rows: usize,
    root_column_x: f32,
    pub wifi_scroll: usize,
    pub install_error: Option<String>,
    /// An installation attempt has written to the target disk.
    pub disk_written: bool,
    pub validation_error: Option<String>,

    /// The control the keyboard acts on when it is not a text field (those are
    /// `active_field`): Enter and Space activate it, a ring marks it.
    pub kbd_focus: Option<HitAction>,
    /// Rows of the app list on the last frame, to keep the focused row in view.
    pub app_list_visible_rows: usize,

    pub dialog: Option<Dialog>,
    /// Keyboard focus inside the dialog: the confirming button, or (the default)
    /// the one that changes nothing.
    pub dialog_focus_confirm: bool,
    /// Stops the running installation; there while one runs.
    pub cancel: Option<CancelToken>,
    /// The user confirmed the cancel; the runner is still winding down.
    pub cancelling: bool,
    pub cancel_outcome: Option<CancelOutcome>,
}

impl WizardState {
    pub fn new(
        probe: SystemProbe,
        theme_id: String,
        show_welcome: bool,
        force_offline: bool,
    ) -> Self {
        let mut plan = InstallPlan {
            theme: theme_id,
            gpu: probe.gpu_vendor,
            gpu_prime: probe.gpu_prime.clone(),
            nvidia_driver: probe.nvidia_driver,
            laptop: probe.is_laptop,
            offline_mode: force_offline || probe.falls_back_to_offline(),
            // Never pre-fill an account name: the user has to choose their own.
            username: String::new(),
            ..Default::default()
        };

        plan.nixos_hardware_profile = probe
            .detected_hw_profile
            .clone()
            .filter(|_| probe.detected_hw_profile_exact);
        plan.enable_fingerprint = probe.has_fingerprint;
        plan.enable_tpm2 = probe.has_tpm2 && plan.encrypt_luks;
        plan.swap_size_mb = ((probe.memory_gib.ceil() as u32).clamp(4, 64)) * 1024;

        let selected_disk_idx = probe.disks.iter().position(|d| !d.is_boot_medium);
        if let Some(idx) = selected_disk_idx {
            plan.disk_device = probe.disks[idx].path.clone();
        } else {
            plan.disk_device.clear();
        }

        // The ESP is only pre-selected when it is unambiguous (it is never formatted);
        // the root partition is never pre-selected.
        let selected_esp_path = single_usable_esp(&probe);

        let german = vexel_i18n::current_locale()
            .to_ascii_lowercase()
            .starts_with("de");
        plan.locale = if german {
            "de_DE.UTF-8".into()
        } else {
            "en_US.UTF-8".into()
        };

        let mut wifi_pass = TextInput::new_password();
        wifi_pass.focused = false;
        let mut luks_pass = TextInput::new_password();
        luks_pass.focused = false;
        let mut luks_confirm = TextInput::new_password();
        luks_confirm.focused = false;
        let mut dual_confirm = TextInput::new();
        dual_confirm.focused = false;
        let mut hostname_input = TextInput::with_text(&plan.host_name);
        hostname_input.focused = false;
        let mut username_input = TextInput::with_text(&plan.username);
        username_input.focused = false;
        let mut fullname_input = TextInput::with_text(&plan.full_name);
        fullname_input.focused = false;
        let mut user_pass = TextInput::new_password();
        user_pass.focused = false;
        let mut user_pass_confirm = TextInput::new_password();
        user_pass_confirm.focused = false;
        let mut kb_test = TextInput::new();
        kb_test.focused = false;
        let mut dropdown_filter = TextInput::new();
        dropdown_filter.focused = false;

        Self {
            step: if show_welcome {
                WizardStep::Welcome
            } else {
                WizardStep::Region
            },
            german,
            probe,
            plan,
            timezones: load_system_timezones(),
            selected_disk_idx,
            selected_kb_preset: 0,
            live_kb_short: "US".into(),
            live_kb_known: false,
            luks_typed_with: Default::default(),
            kb_session: KbSessionState::Untouched,
            open_dropdown: None,
            dropdown_filter,
            dropdown_scroll: 0,
            dropdown_highlight: 0,
            active_field: None,
            kb_test_input: kb_test,
            selected_wifi_ssid: None,
            wifi_job: None,
            wifi_pass_input: wifi_pass,
            wifi_status: None,
            selected_esp_path,
            selected_root_path: None,
            dual_confirm_input: dual_confirm,
            luks_pass_input: luks_pass,
            luks_confirm_input: luks_confirm,
            hostname_input,
            username_input,
            fullname_input,
            user_pass_input: user_pass,
            user_pass_confirm_input: user_pass_confirm,
            offline_by_hand: force_offline,
            show_config_preview: false,
            preview_scroll: 0,
            app_list_scroll: 0,
            show_live_log: true,
            log_scroll: 0,
            installing: false,
            install_started_at: None,
            phase: None,
            install_logs: Vec::new(),
            install_error: None,
            rescanning: false,
            disk_scroll: None,
            disk_window: (0, 1),
            esp_scroll: 0,
            root_scroll: 0,
            partition_rows: 1,
            root_column_x: 0.0,
            wifi_scroll: 0,
            disk_written: false,
            validation_error: None,
            kbd_focus: None,
            app_list_visible_rows: 1,
            dialog: None,
            dialog_focus_confirm: false,
            cancel: None,
            cancelling: false,
            cancel_outcome: None,
        }
    }

    /// The answer to "Re-scan". Keeps what is found out separately (network, Wi-Fi) and
    /// what the user has chosen since.
    pub fn apply_rescan(&mut self, probe: SystemProbe) {
        self.rescanning = false;
        // The installation works on what was confirmed.
        if self.installing {
            return;
        }
        let mut before = std::mem::replace(&mut self.probe, probe);
        self.probe.wifi_networks = std::mem::take(&mut before.wifi_networks);
        self.set_network(before.network);
        self.plan.gpu_prime = self.probe.gpu_prime.clone();
        self.plan.nvidia_driver = self.probe.nvidia_driver;
        self.disk_scroll = None;
        self.esp_scroll = 0;
        self.root_scroll = 0;
        let disks = &self.probe.disks;
        self.selected_disk_idx = if before.first_installable_disk().is_none() {
            disks.iter().position(|d| !d.is_boot_medium)
        } else {
            // A chosen disk that is gone is not silently replaced by another one. Without a
            // serial number another disk of the same model looks the same: then only the one
            // with the same name counts.
            let selected = self.selected_disk_idx.and_then(|i| before.disks.get(i));
            selected.and_then(|want| {
                let same = |d: &DiskInfo| !d.is_boot_medium && d.identity() == want.identity();
                disks
                    .iter()
                    .position(|d| same(d) && d.path == want.path)
                    .or_else(|| {
                        let known = !want.serial.trim().is_empty();
                        disks.iter().position(same).filter(|_| known)
                    })
            })
        };
        // The confirmation is for one specific target. The same /dev path can
        // now name an unrelated, equally installable partition.
        let changed = |path: &String| {
            PartitionIdentity::find(&before.disks, path) != PartitionIdentity::find(disks, path)
        };
        if self.selected_root_path.as_ref().is_some_and(changed)
            || self.selected_esp_path.as_ref().is_some_and(changed)
        {
            self.selected_root_path = None;
            self.dual_confirm_input.clear();
            self.plan.replace_nixos_on_esp = None;
        }
        self.sync_inputs_to_plan();
        self.revalidate_dual_boot_selection();
    }

    /// The network monitor's latest answer.
    pub fn set_network(&mut self, network: NetworkState) {
        self.probe.network = network;
        // A running installation works with its own copy of the plan; the summary keeps
        // showing what was started.
        if !self.offline_by_hand && !self.installing {
            self.plan.offline_mode = self.probe.falls_back_to_offline();
        }
    }

    pub fn toggle_offline_mode(&mut self) {
        self.plan.offline_mode = !self.plan.offline_mode;
        self.offline_by_hand = self.plan.offline_mode != self.probe.falls_back_to_offline();
    }

    fn clear_wifi_password(&mut self) {
        self.wifi_pass_input.clear();
        self.wifi_pass_input.revealed = false;
        if self.active_field == Some(ActiveField::WifiPass) {
            self.focus_field(None);
        }
    }

    /// An open network can be joined right away. Selecting the same secured
    /// network again should just put the cursor back in its password field.
    pub fn select_wifi(&mut self, index: usize) -> Option<WifiNetwork> {
        if self.wifi_job.is_some() {
            return None;
        }
        let net = self.probe.wifi_networks.get(index)?.clone();
        self.wifi_status = None;
        if !net.secured || self.selected_wifi_ssid.as_deref() != Some(&net.ssid) {
            self.clear_wifi_password();
        }
        if net.secured {
            self.selected_wifi_ssid = Some(net.ssid);
            self.focus_field(Some(ActiveField::WifiPass));
            None
        } else {
            self.selected_wifi_ssid = None;
            Some(net)
        }
    }

    /// Enter in the password field can still arrive while a scan is running.
    /// Only take the password once a worker can actually use it.
    pub fn take_wifi_credentials(&mut self) -> Option<(WifiNetwork, String)> {
        if self.wifi_job.is_some() {
            return None;
        }
        let ssid = self.selected_wifi_ssid.as_ref()?;
        let net = self
            .probe
            .wifi_networks
            .iter()
            .find(|n| n.secured && n.ssid == *ssid)?
            .clone();
        let password = self.wifi_pass_input.text().to_string();
        self.clear_wifi_password();
        Some((net, password))
    }

    pub fn apply_wifi_scan(&mut self, networks: Vec<WifiNetwork>) {
        self.wifi_status = None;
        if self
            .selected_wifi_ssid
            .as_ref()
            .is_some_and(|ssid| !networks.iter().any(|net| net.secured && net.ssid == *ssid))
        {
            self.clear_wifi_password();
            self.selected_wifi_ssid = None;
            self.wifi_status = Some(if self.german {
                "Das gewählte WLAN ist nicht mehr verfügbar.".into()
            } else {
                "The selected Wi-Fi network is no longer available.".into()
            });
        }
        self.probe.wifi_networks = networks;
    }

    /// Joining a network in the installer means it is to be used.
    pub fn wifi_connected(&mut self) {
        self.selected_wifi_ssid = None;
        self.clear_wifi_password();
        self.offline_by_hand = false;
        self.set_network(NetworkState::Checking);
    }

    /// The layout the compositor says is active now.
    pub fn set_live_keyboard(&mut self, short: String) {
        self.live_kb_short = short;
        self.live_kb_known = true;
    }

    /// The disk passphrase is asked for before anyone can switch layouts: with the first
    /// one of the list.
    pub fn boot_kb_short(&self) -> String {
        layout_short(self.plan.kb_layout.split(',').next().unwrap_or_default())
    }

    /// The layout and variant of the passphrase prompt at boot.
    pub fn boot_keyboard(&self) -> (String, String) {
        let first = |list: &str| list.split(',').next().unwrap_or_default().to_string();
        (first(&self.plan.kb_layout), first(&self.plan.kb_variant))
    }

    /// Called whenever the text of `field` has changed; `typed`: by typing a character, not
    /// by deleting. Each field counts for itself: they are usually retyped one after the other.
    pub fn note_luks_typing(&mut self, field: ActiveField, typed: bool) {
        let (input, layouts) = match field {
            ActiveField::LuksPass => (&self.luks_pass_input, &mut self.luks_typed_with[0]),
            ActiveField::LuksConfirm => (&self.luks_confirm_input, &mut self.luks_typed_with[1]),
            _ => return,
        };
        let length = input.text().chars().count();
        // A single character that was just typed replaced everything before it.
        if length == 0 || (typed && length == 1) {
            layouts.clear();
        }
        if length > 0 && self.live_kb_known && !layouts.contains(&self.live_kb_short) {
            layouts.push(self.live_kb_short.clone());
        }
    }

    pub fn clear_luks_passphrase(&mut self) {
        self.luks_pass_input.clear();
        self.luks_confirm_input.clear();
        self.luks_typed_with = Default::default();
    }

    /// What is in the passphrase fields was typed with another layout than the one it
    /// will be asked for with: the same keys then give another passphrase.
    fn luks_layout_mismatch(&self) -> Option<String> {
        let boot = self.boot_kb_short();
        let typed = self
            .luks_typed_with
            .iter()
            .flatten()
            .find(|typed| **typed != boot)?;
        Some(vexel_i18n::tf(
            "install.kb.boot_retype",
            &[("typed", typed), ("boot", &boot)],
        ))
    }

    /// TPM2 unlocking is prepared, but the key can only be bound to the chip from the
    /// installed system: its boot chain is what the TPM measures.
    fn tpm2_left_to_set_up(&self) -> bool {
        self.plan.encrypt_luks && self.plan.enable_tpm2
    }

    pub fn select_gpu(&mut self, gpu: GpuVendor) {
        // Its driver would not find the card and would lock out the one that does.
        if gpu == GpuVendor::Nvidia && self.probe.nvidia_too_old {
            self.validation_error = Some(vexel_i18n::t("install.gpu.nvidia_too_old"));
            return;
        }
        self.plan.gpu = gpu;
    }

    pub fn open_dialog(&mut self, dialog: Dialog) {
        self.close_dropdown();
        self.dialog = Some(dialog);
        self.dialog_focus_confirm = false;
    }

    pub fn can_edit_plan(&self) -> bool {
        !self.installing && self.phase != Some(InstallPhase::Completed)
    }

    /// Window-manager close and the visible buttons must offer the same
    /// warning, especially when an earlier attempt left the disk incomplete.
    pub fn window_close_action(&self) -> Option<HitAction> {
        if self.dialog.is_some() {
            None
        } else if self.installing {
            self.can_cancel_install()
                .then_some(HitAction::CancelInstall)
        } else if self.step == WizardStep::Welcome || self.phase == Some(InstallPhase::Completed) {
            Some(HitAction::CloseApp)
        } else {
            Some(HitAction::QuitInstaller)
        }
    }

    pub fn begin_installation(&mut self, cancel: CancelToken) {
        self.cancel = Some(cancel);
        self.cancelling = false;
        self.cancel_outcome = None;
        self.installing = true;
        self.phase = Some(InstallPhase::Preparing);
        self.install_started_at = Some(Instant::now());
        self.install_logs.clear();
        self.install_error = None;
        self.log_scroll = 0;
        // The live log now receives the page keys and the mouse wheel.
        self.show_config_preview = false;
        self.preview_scroll = 0;
        self.kbd_focus = None;
    }

    /// The runner is done, however it ended: nothing is left to cancel.
    pub fn end_installation(&mut self) {
        self.disk_written |= self.cancel.as_ref().is_some_and(CancelToken::disk_touched);
        self.installing = false;
        self.cancelling = false;
        self.cancel = None;
        if self.phase != Some(InstallPhase::Completed) {
            // A network change during the previous attempt affects the retry.
            self.set_network(self.probe.network);
        }
        if self.dialog == Some(Dialog::CancelInstall) {
            self.dialog = None;
        }
    }

    /// The runner found another NixOS on the EFI partition and stopped before it wrote
    /// anything: back to the summary with the question.
    pub fn ask_to_replace_nixos_boot(&mut self) {
        self.end_installation();
        self.phase = None;
        self.open_dialog(Dialog::ReplaceNixosBoot);
    }

    /// The running installation can still be stopped (see [`CancelToken`]).
    pub fn can_cancel_install(&self) -> bool {
        self.installing
            && !self.cancelling
            && self.cancel.as_ref().is_some_and(CancelToken::can_cancel)
    }

    /// An attempt wrote to the target and none completed since: it may be half written.
    pub fn target_left_incomplete(&self) -> bool {
        self.disk_written && self.phase != Some(InstallPhase::Completed)
    }

    /// Title, text, confirming and dismissing button of the open dialog; the flag
    /// marks a confirmation that destroys something.
    pub fn dialog_texts(&self) -> Option<(String, String, String, String, bool)> {
        let t = vexel_i18n::t;
        Some(match self.dialog? {
            Dialog::Quit => (
                t("install.quit.title"),
                t(if self.target_left_incomplete() {
                    "install.quit.body_incomplete"
                } else {
                    "install.quit.body"
                }),
                t("install.quit.confirm"),
                t("common.cancel"),
                false,
            ),
            Dialog::ReplaceNixosBoot => (
                t("install.esp.title"),
                vexel_i18n::tf(
                    "install.esp.body",
                    &[("esp", self.selected_esp_path.as_deref().unwrap_or("EFI"))],
                ),
                t("install.esp.confirm"),
                t("common.cancel"),
                true,
            ),
            Dialog::CancelInstall => (
                t("install.cancel.title"),
                t(
                    if self.cancel.as_ref().is_some_and(CancelToken::disk_touched) {
                        "install.cancel.body"
                    } else {
                        "install.cancel.body_untouched"
                    },
                ),
                t("install.cancel.confirm"),
                t("install.cancel.keep"),
                true,
            ),
        })
    }

    pub fn sync_inputs_to_plan(&mut self) {
        self.plan.host_name = self.hostname_input.text().trim().to_string();
        self.plan.username = self.username_input.text().trim().to_string();
        self.plan.full_name = self.fullname_input.text().trim().to_string();
        if let Some(idx) = self.selected_disk_idx {
            if let Some(d) = self.probe.disks.get(idx) {
                self.plan.disk_device = d.path.clone();
                self.plan.disk_identity = Some(d.identity());
            } else {
                self.selected_disk_idx = None;
                self.plan.disk_device.clear();
                self.plan.disk_identity = None;
            }
        } else {
            self.plan.disk_device.clear();
            self.plan.disk_identity = None;
        }
    }

    /// The system needs [`MIN_DUALBOOT_ROOT_BYTES`]; a hibernation swap file comes on
    /// top. It is only created on first boot, so a target that is too small would
    /// install fine and then run full.
    fn validate_target_size(&self, target_bytes: u64) -> Result<(), String> {
        const MIB: u64 = 1024 * 1024;
        let swap_bytes = if self.plan.enable_hibernation {
            u64::from(self.plan.swap_size_mb.max(2048)) * MIB
        } else {
            0
        };
        if target_bytes >= MIN_DUALBOOT_ROOT_BYTES.saturating_add(swap_bytes) {
            return Ok(());
        }
        let have = format_bytes(target_bytes);
        let need = format_bytes(MIN_DUALBOOT_ROOT_BYTES);
        Err(if swap_bytes > 0 {
            let swap = format_bytes(swap_bytes);
            if self.german {
                format!("Ziel zu klein ({have}): Der Ruhezustand braucht {swap} Swap-Datei zusätzlich zu {need} fürs System.")
            } else {
                format!("Target too small ({have}): hibernation needs a {swap} swap file on top of {need} for the system.")
            }
        } else if self.german {
            format!("Das Ziel ({have}) ist zu klein: VEXEL OS braucht mindestens {need}.")
        } else {
            format!("The target ({have}) is too small: VEXEL OS needs at least {need}.")
        })
    }

    pub fn focus_field(&mut self, target: Option<ActiveField>) {
        if target.is_some() {
            // One focus at a time: typing goes to the field, not to a button.
            self.kbd_focus = None;
        }
        self.active_field = target;
        self.dropdown_filter.focused = target == Some(ActiveField::DropdownFilter);
        self.kb_test_input.focused = target == Some(ActiveField::KbTest);
        self.wifi_pass_input.focused = target == Some(ActiveField::WifiPass);
        self.luks_pass_input.focused = target == Some(ActiveField::LuksPass);
        self.luks_confirm_input.focused = target == Some(ActiveField::LuksConfirm);
        self.dual_confirm_input.focused = target == Some(ActiveField::DualConfirm);
        self.hostname_input.focused = target == Some(ActiveField::Hostname);
        self.username_input.focused = target == Some(ActiveField::Username);
        self.fullname_input.focused = target == Some(ActiveField::FullName);
        self.user_pass_input.focused = target == Some(ActiveField::UserPass);
        self.user_pass_confirm_input.focused = target == Some(ActiveField::UserPassConfirm);
    }

    pub fn active_input_mut(&mut self) -> Option<&mut TextInput> {
        match self.active_field? {
            ActiveField::DropdownFilter => Some(&mut self.dropdown_filter),
            ActiveField::KbTest => Some(&mut self.kb_test_input),
            ActiveField::WifiPass => Some(&mut self.wifi_pass_input),
            ActiveField::LuksPass => Some(&mut self.luks_pass_input),
            ActiveField::LuksConfirm => Some(&mut self.luks_confirm_input),
            ActiveField::DualConfirm => Some(&mut self.dual_confirm_input),
            ActiveField::Hostname => Some(&mut self.hostname_input),
            ActiveField::Username => Some(&mut self.username_input),
            ActiveField::FullName => Some(&mut self.fullname_input),
            ActiveField::UserPass => Some(&mut self.user_pass_input),
            ActiveField::UserPassConfirm => Some(&mut self.user_pass_confirm_input),
        }
    }

    pub fn open_dropdown_menu(&mut self, kind: DropdownKind) {
        if self.open_dropdown == Some(kind) {
            self.close_dropdown();
            return;
        }
        self.open_dropdown = Some(kind);
        self.dropdown_filter.set_text("");
        self.dropdown_scroll = 0;
        self.dropdown_highlight = 0;
        self.focus_field(Some(ActiveField::DropdownFilter));
    }

    pub fn close_dropdown(&mut self) {
        self.open_dropdown = None;
        self.dropdown_filter.set_text("");
        self.dropdown_scroll = 0;
        self.dropdown_highlight = 0;
        if self.active_field == Some(ActiveField::DropdownFilter) {
            self.focus_field(None);
        }
    }

    pub fn filtered_dropdown_items(&self, kind: DropdownKind) -> Vec<(usize, String)> {
        let q = self.dropdown_filter.text().trim().to_ascii_lowercase();
        match kind {
            DropdownKind::Locale => LOCALE_OPTIONS
                .iter()
                .enumerate()
                .filter(|(_, (code, label, _))| {
                    q.is_empty()
                        || label.to_ascii_lowercase().contains(&q)
                        || code.to_ascii_lowercase().contains(&q)
                })
                .map(|(i, (code, label, _))| (i, format!("{label}  ({code})")))
                .collect(),
            DropdownKind::Timezone => self
                .timezones
                .iter()
                .enumerate()
                .filter(|(_, tz)| q.is_empty() || tz.to_ascii_lowercase().contains(&q))
                .map(|(i, tz)| (i, tz.clone()))
                .collect(),
            DropdownKind::Keyboard => KB_PRESETS
                .iter()
                .enumerate()
                .filter(|(_, (label, layout, variant))| {
                    q.is_empty()
                        || label.to_ascii_lowercase().contains(&q)
                        || layout.to_ascii_lowercase().contains(&q)
                        || variant.to_ascii_lowercase().contains(&q)
                })
                .map(|(i, (label, _, _))| (i, (*label).to_string()))
                .collect(),
        }
    }

    pub fn current_locale_label(&self) -> String {
        LOCALE_OPTIONS
            .iter()
            .find(|(code, _, _)| *code == self.plan.locale)
            .map(|(_, label, _)| (*label).to_string())
            .unwrap_or_else(|| self.plan.locale.clone())
    }

    pub fn current_kb_label(&self) -> &'static str {
        KB_PRESETS
            .get(self.selected_kb_preset)
            .map(|(lbl, _, _)| *lbl)
            .unwrap_or("US AltGr-Intl + DE")
    }

    /// What the keyboard currently acts on: a control or a text field.
    pub fn keyboard_target(&self) -> Option<HitAction> {
        self.kbd_focus
            .or(self.active_field.map(HitAction::FocusField))
    }

    pub fn set_keyboard_target(&mut self, action: HitAction) {
        match action {
            HitAction::FocusField(field) => self.focus_field(Some(field)),
            other => {
                self.focus_field(None);
                self.kbd_focus = Some(other);
            }
        }
    }

    /// The member of a list or radio group that Tab lands on: what is selected
    /// there, so the arrows start from the current choice.
    fn group_current(&self, group: FocusGroup) -> Option<HitAction> {
        Some(match group {
            FocusGroup::Steps => HitAction::SelectStep(self.step),
            FocusGroup::Themes => {
                HitAction::SetTheme(THEME_PRESETS.iter().position(|t| t.id == self.plan.theme)?)
            }
            FocusGroup::PartMode if self.is_dual_boot() => HitAction::SetPartModeDualBoot,
            FocusGroup::PartMode => HitAction::SetPartModeErase,
            FocusGroup::Disks => HitAction::SelectDisk(self.selected_disk_idx?),
            FocusGroup::Esp => HitAction::SelectEspPart(
                self.esp_choices()
                    .iter()
                    .position(|c| Some(&c.part.path) == self.selected_esp_path.as_ref())?,
            ),
            FocusGroup::Root => HitAction::SelectRootPart(
                self.root_choices()
                    .iter()
                    .position(|c| Some(&c.part.path) == self.selected_root_path.as_ref())?,
            ),
            FocusGroup::Fs => match self.plan.filesystem {
                FilesystemChoice::Btrfs => HitAction::SetFsBtrfs,
                FilesystemChoice::Ext4 => HitAction::SetFsExt4,
            },
            FocusGroup::Gpu => HitAction::SetGpu(self.plan.gpu),
            FocusGroup::Welcome => HitAction::WelcomeInstall,
            FocusGroup::Wifi | FocusGroup::Apps => return None,
        })
    }

    /// Tab / Shift+Tab: to the next or previous stop of the frame's focus order,
    /// wrapping around. `hits` is what the last frame drew.
    pub fn move_focus(&mut self, hits: &[(UiRect, HitAction)], reverse: bool) {
        let stops = focus_stops(hits);
        if stops.is_empty() {
            return;
        }
        let current = self
            .keyboard_target()
            .and_then(|t| stops.iter().position(|stop| stop.contains(&t)));
        let n = stops.len();
        let next = match (current, reverse) {
            (Some(i), false) => (i + 1) % n,
            (Some(i), true) => (i + n - 1) % n,
            (None, false) => 0,
            (None, true) => n - 1,
        };
        let stop = &stops[next];
        let target = focus_group(stop[0])
            .and_then(|g| self.group_current(g))
            .filter(|current| stop.contains(current))
            .unwrap_or(stop[0]);
        self.set_keyboard_target(target);
    }

    /// Arrow keys: to the neighbour inside the focused list or radio group.
    /// `false` when the focus is not in one (the key then means something else).
    pub fn move_focus_in_group(&mut self, hits: &[(UiRect, HitAction)], forward: bool) -> bool {
        let Some(focus) = self.kbd_focus else {
            return false;
        };
        let Some(group) = focus_group(focus) else {
            return false;
        };
        // The app list scrolls: its neighbours are not all on screen.
        if let HitAction::ToggleExtraApp(idx) = focus {
            let selectable = |i: &usize| !OPTIONAL_APPS[*i].is_included_in_plan(&self.plan);
            let next = if forward {
                (idx + 1..OPTIONAL_APPS.len()).find(selectable)
            } else {
                (0..idx).rev().find(selectable)
            };
            if let Some(next) = next {
                self.kbd_focus = Some(HitAction::ToggleExtraApp(next));
                let rows = self.app_list_visible_rows.max(1);
                if next < self.app_list_scroll {
                    self.app_list_scroll = next;
                } else if next >= self.app_list_scroll + rows {
                    self.app_list_scroll = next + 1 - rows;
                }
            }
            return true;
        }
        // Likewise disks, partitions and Wi-Fi networks, when there are more than fit.
        let next = match focus {
            HitAction::SelectDisk(idx) => {
                let disks = &self.probe.disks;
                let selectable = |i: &usize| !disks[*i].is_boot_medium;
                Some(if forward {
                    (idx + 1..disks.len()).find(selectable)
                } else {
                    (0..idx.min(disks.len())).rev().find(selectable)
                })
                .map(|next| next.map(HitAction::SelectDisk))
            }
            HitAction::SelectWifi(idx)
            | HitAction::SelectEspPart(idx)
            | HitAction::SelectRootPart(idx) => {
                // Both partition lists put every selectable entry first.
                let usable = |choices: Vec<PartChoice<'_>>| {
                    choices.iter().take_while(|c| c.blocker.is_none()).count()
                };
                let (count, action): (usize, fn(usize) -> HitAction) = match focus {
                    HitAction::SelectEspPart(_) => {
                        (usable(self.esp_choices()), HitAction::SelectEspPart)
                    }
                    HitAction::SelectRootPart(_) => {
                        (usable(self.root_choices()), HitAction::SelectRootPart)
                    }
                    _ => (self.probe.wifi_networks.len(), HitAction::SelectWifi),
                };
                let next = if forward {
                    Some(idx + 1)
                } else {
                    idx.checked_sub(1)
                };
                Some(next.filter(|next| *next < count).map(action))
            }
            _ => None,
        };
        if let Some(next) = next {
            if let Some(next) = next {
                self.kbd_focus = Some(next);
                self.scroll_into_view(next);
            }
            return true;
        }
        let members: Vec<HitAction> = focus_stops(hits)
            .into_iter()
            .find(|stop| focus_group(stop[0]) == Some(group))
            .unwrap_or_default();
        if let Some(pos) = members.iter().position(|a| *a == focus) {
            let next = if forward {
                (pos + 1).min(members.len() - 1)
            } else {
                pos.saturating_sub(1)
            };
            self.kbd_focus = Some(members[next]);
        }
        true
    }

    fn scroll_into_view(&mut self, item: HitAction) {
        let into_view = |first: usize, rows: usize, idx: usize| {
            if idx < first {
                idx
            } else {
                first.max((idx + 1).saturating_sub(rows.max(1)))
            }
        };
        match item {
            HitAction::SelectDisk(idx) => {
                let (first, rows) = self.disk_window;
                self.disk_scroll = Some(into_view(first, rows, idx));
            }
            HitAction::SelectWifi(idx) => {
                self.wifi_scroll = into_view(self.wifi_scroll, WIFI_CHIPS, idx);
            }
            HitAction::SelectEspPart(idx) => {
                self.esp_scroll = into_view(self.esp_scroll, self.partition_rows, idx);
            }
            HitAction::SelectRootPart(idx) => {
                self.root_scroll = into_view(self.root_scroll, self.partition_rows, idx);
            }
            _ => {}
        }
    }

    /// Scrolls the disk list by `rows`; the next frame keeps it inside the list.
    pub fn scroll_disks(&mut self, rows: i32, x: f32) {
        if self.is_dual_boot() {
            let (total, first) = if x < self.root_column_x {
                (self.esp_choices().len(), &mut self.esp_scroll)
            } else {
                (self.root_choices().len(), &mut self.root_scroll)
            };
            *first = first
                .saturating_add_signed(rows as isize)
                .min(total.saturating_sub(self.partition_rows));
            return;
        }
        let first = self.disk_window.0.saturating_add_signed(rows as isize);
        let last = self.probe.disks.len().saturating_sub(self.disk_window.1);
        self.disk_scroll = Some(first.min(last));
    }

    /// The "more" buttons: the next part of the list, and after the last the first again.
    pub fn show_more(&mut self, action: HitAction) {
        let next_part = |first: usize, rows: usize, total: usize| {
            if first + rows >= total {
                0
            } else {
                (first + rows).min(total - rows)
            }
        };
        match action {
            HitAction::MoreDisks => {
                let (first, rows) = self.disk_window;
                self.disk_scroll = Some(next_part(first, rows, self.probe.disks.len()));
            }
            HitAction::MoreWifi => {
                let total = self.probe.wifi_networks.len();
                self.wifi_scroll = next_part(self.wifi_scroll, WIFI_CHIPS, total);
            }
            HitAction::MoreEsp => {
                self.esp_scroll = next_part(
                    self.esp_scroll,
                    self.partition_rows,
                    self.esp_choices().len(),
                );
            }
            HitAction::MoreRoot => {
                self.root_scroll = next_part(
                    self.root_scroll,
                    self.partition_rows,
                    self.root_choices().len(),
                );
            }
            _ => {}
        }
    }

    pub fn installable_partitions(&self) -> Vec<&PartitionInfo> {
        installable_partitions(&self.probe)
    }

    pub fn is_dual_boot(&self) -> bool {
        matches!(
            self.plan.partition_mode,
            PartitionMode::ExistingPartitions { .. }
        )
    }

    /// ESP column: every FAT partition, usable ones first. Hit indices refer to this order.
    pub fn esp_choices(&self) -> Vec<PartChoice<'_>> {
        let mut v: Vec<PartChoice<'_>> = self
            .installable_partitions()
            .into_iter()
            .filter(|p| {
                matches!(
                    p.fstype.as_deref().map(str::to_ascii_lowercase).as_deref(),
                    Some("vfat" | "fat" | "fat16" | "fat32" | "msdos")
                ) && !p.is_mapper
            })
            .map(|part| PartChoice {
                part,
                blocker: esp_partition_blocker(part),
            })
            .collect();
        v.sort_by_key(|c| c.blocker.is_some());
        v
    }

    /// Root column: every real partition except FAT ones, usable ones first.
    pub fn root_choices(&self) -> Vec<PartChoice<'_>> {
        let esp = self.selected_esp_path.as_deref();
        let mut v: Vec<PartChoice<'_>> = self
            .installable_partitions()
            .into_iter()
            .filter(|p| !p.is_mapper && Some(p.path.as_str()) != esp)
            .map(|part| PartChoice {
                part,
                blocker: root_partition_blocker(part),
            })
            .filter(|c| c.blocker != Some(PartitionBlocker::FatData))
            .collect();
        v.sort_by_key(|c| c.blocker.is_some());
        v
    }

    pub fn select_esp_choice(&mut self, idx: usize) {
        let path = self
            .esp_choices()
            .get(idx)
            .filter(|c| c.blocker.is_none())
            .map(|c| c.part.path.clone());
        if let Some(path) = path {
            if self.selected_root_path.as_deref() == Some(path.as_str()) {
                self.selected_root_path = None;
                self.dual_confirm_input.clear();
            }
            self.selected_esp_path = Some(path);
            self.sync_dual_boot_partitions();
        }
    }

    pub fn select_root_choice(&mut self, idx: usize) {
        let path = self
            .root_choices()
            .get(idx)
            .filter(|c| c.blocker.is_none())
            .map(|c| c.part.path.clone());
        if let Some(path) = path {
            if self.selected_root_path.as_deref() != Some(path.as_str()) {
                self.dual_confirm_input.clear();
            }
            self.selected_root_path = Some(path);
            self.sync_dual_boot_partitions();
            self.focus_field(Some(ActiveField::DualConfirm));
        }
    }

    /// Drop selections that no longer exist or are no longer safe (e.g. after a rescan).
    pub fn revalidate_dual_boot_selection(&mut self) {
        let esp_ok = self.selected_esp_path.as_deref().is_some_and(|path| {
            self.installable_partitions()
                .into_iter()
                .any(|p| p.path == path && esp_partition_blocker(p).is_none())
        });
        if !esp_ok {
            self.selected_esp_path = single_usable_esp(&self.probe);
        }
        let root_ok = self.selected_root_path.as_deref().is_some_and(|path| {
            Some(path) != self.selected_esp_path.as_deref()
                && self
                    .installable_partitions()
                    .into_iter()
                    .any(|p| p.path == path && root_partition_blocker(p).is_none())
        });
        if !root_ok {
            self.selected_root_path = None;
            self.dual_confirm_input.clear();
        }
        if self.is_dual_boot() {
            self.sync_dual_boot_partitions();
        }
    }

    pub fn selected_root_partition(&self) -> Option<&PartitionInfo> {
        let path = self.selected_root_path.as_deref()?;
        self.installable_partitions()
            .into_iter()
            .find(|p| p.path == path)
    }

    pub fn sync_dual_boot_partitions(&mut self) {
        let identity =
            |path: &Option<String>| PartitionIdentity::find(&self.probe.disks, path.as_deref()?);
        self.plan.esp_identity = identity(&self.selected_esp_path);
        self.plan.root_identity = identity(&self.selected_root_path);
        if self.plan.esp_identity != self.plan.replace_nixos_on_esp {
            self.plan.replace_nixos_on_esp = None;
        }
        self.plan.partition_mode = PartitionMode::ExistingPartitions {
            esp_partition: self.selected_esp_path.clone().unwrap_or_default(),
            root_partition: self.selected_root_path.clone().unwrap_or_default(),
        };
    }

    fn validate_disk_selection(&self) -> Result<(), String> {
        if let PartitionMode::ExistingPartitions {
            esp_partition,
            root_partition,
        } = &self.plan.partition_mode
        {
            if esp_partition.is_empty() || root_partition.is_empty() {
                return Err(if self.german {
                    "Bitte eine EFI-Partition (ESP) und eine Ziel-Root-Partition auswählen.".into()
                } else {
                    "Please select both an EFI System Partition (ESP) and a target root partition."
                        .into()
                });
            }
            if esp_partition == root_partition {
                return Err(if self.german {
                    "ESP- und Root-Partition müssen unterschiedlich sein.".into()
                } else {
                    "ESP and root partition must be different.".into()
                });
            }
            validate_device_path(esp_partition)?;
            validate_device_path(root_partition)?;
            let parts = self.installable_partitions();
            let esp = parts.iter().find(|p| &p.path == esp_partition);
            let root = parts.iter().find(|p| &p.path == root_partition);
            let (Some(esp), Some(root)) = (esp, root) else {
                return Err(if self.german {
                    "Die gewählte Partition ist nicht mehr vorhanden — bitte neu scannen.".into()
                } else {
                    "The selected partition no longer exists — please rescan.".into()
                });
            };
            if let Some(b) = esp_partition_blocker(esp) {
                return Err(format!("{}: {}", esp.path, b.label(self.german)));
            }
            if let Some(b) = root_partition_blocker(root) {
                return Err(format!("{}: {}", root.path, b.label(self.german)));
            }
            self.validate_target_size(root.size_bytes)?;
            if !dual_confirm_matches(self.dual_confirm_input.text(), root) {
                return Err(if self.german {
                    format!(
                        "Zur Bestätigung „{}“ eintippen — diese Partition wird vollständig gelöscht.",
                        root.name
                    )
                } else {
                    format!(
                        "Type \"{}\" to confirm — this partition will be completely erased.",
                        root.name
                    )
                });
            }
            return Ok(());
        }
        let Some(idx) = self.selected_disk_idx else {
            return Err(if self.german {
                "Bitte ein Ziel-Laufwerk auswählen.".into()
            } else {
                "Please select a target disk.".into()
            });
        };
        let Some(d) = self.probe.disks.get(idx) else {
            return Err(if self.german {
                "Das gewählte Laufwerk ist nicht mehr verfügbar — bitte neu scannen.".into()
            } else {
                "The selected disk is no longer available — please rescan.".into()
            });
        };
        if d.is_boot_medium {
            return Err(if self.german {
                "Das Boot-Medium kann nicht überschrieben werden.".into()
            } else {
                "Cannot install onto the active boot medium.".into()
            });
        }
        validate_device_path(&d.path)?;
        self.validate_target_size(d.size_bytes)?;
        if self.plan.encrypt_luks {
            validate_password_pair(
                self.luks_pass_input.text(),
                self.luks_confirm_input.text(),
                self.german,
            )?;
            // Elsewhere the session's layouts are not the installer's to change; the note
            // at the fields has to do.
            let session_follows = self.probe.is_live_medium
                && matches!(
                    self.kb_session,
                    KbSessionState::Untouched | KbSessionState::Applied
                );
            if let Some(mismatch) = self.luks_layout_mismatch().filter(|_| session_follows) {
                return Err(mismatch);
            }
        }
        Ok(())
    }

    pub fn validate_current_step(&mut self) -> Result<(), String> {
        self.sync_inputs_to_plan();
        match self.step {
            WizardStep::Disk => self.validate_disk_selection(),
            WizardStep::User => self.validate_user_step(),
            _ => Ok(()),
        }
    }

    /// Full pre-flight validation run before launching a destructive installation
    /// (users can jump directly to Summary via the sidebar step list).
    pub fn validate_all_before_install(&mut self) -> Result<(), String> {
        self.sync_inputs_to_plan();
        if !self.probe.is_uefi {
            return Err(if self.german {
                "UEFI-Bootmodus erforderlich (Legacy-BIOS wird nicht unterstützt).".into()
            } else {
                "UEFI boot mode is required (Legacy BIOS is not supported).".into()
            });
        }
        self.validate_disk_selection()?;
        self.validate_user_step()?;
        if self.plan.offline_mode && !self.probe.offline_ready {
            return Err(if self.german {
                "Offline-Daten fehlen. Im Systemcheck den Offline-Modus ausschalten oder das vollständige Offline-ISO verwenden.".into()
            } else {
                "Offline files are missing. Turn off offline mode in System Check or use the full offline ISO.".into()
            });
        }
        if !self.plan.offline_mode && self.probe.network != NetworkState::Online {
            return Err(vexel_i18n::t(match self.probe.network {
                NetworkState::Checking => "install.net.still_checking",
                _ if self.probe.offline_ready => "install.net.needed_or_offline",
                _ => "install.net.needed",
            }));
        }
        if self.offline_needs_internet() {
            return Err(if self.german {
                "Offline nicht möglich: Zusatzprofile, Einzelpakete und der NVIDIA-Treiber brauchen Internet. Bitte abwählen oder Netzwerk verbinden.".into()
            } else {
                "Not possible offline: extra profiles, individual packages and the NVIDIA driver need internet. Deselect them or connect to a network.".into()
            });
        }
        Ok(())
    }

    fn validate_user_step(&self) -> Result<(), String> {
        validate_hostname(&self.plan.host_name, self.german)?;
        validate_username(&self.plan.username, self.german)?;
        validate_full_name(&self.plan.full_name, self.german)?;
        validate_password_pair(
            self.user_pass_input.text(),
            self.user_pass_confirm_input.text(),
            self.german,
        )
    }

    /// Only the Base Desktop closure is on the offline medium: anything beyond it has
    /// to be downloaded, and without a network `nixos-install` would fail after the
    /// target has already been erased.
    pub fn offline_needs_internet(&self) -> bool {
        self.plan.offline_mode
            && (self.plan.profile_dev
                || self.plan.profile_gaming
                || self.plan.gpu == GpuVendor::Nvidia
                || self.plan.extra_packages.iter().any(|attr| {
                    !OPTIONAL_APPS
                        .iter()
                        .find(|a| a.attr == attr.as_str())
                        .is_some_and(|a| a.is_included_in_plan(&self.plan))
                }))
    }

    pub fn preview_text(&self) -> String {
        let mut preview_plan = self.plan.clone();
        if preview_plan.password_hash.is_empty() {
            preview_plan.password_hash = "$y$j9T$<hashed-on-install>".into();
        }
        match generate_config(&preview_plan) {
            Ok(gen) => gen.combined_preview(),
            Err(err) => format!("# Validation error: {err}"),
        }
    }
}

/// Lists and radio groups: one Tab stop each, the arrow keys move inside.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FocusGroup {
    Welcome,
    Steps,
    Themes,
    Wifi,
    PartMode,
    Disks,
    Esp,
    Root,
    Fs,
    Gpu,
    Apps,
}

fn focus_group(action: HitAction) -> Option<FocusGroup> {
    Some(match action {
        HitAction::WelcomeTry | HitAction::WelcomeInstall => FocusGroup::Welcome,
        HitAction::SelectStep(_) => FocusGroup::Steps,
        HitAction::SetTheme(_) => FocusGroup::Themes,
        HitAction::SelectWifi(_) => FocusGroup::Wifi,
        HitAction::SetPartModeErase | HitAction::SetPartModeDualBoot => FocusGroup::PartMode,
        HitAction::SelectDisk(_) => FocusGroup::Disks,
        HitAction::SelectEspPart(_) => FocusGroup::Esp,
        HitAction::SelectRootPart(_) => FocusGroup::Root,
        HitAction::SetFsBtrfs | HitAction::SetFsExt4 => FocusGroup::Fs,
        HitAction::SetGpu(_) => FocusGroup::Gpu,
        HitAction::ToggleExtraApp(_) => FocusGroup::Apps,
        _ => return None,
    })
}

/// The keyboard's way through a frame: every control once, in the order Tab
/// visits them. The page comes first (top to bottom, then the footer's buttons),
/// the step list and the quit button after it. A list or radio group is a single
/// stop holding all its members. The open dropdown and a dialog have their own
/// keys and are not part of it.
pub fn focus_stops(hits: &[(UiRect, HitAction)]) -> Vec<Vec<HitAction>> {
    let rank = |action: HitAction| match action {
        HitAction::SelectStep(_) => 1,
        HitAction::QuitInstaller => 2,
        _ => 0,
    };
    let mut ordered: Vec<HitAction> = hits
        .iter()
        .map(|&(_, action)| action)
        .filter(|action| {
            !matches!(
                action,
                HitAction::CloseDropdown
                    | HitAction::SelectDropdownItem(..)
                    | HitAction::FocusField(ActiveField::DropdownFilter)
                    | HitAction::DialogBackdrop
                    | HitAction::DialogConfirm
                    | HitAction::DialogDismiss
            )
        })
        .collect();
    ordered.sort_by_key(|&action| rank(action));

    let mut stops: Vec<Vec<HitAction>> = Vec::new();
    for action in ordered {
        if stops.iter().any(|stop| stop.contains(&action)) {
            continue;
        }
        let group = focus_group(action);
        match stops
            .iter_mut()
            .find(|stop| group.is_some() && focus_group(stop[0]) == group)
        {
            Some(stop) => stop.push(action),
            None => stops.push(vec![action]),
        }
    }
    stops
}

/// The two description lines on a card of the welcome page. Broken by hand: on one line the
/// text is wider than the card and lost both ends.
fn draw_card_lines(
    canvas: &mut Canvas,
    text_engine: &mut TextEngine,
    card: UiRect,
    lines: [&str; 2],
    scale: f32,
    style: TextStyle<'_>,
) {
    let line_h = 20.0 * scale;
    for (i, line) in lines.into_iter().enumerate() {
        text_engine.draw_text(
            canvas,
            line,
            (card.x + 18.0 * scale) as i32,
            (card.y + 84.0 * scale + i as f32 * line_h) as i32,
            (card.w - 36.0 * scale) as i32,
            line_h as i32,
            style,
        );
    }
}

/// The ring around the control the keyboard acts on. Text fields mark their
/// focus themselves (accent border and caret).
fn draw_keyboard_focus(
    canvas: &mut Canvas,
    hits: &[(UiRect, HitAction)],
    state: &WizardState,
    scale: f32,
    color: Color,
) {
    let Some(focus) = state.kbd_focus else {
        return;
    };
    if let Some(&(rect, _)) = hits.iter().find(|(_, action)| *action == focus) {
        draw_focus_ring(canvas, rect, scale, color);
    }
}

pub struct RenderedFrame {
    pub hits: Vec<(UiRect, HitAction)>,
}

pub fn render_installer(
    canvas: &mut Canvas,
    text_engine: &mut TextEngine,
    theme: &Theme,
    state: &mut WizardState,
    hovered: Option<HitAction>,
    scale: f32,
) -> RenderedFrame {
    let w = canvas.width() as f32;
    let h = canvas.height() as f32;
    // Scale down the whole page, including the footer, on small work areas.
    let scale = scale
        .min(w / BASE_LAYOUT.0 as f32)
        .min(h / BASE_LAYOUT.1 as f32);
    let de = state.german;

    let c_bg = Color::from_hex_or(&theme.colors.bg, Color::rgba(20, 23, 31, 255));
    let c_surface = Color::from_hex_or(&theme.colors.surface, Color::rgba(26, 30, 40, 255));
    let c_surface_alt = Color::from_hex_or(&theme.colors.titlebar, Color::rgba(32, 37, 49, 255));
    let c_border = Color::from_hex_or(&theme.colors.border, Color::rgba(46, 52, 68, 255));
    let c_accent = Color::from_hex_or(&theme.colors.accent, Color::rgba(76, 139, 245, 255));
    let c_accent_txt = Color::from_hex_or(&theme.colors.accent_text, Color::WHITE);
    let c_text = Color::from_hex_or(&theme.colors.text_primary, Color::rgba(232, 236, 244, 255));
    let c_text_sec = Color::from_hex_or(
        &theme.colors.text_secondary,
        Color::rgba(164, 174, 194, 255),
    );
    let c_muted = Color::from_hex_or(&theme.colors.text_muted, Color::rgba(130, 140, 162, 255));
    let c_ok = Color::from_hex_or(&theme.colors.ok, Color::rgba(63, 207, 142, 255));
    let c_warn = Color::from_hex_or(&theme.colors.warn, Color::rgba(229, 160, 67, 255));
    let c_err = Color::from_hex_or(&theme.colors.err, Color::rgba(229, 91, 105, 255));

    let ui_font = Some(theme.typography.ui_font.as_str());
    let mono_font = Some(theme.typography.mono_font.as_str());
    let mut hits: Vec<(UiRect, HitAction)> = Vec::new();

    canvas.clear(c_bg);
    canvas.fill_rect_fast(0, 0, w as i32, (3.0 * scale) as i32, c_accent);

    // Optional Live-ISO Welcome Dialog
    if state.step == WizardStep::Welcome {
        if let Some(wp) = render_theme_wallpaper(
            ((w / 2.0) as u32).max(160),
            ((h / 2.0) as u32).max(100),
            &theme.meta.id,
            c_bg,
            c_accent,
            0.70,
        ) {
            canvas.draw_rgba_scaled(
                wp.as_rgba_bytes(),
                wp.width(),
                wp.height(),
                0,
                0,
                w as i32,
                h as i32,
            );
            canvas.fill_rect_fast(0, 0, w as i32, h as i32, Color::rgba(10, 13, 19, 150));
        }

        let card_w = (680.0 * scale).min(w - 48.0 * scale);
        let card_h = (390.0 * scale).min(h - 48.0 * scale);
        let cx = (w - card_w) * 0.5;
        let cy = (h - card_h) * 0.5;
        canvas.fill_rounded_rect(cx, cy, card_w, card_h, 10.0 * scale, c_bg.with_alpha(248));
        canvas.stroke_rounded_rect(cx, cy, card_w, card_h, 10.0 * scale, 1.0 * scale, c_border);

        text_engine.draw_text(
            canvas,
            if de {
                "Willkommen bei VEXEL OS"
            } else {
                "Welcome to VEXEL OS"
            },
            cx as i32,
            (cy + 34.0 * scale) as i32,
            card_w as i32,
            (40.0 * scale) as i32,
            TextStyle {
                font_family: ui_font,
                size: 28.0 * scale,
                bold: true,
                color: c_text,
                align: TextAlign::Center,
                ..Default::default()
            },
        );
        text_engine.draw_text(
            canvas,
            if de {
                "100 % echtes NixOS — leichtgewichtig, deklarativ und sofort startklar."
            } else {
                "100% authentic NixOS — lightweight, declarative, and ready out of the box."
            },
            (cx + 28.0 * scale) as i32,
            (cy + 82.0 * scale) as i32,
            (card_w - 56.0 * scale) as i32,
            (28.0 * scale) as i32,
            TextStyle {
                font_family: ui_font,
                size: 14.0 * scale,
                color: c_text_sec,
                align: TextAlign::Center,
                ..Default::default()
            },
        );

        let btn_gap = 20.0 * scale;
        let btn_w = (card_w - 72.0 * scale - btn_gap) * 0.5;
        let btn_h = 160.0 * scale;
        let by = cy + 148.0 * scale;
        let try_r = UiRect::new(cx + 36.0 * scale, by, btn_w, btn_h);
        let inst_r = UiRect::new(try_r.x + btn_w + btn_gap, by, btn_w, btn_h);

        // Try card (Design B flat outline card)
        let try_bg = if hovered == Some(HitAction::WelcomeTry) {
            c_surface.with_alpha(150)
        } else {
            Color::rgba(0, 0, 0, 0)
        };
        if try_bg.a > 0 {
            canvas.fill_rounded_rect(try_r.x, try_r.y, try_r.w, try_r.h, 6.0 * scale, try_bg);
        }
        canvas.stroke_rounded_rect(
            try_r.x,
            try_r.y,
            try_r.w,
            try_r.h,
            6.0 * scale,
            1.0 * scale,
            if hovered == Some(HitAction::WelcomeTry) {
                c_muted
            } else {
                c_border
            },
        );
        text_engine.draw_text(
            canvas,
            if de {
                "VEXEL OS ausprobieren"
            } else {
                "Try VEXEL OS"
            },
            (try_r.x + 14.0 * scale) as i32,
            (try_r.y + 42.0 * scale) as i32,
            (try_r.w - 28.0 * scale) as i32,
            (28.0 * scale) as i32,
            TextStyle {
                font_family: ui_font,
                size: 17.0 * scale,
                bold: true,
                color: c_text,
                align: TextAlign::Center,
                ..Default::default()
            },
        );
        draw_card_lines(
            canvas,
            text_engine,
            try_r,
            if de {
                [
                    "Live-Desktop testen, ohne deine",
                    "Festplatten zu verändern.",
                ]
            } else {
                ["Explore the live desktop without", "modifying any drives."]
            },
            scale,
            TextStyle {
                font_family: ui_font,
                size: 12.5 * scale,
                color: c_text_sec,
                align: TextAlign::Center,
                ..Default::default()
            },
        );
        hits.push((try_r, HitAction::WelcomeTry));

        // Install card (Design B accent primary card)
        let inst_bg = if hovered == Some(HitAction::WelcomeInstall) {
            c_accent
        } else {
            c_accent.with_alpha(230)
        };
        canvas.fill_rounded_rect(inst_r.x, inst_r.y, inst_r.w, inst_r.h, 6.0 * scale, inst_bg);
        text_engine.draw_text(
            canvas,
            if de {
                "VEXEL OS installieren"
            } else {
                "Install VEXEL OS"
            },
            (inst_r.x + 14.0 * scale) as i32,
            (inst_r.y + 42.0 * scale) as i32,
            (inst_r.w - 28.0 * scale) as i32,
            (28.0 * scale) as i32,
            TextStyle {
                font_family: ui_font,
                size: 17.0 * scale,
                bold: true,
                color: c_accent_txt,
                align: TextAlign::Center,
                ..Default::default()
            },
        );
        draw_card_lines(
            canvas,
            text_engine,
            inst_r,
            if de {
                [
                    "Geführter 6-Schritt-Assistent",
                    "(Btrfs, LUKS2, offlinefähig).",
                ]
            } else {
                ["Guided 6-step wizard", "(Btrfs, LUKS2, offline capable)."]
            },
            scale,
            TextStyle {
                font_family: ui_font,
                size: 12.5 * scale,
                color: c_accent_txt.with_alpha(230),
                align: TextAlign::Center,
                ..Default::default()
            },
        );
        hits.push((inst_r, HitAction::WelcomeInstall));

        draw_keyboard_focus(canvas, &hits, state, scale, c_text);
        return RenderedFrame { hits };
    }

    // ── Sidebar (left 224px — Design B bg_deep + hairline) ──
    let side_w = (224.0 * scale).min(w * 0.28);
    let foot_h = 60.0 * scale;
    canvas.fill_rect_fast(
        0,
        (3.0 * scale) as i32,
        side_w as i32,
        h as i32,
        c_surface_alt,
    );
    canvas.fill_rect_fast(side_w as i32, 0, 1, h as i32, c_border);

    text_engine.draw_text(
        canvas,
        "VEXEL OS",
        (20.0 * scale) as i32,
        (22.0 * scale) as i32,
        (side_w - 36.0 * scale) as i32,
        (28.0 * scale) as i32,
        TextStyle {
            font_family: ui_font,
            size: 18.0 * scale,
            bold: true,
            color: c_text,
            align: TextAlign::Left,
            ..Default::default()
        },
    );
    text_engine.draw_text(
        canvas,
        if de {
            "System-Installer"
        } else {
            "System Installer"
        },
        (20.0 * scale) as i32,
        (48.0 * scale) as i32,
        (side_w - 36.0 * scale) as i32,
        (18.0 * scale) as i32,
        TextStyle {
            font_family: mono_font,
            monospace: true,
            size: 11.0 * scale,
            color: c_muted,
            align: TextAlign::Left,
            ..Default::default()
        },
    );

    let current_step_idx = state.step.index().unwrap_or(0);
    for (i, &step) in WizardStep::ORDERED.iter().enumerate() {
        let sy = 88.0 * scale + i as f32 * 44.0 * scale;
        let rect = UiRect::new(12.0 * scale, sy, side_w - 24.0 * scale, 36.0 * scale);
        let is_active = step == state.step;
        let is_done = i < current_step_idx;
        let is_hover = hovered == Some(HitAction::SelectStep(step));

        if is_active {
            canvas.fill_rounded_rect(
                rect.x,
                rect.y,
                rect.w,
                rect.h,
                5.0 * scale,
                c_accent.with_alpha(30),
            );
            canvas.fill_rounded_rect(
                rect.x,
                rect.y + 6.0 * scale,
                2.5 * scale,
                rect.h - 12.0 * scale,
                1.5 * scale,
                c_accent,
            );
        } else if is_hover && state.can_edit_plan() {
            canvas.fill_rounded_rect(
                rect.x,
                rect.y,
                rect.w,
                rect.h,
                5.0 * scale,
                c_surface.with_alpha(140),
            );
        }

        // Minimalist Design B step indicator
        let b_d = 20.0 * scale;
        let bx = rect.x + 10.0 * scale;
        let by = rect.y + (rect.h - b_d) * 0.5;
        let badge_bg = if is_active {
            c_accent
        } else if is_done {
            c_ok.with_alpha(36)
        } else {
            Color::rgba(0, 0, 0, 0)
        };
        if badge_bg.a > 0 {
            canvas.fill_rounded_rect(bx, by, b_d, b_d, 4.5 * scale, badge_bg);
        }
        canvas.stroke_rounded_rect(
            bx,
            by,
            b_d,
            b_d,
            4.5 * scale,
            1.0 * scale,
            if is_active {
                c_accent
            } else if is_done {
                c_ok
            } else {
                c_border
            },
        );
        let num_txt = if is_done {
            "✓".to_string()
        } else {
            format!("{}", i + 1)
        };
        text_engine.draw_text(
            canvas,
            &num_txt,
            bx as i32,
            by as i32,
            b_d as i32,
            b_d as i32,
            TextStyle {
                font_family: mono_font,
                monospace: true,
                size: 10.5 * scale,
                bold: true,
                color: if is_active {
                    c_accent_txt
                } else if is_done {
                    c_ok
                } else {
                    c_muted
                },
                align: TextAlign::Center,
            },
        );

        text_engine.draw_text_ellipsized(
            canvas,
            step.label(de),
            (bx + b_d + 10.0 * scale) as i32,
            rect.y as i32,
            (rect.w - b_d - 22.0 * scale) as i32,
            rect.h as i32,
            TextStyle {
                font_family: ui_font,
                size: 12.5 * scale,
                bold: is_active,
                color: if is_active { c_text } else { c_text_sec },
                align: TextAlign::Left,
                ..Default::default()
            },
        );

        if state.can_edit_plan() && i <= current_step_idx {
            hits.push((rect, HitAction::SelectStep(step)));
        }
    }

    // Mode pill at bottom-left of sidebar
    {
        let mode_y = h - 42.0 * scale;
        let mode_lbl = if state.plan.offline_mode {
            if de {
                "● Offline-Modus"
            } else {
                "● Offline Mode"
            }
        } else if state.probe.network == NetworkState::Checking {
            if de {
                "● Prüfe Netzwerk…"
            } else {
                "● Checking network…"
            }
        } else if state.probe.network == NetworkState::Online {
            if de {
                "● Online bereit"
            } else {
                "● Online Ready"
            }
        } else if state.probe.network == NetworkState::NoInternet {
            if de {
                "● Kein Internet"
            } else {
                "● No Internet"
            }
        } else if de {
            "● Kein Netzwerk"
        } else {
            "● No Network"
        };
        let mode_col = match state.probe.network {
            _ if state.plan.offline_mode && !state.probe.offline_ready => c_warn,
            _ if state.plan.offline_mode => c_ok,
            NetworkState::Online => c_ok,
            NetworkState::Checking => c_text_sec,
            _ => c_warn,
        };
        text_engine.draw_text(
            canvas,
            mode_lbl,
            (18.0 * scale) as i32,
            mode_y as i32,
            (side_w - 32.0 * scale) as i32,
            (22.0 * scale) as i32,
            TextStyle {
                font_family: mono_font,
                monospace: true,
                size: 11.0 * scale,
                bold: true,
                color: mode_col,
                align: TextAlign::Left,
            },
        );
    }

    // Leaving the installer is always one click away, except while it installs
    // (the footer offers the cancel then) and once it is done (Close).
    if state.can_edit_plan() {
        let quit_r = UiRect::new(
            12.0 * scale,
            h - 86.0 * scale,
            side_w - 24.0 * scale,
            32.0 * scale,
        );
        draw_secondary_btn(
            canvas,
            text_engine,
            quit_r,
            &vexel_i18n::t("install.quit.button"),
            hovered == Some(HitAction::QuitInstaller),
            scale,
            ui_font,
            c_surface_alt,
            c_surface,
            c_border,
            c_text_sec,
        );
        hits.push((quit_r, HitAction::QuitInstaller));
    }

    // ── Main content area ──
    let pad = 26.0 * scale;
    let cx = side_w + pad;
    let cw = (w - side_w - pad * 2.0).max(200.0);
    let cy_top = 24.0 * scale;
    let fy_top = h - foot_h;
    let content_bottom = fy_top - 10.0 * scale;

    let mut dropdown_anchor: Option<(DropdownKind, UiRect)> = None;

    match state.step {
        WizardStep::Welcome => {}
        WizardStep::Region => {
            draw_header(
                canvas,
                text_engine,
                cx,
                cy_top,
                cw,
                scale,
                ui_font,
                c_text,
                c_text_sec,
                if de {
                    "Region, Tastatur & Design"
                } else {
                    "Region, Keyboard & Theme"
                },
                if de {
                    "Sprache, Zeitzone, Tastaturlayout und Catppuccin-Erscheinungsbild wählen."
                } else {
                    "Choose language, time zone, keyboard layout, and Catppuccin theme."
                },
            );

            let mut y = cy_top + 64.0 * scale;

            // Row 1: Language & Timezone dropdown selects side by side
            let col_gap = 14.0 * scale;
            let half_w = (cw - col_gap) * 0.5;
            draw_section_label(
                canvas,
                text_engine,
                cx,
                y,
                half_w,
                scale,
                ui_font,
                c_muted,
                if de {
                    "Sprache & Region"
                } else {
                    "Language & Locale"
                },
            );
            draw_section_label(
                canvas,
                text_engine,
                cx + half_w + col_gap,
                y,
                half_w,
                scale,
                ui_font,
                c_muted,
                if de { "Zeitzone" } else { "Time Zone" },
            );
            y += 20.0 * scale;

            let select_h = 36.0 * scale;
            let loc_r = UiRect::new(cx, y, half_w, select_h);
            let tz_r = UiRect::new(cx + half_w + col_gap, y, half_w, select_h);
            let loc_label = state.current_locale_label();
            draw_select_field(
                canvas,
                text_engine,
                loc_r,
                &loc_label,
                state.open_dropdown == Some(DropdownKind::Locale),
                hovered == Some(HitAction::ToggleDropdown(DropdownKind::Locale)),
                scale,
                ui_font,
                c_surface,
                c_surface_alt,
                c_border,
                c_accent,
                c_text,
                c_muted,
            );
            hits.push((loc_r, HitAction::ToggleDropdown(DropdownKind::Locale)));
            if state.open_dropdown == Some(DropdownKind::Locale) {
                dropdown_anchor = Some((DropdownKind::Locale, loc_r));
            }

            draw_select_field(
                canvas,
                text_engine,
                tz_r,
                &state.plan.time_zone,
                state.open_dropdown == Some(DropdownKind::Timezone),
                hovered == Some(HitAction::ToggleDropdown(DropdownKind::Timezone)),
                scale,
                ui_font,
                c_surface,
                c_surface_alt,
                c_border,
                c_accent,
                c_text,
                c_muted,
            );
            hits.push((tz_r, HitAction::ToggleDropdown(DropdownKind::Timezone)));
            if state.open_dropdown == Some(DropdownKind::Timezone) {
                dropdown_anchor = Some((DropdownKind::Timezone, tz_r));
            }
            y += select_h + 18.0 * scale;

            // Row 2: Keyboard Layout dropdown + Live switch + Test input
            draw_section_label(
                canvas,
                text_engine,
                cx,
                y,
                cw,
                scale,
                ui_font,
                c_muted,
                if de {
                    "Tastaturlayout"
                } else {
                    "Keyboard Layout"
                },
            );
            y += 20.0 * scale;

            let live_btn_w = 148.0 * scale;
            let kb_r = UiRect::new(
                cx,
                y,
                (cw - live_btn_w - 10.0 * scale).max(200.0 * scale),
                select_h,
            );
            draw_select_field(
                canvas,
                text_engine,
                kb_r,
                state.current_kb_label(),
                state.open_dropdown == Some(DropdownKind::Keyboard),
                hovered == Some(HitAction::ToggleDropdown(DropdownKind::Keyboard)),
                scale,
                ui_font,
                c_surface,
                c_surface_alt,
                c_border,
                c_accent,
                c_text,
                c_muted,
            );
            hits.push((kb_r, HitAction::ToggleDropdown(DropdownKind::Keyboard)));
            if state.open_dropdown == Some(DropdownKind::Keyboard) {
                dropdown_anchor = Some((DropdownKind::Keyboard, kb_r));
            }

            let live_r = UiRect::new(kb_r.x + kb_r.w + 10.0 * scale, y, live_btn_w, select_h);
            let live_lbl = format!("Live: {}  ↻", state.live_kb_short);
            draw_secondary_btn(
                canvas,
                text_engine,
                live_r,
                &live_lbl,
                hovered == Some(HitAction::SwitchLiveKbLayout),
                scale,
                mono_font,
                c_surface,
                c_surface_alt,
                c_border,
                c_text,
            );
            hits.push((live_r, HitAction::SwitchLiveKbLayout));
            y += select_h + 10.0 * scale;

            let test_r = UiRect::new(cx, y, cw, 34.0 * scale);
            let test_ph = if de {
                "Tastatur testen (z. B. äöüß @ € / \\)…"
            } else {
                "Type here to test keyboard layout…"
            };
            let _ = state.kb_test_input.render(
                canvas,
                text_engine,
                test_r.x,
                test_r.y,
                test_r.w,
                test_r.h,
                scale,
                theme,
                test_ph,
                13.0 * scale,
                None,
            );
            hits.push((test_r, HitAction::FocusField(ActiveField::KbTest)));

            // Did the session follow the choice? The passwords are typed in it.
            let kb_note = match &state.kb_session {
                KbSessionState::Untouched => None,
                KbSessionState::Applied => Some((vexel_i18n::t("install.kb.applied"), c_ok)),
                KbSessionState::NotLive => Some((
                    vexel_i18n::tf(
                        "install.kb.not_live",
                        &[("active", state.live_kb_short.as_str())],
                    ),
                    c_warn,
                )),
                KbSessionState::Failed(reason) => Some((
                    vexel_i18n::tf(
                        "install.kb.not_applied",
                        &[
                            ("reason", reason.as_str()),
                            ("active", state.live_kb_short.as_str()),
                        ],
                    ),
                    c_warn,
                )),
            };
            if let Some((note, color)) = kb_note {
                text_engine.draw_text_ellipsized(
                    canvas,
                    &note,
                    cx as i32,
                    (test_r.y + test_r.h + 1.0 * scale) as i32,
                    cw as i32,
                    (15.0 * scale) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 10.5 * scale,
                        color,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
            }
            y += 50.0 * scale;

            // Row 3: Catppuccin Mini-Desktop Preview Swatch Cards
            draw_section_label(
                canvas,
                text_engine,
                cx,
                y,
                cw,
                scale,
                ui_font,
                c_muted,
                if de {
                    "Erscheinungsbild (Catppuccin)"
                } else {
                    "Appearance (Catppuccin)"
                },
            );
            y += 22.0 * scale;

            let th_gap = 10.0 * scale;
            let th_w = (cw - th_gap * 3.0) / 4.0;
            let th_h = 106.0 * scale;
            for (i, swatch) in THEME_PRESETS.iter().enumerate() {
                let r = UiRect::new(cx + i as f32 * (th_w + th_gap), y, th_w, th_h);
                let active = state.plan.theme == swatch.id;
                let is_hov = hovered == Some(HitAction::SetTheme(i));
                draw_theme_preview_card(
                    canvas,
                    text_engine,
                    r,
                    swatch,
                    active,
                    is_hov,
                    scale,
                    ui_font,
                    c_surface,
                    c_surface_alt,
                    c_border,
                    c_accent,
                    c_text,
                );
                hits.push((r, HitAction::SetTheme(i)));
            }
        }

        WizardStep::SystemCheck => {
            let rescan_label = &if state.rescanning {
                vexel_i18n::t("install.rescan.running")
            } else if de {
                "↻ Neu prüfen".to_string()
            } else {
                "↻ Re-scan".to_string()
            };
            let (rescan_r, header_bottom) = draw_header_with_action(
                canvas,
                text_engine,
                cx,
                cy_top,
                cw,
                scale,
                ui_font,
                c_text,
                c_text_sec,
                if de { "System-Check" } else { "System Check" },
                if de {
                    "Automatische Prüfung von UEFI, Stromversorgung, Netzwerk und Hardware."
                } else {
                    "Automatic verification of UEFI firmware, power, network, and hardware."
                },
                rescan_label,
            );
            draw_secondary_btn(
                canvas,
                text_engine,
                rescan_r,
                rescan_label,
                !state.rescanning && hovered == Some(HitAction::RescanHardware),
                scale,
                ui_font,
                c_surface,
                c_surface_alt,
                c_border,
                if state.rescanning { c_muted } else { c_text },
            );
            hits.push((rescan_r, HitAction::RescanHardware));

            let mut y = (cy_top + 72.0 * scale).max(header_bottom + 16.0 * scale);
            let checks = [
                (
                    state.probe.is_uefi,
                    "UEFI Firmware",
                    if state.probe.is_uefi {
                        if de {
                            "UEFI-Boot erkannt (systemd-boot + GPT bereit)"
                        } else {
                            "UEFI boot detected (systemd-boot + GPT ready)"
                        }
                        .to_string()
                    } else {
                        if de {
                            "Kein /sys/firmware/efi gefunden — UEFI wird für disko benötigt!"
                        } else {
                            "No /sys/firmware/efi detected — UEFI is required!"
                        }
                        .to_string()
                    },
                ),
                (
                    state.probe.on_ac_power,
                    if de {
                        "Stromversorgung"
                    } else {
                        "Power Supply"
                    },
                    if state.probe.is_laptop {
                        let pct = state
                            .probe
                            .battery_percent
                            .map(|p| format!(" ({p}%)"))
                            .unwrap_or_default();
                        if state.probe.on_ac_power {
                            if de {
                                format!("Laptop am Netzteil angeschlossen{pct}")
                            } else {
                                format!("Laptop plugged into AC power{pct}")
                            }
                        } else {
                            if de {
                                format!("Akkubetrieb{pct} — Netzteil empfohlen")
                            } else {
                                format!("Running on battery{pct} — AC power recommended")
                            }
                        }
                    } else {
                        if de {
                            "Desktop-Netzteil (AC)"
                        } else {
                            "Desktop AC power"
                        }
                        .to_string()
                    },
                ),
                (
                    if state.plan.offline_mode {
                        state.probe.offline_ready
                    } else {
                        state.probe.network == NetworkState::Online
                    },
                    if de {
                        "Netzwerk & Offline-Closure"
                    } else {
                        "Network & Offline Closure"
                    },
                    match (state.probe.network, state.probe.offline_ready) {
                        (NetworkState::Checking, _) => vexel_i18n::t("install.net.checking"),
                        (NetworkState::NoInternet, _) => vexel_i18n::t("install.net.no_internet"),
                        (NetworkState::Online, true) => if de {
                            "Online + Offline-Closure im ISO verfügbar"
                        } else {
                            "Online + Offline ISO closure available"
                        }
                        .into(),
                        (NetworkState::Online, false) => if de {
                            "Online (Pakete werden via Nix-Cache geladen)"
                        } else {
                            "Online (packages fetched via Nix cache)"
                        }
                        .into(),
                        (NetworkState::Offline, true) => if de {
                            "Offline — Base Desktop kann 100 % offline installiert werden!"
                        } else {
                            "Offline — Base Desktop can be installed 100% offline!"
                        }
                        .into(),
                        (NetworkState::Offline, false) => if de {
                            "Offline und kein Offline-ISO-Closure gefunden"
                        } else {
                            "Offline and no offline ISO closure detected"
                        }
                        .into(),
                    },
                ),
                (
                    true,
                    if de {
                        "Hardware-Erkennung"
                    } else {
                        "Detected Hardware"
                    },
                    if state.probe.dmi_model.is_empty() {
                        format!(
                            "{} · {:.0} GiB RAM · GPU: {}",
                            state.probe.cpu_model,
                            state.probe.memory_gib,
                            state.probe.gpu_description
                        )
                    } else {
                        format!(
                            "{} · {} · {:.0} GiB RAM · GPU: {}",
                            state.probe.dmi_model,
                            state.probe.cpu_model,
                            state.probe.memory_gib,
                            state.probe.gpu_description
                        )
                    },
                ),
            ];

            // Reserve room for the network picker, password and status even
            // before a network has been chosen, so the controls do not jump.
            let show_offline = state.probe.offline_ready || state.plan.offline_mode;
            let wifi_h = (128.0 + if show_offline { 44.0 } else { 0.0 }) * scale;
            let stride = ((content_bottom - y - wifi_h) / checks.len() as f32)
                .clamp(56.0 * scale, 64.0 * scale);
            let row_h = (stride - 6.0 * scale).min(54.0 * scale);
            for (ok, title, detail) in checks {
                canvas.fill_rounded_rect(cx, y, cw, row_h, 10.0 * scale, c_surface);
                canvas.stroke_rounded_rect(cx, y, cw, row_h, 10.0 * scale, 1.0 * scale, c_border);
                let dot_col = if ok { c_ok } else { c_warn };
                canvas.fill_rounded_rect(
                    cx + 14.0 * scale,
                    y + (row_h - 14.0 * scale) * 0.5,
                    14.0 * scale,
                    14.0 * scale,
                    7.0 * scale,
                    dot_col,
                );
                text_engine.draw_text(
                    canvas,
                    title,
                    (cx + 38.0 * scale) as i32,
                    (y + 7.0 * scale) as i32,
                    (cw - 52.0 * scale) as i32,
                    (20.0 * scale) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 13.5 * scale,
                        bold: true,
                        color: c_text,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
                text_engine.draw_text_ellipsized(
                    canvas,
                    &detail,
                    (cx + 38.0 * scale) as i32,
                    (y + 28.0 * scale) as i32,
                    (cw - 52.0 * scale) as i32,
                    (20.0 * scale) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 12.0 * scale,
                        color: c_text_sec,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
                y += stride;
            }

            if show_offline {
                let off_r = UiRect::new(cx, y + 4.0 * scale, cw, 34.0 * scale);
                draw_checkbox_row(
                    canvas,
                    text_engine,
                    off_r,
                    state.plan.offline_mode,
                    if !state.probe.offline_ready {
                        if de {
                            "Offline-Daten fehlen – für die Online-Installation abwählen"
                        } else {
                            "Missing offline files – uncheck to install online"
                        }
                    } else if de {
                        "Offline-Installation erzwingen (vorgebautes ISO-Closure ohne Downloads)"
                    } else {
                        "Force offline installation (bundled ISO closure without downloads)"
                    },
                    hovered == Some(HitAction::ToggleOfflineMode),
                    scale,
                    ui_font,
                    c_surface,
                    c_surface_alt,
                    c_border,
                    c_accent,
                    c_text,
                    c_accent_txt,
                );
                hits.push((off_r, HitAction::ToggleOfflineMode));
                y += 44.0 * scale;
            }

            // Inline Wi-Fi Quick-Connect panel (helpful when installing Dev/Gaming/NVIDIA on laptops)
            let wifi_hdr_y = y + 4.0 * scale;
            let scan_label = if de {
                "↻ WLAN scannen"
            } else {
                "↻ Scan Wi-Fi"
            };
            let scan_w =
                secondary_btn_width(text_engine, scan_label, scale, ui_font, 104.0 * scale);
            draw_section_label(
                canvas,
                text_engine,
                cx,
                wifi_hdr_y,
                cw - scan_w - 12.0 * scale,
                scale,
                ui_font,
                c_muted,
                if de {
                    "WLAN verbinden"
                } else {
                    "Connect to Wi-Fi"
                },
            );
            let scan_r = UiRect::new(
                cx + cw - scan_w,
                wifi_hdr_y - 6.0 * scale,
                scan_w,
                28.0 * scale,
            );
            let wifi_idle = state.wifi_job.is_none();
            draw_secondary_btn(
                canvas,
                text_engine,
                scan_r,
                scan_label,
                wifi_idle && hovered == Some(HitAction::RescanWifi),
                scale,
                ui_font,
                c_surface,
                c_surface_alt,
                c_border,
                if wifi_idle { c_text } else { c_muted },
            );
            if wifi_idle {
                hits.push((scan_r, HitAction::RescanWifi));
            }
            let wifi_total = state.probe.wifi_networks.len();
            state.wifi_scroll = state.wifi_scroll.min(wifi_total.saturating_sub(WIFI_CHIPS));
            if wifi_total > WIFI_CHIPS {
                let label = more_label(wifi_total - WIFI_CHIPS);
                let more_w =
                    secondary_btn_width(text_engine, &label, scale, ui_font, 104.0 * scale);
                let more_r =
                    UiRect::new(scan_r.x - more_w - 8.0 * scale, scan_r.y, more_w, scan_r.h);
                draw_secondary_btn(
                    canvas,
                    text_engine,
                    more_r,
                    &label,
                    hovered == Some(HitAction::MoreWifi),
                    scale,
                    ui_font,
                    c_surface,
                    c_surface_alt,
                    c_border,
                    c_text,
                );
                hits.push((more_r, HitAction::MoreWifi));
            }
            y = wifi_hdr_y + 30.0 * scale;

            if state.probe.wifi_networks.is_empty() {
                text_engine.draw_text(
                    canvas,
                    match (state.wifi_status.as_deref(), de) {
                        (Some(status), _) => status,
                        (None, true) => "Keine WLAN-Netzwerke gefunden (oder LAN bereits aktiv).",
                        (None, false) => "No Wi-Fi networks found (or Ethernet is already active).",
                    },
                    cx as i32,
                    y as i32,
                    cw as i32,
                    (20.0 * scale) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 11.5 * scale,
                        color: c_muted,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
            } else {
                let chip_gap = 6.0 * scale;
                let chip_w = (cw - chip_gap * 3.0) / 4.0;
                let chip_h = 30.0 * scale;
                let first = state.wifi_scroll;
                let shown = state.probe.wifi_networks.iter().enumerate();
                for (i, net) in shown.skip(first).take(WIFI_CHIPS) {
                    let column = (i - first) as f32;
                    let r = UiRect::new(cx + column * (chip_w + chip_gap), y, chip_w, chip_h);
                    let selected = state.selected_wifi_ssid.as_deref() == Some(net.ssid.as_str());
                    let bg = if net.active {
                        c_ok.with_alpha(36)
                    } else if selected {
                        c_accent.with_alpha(36)
                    } else if wifi_idle && hovered == Some(HitAction::SelectWifi(i)) {
                        c_surface_alt
                    } else {
                        c_surface
                    };
                    let bdr = if net.active {
                        c_ok
                    } else if selected {
                        c_accent
                    } else {
                        c_border
                    };
                    canvas.fill_rounded_rect(r.x, r.y, r.w, r.h, 6.0 * scale, bg);
                    canvas.stroke_rounded_rect(r.x, r.y, r.w, r.h, 6.0 * scale, 1.0 * scale, bdr);
                    let lock = if net.secured { "🔒 " } else { "" };
                    let lbl = format!("{}{} ({}%)", lock, net.ssid, net.signal);
                    text_engine.draw_text_ellipsized(
                        canvas,
                        &lbl,
                        (r.x + 8.0 * scale) as i32,
                        r.y as i32,
                        (r.w - 16.0 * scale) as i32,
                        r.h as i32,
                        TextStyle {
                            font_family: ui_font,
                            size: 11.0 * scale,
                            bold: net.active || selected,
                            color: if wifi_idle { c_text } else { c_muted },
                            align: TextAlign::Left,
                            ..Default::default()
                        },
                    );
                    if wifi_idle {
                        hits.push((r, HitAction::SelectWifi(i)));
                    }
                }
                y += chip_h + 8.0 * scale;

                if let Some(ssid) = state
                    .selected_wifi_ssid
                    .as_ref()
                    .filter(|_| state.wifi_job != Some(WifiJob::Connecting))
                {
                    let btn_w = 104.0 * scale;
                    let pass_r = UiRect::new(cx, y, cw - btn_w - 8.0 * scale, 32.0 * scale);
                    let conn_r = UiRect::new(cx + cw - btn_w, y, btn_w, 32.0 * scale);
                    let ph = if de {
                        format!("WLAN-Passwort für {ssid}")
                    } else {
                        format!("Wi-Fi password for {ssid}")
                    };
                    let d = state.wifi_pass_input.render(
                        canvas,
                        text_engine,
                        pass_r.x,
                        pass_r.y,
                        pass_r.w,
                        pass_r.h,
                        scale,
                        theme,
                        &ph,
                        12.0 * scale,
                        None,
                    );
                    hits.push((pass_r, HitAction::FocusField(ActiveField::WifiPass)));
                    if let Some(eye) = d.action_rect {
                        hits.push((eye, HitAction::TogglePasswordEye(ActiveField::WifiPass)));
                    }
                    draw_secondary_btn(
                        canvas,
                        text_engine,
                        conn_r,
                        if de { "Verbinden" } else { "Connect" },
                        wifi_idle && hovered == Some(HitAction::ConnectWifi),
                        scale,
                        ui_font,
                        if wifi_idle { c_accent } else { c_surface },
                        c_accent.with_alpha(220),
                        if wifi_idle { c_accent } else { c_border },
                        if wifi_idle { c_accent_txt } else { c_muted },
                    );
                    if wifi_idle {
                        hits.push((conn_r, HitAction::ConnectWifi));
                    }
                    y += 38.0 * scale;
                }
                if let Some(ref st) = state.wifi_status {
                    text_engine.draw_text_ellipsized(
                        canvas,
                        st,
                        cx as i32,
                        y as i32,
                        cw as i32,
                        (18.0 * scale) as i32,
                        TextStyle {
                            font_family: ui_font,
                            size: 11.0 * scale,
                            color: c_text_sec,
                            align: TextAlign::Left,
                            ..Default::default()
                        },
                    );
                }
            }
        }

        WizardStep::Disk => {
            draw_header(
                canvas,
                text_engine,
                cx,
                cy_top,
                cw,
                scale,
                ui_font,
                c_text,
                c_text_sec,
                if de {
                    "Datenträger & Verschlüsselung"
                } else {
                    "Target Disk & Encryption"
                },
                if de {
                    "Wähle das Ziel-Laufwerk. Das aktive Boot-Medium ist automatisch geschützt."
                } else {
                    "Choose target drive. The active boot medium is automatically protected."
                },
            );

            let mut y = cy_top + 60.0 * scale;
            // Partitioning mode toggle: Erase Whole Disk (disko) vs Dual-Boot (Existing Partitions)
            let is_dual = matches!(
                state.plan.partition_mode,
                PartitionMode::ExistingPartitions { .. }
            );
            let mode_w = (cw - 10.0 * scale) * 0.5;
            let mode_h = 30.0 * scale;
            let erase_r = UiRect::new(cx, y, mode_w, mode_h);
            let dual_r = UiRect::new(cx + mode_w + 10.0 * scale, y, mode_w, mode_h);
            draw_secondary_btn(
                canvas,
                text_engine,
                erase_r,
                if de {
                    "Ganze Festplatte (disko)"
                } else {
                    "Erase Entire Disk (disko)"
                },
                hovered == Some(HitAction::SetPartModeErase),
                scale,
                ui_font,
                if !is_dual { c_accent } else { c_surface },
                if !is_dual {
                    c_accent.with_alpha(220)
                } else {
                    c_surface_alt
                },
                if !is_dual { c_accent } else { c_border },
                if !is_dual { c_accent_txt } else { c_text },
            );
            draw_secondary_btn(
                canvas,
                text_engine,
                dual_r,
                if de {
                    "Dual-Boot (Bestehende Partitionen)"
                } else {
                    "Dual-Boot (Existing Partitions)"
                },
                hovered == Some(HitAction::SetPartModeDualBoot),
                scale,
                ui_font,
                if is_dual { c_accent } else { c_surface },
                if is_dual {
                    c_accent.with_alpha(220)
                } else {
                    c_surface_alt
                },
                if is_dual { c_accent } else { c_border },
                if is_dual { c_accent_txt } else { c_text },
            );
            hits.push((erase_r, HitAction::SetPartModeErase));
            hits.push((dual_r, HitAction::SetPartModeDualBoot));
            y += mode_h + 10.0 * scale;

            if is_dual {
                let esp_choices = state.esp_choices();
                let root_choices = state.root_choices();
                if esp_choices.is_empty() && root_choices.is_empty() {
                    text_engine.draw_text(
                        canvas,
                        if de {
                            "Keine vorhandenen Partitionen gefunden — nutze „Ganze Festplatte“."
                        } else {
                            "No existing partitions detected — use 'Erase Entire Disk'."
                        },
                        cx as i32,
                        y as i32,
                        cw as i32,
                        (24.0 * scale) as i32,
                        TextStyle {
                            font_family: ui_font,
                            size: 12.5 * scale,
                            color: c_warn,
                            align: TextAlign::Left,
                            ..Default::default()
                        },
                    );
                    y += 32.0 * scale;
                } else {
                    let col_w = (cw - 12.0 * scale) * 0.5;
                    let root_x = cx + col_w + 12.0 * scale;
                    draw_section_label(
                        canvas,
                        text_engine,
                        cx,
                        y,
                        col_w,
                        scale,
                        ui_font,
                        c_muted,
                        if de {
                            "EFI-Partition (bleibt erhalten)"
                        } else {
                            "EFI partition (kept)"
                        },
                    );
                    draw_section_label(
                        canvas,
                        text_engine,
                        root_x,
                        y,
                        col_w,
                        scale,
                        ui_font,
                        c_err,
                        if de {
                            "Ziel für VEXEL (wird gelöscht)"
                        } else {
                            "Target for VEXEL (erased)"
                        },
                    );
                    y += 18.0 * scale;
                    let part_label = |c: &PartChoice<'_>| {
                        let mut l = format!(
                            "{} · {} · {}",
                            c.part.name,
                            format_bytes(c.part.size_bytes),
                            c.part
                                .fstype
                                .as_deref()
                                .unwrap_or(if de { "leer" } else { "empty" })
                        );
                        if let Some(lbl) = c.part.label.as_deref() {
                            l.push_str(&format!(" „{lbl}“"));
                        }
                        if let Some(b) = c.blocker {
                            l.push_str(&format!(" — {}", b.label(de)));
                        }
                        l
                    };
                    // Leave room for filesystem and options (214), plus the
                    // confirmation (54) even before a target has been picked.
                    let room = content_bottom - y - 268.0 * scale;
                    let stride = 32.0 * scale;
                    let total = esp_choices.len().max(root_choices.len());
                    let page_h = 28.0 * scale;
                    let paging = total as f32 * stride > room;
                    let available = if paging { room - page_h } else { room };
                    let rows = total.min((available / stride).max(1.0) as usize);
                    let esp_first = state.esp_scroll.min(esp_choices.len().saturating_sub(rows));
                    let root_first = state
                        .root_scroll
                        .min(root_choices.len().saturating_sub(rows));
                    for row in 0..rows {
                        for (col_x, choices, first, is_esp) in [
                            (cx, &esp_choices, esp_first, true),
                            (root_x, &root_choices, root_first, false),
                        ] {
                            let index = first + row;
                            let Some(c) = choices.get(index) else {
                                continue;
                            };
                            let r = UiRect::new(col_x, y, col_w, 28.0 * scale);
                            let selected = if is_esp {
                                state.selected_esp_path.as_deref() == Some(c.part.path.as_str())
                            } else {
                                state.selected_root_path.as_deref() == Some(c.part.path.as_str())
                            };
                            let action = if is_esp {
                                HitAction::SelectEspPart(index)
                            } else {
                                HitAction::SelectRootPart(index)
                            };
                            let usable = c.blocker.is_none();
                            let accent = if is_esp { c_accent } else { c_err };
                            draw_secondary_btn(
                                canvas,
                                text_engine,
                                r,
                                &part_label(c),
                                usable && hovered == Some(action),
                                scale,
                                ui_font,
                                if selected {
                                    accent.with_alpha(40)
                                } else if usable {
                                    c_surface
                                } else {
                                    c_surface.with_alpha(60)
                                },
                                c_surface_alt,
                                if selected { accent } else { c_border },
                                if usable { c_text } else { c_muted },
                            );
                            if usable {
                                hits.push((r, action));
                            }
                        }
                        y += stride;
                    }
                    if paging {
                        for (x, total, first, action) in [
                            (cx, esp_choices.len(), esp_first, HitAction::MoreEsp),
                            (root_x, root_choices.len(), root_first, HitAction::MoreRoot),
                        ] {
                            if total <= rows {
                                continue;
                            }
                            let next = match (first + rows == total, de) {
                                (true, true) => "Zum Anfang ↺",
                                (true, false) => "First page ↺",
                                (false, true) => "Weitere →",
                                (false, false) => "More →",
                            };
                            let label =
                                format!("{}–{} / {total}  ·  {next}", first + 1, first + rows);
                            let rect = UiRect::new(x, y, col_w, 24.0 * scale);
                            draw_secondary_btn(
                                canvas,
                                text_engine,
                                rect,
                                &label,
                                hovered == Some(action),
                                scale,
                                ui_font,
                                c_surface,
                                c_surface_alt,
                                c_border,
                                c_text,
                            );
                            hits.push((rect, action));
                        }
                        y += page_h;
                    }
                    let usable_root = root_choices.iter().any(|c| c.blocker.is_none());
                    state.partition_rows = rows;
                    state.esp_scroll = esp_first;
                    state.root_scroll = root_first;
                    state.root_column_x = root_x;
                    if !usable_root {
                        let note = if de {
                            "Lege zuerst eine freie Partition mit mindestens 20 GiB an."
                        } else {
                            "First create a free partition of at least 20 GiB."
                        };
                        text_engine.draw_text_ellipsized(
                            canvas,
                            note,
                            cx as i32,
                            y as i32,
                            cw as i32,
                            (20.0 * scale) as i32,
                            TextStyle {
                                font_family: ui_font,
                                size: 11.5 * scale,
                                color: c_warn,
                                align: TextAlign::Left,
                                ..Default::default()
                            },
                        );
                        y += 22.0 * scale;
                    }
                }
            } else if state.probe.disks.is_empty() {
                text_engine.draw_text(
                    canvas,
                    if de {
                        "Keine Laufwerke gefunden."
                    } else {
                        "No storage disks detected."
                    },
                    cx as i32,
                    y as i32,
                    cw as i32,
                    (28.0 * scale) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 14.0 * scale,
                        color: c_warn,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
                y += 40.0 * scale;
            } else {
                // As many as fit above everything that follows on this page.
                let row_step = 62.0 * scale;
                let more_h = 28.0 * scale;
                let total = state.probe.disks.len();
                let room = fy_top - y - DISK_PAGE_REST * scale + 0.5;
                let mut rows = (room / row_step).max(1.0) as usize;
                if rows < total {
                    rows = ((room - more_h) / row_step).max(1.0) as usize;
                }
                let follow_selection = state
                    .selected_disk_idx
                    .map_or(0, |i| (i + 1).saturating_sub(rows));
                let first = state
                    .disk_scroll
                    .unwrap_or(follow_selection)
                    .min(total.saturating_sub(rows));
                state.disk_window = (first, rows);
                let shown = state.probe.disks.iter().enumerate();
                for (i, disk) in shown.skip(first).take(rows) {
                    let r = UiRect::new(cx, y, cw, 54.0 * scale);
                    let selected = state.selected_disk_idx == Some(i);
                    let bg = if disk.is_boot_medium {
                        c_surface.with_alpha(65)
                    } else if selected {
                        c_accent.with_alpha(22)
                    } else if hovered == Some(HitAction::SelectDisk(i)) {
                        c_surface.with_alpha(120)
                    } else {
                        Color::rgba(0, 0, 0, 0)
                    };
                    let border = if selected { c_accent } else { c_border };
                    if bg.a > 0 {
                        canvas.fill_rounded_rect(r.x, r.y, r.w, r.h, 6.0 * scale, bg);
                    }
                    canvas.stroke_rounded_rect(
                        r.x,
                        r.y,
                        r.w,
                        r.h,
                        6.0 * scale,
                        if selected { 1.5 * scale } else { 1.0 * scale },
                        border,
                    );

                    let title = disk.display_title();
                    text_engine.draw_text_ellipsized(
                        canvas,
                        &title,
                        (r.x + 14.0 * scale) as i32,
                        (r.y + 8.0 * scale) as i32,
                        (r.w - 170.0 * scale) as i32,
                        (20.0 * scale) as i32,
                        TextStyle {
                            font_family: ui_font,
                            size: 13.5 * scale,
                            bold: true,
                            color: if disk.is_boot_medium { c_muted } else { c_text },
                            align: TextAlign::Left,
                            ..Default::default()
                        },
                    );
                    let meta = format!(
                        "{} · {} · {} {}",
                        format_bytes(disk.size_bytes),
                        disk.transport_badge(),
                        disk.partitions.len(),
                        if de { "Partition(en)" } else { "partition(s)" }
                    );
                    text_engine.draw_text(
                        canvas,
                        &meta,
                        (r.x + 14.0 * scale) as i32,
                        (r.y + 29.0 * scale) as i32,
                        (r.w - 170.0 * scale) as i32,
                        (18.0 * scale) as i32,
                        TextStyle {
                            font_family: mono_font,
                            monospace: true,
                            size: 11.0 * scale,
                            color: c_muted,
                            align: TextAlign::Left,
                            ..Default::default()
                        },
                    );

                    if disk.is_boot_medium {
                        let badge_w = 136.0 * scale;
                        let bx = r.x + r.w - badge_w - 12.0 * scale;
                        let by = r.y + 15.0 * scale;
                        canvas.fill_rounded_rect(
                            bx,
                            by,
                            badge_w,
                            24.0 * scale,
                            6.0 * scale,
                            c_warn.with_alpha(40),
                        );
                        text_engine.draw_text(
                            canvas,
                            if de { "Boot-Medium" } else { "Boot Medium" },
                            bx as i32,
                            by as i32,
                            badge_w as i32,
                            (24.0 * scale) as i32,
                            TextStyle {
                                font_family: mono_font,
                                monospace: true,
                                size: 10.5 * scale,
                                bold: true,
                                color: c_warn,
                                align: TextAlign::Center,
                            },
                        );
                    } else {
                        hits.push((r, HitAction::SelectDisk(i)));
                    }

                    y += row_step;
                }
                if rows < total {
                    let label = more_label(total - rows);
                    let more_w =
                        secondary_btn_width(text_engine, &label, scale, ui_font, 104.0 * scale);
                    let more_r = UiRect::new(cx, y - 2.0 * scale, more_w, 24.0 * scale);
                    draw_secondary_btn(
                        canvas,
                        text_engine,
                        more_r,
                        &label,
                        hovered == Some(HitAction::MoreDisks),
                        scale,
                        ui_font,
                        c_surface,
                        c_surface_alt,
                        c_border,
                        c_text,
                    );
                    hits.push((more_r, HitAction::MoreDisks));
                    y += more_h;
                }
            }

            y += 6.0 * scale;
            draw_section_label(
                canvas,
                text_engine,
                cx,
                y,
                cw,
                scale,
                ui_font,
                c_muted,
                if de { "Dateisystem" } else { "Filesystem" },
            );
            y += 20.0 * scale;
            let fs_w = (cw - 12.0 * scale) * 0.5;
            let fs_h = 54.0 * scale;
            let btrfs_r = UiRect::new(cx, y, fs_w, fs_h);
            let ext4_r = UiRect::new(cx + fs_w + 12.0 * scale, y, fs_w, fs_h);
            draw_radio_card(
                canvas,
                text_engine,
                btrfs_r,
                "Btrfs",
                if de {
                    "zstd-Kompression, Subvolumes & Snapshots"
                } else {
                    "zstd compression, subvolumes & snapshots"
                },
                state.plan.filesystem == FilesystemChoice::Btrfs,
                hovered == Some(HitAction::SetFsBtrfs),
                scale,
                ui_font,
                c_surface,
                c_surface_alt,
                c_border,
                c_accent,
                c_text,
                c_text_sec,
            );
            draw_radio_card(
                canvas,
                text_engine,
                ext4_r,
                "ext4",
                if de {
                    "Klassisch, einfach & bewährt"
                } else {
                    "Classic, simple & battle-tested"
                },
                state.plan.filesystem == FilesystemChoice::Ext4,
                hovered == Some(HitAction::SetFsExt4),
                scale,
                ui_font,
                c_surface,
                c_surface_alt,
                c_border,
                c_accent,
                c_text,
                c_text_sec,
            );
            hits.push((btrfs_r, HitAction::SetFsBtrfs));
            hits.push((ext4_r, HitAction::SetFsExt4));
            y += fs_h + 12.0 * scale;

            // Storage & security options: 2x2 cards with a short explanation each.
            let opt_colors = OptionColors {
                surface: c_surface,
                surface_alt: c_surface_alt,
                border: c_border,
                accent: c_accent,
                text: c_text,
                text_sec: c_text_sec,
                accent_txt: c_accent_txt,
            };
            let opt_gap = 10.0 * scale;
            let opt_w = (cw - opt_gap) / 2.0;
            let opt_h = 50.0 * scale;
            let enc_r = UiRect::new(cx, y, opt_w, opt_h);
            let tpm_r = UiRect::new(cx + opt_w + opt_gap, y, opt_w, opt_h);
            let snap_r = UiRect::new(cx, y + opt_h + opt_gap, opt_w, opt_h);
            let hib_r = UiRect::new(cx + opt_w + opt_gap, y + opt_h + opt_gap, opt_w, opt_h);

            let luks_on = state.plan.encrypt_luks && !is_dual;
            draw_option_card(
                canvas,
                text_engine,
                enc_r,
                luks_on,
                !is_dual,
                if de {
                    "Festplatte verschlüsseln"
                } else {
                    "Encrypt disk"
                },
                match (is_dual, de) {
                    (true, true) => "Im Dual-Boot-Modus nicht verfügbar",
                    (true, false) => "Not available in dual-boot mode",
                    (false, true) => "LUKS2, Passwort beim Start",
                    (false, false) => "LUKS2, passphrase at boot",
                },
                !is_dual && hovered == Some(HitAction::ToggleEncrypt),
                scale,
                ui_font,
                opt_colors,
            );
            if !is_dual {
                hits.push((enc_r, HitAction::ToggleEncrypt));
            }

            draw_option_card(
                canvas,
                text_engine,
                tpm_r,
                state.plan.enable_tpm2 && luks_on,
                luks_on,
                if de {
                    "TPM2-Entsperrung"
                } else {
                    "TPM2 auto-unlock"
                },
                &match (luks_on, de) {
                    (true, _) => vexel_i18n::t("install.tpm.card"),
                    (false, true) => "Erfordert Festplattenverschlüsselung".to_string(),
                    (false, false) => "Requires disk encryption".to_string(),
                },
                luks_on && hovered == Some(HitAction::ToggleTpm2),
                scale,
                ui_font,
                opt_colors,
            );
            if luks_on {
                hits.push((tpm_r, HitAction::ToggleTpm2));
            }

            let is_btrfs = state.plan.filesystem == FilesystemChoice::Btrfs;
            draw_option_card(
                canvas,
                text_engine,
                snap_r,
                state.plan.enable_snapshots && is_btrfs,
                is_btrfs,
                if de {
                    "Snapshots von /home"
                } else {
                    "/home snapshots"
                },
                match (is_btrfs, de) {
                    (true, true) => "Stündliche Sicherungspunkte",
                    (true, false) => "Hourly restore points",
                    (false, true) => "Nur mit Btrfs verfügbar",
                    (false, false) => "Only available with Btrfs",
                },
                is_btrfs && hovered == Some(HitAction::ToggleSnapshots),
                scale,
                ui_font,
                opt_colors,
            );
            if is_btrfs {
                hits.push((snap_r, HitAction::ToggleSnapshots));
            }

            draw_option_card(
                canvas,
                text_engine,
                hib_r,
                state.plan.enable_hibernation,
                true,
                if de {
                    "Ruhezustand (Hibernate)"
                } else {
                    "Hibernation"
                },
                if de {
                    "Swap-Datei für Suspend-to-Disk"
                } else {
                    "Swap file for suspend-to-disk"
                },
                hovered == Some(HitAction::ToggleHibernation),
                scale,
                ui_font,
                opt_colors,
            );
            hits.push((hib_r, HitAction::ToggleHibernation));
            y += opt_h * 2.0 + opt_gap + 12.0 * scale;

            if is_dual {
                if let Some(root) = state.selected_root_partition() {
                    let confirm_lbl = if de {
                        format!("Bestätigen: „{}“ eintippen", root.name)
                    } else {
                        format!("Confirm: type \"{}\"", root.name)
                    };
                    // The device name must match exactly. Section headings
                    // normally uppercase their text, including that name.
                    text_engine.draw_text(
                        canvas,
                        &confirm_lbl,
                        cx as i32,
                        y as i32,
                        cw as i32,
                        (16.0 * scale) as i32,
                        TextStyle {
                            font_family: ui_font,
                            size: 11.0 * scale,
                            bold: true,
                            color: c_err,
                            ..Default::default()
                        },
                    );
                    y += 18.0 * scale;
                    let r = UiRect::new(cx, y, cw, 36.0 * scale);
                    let placeholder = if de {
                        format!("Zur Bestätigung „{}“ eintippen — wird gelöscht", root.name)
                    } else {
                        format!("Type \"{}\" to confirm — will be erased", root.name)
                    };
                    state.dual_confirm_input.render(
                        canvas,
                        text_engine,
                        r.x,
                        r.y,
                        r.w,
                        r.h,
                        scale,
                        theme,
                        &placeholder,
                        13.0 * scale,
                        None,
                    );
                    hits.push((r, HitAction::FocusField(ActiveField::DualConfirm)));
                }
            } else if state.plan.encrypt_luks {
                let half = (cw - 12.0 * scale) * 0.5;
                let r1 = UiRect::new(cx, y, half, 36.0 * scale);
                let r2 = UiRect::new(cx + half + 12.0 * scale, y, half, 36.0 * scale);
                let d1 = state.luks_pass_input.render(
                    canvas,
                    text_engine,
                    r1.x,
                    r1.y,
                    r1.w,
                    r1.h,
                    scale,
                    theme,
                    if de {
                        "LUKS2-Passphrase"
                    } else {
                        "LUKS2 passphrase"
                    },
                    13.0 * scale,
                    None,
                );
                let d2 = state.luks_confirm_input.render(
                    canvas,
                    text_engine,
                    r2.x,
                    r2.y,
                    r2.w,
                    r2.h,
                    scale,
                    theme,
                    if de {
                        "Passphrase bestätigen"
                    } else {
                        "Confirm passphrase"
                    },
                    13.0 * scale,
                    None,
                );
                hits.push((r1, HitAction::FocusField(ActiveField::LuksPass)));
                hits.push((r2, HitAction::FocusField(ActiveField::LuksConfirm)));
                if let Some(eye) = d1.action_rect {
                    hits.push((eye, HitAction::TogglePasswordEye(ActiveField::LuksPass)));
                }
                if let Some(eye) = d2.action_rect {
                    hits.push((eye, HitAction::TogglePasswordEye(ActiveField::LuksConfirm)));
                }
                if state.live_kb_known {
                    let boot = state.boot_kb_short();
                    let (note, color) = if let Some(mismatch) = state.luks_layout_mismatch() {
                        (mismatch, c_err)
                    } else if state.live_kb_short != boot {
                        let args = [("active", state.live_kb_short.as_str()), ("boot", &boot)];
                        (vexel_i18n::tf("install.kb.boot_differs", &args), c_warn)
                    } else {
                        let args = [("boot", boot.as_str())];
                        (vexel_i18n::tf("install.kb.boot_same", &args), c_muted)
                    };
                    text_engine.draw_text_ellipsized(
                        canvas,
                        &note,
                        cx as i32,
                        (y + 37.0 * scale) as i32,
                        cw as i32,
                        (15.0 * scale) as i32,
                        TextStyle {
                            font_family: ui_font,
                            size: 10.5 * scale,
                            color,
                            align: TextAlign::Left,
                            ..Default::default()
                        },
                    );
                }
            }
        }

        WizardStep::User => {
            draw_header(
                canvas,
                text_engine,
                cx,
                cy_top,
                cw,
                scale,
                ui_font,
                c_text,
                c_text_sec,
                if de {
                    "Benutzer & Computer"
                } else {
                    "User & Computer"
                },
                if de {
                    "Das Passwort wird lokal per yescrypt/SHA-512 gehasht — niemals Klartext."
                } else {
                    "Password is hashed locally via yescrypt/SHA-512 — never stored in plaintext."
                },
            );

            let mut y = cy_top + 68.0 * scale;
            let half = (cw - 14.0 * scale) * 0.5;

            // Row 1: Hostname & Username
            draw_section_label(
                canvas,
                text_engine,
                cx,
                y,
                half,
                scale,
                ui_font,
                c_muted,
                if de {
                    "Computername (Hostname)"
                } else {
                    "Hostname"
                },
            );
            draw_section_label(
                canvas,
                text_engine,
                cx + half + 14.0 * scale,
                y,
                half,
                scale,
                ui_font,
                c_muted,
                if de { "Benutzername" } else { "Username" },
            );
            y += 22.0 * scale;
            let hr = UiRect::new(cx, y, half, 36.0 * scale);
            let ur = UiRect::new(cx + half + 14.0 * scale, y, half, 36.0 * scale);
            let _ = state.hostname_input.render(
                canvas,
                text_engine,
                hr.x,
                hr.y,
                hr.w,
                hr.h,
                scale,
                theme,
                "thinkpad",
                13.5 * scale,
                None,
            );
            let _ = state.username_input.render(
                canvas,
                text_engine,
                ur.x,
                ur.y,
                ur.w,
                ur.h,
                scale,
                theme,
                "alex",
                13.5 * scale,
                None,
            );
            hits.push((hr, HitAction::FocusField(ActiveField::Hostname)));
            hits.push((ur, HitAction::FocusField(ActiveField::Username)));
            y += 52.0 * scale;

            // Row 2: Full name
            draw_section_label(
                canvas,
                text_engine,
                cx,
                y,
                cw,
                scale,
                ui_font,
                c_muted,
                if de {
                    "Vollständiger Name"
                } else {
                    "Full Name"
                },
            );
            y += 22.0 * scale;
            let fn_r = UiRect::new(cx, y, cw, 36.0 * scale);
            let _ = state.fullname_input.render(
                canvas,
                text_engine,
                fn_r.x,
                fn_r.y,
                fn_r.w,
                fn_r.h,
                scale,
                theme,
                "VEXEL User",
                13.5 * scale,
                None,
            );
            hits.push((fn_r, HitAction::FocusField(ActiveField::FullName)));
            y += 52.0 * scale;

            // Row 3: Password & Confirm
            draw_section_label(
                canvas,
                text_engine,
                cx,
                y,
                half,
                scale,
                ui_font,
                c_muted,
                if de { "Passwort" } else { "Password" },
            );
            draw_section_label(
                canvas,
                text_engine,
                cx + half + 14.0 * scale,
                y,
                half,
                scale,
                ui_font,
                c_muted,
                if de {
                    "Passwort bestätigen"
                } else {
                    "Confirm Password"
                },
            );
            y += 22.0 * scale;
            let pr1 = UiRect::new(cx, y, half, 36.0 * scale);
            let pr2 = UiRect::new(cx + half + 14.0 * scale, y, half, 36.0 * scale);
            let dp1 = state.user_pass_input.render(
                canvas,
                text_engine,
                pr1.x,
                pr1.y,
                pr1.w,
                pr1.h,
                scale,
                theme,
                if de {
                    "Mind. 4 Zeichen"
                } else {
                    "Min. 4 chars"
                },
                13.5 * scale,
                None,
            );
            let dp2 = state.user_pass_confirm_input.render(
                canvas,
                text_engine,
                pr2.x,
                pr2.y,
                pr2.w,
                pr2.h,
                scale,
                theme,
                if de { "Wiederholen" } else { "Repeat password" },
                13.5 * scale,
                None,
            );
            hits.push((pr1, HitAction::FocusField(ActiveField::UserPass)));
            hits.push((pr2, HitAction::FocusField(ActiveField::UserPassConfirm)));
            if let Some(eye) = dp1.action_rect {
                hits.push((eye, HitAction::TogglePasswordEye(ActiveField::UserPass)));
            }
            if let Some(eye) = dp2.action_rect {
                hits.push((
                    eye,
                    HitAction::TogglePasswordEye(ActiveField::UserPassConfirm),
                ));
            }
            // Which layout the password is being typed with (see KbSessionState).
            text_engine.draw_text_ellipsized(
                canvas,
                &vexel_i18n::tf(
                    "install.kb.typing_with",
                    &[("layout", state.live_kb_short.as_str())],
                ),
                cx as i32,
                (y + 37.0 * scale) as i32,
                cw as i32,
                (15.0 * scale) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 10.5 * scale,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
            y += 54.0 * scale;

            let al_r = UiRect::new(cx, y, cw, 38.0 * scale);
            draw_checkbox_row(
                canvas,
                text_engine,
                al_r,
                state.plan.auto_login,
                if de {
                    "Beim Systemstart automatisch anmelden"
                } else {
                    "Log in automatically on boot"
                },
                hovered == Some(HitAction::ToggleAutoLogin),
                scale,
                ui_font,
                c_surface,
                c_surface_alt,
                c_border,
                c_accent,
                c_text,
                c_accent_txt,
            );
            hits.push((al_r, HitAction::ToggleAutoLogin));
        }

        WizardStep::HardwareProfiles => {
            draw_header(
                canvas,
                text_engine,
                cx,
                cy_top,
                cw,
                scale,
                ui_font,
                c_text,
                c_text_sec,
                "Hardware & Software",
                if de {
                    "Hardware-Preset, Software-Profile und optionale Einzel-Apps."
                } else {
                    "Hardware preset, software profiles and optional individual apps."
                },
            );

            let mut y = cy_top + 58.0 * scale;

            // Row 1: GPU preset across the full width
            draw_section_label(
                canvas,
                text_engine,
                cx,
                y,
                cw,
                scale,
                ui_font,
                c_muted,
                if de {
                    "Grafikkarte (GPU)"
                } else {
                    "Graphics Driver"
                },
            );
            y += 18.0 * scale;

            let seg_r = UiRect::new(cx, y, cw, 32.0 * scale);
            let gpu_items = [
                ("Auto", GpuVendor::Auto),
                ("AMD", GpuVendor::Amd),
                ("Intel", GpuVendor::Intel),
                ("NVIDIA", GpuVendor::Nvidia),
            ];
            draw_segmented_control(
                canvas,
                text_engine,
                seg_r,
                &gpu_items,
                state.plan.gpu,
                hovered,
                scale,
                ui_font,
                c_surface,
                c_surface_alt,
                c_border,
                c_accent,
                c_text,
                c_accent_txt,
                &mut hits,
            );
            y += 32.0 * scale + 14.0 * scale;

            // Row 2: device options as cards with a short explanation each
            draw_section_label(
                canvas,
                text_engine,
                cx,
                y,
                cw,
                scale,
                ui_font,
                c_muted,
                if de { "Gerät" } else { "Device" },
            );
            y += 18.0 * scale;
            let opt_colors = OptionColors {
                surface: c_surface,
                surface_alt: c_surface_alt,
                border: c_border,
                accent: c_accent,
                text: c_text,
                text_sec: c_text_sec,
                accent_txt: c_accent_txt,
            };
            let opt_gap = 10.0 * scale;
            let opt_w = (cw - opt_gap * 2.0) / 3.0;
            let opt_h = 50.0 * scale;
            let lap_r = UiRect::new(cx, y, opt_w, opt_h);
            let fp_r = UiRect::new(cx + opt_w + opt_gap, y, opt_w, opt_h);
            let hw_r = UiRect::new(cx + (opt_w + opt_gap) * 2.0, y, opt_w, opt_h);

            draw_option_card(
                canvas,
                text_engine,
                lap_r,
                state.plan.laptop,
                true,
                "Laptop",
                if de {
                    "Akku & Energie"
                } else {
                    "Battery & power"
                },
                hovered == Some(HitAction::ToggleLaptop),
                scale,
                ui_font,
                opt_colors,
            );
            hits.push((lap_r, HitAction::ToggleLaptop));

            draw_option_card(
                canvas,
                text_engine,
                fp_r,
                state.plan.enable_fingerprint,
                true,
                if de { "Fingerabdruck" } else { "Fingerprint" },
                if de { "Login & Sperre" } else { "Login & lock" },
                hovered == Some(HitAction::ToggleFingerprint),
                scale,
                ui_font,
                opt_colors,
            );
            hits.push((fp_r, HitAction::ToggleFingerprint));

            let has_hw_profile = state.probe.detected_hw_profile.is_some();
            let hw_desc = match (&state.probe.detected_hw_profile, de) {
                (Some(prof), _) if state.probe.detected_hw_profile_exact => prof.clone(),
                (Some(prof), true) => format!("Vermutet: {prof}"),
                (Some(prof), false) => format!("Guess: {prof}"),
                (None, true) => "Nicht nötig".to_string(),
                (None, false) => "Not needed".to_string(),
            };
            draw_option_card(
                canvas,
                text_engine,
                hw_r,
                state.plan.nixos_hardware_profile.is_some(),
                has_hw_profile,
                if de {
                    "Hardware-Profil"
                } else {
                    "Hardware profile"
                },
                &hw_desc,
                has_hw_profile && hovered == Some(HitAction::ToggleNixosHwProfile),
                scale,
                ui_font,
                opt_colors,
            );
            if has_hw_profile {
                hits.push((hw_r, HitAction::ToggleNixosHwProfile));
            }
            y += opt_h + 14.0 * scale;

            // Row 2: 3 side-by-side Software Profile cards with clear summary of included stack
            draw_section_label(
                canvas,
                text_engine,
                cx,
                y,
                cw,
                scale,
                ui_font,
                c_muted,
                if de {
                    "Software-Profile"
                } else {
                    "Software Profiles"
                },
            );
            y += 18.0 * scale;

            let card_gap = 8.0 * scale;
            let card_w = (cw - card_gap * 2.0) / 3.0;
            let card_h = 72.0 * scale;
            let profile_cards = [
                (
                    "Base Desktop",
                    "VEXEL DE, Firefox, mpv",
                    if de {
                        "PipeWire, btop, Basis-Tools (Offline)"
                    } else {
                        "PipeWire, btop, utilities (Offline)"
                    },
                    true,
                    c_ok,
                    None,
                ),
                (
                    if de { "Entwicklung" } else { "Development" },
                    "Neovim, Git/gh, Podman",
                    "Rust, Go, Node, Python, CLI",
                    state.plan.profile_dev,
                    c_accent,
                    Some(HitAction::ToggleProfileDev),
                ),
                (
                    "Gaming",
                    "Steam + Proton-GE, Lutris",
                    "ProtonUp-Qt, GameMode, HUD",
                    state.plan.profile_gaming,
                    c_accent,
                    Some(HitAction::ToggleProfileGaming),
                ),
            ];
            for (idx, (title, line1, line2, checked, active_col, action)) in
                profile_cards.iter().enumerate()
            {
                let r = UiRect::new(cx + idx as f32 * (card_w + card_gap), y, card_w, card_h);
                let is_hov = action.is_some() && hovered == *action;
                let bg = if *checked {
                    active_col.with_alpha(22)
                } else if is_hov {
                    c_surface.with_alpha(120)
                } else {
                    Color::rgba(0, 0, 0, 0)
                };
                let border = if *checked { *active_col } else { c_border };
                if bg.a > 0 {
                    canvas.fill_rounded_rect(r.x, r.y, r.w, r.h, 6.0 * scale, bg);
                }
                canvas.stroke_rounded_rect(
                    r.x,
                    r.y,
                    r.w,
                    r.h,
                    6.0 * scale,
                    if *checked { 1.5 * scale } else { 1.0 * scale },
                    border,
                );

                let box_sz = 15.0 * scale;
                let bx = r.x + 10.0 * scale;
                let by = r.y + 10.0 * scale;
                canvas.fill_rounded_rect(
                    bx,
                    by,
                    box_sz,
                    box_sz,
                    4.0 * scale,
                    if *checked { *active_col } else { c_bg },
                );
                canvas.stroke_rounded_rect(
                    bx,
                    by,
                    box_sz,
                    box_sz,
                    4.0 * scale,
                    1.0 * scale,
                    if *checked { *active_col } else { c_border },
                );
                if *checked {
                    text_engine.draw_text(
                        canvas,
                        "✓",
                        bx as i32,
                        (by - 1.0 * scale) as i32,
                        box_sz as i32,
                        box_sz as i32,
                        TextStyle {
                            font_family: ui_font,
                            size: 10.5 * scale,
                            bold: true,
                            color: c_accent_txt,
                            align: TextAlign::Center,
                            ..Default::default()
                        },
                    );
                }

                text_engine.draw_text_ellipsized(
                    canvas,
                    title,
                    (bx + box_sz + 7.0 * scale) as i32,
                    (r.y + 8.0 * scale) as i32,
                    (r.w - box_sz - 24.0 * scale) as i32,
                    (18.0 * scale) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 12.5 * scale,
                        bold: true,
                        color: c_text,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
                text_engine.draw_text_ellipsized(
                    canvas,
                    line1,
                    (r.x + 10.0 * scale) as i32,
                    (r.y + 31.0 * scale) as i32,
                    (r.w - 18.0 * scale) as i32,
                    (16.0 * scale) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 10.5 * scale,
                        color: c_text_sec,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
                text_engine.draw_text_ellipsized(
                    canvas,
                    line2,
                    (r.x + 10.0 * scale) as i32,
                    (r.y + 48.0 * scale) as i32,
                    (r.w - 18.0 * scale) as i32,
                    (16.0 * scale) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 10.5 * scale,
                        color: c_muted,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
                if let Some(act) = action {
                    hits.push((r, *act));
                }
            }
            y += card_h + 12.0 * scale;

            // Row 3: Scrollable Individual Apps List with descriptions & profile relation badges
            let extra_selected_count = OPTIONAL_APPS
                .iter()
                .filter(|app| {
                    !app.is_included_in_plan(&state.plan)
                        && state.plan.extra_packages.iter().any(|p| p == app.attr)
                })
                .count();
            draw_section_label(
                canvas,
                text_engine,
                cx,
                y,
                cw * 0.6,
                scale,
                ui_font,
                c_muted,
                if de {
                    "Einzelpakete (optional)"
                } else {
                    "Individual Packages (optional)"
                },
            );
            let hint_txt = if de {
                if extra_selected_count > 0 {
                    format!("{extra_selected_count} zusätzlich gewählt · Mausrad zum Scrollen")
                } else {
                    "Mausrad zum Scrollen".to_string()
                }
            } else if extra_selected_count > 0 {
                format!("{extra_selected_count} extra selected · Scroll with wheel")
            } else {
                "Scroll with mouse wheel".to_string()
            };
            text_engine.draw_text(
                canvas,
                &hint_txt,
                (cx + cw * 0.45) as i32,
                y as i32,
                (cw * 0.55) as i32,
                (18.0 * scale) as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 10.5 * scale,
                    color: if extra_selected_count > 0 {
                        c_accent
                    } else {
                        c_muted
                    },
                    align: TextAlign::Right,
                    ..Default::default()
                },
            );
            y += 20.0 * scale;

            let offline_warn_active = state.plan.offline_mode
                && (state.plan.profile_dev
                    || state.plan.profile_gaming
                    || state.plan.gpu == GpuVendor::Nvidia
                    || extra_selected_count > 0);
            let bottom_reserve = if offline_warn_active {
                24.0 * scale
            } else {
                4.0 * scale
            };
            let list_h = (content_bottom - y - bottom_reserve).max(56.0 * scale);
            canvas.fill_rect(cx, y, cw, 1.0, c_border.with_alpha(145));
            canvas.fill_rect(cx, y + list_h - 1.0, cw, 1.0, c_border.with_alpha(145));

            let pad_in = 6.0 * scale;
            let sb_w = 6.0 * scale;
            let row_gap = 4.0 * scale;
            // With Gaming enabled the first two entries are already included.
            // Keep at least one selectable row for keyboard navigation.
            let row_h =
                ((list_h - pad_in * 2.0 - row_gap * 2.0) / 3.0).clamp(38.0 * scale, 44.0 * scale);
            let stride = row_h + row_gap;
            let inner_h = (list_h - pad_in * 2.0).max(row_h);
            let visible_rows = ((inner_h + row_gap + 0.5) / stride).floor().max(1.0) as usize;
            let total_apps = OPTIONAL_APPS.len();
            state.app_list_visible_rows = visible_rows;
            let max_scroll = total_apps.saturating_sub(visible_rows);
            if state.app_list_scroll > max_scroll {
                state.app_list_scroll = max_scroll;
            }
            let start_idx = state.app_list_scroll;
            let end_idx = (start_idx + visible_rows).min(total_apps);
            let row_w = cw - pad_in * 2.0 - sb_w - 6.0 * scale;

            for (vis_i, app_idx) in (start_idx..end_idx).enumerate() {
                let app = OPTIONAL_APPS[app_idx];
                let included = app.is_included_in_plan(&state.plan);
                let manually_selected = state.plan.extra_packages.iter().any(|p| p == app.attr);
                let checked = included || manually_selected;
                let recommended = !included && app.is_recommended_for_plan(&state.plan);

                let ry = y + pad_in + vis_i as f32 * stride;
                let r = UiRect::new(cx + pad_in, ry, row_w, row_h);
                let is_hov = !included && hovered == Some(HitAction::ToggleExtraApp(app_idx));

                let row_bg = if included {
                    c_ok.with_alpha(18)
                } else if manually_selected {
                    c_accent.with_alpha(22)
                } else if is_hov {
                    c_surface.with_alpha(110)
                } else {
                    Color::rgba(0, 0, 0, 0)
                };
                if row_bg.a > 0 {
                    canvas.fill_rounded_rect(r.x, r.y, r.w, r.h, 5.0 * scale, row_bg);
                }
                canvas.fill_rect(r.x, r.y + r.h, r.w, 1.0, c_border.with_alpha(85));

                // Checkbox
                let box_sz = 16.0 * scale;
                let bx = r.x + 10.0 * scale;
                let by = r.y + (r.h - box_sz) * 0.5;
                let check_col = if included { c_ok } else { c_accent };
                canvas.fill_rounded_rect(
                    bx,
                    by,
                    box_sz,
                    box_sz,
                    4.0 * scale,
                    if checked { check_col } else { c_bg },
                );
                canvas.stroke_rounded_rect(
                    bx,
                    by,
                    box_sz,
                    box_sz,
                    4.0 * scale,
                    1.0 * scale,
                    if checked { check_col } else { c_border },
                );
                if checked {
                    text_engine.draw_text(
                        canvas,
                        "✓",
                        bx as i32,
                        (by - 1.0 * scale) as i32,
                        box_sz as i32,
                        box_sz as i32,
                        TextStyle {
                            font_family: ui_font,
                            size: 11.0 * scale,
                            bold: true,
                            color: c_accent_txt,
                            align: TextAlign::Center,
                            ..Default::default()
                        },
                    );
                }

                // Right-aligned status/recommendation badge
                let badge: Option<(String, Color)> =
                    if let (true, Some(prof)) = (included, app.included_in) {
                        let lbl = prof.label(de);
                        Some((format!("In {lbl}"), c_ok))
                    } else if let (true, Some(prof)) = (recommended, app.recommended_with) {
                        let lbl = prof.label(de);
                        Some((
                            if de {
                                format!("★ Tipp: {lbl}")
                            } else {
                                format!("★ Pairs w/ {lbl}")
                            },
                            c_accent,
                        ))
                    } else if app.unfree {
                        Some(("Unfree".to_string(), c_muted))
                    } else {
                        None
                    };

                let badge_reserve = if let Some((ref btxt, bcol)) = badge {
                    let bw = ((btxt.chars().count() as f32 * 6.8 + 16.0) * scale)
                        .clamp(58.0 * scale, 136.0 * scale);
                    let bh = 20.0 * scale;
                    let b_rx = r.x + r.w - bw - 10.0 * scale;
                    let b_ry = r.y + 6.0 * scale;
                    canvas.fill_rounded_rect(b_rx, b_ry, bw, bh, 5.0 * scale, bcol.with_alpha(36));
                    text_engine.draw_text(
                        canvas,
                        btxt,
                        b_rx as i32,
                        b_ry as i32,
                        bw as i32,
                        bh as i32,
                        TextStyle {
                            font_family: mono_font,
                            monospace: true,
                            size: 9.5 * scale,
                            bold: true,
                            color: bcol,
                            align: TextAlign::Center,
                        },
                    );
                    bw + 16.0 * scale
                } else {
                    10.0 * scale
                };

                let tx = bx + box_sz + 10.0 * scale;
                let title_w = (r.w - (tx - r.x) - badge_reserve).max(80.0 * scale);
                let desc_w = (r.w - (tx - r.x) - 12.0 * scale).max(120.0 * scale);
                let title_y = r.y + (row_h - 34.0 * scale) * 0.5;
                text_engine.draw_text_ellipsized(
                    canvas,
                    app.label,
                    tx as i32,
                    title_y as i32,
                    title_w as i32,
                    (17.0 * scale) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 12.5 * scale,
                        bold: true,
                        color: c_text,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
                text_engine.draw_text_ellipsized(
                    canvas,
                    app.desc(de),
                    tx as i32,
                    (title_y + 18.0 * scale) as i32,
                    desc_w as i32,
                    (16.0 * scale) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 10.5 * scale,
                        color: c_text_sec,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );

                if !included {
                    hits.push((r, HitAction::ToggleExtraApp(app_idx)));
                }
            }

            // Visual scrollbar on the right edge of the app list
            if total_apps > visible_rows {
                let track_x = cx + cw - pad_in - sb_w;
                let track_y = y + pad_in;
                let track_h = (list_h - pad_in * 2.0).max(20.0 * scale);
                canvas.fill_rounded_rect(
                    track_x,
                    track_y,
                    sb_w,
                    track_h,
                    sb_w * 0.5,
                    c_bg.with_alpha(130),
                );
                let thumb_h =
                    (track_h * (visible_rows as f32 / total_apps as f32)).max(24.0 * scale);
                let frac = if max_scroll > 0 {
                    state.app_list_scroll as f32 / max_scroll as f32
                } else {
                    0.0
                };
                let thumb_y = track_y + (track_h - thumb_h) * frac;
                canvas.fill_rounded_rect(
                    track_x,
                    thumb_y,
                    sb_w,
                    thumb_h,
                    sb_w * 0.5,
                    c_accent.with_alpha(180),
                );
            }

            if offline_warn_active {
                text_engine.draw_text(
                    canvas,
                    if de {
                        "Zusatzprofile, einzelne Pakete und NVIDIA-Treiber benötigen Internet."
                    } else {
                        "Extra profiles, individual packages and NVIDIA drivers require internet."
                    },
                    cx as i32,
                    (y + list_h + 4.0 * scale) as i32,
                    cw as i32,
                    (20.0 * scale) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 10.5 * scale,
                        bold: true,
                        color: c_warn,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
            }
        }

        WizardStep::Summary => {
            if state.installing || state.phase.is_some() {
                let phase = state.phase.unwrap_or(InstallPhase::Preparing);
                draw_header(
                    canvas,
                    text_engine,
                    cx,
                    cy_top,
                    cw,
                    scale,
                    ui_font,
                    c_text,
                    c_text_sec,
                    if de {
                        "VEXEL OS Installation"
                    } else {
                        "Installing VEXEL OS"
                    },
                    &phase.label(de),
                );

                let mut y = cy_top + 70.0 * scale;
                // Progress bar
                let bar_h = 12.0 * scale;
                canvas.fill_rounded_rect(cx, y, cw, bar_h, 6.0 * scale, c_surface);
                let fill_col = match phase {
                    InstallPhase::Completed => c_ok,
                    InstallPhase::Failed => c_err,
                    InstallPhase::Cancelled => c_warn,
                    _ => c_accent,
                };
                let fill_w = (cw * phase.progress_fraction()).max(16.0 * scale);
                canvas.fill_rounded_rect(cx, y, fill_w, bar_h, 6.0 * scale, fill_col);

                if state.installing {
                    let elapsed = state
                        .install_started_at
                        .map(|t| t.elapsed().as_secs_f32())
                        .unwrap_or(0.0);
                    draw_spinner(
                        canvas,
                        cx + cw - 14.0 * scale,
                        cy_top + 16.0 * scale,
                        10.0 * scale,
                        2.5 * scale,
                        elapsed,
                        c_accent,
                    );
                }
                y += 28.0 * scale;

                // Why it stopped: the error, or what a cancel left behind.
                let notice: Option<(String, Color)> =
                    match (&state.install_error, state.cancel_outcome) {
                        (Some(err), _) => Some((err.clone(), c_err)),
                        (None, Some(outcome)) if phase == InstallPhase::Cancelled => {
                            let mut text = vexel_i18n::t(if outcome.disk_touched {
                                "install.cancel.done_touched"
                            } else {
                                "install.cancel.done_untouched"
                            });
                            if !outcome.released {
                                text.push(' ');
                                text.push_str(&vexel_i18n::t("install.cancel.not_released"));
                            }
                            Some((text, c_warn))
                        }
                        _ if phase == InstallPhase::Completed && state.tpm2_left_to_set_up() => {
                            Some((vexel_i18n::t("install.tpm.finish_setup"), c_accent))
                        }
                        _ => None,
                    };
                if let Some((ref err, c_err)) = notice {
                    let err_style = TextStyle {
                        font_family: ui_font,
                        size: 12.0 * scale,
                        bold: true,
                        color: c_err,
                        align: TextAlign::Left,
                        ..Default::default()
                    };
                    let err_w = (cw - 24.0 * scale) as i32;
                    let text_h = text_engine
                        .measure_wrapped_height(err, err_w, 1.25, err_style)
                        .min((140.0 * scale) as i32);
                    let err_h = (text_h as f32 + 20.0 * scale).max(38.0 * scale);
                    canvas.fill_rounded_rect(cx, y, cw, err_h, 8.0 * scale, c_err.with_alpha(38));
                    canvas.stroke_rounded_rect(cx, y, cw, err_h, 8.0 * scale, 1.0 * scale, c_err);
                    text_engine.draw_text_wrapped(
                        canvas,
                        err,
                        (cx + 12.0 * scale) as i32,
                        (y + (err_h - text_h as f32) * 0.5) as i32,
                        err_w,
                        text_h,
                        1.25,
                        err_style,
                    );
                    y += err_h + 12.0 * scale;
                }

                // Live-Log toggle & scrollable monospace terminal box
                let log_toggle_r = UiRect::new(cx, y, 210.0 * scale, 26.0 * scale);
                draw_secondary_btn(
                    canvas,
                    text_engine,
                    log_toggle_r,
                    if state.show_live_log {
                        if de {
                            "▾ Live-Log ausblenden"
                        } else {
                            "▾ Hide Live Log"
                        }
                    } else if de {
                        "▸ Live-Log anzeigen"
                    } else {
                        "▸ Show Live Log"
                    },
                    hovered == Some(HitAction::ToggleLiveLog),
                    scale,
                    mono_font,
                    c_surface,
                    c_surface_alt,
                    c_border,
                    c_text_sec,
                );
                hits.push((log_toggle_r, HitAction::ToggleLiveLog));
                y += 34.0 * scale;

                if state.show_live_log {
                    let log_h = (content_bottom - y).max(120.0 * scale);
                    canvas.fill_rounded_rect(cx, y, cw, log_h, 8.0 * scale, c_surface_alt);
                    canvas.stroke_rounded_rect(
                        cx,
                        y,
                        cw,
                        log_h,
                        8.0 * scale,
                        1.0 * scale,
                        c_border,
                    );

                    let line_h = 16.5 * scale;
                    let visible = ((log_h - 16.0 * scale) / line_h).max(1.0) as usize;
                    let total = state.install_logs.len();
                    let max_log_scroll = total.saturating_sub(visible);
                    state.log_scroll = state.log_scroll.min(max_log_scroll);
                    let start = total.saturating_sub(visible + state.log_scroll);
                    let end = (start + visible).min(total);
                    for (row, line) in state.install_logs[start..end].iter().enumerate() {
                        text_engine.draw_text_ellipsized(
                            canvas,
                            line,
                            (cx + 10.0 * scale) as i32,
                            (y + 8.0 * scale + row as f32 * line_h) as i32,
                            (cw - 20.0 * scale) as i32,
                            line_h as i32,
                            TextStyle {
                                font_family: mono_font,
                                monospace: true,
                                size: 11.0 * scale,
                                color: if line.starts_with("ERROR:") {
                                    c_err
                                } else {
                                    c_text_sec
                                },
                                align: TextAlign::Left,
                                ..Default::default()
                            },
                        );
                    }
                }
            } else {
                let prev_label = if state.show_config_preview {
                    if de {
                        "Zurück zur Übersicht"
                    } else {
                        "Back to Summary"
                    }
                } else if de {
                    "Konfiguration anzeigen"
                } else {
                    "Preview NixOS Config"
                };
                let (prev_btn_r, header_bottom) = draw_header_with_action(
                    canvas,
                    text_engine,
                    cx,
                    cy_top,
                    cw,
                    scale,
                    ui_font,
                    c_text,
                    c_text_sec,
                    if de {
                        "Zusammenfassung & Vorschau"
                    } else {
                        "Summary & Config Preview"
                    },
                    if de {
                        "Prüfe deine Einstellungen oder inspiziere die generierte NixOS-Flake."
                    } else {
                        "Review your choices or inspect the generated NixOS flake before installing."
                    },
                    prev_label,
                );
                draw_secondary_btn(
                    canvas,
                    text_engine,
                    prev_btn_r,
                    prev_label,
                    hovered == Some(HitAction::ToggleConfigPreview),
                    scale,
                    ui_font,
                    if state.show_config_preview {
                        c_surface_alt
                    } else {
                        c_surface
                    },
                    c_surface_alt,
                    if state.show_config_preview {
                        c_accent
                    } else {
                        c_border
                    },
                    c_text,
                );
                hits.push((prev_btn_r, HitAction::ToggleConfigPreview));

                let mut y = (cy_top + 64.0 * scale).max(header_bottom + 14.0 * scale);
                if state.show_config_preview {
                    let preview = state.preview_text();
                    let lines: Vec<&str> = preview.lines().collect();
                    let box_h = (content_bottom - y).max(160.0 * scale);
                    canvas.fill_rounded_rect(cx, y, cw, box_h, 8.0 * scale, c_surface_alt);
                    canvas.stroke_rounded_rect(
                        cx,
                        y,
                        cw,
                        box_h,
                        8.0 * scale,
                        1.0 * scale,
                        c_border,
                    );

                    let line_h = 16.0 * scale;
                    let visible = ((box_h - 16.0 * scale) / line_h).max(1.0) as usize;
                    let max_scroll = lines.len().saturating_sub(visible);
                    state.preview_scroll = state.preview_scroll.min(max_scroll);
                    for (row, line) in lines
                        .iter()
                        .skip(state.preview_scroll)
                        .take(visible)
                        .enumerate()
                    {
                        text_engine.draw_text_ellipsized(
                            canvas,
                            line,
                            (cx + 12.0 * scale) as i32,
                            (y + 8.0 * scale + row as f32 * line_h) as i32,
                            (cw - 24.0 * scale) as i32,
                            line_h as i32,
                            TextStyle {
                                font_family: mono_font,
                                monospace: true,
                                size: 11.0 * scale,
                                color: if line.trim_start().starts_with('#') {
                                    c_accent
                                } else {
                                    c_text_sec
                                },
                                align: TextAlign::Left,
                                ..Default::default()
                            },
                        );
                    }
                } else {
                    let dual_parts = match &state.plan.partition_mode {
                        PartitionMode::ExistingPartitions {
                            esp_partition,
                            root_partition,
                        } => Some((esp_partition.clone(), root_partition.clone())),
                        PartitionMode::EraseDisk => None,
                    };
                    let root_desc = state.selected_root_partition().map(|p| {
                        format!(
                            "{} ({}, {}{})",
                            p.path,
                            format_bytes(p.size_bytes),
                            p.fstype
                                .as_deref()
                                .unwrap_or(if de { "leer" } else { "empty" }),
                            p.label
                                .as_deref()
                                .map(|l| format!(", „{l}“"))
                                .unwrap_or_default()
                        )
                    });
                    // Same wording as on the disk page (model, path, size): a bare
                    // /dev name says little about which disk is about to be erased.
                    let target_disk_desc = state
                        .selected_disk_idx
                        .and_then(|i| state.probe.disks.get(i))
                        .filter(|d| d.path == state.plan.disk_device)
                        .map(|d| format!("{}, {}", d.display_title(), format_bytes(d.size_bytes)))
                        .unwrap_or_else(|| state.plan.disk_device.clone());
                    let warn_txt = match (&dual_parts, &root_desc) {
                        (Some(_), Some(root)) => {
                            if de {
                                format!("ACHTUNG: Partition {root} wird gelöscht. Alle anderen Partitionen bleiben erhalten.")
                            } else {
                                format!("WARNING: Partition {root} will be erased. All other partitions are kept.")
                            }
                        }
                        (Some((_, root)), None) => {
                            if de {
                                format!("ACHTUNG: Partition {root} wird gelöscht.")
                            } else {
                                format!("WARNING: Partition {root} will be erased.")
                            }
                        }
                        (None, _) => {
                            if de {
                                format!(
                                    "ACHTUNG: Alle Daten auf {target_disk_desc} werden vollständig gelöscht!"
                                )
                            } else {
                                format!(
                                    "WARNING: All data on {target_disk_desc} will be permanently erased!"
                                )
                            }
                        }
                    };
                    // Destructive disk warning banner. Wrapped, never cut off: "will be erased"
                    // stands at the end, after a disk name of any length.
                    let warn_style = TextStyle {
                        font_family: ui_font,
                        size: 13.0 * scale,
                        bold: true,
                        color: c_err,
                        align: TextAlign::Left,
                        ..Default::default()
                    };
                    let warn_w = (cw - 28.0 * scale) as i32;
                    let text_h =
                        text_engine.measure_wrapped_height(&warn_txt, warn_w, 1.25, warn_style);
                    let warn_h = (text_h as f32 + 20.0 * scale).max(46.0 * scale);
                    canvas.fill_rounded_rect(cx, y, cw, warn_h, 8.0 * scale, c_err.with_alpha(32));
                    canvas.stroke_rounded_rect(cx, y, cw, warn_h, 8.0 * scale, 1.2 * scale, c_err);
                    text_engine.draw_text_wrapped(
                        canvas,
                        &warn_txt,
                        (cx + 14.0 * scale) as i32,
                        (y + (warn_h - text_h as f32) * 0.5) as i32,
                        warn_w,
                        text_h,
                        1.25,
                        warn_style,
                    );
                    y += warn_h + 14.0 * scale;

                    // Summary rows
                    let fs_desc = format!(
                        "{}{}",
                        state.plan.filesystem.label(),
                        if state.plan.encrypt_luks {
                            " + LUKS2"
                        } else {
                            ""
                        }
                    );
                    let mut profs = vec!["desktop"];
                    if state.plan.profile_dev {
                        profs.push("dev");
                    }
                    if state.plan.profile_gaming {
                        profs.push("gaming");
                    }
                    let effective_extras: Vec<&str> = state
                        .plan
                        .extra_packages
                        .iter()
                        .map(|s| s.as_str())
                        .filter(|attr| {
                            !OPTIONAL_APPS
                                .iter()
                                .find(|a| a.attr == *attr)
                                .is_some_and(|a| a.is_included_in_plan(&state.plan))
                        })
                        .collect();
                    let extras_desc = if effective_extras.is_empty() {
                        String::new()
                    } else {
                        format!(" + {}", effective_extras.join(", "))
                    };
                    let summary_rows = [
                        match &dual_parts {
                            Some((esp, root)) => (
                                "Dual-Boot",
                                if de {
                                    format!("Root: {root} (wird formatiert) · EFI: {esp} (bleibt)")
                                } else {
                                    format!("Root: {root} (formatted) · EFI: {esp} (kept)")
                                },
                            ),
                            None => (
                                if de {
                                    "Ziel-Datenträger"
                                } else {
                                    "Target Disk"
                                },
                                target_disk_desc.clone(),
                            ),
                        },
                        (if de { "Dateisystem" } else { "Filesystem" }, fs_desc),
                        (
                            if de {
                                "Computer & Benutzer"
                            } else {
                                "Host & User"
                            },
                            format!(
                                "{} @ {} ({}: {})",
                                state.plan.username,
                                state.plan.host_name,
                                if de {
                                    "automatische Anmeldung"
                                } else {
                                    "auto-login"
                                },
                                match (state.plan.auto_login, de) {
                                    (true, true) => "an",
                                    (true, false) => "on",
                                    (false, true) => "aus",
                                    (false, false) => "off",
                                }
                            ),
                        ),
                        (
                            if de {
                                "Region & Tastatur"
                            } else {
                                "Region & Keyboard"
                            },
                            format!(
                                "{} · {} · {}",
                                state.plan.locale, state.plan.time_zone, state.plan.kb_layout
                            ),
                        ),
                        (
                            "Hardware & Theme",
                            format!(
                                "GPU: {}{}{} · Laptop: {} · Theme: {}",
                                // "Auto (Generic / Mesa)" -> "Auto": with the note the theme did not fit.
                                state
                                    .plan
                                    .gpu
                                    .label()
                                    .split(" (")
                                    .next()
                                    .unwrap_or_default(),
                                match state.plan.gpu_preset() {
                                    "nvidia-legacy-580" => " 580",
                                    _ => "",
                                },
                                // Hybrid machine: the integrated GPU drives the screens.
                                match state.plan.prime_offload().map(|p| p.integrated) {
                                    Some(GpuVendor::Amd) => " + PRIME (AMD)",
                                    Some(_) => " + PRIME (Intel)",
                                    None => "",
                                },
                                match (state.plan.laptop, de) {
                                    (true, true) => "ja",
                                    (true, false) => "yes",
                                    (false, true) => "nein",
                                    (false, false) => "no",
                                },
                                state.plan.theme
                            ),
                        ),
                        (
                            if de {
                                "Profile & Apps"
                            } else {
                                "Profiles & Apps"
                            },
                            format!(
                                "{}{} · {}",
                                profs.join(", "),
                                extras_desc,
                                if state.plan.offline_mode {
                                    "Offline ISO"
                                } else {
                                    "Online"
                                }
                            ),
                        ),
                    ];

                    let card_h = summary_rows.len() as f32 * 38.0 * scale + 16.0 * scale;
                    canvas.fill_rect(cx, y, cw, 1.0, c_border.with_alpha(145));
                    canvas.fill_rect(cx, y + card_h, cw, 1.0, c_border.with_alpha(145));

                    for (idx, (k, v)) in summary_rows.iter().enumerate() {
                        let ry = y + 8.0 * scale + idx as f32 * 38.0 * scale;
                        text_engine.draw_text(
                            canvas,
                            k,
                            (cx + 16.0 * scale) as i32,
                            ry as i32,
                            (180.0 * scale) as i32,
                            (34.0 * scale) as i32,
                            TextStyle {
                                font_family: ui_font,
                                size: 12.5 * scale,
                                bold: true,
                                color: c_muted,
                                align: TextAlign::Left,
                                ..Default::default()
                            },
                        );
                        text_engine.draw_text_ellipsized(
                            canvas,
                            v,
                            (cx + 204.0 * scale) as i32,
                            ry as i32,
                            (cw - 220.0 * scale) as i32,
                            (34.0 * scale) as i32,
                            TextStyle {
                                font_family: ui_font,
                                size: 12.5 * scale,
                                color: c_text,
                                align: TextAlign::Left,
                                ..Default::default()
                            },
                        );
                    }
                }
            }
        }
    }

    // ── Bottom footer bar (Design B bg_deep + top hairline) ──
    let fy = h - foot_h;
    canvas.fill_rect_fast(
        side_w as i32,
        fy as i32,
        (w - side_w) as i32,
        foot_h as i32,
        c_surface_alt,
    );
    canvas.fill_rect_fast(side_w as i32, fy as i32, (w - side_w) as i32, 1, c_border);

    if let Some(ref verr) = state.validation_error {
        // Up to three lines: these messages say why nothing happened, so they must
        // not be cut off.
        let verr_style = TextStyle {
            font_family: ui_font,
            size: 12.0 * scale,
            bold: true,
            color: c_err,
            align: TextAlign::Left,
            ..Default::default()
        };
        let verr_w = (cw - 290.0 * scale).max(120.0) as i32;
        let verr_h = text_engine
            .measure_wrapped_height(verr, verr_w, 1.25, verr_style)
            .min((foot_h - 8.0 * scale) as i32);
        text_engine.draw_text_wrapped(
            canvas,
            verr,
            cx as i32,
            (fy + (foot_h - verr_h as f32) * 0.5) as i32,
            verr_w,
            verr_h,
            1.25,
            verr_style,
        );
    }

    let btn_h = 36.0 * scale;
    let by = fy + (foot_h - btn_h) * 0.5;
    let right_edge = w - pad;

    if state.phase == Some(InstallPhase::Completed) {
        let rb_w = 170.0 * scale;
        let rb_r = UiRect::new(right_edge - rb_w, by, rb_w, btn_h);
        draw_primary_btn(
            canvas,
            text_engine,
            rb_r,
            if de {
                "Jetzt neu starten"
            } else {
                "Reboot Now"
            },
            hovered == Some(HitAction::Reboot),
            scale,
            ui_font,
            c_ok,
            c_accent_txt,
        );
        hits.push((rb_r, HitAction::Reboot));

        let cl_w = 110.0 * scale;
        let cl_r = UiRect::new(rb_r.x - cl_w - 10.0 * scale, by, cl_w, btn_h);
        draw_secondary_btn(
            canvas,
            text_engine,
            cl_r,
            if de { "Schließen" } else { "Close" },
            hovered == Some(HitAction::CloseApp),
            scale,
            ui_font,
            c_bg,
            c_surface_alt,
            c_border,
            c_text,
        );
        hits.push((cl_r, HitAction::CloseApp));
    } else if state.installing {
        // Cancelling is offered until the boot loader is being installed; from
        // then on finishing is the safer way out (see CancelToken).
        if state.can_cancel_install() {
            let label = vexel_i18n::t("install.cancel.button");
            let cancel_w =
                secondary_btn_width(text_engine, &label, scale, ui_font, 150.0 * scale).min(cw);
            let cancel_r = UiRect::new(right_edge - cancel_w, by, cancel_w, btn_h);
            draw_secondary_btn(
                canvas,
                text_engine,
                cancel_r,
                &label,
                hovered == Some(HitAction::CancelInstall),
                scale,
                ui_font,
                c_bg,
                c_surface_alt,
                c_border,
                c_text,
            );
            hits.push((cancel_r, HitAction::CancelInstall));
        } else {
            let note = vexel_i18n::t(if state.cancelling {
                "install.cancel.in_progress"
            } else {
                "install.cancel.not_now"
            });
            text_engine.draw_text_ellipsized(
                canvas,
                &note,
                cx as i32,
                by as i32,
                cw as i32,
                btn_h as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.0 * scale,
                    bold: true,
                    color: if state.cancelling { c_warn } else { c_text_sec },
                    align: TextAlign::Right,
                    ..Default::default()
                },
            );
        }
    } else {
        let primary_w = 160.0 * scale;
        let primary_r = UiRect::new(right_edge - primary_w, by, primary_w, btn_h);

        if state.step == WizardStep::Summary {
            draw_primary_btn(
                canvas,
                text_engine,
                primary_r,
                if de {
                    "Jetzt installieren"
                } else {
                    "Install Now"
                },
                hovered == Some(HitAction::StartInstall),
                scale,
                ui_font,
                c_accent,
                c_accent_txt,
            );
            hits.push((primary_r, HitAction::StartInstall));
        } else {
            draw_primary_btn(
                canvas,
                text_engine,
                primary_r,
                if de { "Weiter →" } else { "Next →" },
                hovered == Some(HitAction::Next),
                scale,
                ui_font,
                c_accent,
                c_accent_txt,
            );
            hits.push((primary_r, HitAction::Next));
        }

        if current_step_idx > 0 {
            let back_w = 112.0 * scale;
            let back_r = UiRect::new(primary_r.x - back_w - 10.0 * scale, by, back_w, btn_h);
            draw_secondary_btn(
                canvas,
                text_engine,
                back_r,
                if de { "← Zurück" } else { "← Back" },
                hovered == Some(HitAction::Back),
                scale,
                ui_font,
                c_bg,
                c_surface_alt,
                c_border,
                c_text,
            );
            hits.push((back_r, HitAction::Back));
        }
    }

    draw_keyboard_focus(canvas, &hits, state, scale, c_text);

    // Floating searchable dropdown overlay (rendered last on top of all widgets)
    if let Some((kind, anchor)) = dropdown_anchor {
        // Click anywhere outside closes the dropdown without hitting widgets underneath
        hits.push((UiRect::new(0.0, 0.0, w, h), HitAction::CloseDropdown));

        let items = state.filtered_dropdown_items(kind);
        let row_h = 30.0 * scale;
        let search_h = 32.0 * scale;
        let pad_d = 8.0 * scale;
        let max_vis = 6usize;
        let vis_rows = items.len().clamp(1, max_vis);
        let pop_w = anchor.w.max(260.0 * scale);
        let pop_h = pad_d * 2.0 + search_h + 6.0 * scale + vis_rows as f32 * row_h;
        let pop_x = anchor.x.min(w - pop_w - 12.0 * scale).max(12.0 * scale);
        let below_y = anchor.y + anchor.h + 4.0 * scale;
        let pop_y = if below_y + pop_h <= h - 10.0 * scale {
            below_y
        } else {
            (anchor.y - pop_h - 4.0 * scale).max(10.0 * scale)
        };

        // Subtle drop shadow + elevated panel
        canvas.fill_rounded_rect(
            pop_x + 2.0 * scale,
            pop_y + 4.0 * scale,
            pop_w,
            pop_h,
            8.0 * scale,
            Color::rgba(0, 0, 0, 120),
        );
        canvas.fill_rounded_rect(pop_x, pop_y, pop_w, pop_h, 8.0 * scale, c_surface);
        canvas.stroke_rounded_rect(
            pop_x,
            pop_y,
            pop_w,
            pop_h,
            8.0 * scale,
            1.4 * scale,
            c_accent,
        );

        // Search input
        let sr = UiRect::new(pop_x + pad_d, pop_y + pad_d, pop_w - pad_d * 2.0, search_h);
        let ph = if de {
            "Tippen zum Filtern…"
        } else {
            "Type to filter…"
        };
        let _ = state.dropdown_filter.render(
            canvas,
            text_engine,
            sr.x,
            sr.y,
            sr.w,
            sr.h,
            scale,
            theme,
            ph,
            12.0 * scale,
            None,
        );
        hits.push((sr, HitAction::FocusField(ActiveField::DropdownFilter)));

        let list_y = sr.y + sr.h + 6.0 * scale;
        let total = items.len();
        let max_scroll = total.saturating_sub(max_vis);
        if state.dropdown_scroll > max_scroll {
            state.dropdown_scroll = max_scroll;
        }
        if total > 0 && state.dropdown_highlight >= total {
            state.dropdown_highlight = total - 1;
        }
        if total == 0 {
            text_engine.draw_text(
                canvas,
                if de { "Keine Treffer" } else { "No matches" },
                (pop_x + pad_d + 6.0 * scale) as i32,
                list_y as i32,
                (pop_w - pad_d * 2.0) as i32,
                row_h as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 12.0 * scale,
                    color: c_muted,
                    align: TextAlign::Left,
                    ..Default::default()
                },
            );
        } else {
            let has_sb = total > max_vis;
            let sb_w = if has_sb { 6.0 * scale } else { 0.0 };
            let item_w = pop_w - pad_d * 2.0 - if has_sb { sb_w + 6.0 * scale } else { 0.0 };
            let start = state.dropdown_scroll;
            let end = (start + max_vis).min(total);
            for (vis_i, filt_idx) in (start..end).enumerate() {
                let (orig_idx, ref label) = items[filt_idx];
                let ir = UiRect::new(
                    pop_x + pad_d,
                    list_y + vis_i as f32 * row_h,
                    item_w,
                    row_h - 2.0 * scale,
                );
                let act = HitAction::SelectDropdownItem(kind, orig_idx);
                let is_hov = hovered == Some(act);
                let is_hl = filt_idx == state.dropdown_highlight;
                let is_curr = match kind {
                    DropdownKind::Locale => LOCALE_OPTIONS
                        .get(orig_idx)
                        .is_some_and(|(c, _, _)| *c == state.plan.locale),
                    DropdownKind::Timezone => state
                        .timezones
                        .get(orig_idx)
                        .is_some_and(|tz| tz == &state.plan.time_zone),
                    DropdownKind::Keyboard => orig_idx == state.selected_kb_preset,
                };
                if is_hov || is_hl {
                    canvas.fill_rounded_rect(
                        ir.x,
                        ir.y,
                        ir.w,
                        ir.h,
                        5.0 * scale,
                        c_accent.with_alpha(55),
                    );
                } else if is_curr {
                    canvas.fill_rounded_rect(ir.x, ir.y, ir.w, ir.h, 5.0 * scale, c_surface_alt);
                }
                text_engine.draw_text_ellipsized(
                    canvas,
                    label,
                    (ir.x + 8.0 * scale) as i32,
                    ir.y as i32,
                    (ir.w - 28.0 * scale) as i32,
                    ir.h as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 12.0 * scale,
                        bold: is_curr,
                        color: c_text,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
                if is_curr {
                    text_engine.draw_text(
                        canvas,
                        "✓",
                        (ir.x + ir.w - 22.0 * scale) as i32,
                        ir.y as i32,
                        (18.0 * scale) as i32,
                        ir.h as i32,
                        TextStyle {
                            font_family: ui_font,
                            size: 12.0 * scale,
                            bold: true,
                            color: c_accent,
                            align: TextAlign::Center,
                            ..Default::default()
                        },
                    );
                }
                hits.push((ir, act));
            }
            if has_sb {
                let track_x = pop_x + pop_w - pad_d - sb_w;
                let track_h = (vis_rows as f32 * row_h - 2.0 * scale).max(20.0 * scale);
                canvas.fill_rounded_rect(
                    track_x,
                    list_y,
                    sb_w,
                    track_h,
                    sb_w * 0.5,
                    c_bg.with_alpha(140),
                );
                let thumb_h = (track_h * (max_vis as f32 / total as f32)).max(22.0 * scale);
                let frac = if max_scroll > 0 {
                    state.dropdown_scroll as f32 / max_scroll as f32
                } else {
                    0.0
                };
                canvas.fill_rounded_rect(
                    track_x,
                    list_y + (track_h - thumb_h) * frac,
                    sb_w,
                    thumb_h,
                    sb_w * 0.5,
                    c_accent.with_alpha(180),
                );
            }
        }
    }

    // Confirmation dialog: above everything, and nothing below it reacts.
    if let Some((title, body, confirm, dismiss, destructive)) = state.dialog_texts() {
        hits.push((UiRect::new(0.0, 0.0, w, h), HitAction::DialogBackdrop));
        let (confirm_r, dismiss_r) = draw_confirm_modal(
            canvas,
            text_engine,
            w,
            h,
            scale,
            theme,
            &title,
            &body,
            &confirm,
            &dismiss,
            destructive,
            hovered == Some(HitAction::DialogConfirm),
            hovered == Some(HitAction::DialogDismiss),
        );
        hits.push((dismiss_r, HitAction::DialogDismiss));
        hits.push((confirm_r, HitAction::DialogConfirm));
        let focus_r = if state.dialog_focus_confirm {
            confirm_r
        } else {
            dismiss_r
        };
        draw_focus_ring(canvas, focus_r, scale, c_text);
    }

    RenderedFrame { hits }
}

/// Marks the control the keyboard acts on.
fn draw_focus_ring(canvas: &mut Canvas, r: UiRect, scale: f32, color: Color) {
    let gap = 2.0 * scale;
    canvas.stroke_rounded_rect(
        r.x - gap,
        r.y - gap,
        r.w + gap * 2.0,
        r.h + gap * 2.0,
        7.0 * scale,
        2.0 * scale,
        color,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_header(
    canvas: &mut Canvas,
    text_engine: &mut TextEngine,
    x: f32,
    y: f32,
    w: f32,
    scale: f32,
    font: Option<&str>,
    c_text: Color,
    c_sec: Color,
    title: &str,
    subtitle: &str,
) {
    text_engine.draw_text(
        canvas,
        title,
        x as i32,
        y as i32,
        w as i32,
        (30.0 * scale) as i32,
        TextStyle {
            font_family: font,
            size: 22.0 * scale,
            bold: true,
            color: c_text,
            align: TextAlign::Left,
            ..Default::default()
        },
    );
    text_engine.draw_text_ellipsized(
        canvas,
        subtitle,
        x as i32,
        (y + 32.0 * scale) as i32,
        w as i32,
        (22.0 * scale) as i32,
        TextStyle {
            font_family: font,
            size: 13.0 * scale,
            color: c_sec,
            align: TextAlign::Left,
            ..Default::default()
        },
    );
}

/// Width a secondary button needs for `label` (label + padding), never below `min_w`.
fn secondary_btn_width(
    text_engine: &mut TextEngine,
    label: &str,
    scale: f32,
    font: Option<&str>,
    min_w: f32,
) -> f32 {
    let label_w = text_engine.measure_width(
        label,
        TextStyle {
            font_family: font,
            size: 12.0 * scale,
            ..Default::default()
        },
    );
    (label_w + 32.0 * scale).max(min_w)
}

/// Page header with an action button on the right (e.g. "Re-scan"). Title and subtitle
/// keep clear of the button (the subtitle wraps onto a second line instead of running
/// underneath it). Returns the button rect and the y below the header.
#[allow(clippy::too_many_arguments)]
fn draw_header_with_action(
    canvas: &mut Canvas,
    text_engine: &mut TextEngine,
    x: f32,
    y: f32,
    w: f32,
    scale: f32,
    font: Option<&str>,
    c_text: Color,
    c_sec: Color,
    title: &str,
    subtitle: &str,
    action_label: &str,
) -> (UiRect, f32) {
    let btn_w = secondary_btn_width(text_engine, action_label, scale, font, 120.0 * scale);
    let btn_h = 32.0 * scale;
    let gap = 20.0 * scale;
    let text_w = (w - btn_w - gap).max(120.0 * scale);
    let btn_r = UiRect::new(x + w - btn_w, y, btn_w, btn_h);
    text_engine.draw_text_ellipsized(
        canvas,
        title,
        x as i32,
        y as i32,
        text_w as i32,
        (30.0 * scale) as i32,
        TextStyle {
            font_family: font,
            size: 22.0 * scale,
            bold: true,
            color: c_text,
            align: TextAlign::Left,
            ..Default::default()
        },
    );
    let sub_style = TextStyle {
        font_family: font,
        size: 13.0 * scale,
        color: c_sec,
        align: TextAlign::Left,
        ..Default::default()
    };
    let sub_y = y + 34.0 * scale;
    let line_h = 20.0 * scale;
    let sub_h = text_engine
        .measure_wrapped_height(subtitle, text_w as i32, 1.25, sub_style)
        .clamp(line_h as i32, (2.0 * line_h) as i32);
    text_engine.draw_text_wrapped(
        canvas,
        subtitle,
        x as i32,
        sub_y as i32,
        text_w as i32,
        sub_h,
        1.25,
        sub_style,
    );
    (btn_r, sub_y + sub_h as f32)
}

#[allow(clippy::too_many_arguments)]
fn draw_section_label(
    canvas: &mut Canvas,
    text_engine: &mut TextEngine,
    x: f32,
    y: f32,
    w: f32,
    scale: f32,
    font: Option<&str>,
    color: Color,
    label: &str,
) {
    text_engine.draw_text(
        canvas,
        &label.to_uppercase(),
        x as i32,
        y as i32,
        w as i32,
        (16.0 * scale) as i32,
        TextStyle {
            font_family: font,
            size: 10.2 * scale,
            bold: true,
            color,
            align: TextAlign::Left,
            ..Default::default()
        },
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_secondary_btn(
    canvas: &mut Canvas,
    text_engine: &mut TextEngine,
    r: UiRect,
    label: &str,
    hovered: bool,
    scale: f32,
    font: Option<&str>,
    c_surface: Color,
    c_surface_alt: Color,
    c_border: Color,
    c_text: Color,
) {
    let bg = if hovered { c_surface_alt } else { c_surface };
    canvas.fill_rounded_rect(r.x, r.y, r.w, r.h, 5.0 * scale, bg);
    canvas.stroke_rounded_rect(
        r.x,
        r.y,
        r.w,
        r.h,
        5.0 * scale,
        1.0 * scale,
        if hovered {
            c_text.with_alpha(150)
        } else {
            c_border
        },
    );
    text_engine.draw_text_ellipsized(
        canvas,
        label,
        (r.x + 8.0 * scale) as i32,
        r.y as i32,
        (r.w - 16.0 * scale) as i32,
        r.h as i32,
        TextStyle {
            font_family: font,
            size: 12.0 * scale,
            color: c_text,
            align: TextAlign::Center,
            ..Default::default()
        },
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_select_field(
    canvas: &mut Canvas,
    text_engine: &mut TextEngine,
    r: UiRect,
    value: &str,
    is_open: bool,
    hovered: bool,
    scale: f32,
    font: Option<&str>,
    c_surface: Color,
    c_surface_alt: Color,
    c_border: Color,
    c_accent: Color,
    c_text: Color,
    c_muted: Color,
) {
    let bg = if is_open || hovered {
        c_surface_alt
    } else {
        c_surface.with_alpha(90)
    };
    let border = if is_open {
        c_accent
    } else if hovered {
        c_muted
    } else {
        c_border
    };
    canvas.fill_rounded_rect(r.x, r.y, r.w, r.h, 5.0 * scale, bg);
    canvas.stroke_rounded_rect(
        r.x,
        r.y,
        r.w,
        r.h,
        5.0 * scale,
        if is_open { 1.4 * scale } else { 1.0 * scale },
        border,
    );
    text_engine.draw_text_ellipsized(
        canvas,
        value,
        (r.x + 11.0 * scale) as i32,
        r.y as i32,
        (r.w - 34.0 * scale) as i32,
        r.h as i32,
        TextStyle {
            font_family: font,
            size: 12.2 * scale,
            color: c_text,
            align: TextAlign::Left,
            ..Default::default()
        },
    );
    text_engine.draw_text(
        canvas,
        if is_open { "▴" } else { "▾" },
        (r.x + r.w - 24.0 * scale) as i32,
        r.y as i32,
        (18.0 * scale) as i32,
        r.h as i32,
        TextStyle {
            font_family: font,
            size: 11.5 * scale,
            color: if is_open { c_accent } else { c_muted },
            align: TextAlign::Center,
            ..Default::default()
        },
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_radio_card(
    canvas: &mut Canvas,
    text_engine: &mut TextEngine,
    r: UiRect,
    title: &str,
    subtitle: &str,
    selected: bool,
    hovered: bool,
    scale: f32,
    font: Option<&str>,
    c_surface: Color,
    c_surface_alt: Color,
    c_border: Color,
    c_accent: Color,
    c_text: Color,
    c_text_sec: Color,
) {
    let bg = if selected {
        c_accent.with_alpha(22)
    } else if hovered {
        c_surface.with_alpha(120)
    } else {
        Color::rgba(0, 0, 0, 0)
    };
    let _ = c_surface_alt;
    let border = if selected { c_accent } else { c_border };
    if bg.a > 0 {
        canvas.fill_rounded_rect(r.x, r.y, r.w, r.h, 6.0 * scale, bg);
    }
    canvas.stroke_rounded_rect(
        r.x,
        r.y,
        r.w,
        r.h,
        6.0 * scale,
        if selected { 1.5 * scale } else { 1.0 * scale },
        border,
    );

    let rad_sz = 14.0 * scale;
    let rx = r.x + 12.0 * scale;
    let ry = r.y + (r.h - rad_sz) * 0.5;
    canvas.stroke_rounded_rect(
        rx,
        ry,
        rad_sz,
        rad_sz,
        rad_sz * 0.5,
        1.4 * scale,
        if selected { c_accent } else { c_border },
    );
    if selected {
        let dot = 6.0 * scale;
        canvas.fill_rounded_rect(
            rx + (rad_sz - dot) * 0.5,
            ry + (rad_sz - dot) * 0.5,
            dot,
            dot,
            dot * 0.5,
            c_accent,
        );
    }

    let tx = rx + rad_sz + 10.0 * scale;
    let tw = (r.w - (tx - r.x) - 10.0 * scale).max(60.0 * scale);
    text_engine.draw_text_ellipsized(
        canvas,
        title,
        tx as i32,
        (r.y + 8.0 * scale) as i32,
        tw as i32,
        (19.0 * scale) as i32,
        TextStyle {
            font_family: font,
            size: 12.8 * scale,
            bold: true,
            color: if selected { c_accent } else { c_text },
            align: TextAlign::Left,
            ..Default::default()
        },
    );
    text_engine.draw_text_ellipsized(
        canvas,
        subtitle,
        tx as i32,
        (r.y + 28.0 * scale) as i32,
        tw as i32,
        (18.0 * scale) as i32,
        TextStyle {
            font_family: font,
            size: 10.5 * scale,
            color: c_text_sec,
            align: TextAlign::Left,
            ..Default::default()
        },
    );
}

/// Design B Underline Tab Selector (replaces boxed segmented control pills!)
#[allow(clippy::too_many_arguments)]
fn draw_segmented_control(
    canvas: &mut Canvas,
    text_engine: &mut TextEngine,
    r: UiRect,
    items: &[(&str, GpuVendor)],
    selected: GpuVendor,
    hovered: Option<HitAction>,
    scale: f32,
    font: Option<&str>,
    _c_surface: Color,
    _c_surface_alt: Color,
    c_border: Color,
    c_accent: Color,
    c_text: Color,
    _c_accent_txt: Color,
    hits: &mut Vec<(UiRect, HitAction)>,
) {
    // Shared subtle baseline hairline
    canvas.fill_rect(r.x, r.y + r.h - 1.0, r.w, 1.0, c_border.with_alpha(145));

    let seg_w = r.w / items.len().max(1) as f32;
    for (i, &(label, gpu)) in items.iter().enumerate() {
        let sx = r.x + i as f32 * seg_w;
        let sr = UiRect::new(sx, r.y, seg_w, r.h);
        let active = selected == gpu;
        let is_hov = hovered == Some(HitAction::SetGpu(gpu));
        if active {
            canvas.fill_rounded_rect(
                sr.x + 4.0 * scale,
                r.y + r.h - 2.0 * scale,
                (sr.w - 8.0 * scale).max(12.0 * scale),
                2.0 * scale,
                1.0 * scale,
                c_accent,
            );
        } else if is_hov {
            canvas.fill_rect(
                sr.x + 4.0 * scale,
                r.y + r.h - 1.5 * scale,
                (sr.w - 8.0 * scale).max(12.0 * scale),
                1.5 * scale,
                c_border,
            );
        }
        text_engine.draw_text(
            canvas,
            label,
            sr.x as i32,
            (sr.y - 1.0 * scale) as i32,
            sr.w as i32,
            (sr.h - 2.0 * scale) as i32,
            TextStyle {
                font_family: font,
                size: 12.2 * scale,
                bold: active,
                color: if active {
                    c_accent
                } else if is_hov {
                    c_text
                } else {
                    c_text.with_alpha(180)
                },
                align: TextAlign::Center,
                ..Default::default()
            },
        );
        hits.push((sr, HitAction::SetGpu(gpu)));
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_theme_preview_card(
    canvas: &mut Canvas,
    text_engine: &mut TextEngine,
    r: UiRect,
    swatch: &ThemeSwatch,
    active: bool,
    hovered: bool,
    scale: f32,
    font: Option<&str>,
    c_surface: Color,
    c_surface_alt: Color,
    c_border: Color,
    c_accent: Color,
    c_text: Color,
) {
    let card_bg = if active {
        c_accent.with_alpha(22)
    } else if hovered {
        c_surface.with_alpha(120)
    } else {
        Color::rgba(0, 0, 0, 0)
    };
    if card_bg.a > 0 {
        canvas.fill_rounded_rect(r.x, r.y, r.w, r.h, 6.0 * scale, card_bg);
    }
    canvas.stroke_rounded_rect(
        r.x,
        r.y,
        r.w,
        r.h,
        6.0 * scale,
        if active { 1.6 * scale } else { 1.0 * scale },
        if active { c_accent } else { c_border },
    );

    // Miniature desktop preview inside the top portion of the card
    let pad = 7.0 * scale;
    let pv_x = r.x + pad;
    let pv_y = r.y + pad;
    let pv_w = r.w - pad * 2.0;
    let pv_h = r.h - 34.0 * scale;
    let sw_base = Color::from_hex_or(swatch.base, c_surface);
    let sw_mantle = Color::from_hex_or(swatch.mantle, c_surface);
    let sw_surf = Color::from_hex_or(swatch.surface, c_surface_alt);
    let sw_acc = Color::from_hex_or(swatch.accent, c_accent);
    let sw_txt = Color::from_hex_or(swatch.text, c_text);

    canvas.fill_rounded_rect(pv_x, pv_y, pv_w, pv_h, 4.5 * scale, sw_base);
    // Mini taskbar at bottom of preview
    let tb_h = 10.0 * scale;
    canvas.fill_rounded_rect(pv_x, pv_y + pv_h - tb_h, pv_w, tb_h, 2.5 * scale, sw_mantle);
    canvas.fill_rounded_rect(
        pv_x + 4.0 * scale,
        pv_y + pv_h - tb_h + 2.5 * scale,
        10.0 * scale,
        5.0 * scale,
        1.5 * scale,
        sw_acc,
    );
    // Mini window inside preview
    let wx = pv_x + 12.0 * scale;
    let wy = pv_y + 8.0 * scale;
    let ww = (pv_w - 24.0 * scale).max(32.0 * scale);
    let wh = (pv_h - tb_h - 14.0 * scale).max(18.0 * scale);
    canvas.fill_rounded_rect(wx, wy, ww, wh, 3.5 * scale, sw_surf);
    canvas.fill_rounded_rect(
        wx + 5.0 * scale,
        wy + 5.0 * scale,
        ww * 0.48,
        4.0 * scale,
        1.5 * scale,
        sw_txt.with_alpha(180),
    );
    canvas.fill_rounded_rect(
        wx + 5.0 * scale,
        wy + 13.0 * scale,
        ww * 0.34,
        6.0 * scale,
        2.0 * scale,
        sw_acc,
    );
    canvas.stroke_rounded_rect(
        pv_x,
        pv_y,
        pv_w,
        pv_h,
        4.5 * scale,
        0.8 * scale,
        c_border.with_alpha(140),
    );

    // Bottom label row with radio circle
    let foot_y = pv_y + pv_h + 6.0 * scale;
    let rad = 12.0 * scale;
    let rx = r.x + 10.0 * scale;
    let ry = foot_y + 3.0 * scale;
    canvas.stroke_rounded_rect(
        rx,
        ry,
        rad,
        rad,
        rad * 0.5,
        1.4 * scale,
        if active { c_accent } else { c_border },
    );
    if active {
        let dot = 5.5 * scale;
        canvas.fill_rounded_rect(
            rx + (rad - dot) * 0.5,
            ry + (rad - dot) * 0.5,
            dot,
            dot,
            dot * 0.5,
            c_accent,
        );
    }
    text_engine.draw_text_ellipsized(
        canvas,
        swatch.label,
        (rx + rad + 6.0 * scale) as i32,
        foot_y as i32,
        (r.w - rad - 22.0 * scale) as i32,
        (18.0 * scale) as i32,
        TextStyle {
            font_family: font,
            size: 12.0 * scale,
            bold: active,
            color: if active { c_accent } else { c_text },
            align: TextAlign::Left,
            ..Default::default()
        },
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_primary_btn(
    canvas: &mut Canvas,
    text_engine: &mut TextEngine,
    r: UiRect,
    label: &str,
    hovered: bool,
    scale: f32,
    font: Option<&str>,
    c_accent: Color,
    c_accent_txt: Color,
) {
    let bg = if hovered {
        c_accent
    } else {
        c_accent.with_alpha(230)
    };
    canvas.fill_rounded_rect(r.x, r.y, r.w, r.h, 5.0 * scale, bg);
    text_engine.draw_text(
        canvas,
        label,
        r.x as i32,
        r.y as i32,
        r.w as i32,
        r.h as i32,
        TextStyle {
            font_family: font,
            size: 13.0 * scale,
            bold: true,
            color: c_accent_txt,
            align: TextAlign::Center,
            ..Default::default()
        },
    );
}

/// Design B open hairline toggle row with crisp rectangular switch (36x20, radius 5) on the right.
/// Colors for [`draw_option_card`].
#[derive(Clone, Copy)]
struct OptionColors {
    surface: Color,
    surface_alt: Color,
    border: Color,
    accent: Color,
    text: Color,
    text_sec: Color,
    accent_txt: Color,
}

/// Card with a title, a one-line explanation and a switch on the right. Disabled cards
/// are dimmed (the caller does not register a hit for them).
#[allow(clippy::too_many_arguments)]
fn draw_option_card(
    canvas: &mut Canvas,
    text_engine: &mut TextEngine,
    r: UiRect,
    checked: bool,
    enabled: bool,
    title: &str,
    desc: &str,
    hovered: bool,
    scale: f32,
    font: Option<&str>,
    c: OptionColors,
) {
    let bg = if hovered { c.surface_alt } else { c.surface };
    canvas.fill_rounded_rect(r.x, r.y, r.w, r.h, 7.0 * scale, bg);
    canvas.stroke_rounded_rect(
        r.x,
        r.y,
        r.w,
        r.h,
        7.0 * scale,
        1.0 * scale,
        if checked && enabled {
            c.accent.with_alpha(170)
        } else {
            c.border
        },
    );

    let sw_w = 36.0 * scale;
    let sw_h = 20.0 * scale;
    let sw_x = r.x + r.w - sw_w - 12.0 * scale;
    let sw_y = r.y + (r.h - sw_h) * 0.5;
    let on = checked && enabled;
    let track_col = if on {
        c.accent
    } else {
        Color::rgba(0, 0, 0, 45)
    };
    canvas.fill_rounded_rect(sw_x, sw_y, sw_w, sw_h, 5.0 * scale, track_col);
    canvas.stroke_rounded_rect(
        sw_x,
        sw_y,
        sw_w,
        sw_h,
        5.0 * scale,
        1.0 * scale,
        if on { c.accent } else { c.border },
    );
    let pad = 3.0 * scale;
    let thumb_sz = sw_h - pad * 2.0;
    let tx = if on {
        sw_x + sw_w - pad - thumb_sz
    } else {
        sw_x + pad
    };
    canvas.fill_rounded_rect(
        tx,
        sw_y + pad,
        thumb_sz,
        thumb_sz,
        3.0 * scale,
        if on {
            c.accent_txt
        } else {
            c.text.with_alpha(if enabled { 160 } else { 80 })
        },
    );

    let text_x = r.x + 12.0 * scale;
    let text_w = (sw_x - text_x - 10.0 * scale).max(40.0 * scale);
    let title_col = if enabled {
        c.text
    } else {
        c.text.with_alpha(120)
    };
    let desc_col = if enabled {
        c.text_sec
    } else {
        c.text_sec.with_alpha(130)
    };
    let title_h = 18.0 * scale;
    let desc_h = 16.0 * scale;
    let top = r.y + (r.h - title_h - desc_h - 2.0 * scale) * 0.5;
    text_engine.draw_text_ellipsized(
        canvas,
        title,
        text_x as i32,
        top as i32,
        text_w as i32,
        title_h as i32,
        TextStyle {
            font_family: font,
            size: 12.5 * scale,
            bold: true,
            color: title_col,
            align: TextAlign::Left,
            ..Default::default()
        },
    );
    text_engine.draw_text_ellipsized(
        canvas,
        desc,
        text_x as i32,
        (top + title_h + 2.0 * scale) as i32,
        text_w as i32,
        desc_h as i32,
        TextStyle {
            font_family: font,
            size: 11.0 * scale,
            color: desc_col,
            align: TextAlign::Left,
            ..Default::default()
        },
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_checkbox_row(
    canvas: &mut Canvas,
    text_engine: &mut TextEngine,
    r: UiRect,
    checked: bool,
    label: &str,
    hovered: bool,
    scale: f32,
    font: Option<&str>,
    c_surface: Color,
    _c_surface_alt: Color,
    c_border: Color,
    c_accent: Color,
    c_text: Color,
    c_accent_txt: Color,
) {
    if hovered {
        canvas.fill_rounded_rect(r.x, r.y, r.w, r.h, 5.0 * scale, c_surface.with_alpha(110));
    }
    canvas.fill_rect(r.x, r.y + r.h - 1.0, r.w, 1.0, c_border.with_alpha(115));

    let sw_w = 36.0 * scale;
    let sw_h = 20.0 * scale;
    let sw_x = r.x + r.w - sw_w - 4.0 * scale;
    let sw_y = r.y + (r.h - sw_h) * 0.5;

    let track_col = if checked {
        if hovered {
            c_accent.with_alpha(230)
        } else {
            c_accent
        }
    } else if hovered {
        c_surface
    } else {
        Color::rgba(0, 0, 0, 45)
    };
    canvas.fill_rounded_rect(sw_x, sw_y, sw_w, sw_h, 5.0 * scale, track_col);
    canvas.stroke_rounded_rect(
        sw_x,
        sw_y,
        sw_w,
        sw_h,
        5.0 * scale,
        1.0 * scale,
        if checked { c_accent } else { c_border },
    );
    let pad = 3.0 * scale;
    let thumb_sz = sw_h - pad * 2.0;
    let tx = if checked {
        sw_x + sw_w - pad - thumb_sz
    } else {
        sw_x + pad
    };
    canvas.fill_rounded_rect(
        tx,
        sw_y + pad,
        thumb_sz,
        thumb_sz,
        3.0 * scale,
        if checked {
            c_accent_txt
        } else {
            c_text.with_alpha(160)
        },
    );

    text_engine.draw_text_ellipsized(
        canvas,
        label,
        (r.x + 4.0 * scale) as i32,
        r.y as i32,
        (sw_x - r.x - 16.0 * scale).max(60.0 * scale) as i32,
        r.h as i32,
        TextStyle {
            font_family: font,
            size: 12.5 * scale,
            bold: false,
            color: c_text,
            align: TextAlign::Left,
            ..Default::default()
        },
    );
}

/// One row of the dual-boot partition picker.
pub struct PartChoice<'a> {
    pub part: &'a PartitionInfo,
    pub blocker: Option<PartitionBlocker>,
}

fn installable_partitions(probe: &SystemProbe) -> Vec<&PartitionInfo> {
    probe
        .disks
        .iter()
        .filter(|d| !d.is_boot_medium)
        .flat_map(|d| d.partitions.iter())
        .collect()
}

fn single_usable_esp(probe: &SystemProbe) -> Option<String> {
    let mut usable = installable_partitions(probe)
        .into_iter()
        .filter(|p| esp_partition_blocker(p).is_none());
    match (usable.next(), usable.next()) {
        (Some(p), None) => Some(p.path.clone()),
        _ => None,
    }
}

/// Accepts the kernel name (`nvme0n1p5`) or the full path (`/dev/nvme0n1p5`).
pub fn dual_confirm_matches(typed: &str, root: &PartitionInfo) -> bool {
    let t = typed.trim();
    !t.is_empty() && (t == root.name || t == root.path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::DiskInfo;
    use std::path::PathBuf;

    fn sample_probe() -> SystemProbe {
        SystemProbe {
            is_uefi: true,
            is_laptop: true,
            on_ac_power: true,
            battery_percent: Some(88),
            network: NetworkState::Online,
            offline_ready: true,
            offline_inputs_dir: PathBuf::from("/etc/vexel-os/offline-inputs"),
            is_live_medium: false,
            gpu_vendor: GpuVendor::Intel,
            gpu_prime: None,
            nvidia_driver: crate::probe::NvidiaDriver::Current,
            nvidia_too_old: false,
            gpu_description: "Intel UHD Graphics 620".into(),
            memory_gib: 16.0,
            cpu_model: "Intel Core i7-8565U".into(),
            dmi_model: "LENOVO ThinkPad T14 Gen 4".into(),
            detected_hw_profile: Some("lenovo-thinkpad-t14-amd-gen4".into()),
            detected_hw_profile_exact: true,
            has_tpm2: true,
            has_fingerprint: true,
            wifi_networks: vec![],
            disks: vec![
                DiskInfo {
                    name: "nvme0n1".into(),
                    path: "/dev/nvme0n1".into(),
                    model: "Samsung 980 PRO".into(),
                    serial: "S5GXNX0T123456".into(),
                    disk_seq: 1,
                    size_bytes: 512 * 1024 * 1024 * 1024,
                    transport: "nvme".into(),
                    removable: false,
                    is_boot_medium: false,
                    partitions: vec![],
                },
                DiskInfo {
                    name: "sda".into(),
                    path: "/dev/sda".into(),
                    model: "Live USB".into(),
                    serial: String::new(),
                    disk_seq: 2,
                    size_bytes: 16 * 1024 * 1024 * 1024,
                    transport: "usb".into(),
                    removable: true,
                    is_boot_medium: true,
                    partitions: vec![],
                },
            ],
        }
    }

    fn part(name: &str, gib: u64, fstype: Option<&str>, parttype: Option<&str>) -> PartitionInfo {
        PartitionInfo {
            name: name.into(),
            path: format!("/dev/{name}"),
            start_sector: 2048,
            size_bytes: gib * 1024 * 1024 * 1024,
            read_only: false,
            part_uuid: Some(format!("id-{name}")),
            fs_uuid: None,
            fstype: fstype.map(Into::into),
            label: None,
            mountpoints: vec![],
            parttype: parttype.map(Into::into),
            is_mapper: false,
        }
    }

    /// Typical Windows laptop with a shrunk C: and an empty partition for Linux.
    fn windows_probe() -> SystemProbe {
        let mut probe = sample_probe();
        probe.disks[0].partitions = vec![
            PartitionInfo {
                size_bytes: 600 * 1024 * 1024,
                ..part("nvme0n1p1", 0, Some("vfat"), Some(crate::probe::GPT_ESP))
            },
            part(
                "nvme0n1p2",
                0,
                None,
                Some("e3c9e316-0b5c-4db8-817d-f92df00215ae"),
            ),
            part(
                "nvme0n1p3",
                300,
                Some("ntfs"),
                Some("ebd0a0a2-b9e5-4433-87c0-68b6b72699c7"),
            ),
            part(
                "nvme0n1p4",
                1,
                Some("ntfs"),
                Some("de94bba4-06d1-4d40-a16a-bfd50179d6ac"),
            ),
            part(
                "nvme0n1p5",
                120,
                None,
                Some("ebd0a0a2-b9e5-4433-87c0-68b6b72699c7"),
            ),
        ];
        probe
    }

    #[test]
    fn dual_boot_never_preselects_root_and_blocks_windows() {
        let theme = Theme::from_toml_str(crate::FALLBACK_THEME_TOML).unwrap();
        let mut state = WizardState::new(windows_probe(), "catppuccin-frappe".into(), true, false);
        state.step = WizardStep::Disk;
        state.plan.encrypt_luks = true;
        state.plan.enable_tpm2 = true;

        // Entering dual-boot: LUKS/TPM off, unambiguous ESP picked, root left empty.
        state.plan.encrypt_luks = false;
        state.plan.enable_tpm2 = false;
        state.revalidate_dual_boot_selection();
        state.sync_dual_boot_partitions();
        assert_eq!(state.selected_esp_path.as_deref(), Some("/dev/nvme0n1p1"));
        assert_eq!(state.selected_root_path, None);
        assert!(state.validate_current_step().is_err());

        // Only the empty partition is selectable as root; Windows, MSR and recovery are not.
        let roots = state.root_choices();
        let usable: Vec<&str> = roots
            .iter()
            .filter(|c| c.blocker.is_none())
            .map(|c| c.part.path.as_str())
            .collect();
        assert_eq!(usable, vec!["/dev/nvme0n1p5"]);
        let c_drive = roots.iter().find(|c| c.part.name == "nvme0n1p3").unwrap();
        assert_eq!(c_drive.blocker, Some(PartitionBlocker::Windows));

        // Blocked rows render without a hit box.
        let mut canvas = Canvas::new(980, 680).unwrap();
        let mut text = TextEngine::new();
        let f = render_installer(&mut canvas, &mut text, &theme, &mut state, None, 1.0);
        assert!(f
            .hits
            .iter()
            .any(|(_, a)| *a == HitAction::SelectRootPart(0)));
        assert!(!f
            .hits
            .iter()
            .any(|(_, a)| *a == HitAction::SelectRootPart(1)));
        assert!(!f.hits.iter().any(|(_, a)| *a == HitAction::ToggleEncrypt));

        // Selecting a blocked index does nothing; the usable one needs typed confirmation.
        state.select_root_choice(1);
        assert_eq!(state.selected_root_path, None);
        state.select_root_choice(0);
        assert_eq!(state.selected_root_path.as_deref(), Some("/dev/nvme0n1p5"));
        assert!(state.validate_current_step().is_err());
        state.dual_confirm_input.set_text("nvme0n1p3");
        assert!(state.validate_current_step().is_err());
        state.dual_confirm_input.set_text("nvme0n1p5");
        assert!(state.validate_current_step().is_ok());

        // A rescan where the partition got formatted as NTFS drops the selection.
        state.probe.disks[0].partitions[4].fstype = Some("ntfs".into());
        state.revalidate_dual_boot_selection();
        assert_eq!(state.selected_root_path, None);
        assert_eq!(state.dual_confirm_input.text(), "");
        assert!(state.validate_current_step().is_err());
    }

    #[test]
    fn both_dual_boot_lists_reach_every_partition_and_leave_space_for_confirmation() {
        let mut probe = windows_probe();
        for n in 6..=12 {
            let disk = &mut probe.disks[0];
            disk.partitions
                .push(part(&format!("nvme0n1p{n}"), 32, Some("ext4"), None));
            disk.partitions.push(part(
                &format!("nvme0n1p{}", n + 7),
                1,
                Some("vfat"),
                Some(crate::probe::GPT_ESP),
            ));
        }
        let mut state = WizardState::new(probe, "catppuccin-frappe".into(), false, false);
        state.step = WizardStep::Disk;
        state.sync_dual_boot_partitions();
        let theme = Theme::from_toml_str(crate::FALLBACK_THEME_TOML).unwrap();
        let mut text = TextEngine::new();
        let mut canvas = Canvas::new(BASE_LAYOUT.0, BASE_LAYOUT.1).unwrap();
        let mut render = |state: &mut WizardState| {
            render_installer(
                &mut canvas,
                &mut text,
                &theme,
                state,
                None,
                vexel_ui::ui_layout_scale(1.),
            )
            .hits
        };
        for (page, select) in [
            (
                HitAction::MoreEsp,
                HitAction::SelectEspPart as fn(usize) -> HitAction,
            ),
            (HitAction::MoreRoot, HitAction::SelectRootPart),
        ] {
            let visible = |hits: &[(UiRect, HitAction)], idx: usize| {
                hits.iter().any(|(_, a)| *a == select(idx))
            };
            for idx in 0..8 {
                if !visible(&render(&mut state), idx) {
                    state.show_more(page);
                }
                assert!(visible(&render(&mut state), idx), "{:?}", select(idx));
            }
            state.set_keyboard_target(select(7));
            for idx in (0..7).rev() {
                let hits = render(&mut state);
                assert!(state.move_focus_in_group(&hits, false));
                assert_eq!(state.kbd_focus, Some(select(idx)));
                assert!(visible(&render(&mut state), idx));
            }
        }
        state.scroll_disks(6, state.root_column_x);
        assert_eq!((state.esp_scroll, state.root_scroll), (0, 6));
        state.select_esp_choice(0);
        state.select_root_choice(7);
        let hits = render(&mut state);
        let rect = hits
            .iter()
            .find(|(_, a)| *a == HitAction::FocusField(ActiveField::DualConfirm))
            .unwrap()
            .0;
        assert!(rect.y + rect.h <= (BASE_LAYOUT.1 - 60) as f32);
        state.dual_confirm_input.set_text("nvme0n1p12");
        assert_eq!(state.validate_current_step(), Ok(()));
    }

    #[test]
    fn a_partition_name_is_not_enough_to_keep_a_dual_boot_confirmation() {
        let mut state = WizardState::new(windows_probe(), "catppuccin-frappe".into(), false, false);
        state.step = WizardStep::Disk;
        state.sync_dual_boot_partitions();
        let confirm = |s: &mut WizardState| {
            s.select_root_choice(0);
            s.dual_confirm_input.set_text("nvme0n1p5");
            s.plan.replace_nixos_on_esp = s.plan.esp_identity.clone();
            assert_eq!(s.validate_current_step(), Ok(()));
        };
        confirm(&mut state);
        state.apply_rescan(windows_probe());
        assert_eq!(state.validate_current_step(), Ok(()));
        assert!(state.plan.replace_nixos_on_esp.is_some());

        for change in 0..4 {
            let mut probe = state.probe.clone();
            let disk = &mut probe.disks[0];
            match change {
                0 => disk.serial = "other".into(),
                1 => disk.disk_seq += 1,
                2 => disk.partitions[4].part_uuid = Some("new partition".into()),
                _ => disk.partitions[0].fs_uuid = Some("new ESP".into()),
            }
            // The same change can happen after the summary, without a rescan.
            let root = PartitionIdentity::verify(
                &probe.disks,
                "/dev/nvme0n1p5",
                state.plan.root_identity.as_ref(),
                root_partition_blocker,
            );
            let esp = PartitionIdentity::verify(
                &probe.disks,
                "/dev/nvme0n1p1",
                state.plan.esp_identity.as_ref(),
                esp_partition_blocker,
            );
            assert!(root.is_err() || esp.is_err());
            state.apply_rescan(probe);
            assert!(state.validate_current_step().is_err());
            assert_eq!(state.selected_root_path, None);
            assert_eq!(state.dual_confirm_input.text(), "");
            assert_eq!(state.plan.replace_nixos_on_esp, None);
            confirm(&mut state);
        }
    }

    #[test]
    fn the_passphrase_has_to_be_typed_with_the_layout_of_the_boot_prompt() {
        let mut state = WizardState::new(sample_probe(), "catppuccin-frappe".into(), false, false);
        state.probe.is_live_medium = true;
        state.plan.encrypt_luks = true;
        assert_eq!(state.boot_kb_short(), "US", "the default is us,de");
        let retype = |typed: &str, boot: &str| {
            Err(vexel_i18n::tf(
                "install.kb.boot_retype",
                &[("typed", typed), ("boot", boot)],
            ))
        };
        let fill = |state: &mut WizardState, text: &str| {
            for field in [ActiveField::LuksPass, ActiveField::LuksConfirm] {
                state.focus_field(Some(field));
                state.active_input_mut().unwrap().clear();
                state.note_luks_typing(field, false);
                for ch in text.chars() {
                    state
                        .active_input_mut()
                        .unwrap()
                        .insert_str(&ch.to_string());
                    state.note_luks_typing(field, true);
                }
            }
        };

        // Switched to DE with Super+K, but the prompt at boot is US.
        state.set_live_keyboard("DE".into());
        fill(&mut state, "xyz-12345678");
        assert_eq!(state.validate_disk_selection(), retype("DE", "US"));
        // Switching back alone does not change what was typed ...
        state.set_live_keyboard("US".into());
        assert_eq!(state.validate_disk_selection(), retype("DE", "US"));
        // ... typing it again does, one field after the other.
        fill(&mut state, "xyz-12345678");
        assert_eq!(state.validate_disk_selection(), Ok(()));

        // Also by typing over the selected text, without emptying the field first.
        state.set_live_keyboard("DE".into());
        fill(&mut state, "xyz-12345678");
        state.set_live_keyboard("US".into());
        for field in [ActiveField::LuksPass, ActiveField::LuksConfirm] {
            state.focus_field(Some(field));
            state.active_input_mut().unwrap().select_all();
            for ch in "abc-12345678".chars() {
                state
                    .active_input_mut()
                    .unwrap()
                    .insert_str(&ch.to_string());
                state.note_luks_typing(field, true);
            }
        }
        assert_eq!(state.validate_disk_selection(), Ok(()));

        // Deleting down to one character does not make it a new one.
        state.set_live_keyboard("DE".into());
        fill(&mut state, "xyz-12345678");
        state.set_live_keyboard("US".into());
        state.luks_pass_input.set_text("x");
        state.note_luks_typing(ActiveField::LuksPass, false);
        assert!(state.luks_layout_mismatch().is_some());
        state.set_live_keyboard("US".into());
        fill(&mut state, "xyz-12345678");

        // Another layout picked for the system afterwards.
        state.plan.kb_layout = "de,us".into();
        assert_eq!(state.validate_disk_selection(), retype("US", "DE"));

        // US and US Dvorak share the short name; what is typed at boot still differs.
        let us = state.boot_keyboard();
        state.plan.kb_layout = "us".into();
        state.plan.kb_variant = "dvorak".into();
        assert_ne!(state.boot_keyboard(), us);
        state.plan.kb_layout = "de,us".into();
        state.plan.kb_variant = ",altgr-intl".into();
        assert_eq!(state.boot_keyboard(), ("de".into(), String::new()));

        // A session that could not be switched must not block the installation.
        state.kb_session = KbSessionState::Failed("no compositor".into());
        assert_eq!(state.validate_disk_selection(), Ok(()));
    }

    #[test]
    fn online_or_offline_follows_the_connection_until_chosen_by_hand() {
        let mut state = WizardState::new(sample_probe(), "catppuccin-frappe".into(), false, false);
        assert!(!state.plan.offline_mode);
        state.set_network(NetworkState::Offline);
        assert!(state.plan.offline_mode, "the medium has everything");
        state.set_network(NetworkState::NoInternet);
        assert!(state.plan.offline_mode);
        state.set_network(NetworkState::Online);
        assert!(!state.plan.offline_mode);

        // Forced offline: a connection does not change that ...
        state.toggle_offline_mode();
        state.set_network(NetworkState::Offline);
        state.set_network(NetworkState::Online);
        assert!(state.plan.offline_mode);
        // ... unless it was made for this installation.
        state.wifi_connected();
        state.set_network(NetworkState::Online);
        assert!(!state.plan.offline_mode);

        // Without the packages on the medium there is no offline installation.
        state.probe.offline_ready = false;
        state.set_network(NetworkState::Offline);
        assert!(!state.plan.offline_mode);

        // `--offline` stays.
        let mut state = WizardState::new(sample_probe(), "catppuccin-frappe".into(), false, true);
        state.set_network(NetworkState::Online);
        assert!(state.plan.offline_mode);
    }

    #[test]
    fn forced_offline_on_an_online_only_medium_can_be_reversed_before_installing() {
        let mut probe = sample_probe();
        probe.offline_ready = false;
        probe.is_uefi = true;
        let mut state = WizardState::new(probe, "catppuccin-frappe".into(), false, true);
        state.username_input.set_text("alex");
        state.user_pass_input.set_text("secret-123");
        state.user_pass_confirm_input.set_text("secret-123");
        state.set_network(NetworkState::Online);
        assert!(state.validate_all_before_install().is_err());
        state.toggle_offline_mode();
        assert_eq!(state.validate_all_before_install(), Ok(()));
    }

    #[test]
    fn an_online_installation_does_not_start_without_internet() {
        let mut state = WizardState::new(sample_probe(), "catppuccin-frappe".into(), false, false);
        state.probe.is_uefi = true;
        state.username_input.set_text("alex");
        state.user_pass_input.set_text("secret-123");
        state.user_pass_confirm_input.set_text("secret-123");
        assert_eq!(state.validate_all_before_install(), Ok(()));
        // Switched to online by hand, for a package that is not on the medium.
        state.set_network(NetworkState::Offline);
        state.toggle_offline_mode();
        for (network, offline_ready, key) in [
            (NetworkState::Offline, true, "install.net.needed_or_offline"),
            (NetworkState::NoInternet, false, "install.net.needed"),
            (NetworkState::Checking, true, "install.net.still_checking"),
        ] {
            state.probe.offline_ready = offline_ready;
            state.probe.network = network;
            assert_eq!(
                state.validate_all_before_install(),
                Err(vexel_i18n::t(key)),
                "{network:?}"
            );
        }
        state.set_network(NetworkState::Online);
        assert_eq!(state.validate_all_before_install(), Ok(()));
    }

    /// `sample_probe` with `count` disks; the last one is the boot medium.
    fn probe_with_disks(count: usize) -> SystemProbe {
        let mut probe = sample_probe();
        let template = probe.disks[0].clone();
        probe.disks = (0..count)
            .map(|i| DiskInfo {
                name: format!("sd{i}"),
                path: format!("/dev/sd{i}"),
                serial: format!("serial-{i}"),
                is_boot_medium: i + 1 == count,
                ..template.clone()
            })
            .collect();
        probe
    }

    #[test]
    fn scaled_live_desktops_keep_navigation_inside_the_work_area() {
        let theme = Theme::from_toml_str(crate::FALLBACK_THEME_TOML).unwrap();
        let mut text = TextEngine::new();
        let mut state = WizardState::new(sample_probe(), "catppuccin-frappe".into(), false, true);
        state.german = true;
        // Content space after title bar, borders and taskbar on 1280x800 at 140%,
        // 1280x720 at 150% and 800x600 at 125%. Wayland must respect our minimum.
        for (width, height) in [(912, 494), (851, 403), (638, 403), MIN_WINDOW] {
            let mut canvas =
                Canvas::new(width.max(MIN_WINDOW.0), height.max(MIN_WINDOW.1)).unwrap();
            for step in std::iter::once(WizardStep::Welcome).chain(WizardStep::ORDERED) {
                state.step = step;
                let frame = render_installer(
                    &mut canvas,
                    &mut text,
                    &theme,
                    &mut state,
                    None,
                    vexel_ui::ui_layout_scale(1.0),
                );
                let primary = match step {
                    WizardStep::Welcome => HitAction::WelcomeInstall,
                    WizardStep::Summary => HitAction::StartInstall,
                    _ => HitAction::Next,
                };
                assert!(frame.hits.iter().any(|(_, action)| *action == primary));
                if !matches!(step, WizardStep::Welcome | WizardStep::Region) {
                    assert!(frame
                        .hits
                        .iter()
                        .any(|(_, action)| *action == HitAction::Back));
                }
                for (rect, action) in frame.hits {
                    assert!(
                        rect.x >= 0.0
                            && rect.y >= 0.0
                            && rect.x + rect.w <= width as f32
                            && rect.y + rect.h <= height as f32,
                        "{width}x{height} {step:?} {action:?} {rect:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_minimum_window_keeps_controls_above_the_footer_at_desktop_density() {
        let theme = Theme::from_toml_str(crate::FALLBACK_THEME_TOML).unwrap();
        let mut text = TextEngine::new();
        let mut state = WizardState::new(sample_probe(), "catppuccin-frappe".into(), false, true);
        state.german = true;
        state.probe.wifi_networks = vec![crate::probe::WifiNetwork {
            ssid: "Office".into(),
            signal: 80,
            secured: true,
            active: false,
            security: "WPA2".into(),
        }];
        state.selected_wifi_ssid = Some("Office".into());
        state.plan.encrypt_luks = true;
        state.plan.profile_gaming = true;
        for (size, density) in [
            (BASE_LAYOUT, 1),
            (BASE_LAYOUT, 2),
            (MIN_WINDOW, 1),
            (MIN_WINDOW, 2),
        ] {
            let (w, h) = (size.0 * density, size.1 * density);
            let mut canvas = Canvas::new(w, h).unwrap();
            for (step, action) in [
                (WizardStep::SystemCheck, HitAction::ConnectWifi),
                (
                    WizardStep::Disk,
                    HitAction::FocusField(ActiveField::LuksConfirm),
                ),
                (WizardStep::HardwareProfiles, HitAction::ToggleExtraApp(2)),
            ] {
                state.step = step;
                let scale = vexel_ui::ui_layout_scale(density as f32);
                let frame =
                    render_installer(&mut canvas, &mut text, &theme, &mut state, None, scale);
                let rect = frame.hits.iter().find(|(_, a)| *a == action).unwrap().0;
                assert!(
                    rect.y + rect.h <= h as f32 * (1.0 - 60.0 / BASE_LAYOUT.1 as f32),
                    "{action:?} {rect:?}"
                );
            }
        }
    }

    #[test]
    fn wifi_jobs_preserve_input_and_never_steal_focus_from_another_page() {
        let mut state = WizardState::new(sample_probe(), "catppuccin-frappe".into(), false, false);
        state.step = WizardStep::SystemCheck;
        let nets = crate::probe::parse_nmcli_wifi_list("Office:90:WPA2:no\nCafe:40::no");
        state.apply_wifi_scan(nets.clone());
        assert!(state.select_wifi(0).is_none());
        state.wifi_pass_input.set_text("secret");
        state.select_wifi(0);
        state.wifi_job = Some(WifiJob::Scanning);
        assert!(state.select_wifi(1).is_none());
        assert!(state.take_wifi_credentials().is_none());
        assert_eq!(state.wifi_pass_input.text(), "secret");
        let (hits, _) = tab_order(&mut state);
        assert!(!hits.iter().any(|(_, a)| matches!(
            a,
            HitAction::ConnectWifi | HitAction::SelectWifi(_) | HitAction::RescanWifi
        )));
        state.wifi_job = None;
        state.apply_wifi_scan(nets.clone());
        let (net, pw) = state.take_wifi_credentials().unwrap();
        assert_eq!((net.ssid.as_str(), pw.as_str()), ("Office", "secret"));
        assert!(state.wifi_pass_input.is_empty());
        state.step = WizardStep::User;
        state.focus_field(Some(ActiveField::UserPass));
        state.wifi_connected();
        assert_eq!(state.active_field, Some(ActiveField::UserPass));

        state.step = WizardStep::SystemCheck;
        state.select_wifi(0);
        state.wifi_pass_input.set_text("secret");
        assert_eq!(state.select_wifi(1).unwrap().ssid, "Cafe");
        assert!(state.wifi_pass_input.is_empty());
        assert_eq!(state.active_field, None);
        state.select_wifi(0);
        state.wifi_pass_input.set_text("secret");
        state.apply_wifi_scan(vec![nets[1].clone()]);
        assert_eq!(state.selected_wifi_ssid, None);
        assert_eq!(state.active_field, None);
        assert!(state.wifi_pass_input.is_empty());
        assert!(state.wifi_status.is_some());
    }

    #[test]
    fn every_disk_and_every_network_can_be_reached() {
        let theme = Theme::from_toml_str(crate::FALLBACK_THEME_TOML).unwrap();
        let mut text = TextEngine::new();
        let mut hits_of = |state: &mut WizardState| {
            let mut canvas = Canvas::new(980, 680).unwrap();
            render_installer(&mut canvas, &mut text, &theme, state, None, 1.0).hits
        };
        let shown = |hits: &[(UiRect, HitAction)]| -> Vec<HitAction> {
            let listed =
                |a: &HitAction| matches!(a, HitAction::SelectDisk(_) | HitAction::SelectWifi(_));
            hits.iter().map(|(_, a)| *a).filter(listed).collect()
        };
        let mut probe = probe_with_disks(8);
        probe.wifi_networks = (0..11)
            .map(|i| crate::probe::WifiNetwork {
                ssid: format!("net-{i}"),
                signal: 90 - i,
                security: "WPA2".into(),
                secured: true,
                active: false,
            })
            .collect();
        let mut state = WizardState::new(probe, "catppuccin-frappe".into(), false, false);

        for (step, more, count) in [
            (WizardStep::Disk, HitAction::MoreDisks, 7),
            (WizardStep::SystemCheck, HitAction::MoreWifi, 11),
        ] {
            state.step = step;
            // By mouse, page by page.
            let mut seen = Vec::new();
            for _ in 0..5 {
                let hits = hits_of(&mut state);
                assert!(hits.iter().any(|(_, a)| *a == more), "{step:?}");
                seen.extend(shown(&hits));
                state.show_more(more);
            }
            seen.sort_by_key(|a| format!("{a:?}"));
            seen.dedup();
            assert_eq!(seen.len(), count, "{step:?}: {seen:?}");

            // With the arrow keys; the focused entry is always on screen.
            state.disk_scroll = Some(0);
            state.wifi_scroll = 0;
            let first = shown(&hits_of(&mut state))[0];
            state.kbd_focus = Some(first);
            let mut walked = vec![first];
            for forward in [true, false] {
                for _ in 0..count - 1 {
                    let hits = hits_of(&mut state);
                    assert!(state.move_focus_in_group(&hits, forward));
                    let focus = state.kbd_focus.unwrap();
                    assert!(shown(&hits_of(&mut state)).contains(&focus), "{focus:?}");
                    walked.push(focus);
                }
            }
            assert_eq!(state.kbd_focus, Some(first), "there and back");
            walked.sort_by_key(|a| format!("{a:?}"));
            walked.dedup();
            assert_eq!(walked.len(), count, "{step:?}");
        }

        // A selected disk further down is shown right away.
        state.step = WizardStep::Disk;
        state.disk_scroll = None;
        state.selected_disk_idx = Some(6);
        assert!(shown(&hits_of(&mut state)).contains(&HitAction::SelectDisk(6)));

        // What fits needs no button.
        let mut state = WizardState::new(
            probe_with_disks(3),
            "catppuccin-frappe".into(),
            false,
            false,
        );
        state.step = WizardStep::Disk;
        assert!(!hits_of(&mut state)
            .iter()
            .any(|(_, a)| *a == HitAction::MoreDisks));
    }

    #[test]
    fn a_rescan_keeps_the_choice_and_never_picks_another_disk() {
        let mut state = WizardState::new(
            probe_with_disks(4),
            "catppuccin-frappe".into(),
            false,
            false,
        );
        state.selected_disk_idx = Some(2);
        state.sync_inputs_to_plan();
        state.set_network(NetworkState::NoInternet);
        state.rescanning = true;

        // The same disks in another order: names moved, the choice stays with the disk.
        let mut probe = probe_with_disks(4);
        probe.disks.swap(0, 2);
        probe.disks[0].path = "/dev/sd0".into();
        probe.disks[2].path = "/dev/sd2".into();
        probe.network = NetworkState::Checking;
        state.apply_rescan(probe);
        assert!(!state.rescanning);
        assert_eq!(state.selected_disk_idx, Some(0));
        assert_eq!(state.plan.disk_device, "/dev/sd0");
        assert_eq!(state.probe.network, NetworkState::NoInternet);

        // Unplugged: nothing is selected, instead of the next best disk.
        let mut probe = probe_with_disks(4);
        probe.disks.remove(2);
        state.apply_rescan(probe);
        assert_eq!(state.selected_disk_idx, None);
        assert!(state.validate_disk_selection().is_err());

        // Neither is a disk of the same model, when no serial number tells them apart.
        let twins = |paths: &[&str]| {
            let mut probe = probe_with_disks(paths.len());
            for (disk, path) in probe.disks.iter_mut().zip(paths) {
                disk.path = (*path).into();
                disk.serial = String::new();
                disk.is_boot_medium = false;
            }
            probe
        };
        let mut two = WizardState::new(
            twins(&["/dev/sda", "/dev/sdb"]),
            "catppuccin-frappe".into(),
            false,
            false,
        );
        two.selected_disk_idx = Some(1);
        two.apply_rescan(twins(&["/dev/sda", "/dev/sdb"]));
        assert_eq!(two.selected_disk_idx, Some(1));
        two.apply_rescan(twins(&["/dev/sda"]));
        assert_eq!(two.selected_disk_idx, None);

        // While it installs an old answer changes nothing.
        state.selected_disk_idx = Some(1);
        state.sync_inputs_to_plan();
        state.installing = true;
        state.apply_rescan(probe_with_disks(1));
        assert_eq!(state.plan.disk_device, "/dev/sd1");
        assert_eq!(state.probe.disks.len(), 3);
    }

    #[test]
    fn the_tpm_is_said_to_need_a_step_after_the_installation() {
        let mut state = WizardState::new(sample_probe(), "catppuccin-frappe".into(), false, false);
        assert!(!state.tpm2_left_to_set_up());
        state.plan.enable_tpm2 = true;
        assert!(!state.tpm2_left_to_set_up(), "nothing to unlock");
        state.plan.encrypt_luks = true;
        assert!(state.tpm2_left_to_set_up());
    }

    #[test]
    fn the_nvidia_driver_is_not_offered_for_a_card_it_dropped() {
        let mut probe = sample_probe();
        probe.nvidia_too_old = true;
        let mut state = WizardState::new(probe, "catppuccin-frappe".into(), true, false);
        state.select_gpu(GpuVendor::Nvidia);
        assert_eq!(state.plan.gpu, GpuVendor::Intel);
        assert!(state.validation_error.is_some());
        state.select_gpu(GpuVendor::Auto);
        assert_eq!(state.plan.gpu, GpuVendor::Auto);
    }

    #[test]
    fn small_windows_esp_is_rejected() {
        let mut probe = windows_probe();
        probe.disks[0].partitions[0].size_bytes = 100 * 1024 * 1024;
        let state = WizardState::new(probe, "catppuccin-frappe".into(), true, false);
        assert_eq!(state.selected_esp_path, None);
        assert_eq!(
            state.esp_choices()[0].blocker,
            Some(PartitionBlocker::TooSmall)
        );
    }

    #[test]
    fn renders_all_wizard_steps_and_validates_transitions() {
        let theme = Theme::from_toml_str(crate::FALLBACK_THEME_TOML).unwrap();
        let mut state = WizardState::new(sample_probe(), "catppuccin-frappe".into(), true, false);
        let mut canvas = Canvas::new(980, 680).unwrap();
        let mut text = TextEngine::new();

        // Welcome screen must offer Try & Install
        let frame = render_installer(&mut canvas, &mut text, &theme, &mut state, None, 1.0);
        assert!(frame.hits.iter().any(|(_, a)| *a == HitAction::WelcomeTry));
        assert!(frame
            .hits
            .iter()
            .any(|(_, a)| *a == HitAction::WelcomeInstall));

        // Render every ordered step cleanly (including LUKS fields, config preview & live log)
        state.plan.encrypt_luks = true;
        state.luks_pass_input.set_text("luks-pass-123");
        state.luks_confirm_input.set_text("luks-pass-123");
        state.user_pass_input.set_text("user-pass-123");
        state.user_pass_confirm_input.set_text("user-pass-123");

        // The account name is never pre-filled; the user step stays blocked until one is typed.
        assert_eq!(state.username_input.text(), "");
        state.step = WizardStep::User;
        assert!(state.validate_current_step().is_err());
        state.username_input.set_text("alex");

        for &step in &WizardStep::ORDERED {
            state.step = step;
            assert!(
                state.validate_current_step().is_ok(),
                "step {step:?} should validate"
            );
            let f = render_installer(&mut canvas, &mut text, &theme, &mut state, None, 1.0);
            assert!(
                !f.hits.is_empty(),
                "step {step:?} should emit interactive hit boxes"
            );
            if step == WizardStep::HardwareProfiles {
                assert!(f
                    .hits
                    .iter()
                    .any(|(_, a)| *a == HitAction::ToggleExtraApp(0)));
            }
            if step == WizardStep::Disk {
                let focus_pos = f
                    .hits
                    .iter()
                    .position(|(_, a)| *a == HitAction::FocusField(ActiveField::LuksPass))
                    .expect("LUKS focus hit");
                let eye_pos = f
                    .hits
                    .iter()
                    .position(|(_, a)| *a == HitAction::TogglePasswordEye(ActiveField::LuksPass))
                    .expect("LUKS eye hit");
                assert!(
                    eye_pos > focus_pos,
                    "eye button must be pushed after input rect for rev() hit-testing"
                );
            }
            if step == WizardStep::User {
                let focus_pos = f
                    .hits
                    .iter()
                    .position(|(_, a)| *a == HitAction::FocusField(ActiveField::UserPass))
                    .expect("UserPass focus hit");
                let eye_pos = f
                    .hits
                    .iter()
                    .position(|(_, a)| *a == HitAction::TogglePasswordEye(ActiveField::UserPass))
                    .expect("UserPass eye hit");
                assert!(
                    eye_pos > focus_pos,
                    "eye button must be pushed after input rect for rev() hit-testing"
                );
            }
        }

        // Pre-flight validation must pass when all fields are valid and reject empty passwords / stale disks
        assert!(state.validate_all_before_install().is_ok());
        state.selected_disk_idx = Some(99);
        assert!(state.validate_all_before_install().is_err());
        state.selected_disk_idx = Some(0);
        state.user_pass_input.set_text("");
        assert!(state.validate_all_before_install().is_err());
        state.user_pass_input.set_text("user-pass-123");

        // The identity of the confirmed disk travels with the plan to the runner.
        assert_eq!(
            state.plan.disk_identity,
            Some(state.probe.disks[0].identity())
        );

        // A target that cannot hold the system (plus the hibernation swap file) is refused
        // before anything is erased.
        state.probe.disks[0].size_bytes = 8 * 1024 * 1024 * 1024;
        assert!(state.validate_all_before_install().is_err());
        state.probe.disks[0].size_bytes = 32 * 1024 * 1024 * 1024;
        assert!(state.validate_all_before_install().is_ok());
        state.plan.enable_hibernation = true;
        state.plan.swap_size_mb = 16 * 1024;
        let too_small = state.validate_all_before_install().unwrap_err();
        assert!(too_small.contains("16.0 GiB"), "{too_small}");
        state.plan.enable_hibernation = false;
        state.probe.disks[0].size_bytes = 512 * 1024 * 1024 * 1024;

        // A full name NixOS would reject must not get as far as the installation.
        state.fullname_input.set_text("Alex: Admin");
        assert!(state.validate_all_before_install().is_err());
        state.fullname_input.set_text("Alex Admin");

        // Offline, only the Base Desktop can be installed.
        state.plan.offline_mode = true;
        assert!(state.validate_all_before_install().is_ok());
        state.plan.extra_packages = vec!["thunderbird".into()];
        assert!(state.validate_all_before_install().is_err());
        state.plan.extra_packages.clear();
        state.plan.profile_dev = true;
        assert!(state.validate_all_before_install().is_err());
        state.plan.profile_dev = false;
        state.plan.gpu = GpuVendor::Nvidia;
        assert!(state.validate_all_before_install().is_err());
        state.plan.gpu = GpuVendor::Intel;
        state.plan.offline_mode = false;
        assert!(state.validate_all_before_install().is_ok());

        // Config preview & installing progress screen
        state.step = WizardStep::Summary;
        state.show_config_preview = true;
        let preview_frame = render_installer(&mut canvas, &mut text, &theme, &mut state, None, 1.0);
        assert!(preview_frame
            .hits
            .iter()
            .any(|(_, a)| *a == HitAction::ToggleConfigPreview));

        state.show_config_preview = false;
        state.installing = true;
        state.phase = Some(InstallPhase::InstallingSystem);
        state
            .install_logs
            .push("$ nixos-install --root /mnt ...".into());
        let progress_frame =
            render_installer(&mut canvas, &mut text, &theme, &mut state, None, 1.0);
        assert!(progress_frame
            .hits
            .iter()
            .any(|(_, a)| *a == HitAction::ToggleLiveLog));

        // Searchable dropdown overlay renders backdrop + filtered item hits
        state.installing = false;
        state.phase = None;
        state.step = WizardStep::Region;
        state.open_dropdown_menu(DropdownKind::Timezone);
        state.dropdown_filter.set_text("berlin");
        let filtered = state.filtered_dropdown_items(DropdownKind::Timezone);
        assert!(filtered.iter().any(|(_, z)| z == "Europe/Berlin"));
        let dd_frame = render_installer(&mut canvas, &mut text, &theme, &mut state, None, 1.0);
        assert!(dd_frame
            .hits
            .iter()
            .any(|(_, a)| *a == HitAction::CloseDropdown));
        assert!(dd_frame
            .hits
            .iter()
            .any(|(_, a)| matches!(a, HitAction::SelectDropdownItem(DropdownKind::Timezone, _))));
    }
    #[test]
    fn quit_and_cancel_are_offered_when_they_are_safe_and_ask_first() {
        let theme = Theme::from_toml_str(crate::FALLBACK_THEME_TOML).unwrap();
        let mut state = WizardState::new(sample_probe(), "catppuccin-frappe".into(), false, false);
        let mut canvas = Canvas::new(980, 680).unwrap();
        let mut text = TextEngine::new();
        let mut actions = |state: &mut WizardState| -> Vec<HitAction> {
            render_installer(&mut canvas, &mut text, &theme, state, None, 1.0)
                .hits
                .into_iter()
                .map(|(_, a)| a)
                .collect()
        };

        // Before the installation: every page can be left, none can be cancelled.
        for &step in &WizardStep::ORDERED {
            state.step = step;
            let hits = actions(&mut state);
            assert_eq!(state.window_close_action(), Some(HitAction::QuitInstaller));
            assert!(hits.contains(&HitAction::QuitInstaller), "{step:?}");
            assert!(!hits.contains(&HitAction::CancelInstall), "{step:?}");
        }

        // The dialog lies on top: its buttons are hit first, then the scrim.
        state.open_dialog(Dialog::Quit);
        assert_eq!(state.window_close_action(), None);
        assert!(
            !state.dialog_focus_confirm,
            "focus starts on the harmless button"
        );
        let hits = actions(&mut state);
        assert_eq!(
            hits[hits.len() - 3..],
            [
                HitAction::DialogBackdrop,
                HitAction::DialogDismiss,
                HitAction::DialogConfirm
            ]
        );
        state.dialog = None;

        // While it installs: cancel instead of quit, back, next or the step list.
        let cancel = CancelToken::new();
        state.step = WizardStep::Summary;
        state.show_config_preview = true;
        state.kbd_focus = Some(HitAction::StartInstall);
        state.begin_installation(cancel.clone());
        assert_eq!(state.window_close_action(), Some(HitAction::CancelInstall));
        assert!(!state.show_config_preview);
        assert_eq!(state.kbd_focus, None);
        state.phase = Some(InstallPhase::InstallingSystem);
        let hits = actions(&mut state);
        assert!(hits.contains(&HitAction::CancelInstall));
        for gone in [
            HitAction::QuitInstaller,
            HitAction::Back,
            HitAction::StartInstall,
            HitAction::SelectStep(WizardStep::Region),
        ] {
            assert!(!hits.contains(&gone), "{gone:?}");
        }
        // Nothing written yet / target already rewritten: the dialog says which.
        state.open_dialog(Dialog::CancelInstall);
        let (_, body, _, _, destructive) = state.dialog_texts().unwrap();
        assert!(destructive);
        assert_eq!(body, vexel_i18n::t("install.cancel.body_untouched"));
        state.dialog = None;

        // The boot loader step has begun: no cancel any more.
        assert!(cancel.enter_no_return());
        state.phase = Some(InstallPhase::InstallingBootloader);
        assert!(!state.can_cancel_install());
        assert_eq!(state.window_close_action(), None);
        assert!(!actions(&mut state).contains(&HitAction::CancelInstall));

        // Cancelled: the dialog goes away with the installation, quit is back.
        state.open_dialog(Dialog::CancelInstall);
        cancel.mark_disk_touched();
        state.set_network(NetworkState::Offline);
        assert!(!state.plan.offline_mode);
        state.end_installation();
        assert!(state.plan.offline_mode);
        state.phase = Some(InstallPhase::Cancelled);
        state.cancel_outcome = Some(CancelOutcome {
            disk_touched: true,
            released: true,
        });
        assert_eq!(state.dialog, None);
        assert!(state.target_left_incomplete());
        assert_eq!(state.window_close_action(), Some(HitAction::QuitInstaller));
        let hits = actions(&mut state);
        assert!(hits.contains(&HitAction::QuitInstaller));
        assert!(
            hits.contains(&HitAction::StartInstall),
            "a new attempt is possible"
        );

        // The next attempt ends before it writes anything: that does not repair the disk.
        state.cancel = Some(CancelToken::new());
        state.end_installation();
        state.phase = Some(InstallPhase::Failed);
        assert!(state.target_left_incomplete());
        state.phase = Some(InstallPhase::Completed);
        assert!(!state.target_left_incomplete());
        assert_eq!(state.window_close_action(), Some(HitAction::CloseApp));
        let hits = actions(&mut state);
        assert!(hits.contains(&HitAction::Reboot));
        assert!(!hits.iter().any(|a| matches!(a, HitAction::SelectStep(_))));
    }

    #[test]
    fn replacing_another_nixos_boot_loader_is_asked_first() {
        let mut state = WizardState::new(windows_probe(), "catppuccin-frappe".into(), false, false);
        state.step = WizardStep::Summary;
        state.installing = true;
        state.phase = Some(InstallPhase::CheckingConfig);
        state.cancel = Some(CancelToken::new());
        state.ask_to_replace_nixos_boot();
        assert!(!state.installing && !state.target_left_incomplete());
        assert_eq!(state.phase, None);
        assert!(!state.dialog_focus_confirm, "Enter changes nothing");
        let (_, body, _, _, destructive) = state.dialog_texts().unwrap();
        assert!(destructive);
        assert!(body.contains("/dev/nvme0n1p1"), "{body}");
    }

    #[test]
    fn a_failure_before_the_first_write_leaves_the_disk_as_it_was() {
        let mut state = WizardState::new(sample_probe(), "catppuccin-frappe".into(), false, false);
        state.cancel = Some(CancelToken::new());
        state.end_installation();
        state.phase = Some(InstallPhase::Failed);
        assert!(!state.target_left_incomplete());
        state.open_dialog(Dialog::Quit);
        let (_, body, ..) = state.dialog_texts().unwrap();
        assert_eq!(body, vexel_i18n::t("install.quit.body"));
    }

    /// Renders `state` and walks Tab once around, returning the targets in order.
    fn tab_order(state: &mut WizardState) -> (Vec<(UiRect, HitAction)>, Vec<HitAction>) {
        let theme = Theme::from_toml_str(crate::FALLBACK_THEME_TOML).unwrap();
        let mut canvas = Canvas::new(980, 680).unwrap();
        let mut text = TextEngine::new();
        let hits = render_installer(&mut canvas, &mut text, &theme, state, None, 1.0).hits;
        state.kbd_focus = None;
        state.focus_field(None);
        let mut order = Vec::new();
        for _ in 0..focus_stops(&hits).len() {
            state.move_focus(&hits, false);
            order.push(state.keyboard_target().expect("Tab lands somewhere"));
        }
        (hits, order)
    }

    #[test]
    fn every_control_of_every_page_is_reachable_with_tab() {
        let mut state = WizardState::new(windows_probe(), "catppuccin-frappe".into(), true, false);
        state.plan.encrypt_luks = true;
        let mut pages = vec![WizardStep::Welcome];
        pages.extend(WizardStep::ORDERED);
        for step in pages {
            state.step = step;
            let (hits, order) = tab_order(&mut state);
            let stops = focus_stops(&hits);
            assert!(!stops.is_empty(), "{step:?}");
            // Every control the pointer can hit belongs to exactly one stop ...
            for (_, action) in &hits {
                let holders = stops.iter().filter(|s| s.contains(action)).count();
                assert_eq!(holders, 1, "{step:?}: {action:?}");
            }
            // ... one round of Tab visits every stop once and then starts over.
            for (stop, target) in stops.iter().zip(&order) {
                assert!(
                    stop.contains(target),
                    "{step:?}: {target:?} not in {stop:?}"
                );
            }
            state.move_focus(&hits, false);
            assert_eq!(state.keyboard_target(), Some(order[0]), "{step:?} wraps");
            // Shift+Tab from the first stop goes to the last one.
            state.move_focus(&hits, true);
            assert_eq!(state.keyboard_target(), order.last().copied(), "{step:?}");

            if step != WizardStep::Welcome {
                // The page first, then the way on, the step list and the way out.
                let way_on = if step == WizardStep::Summary {
                    HitAction::StartInstall
                } else {
                    HitAction::Next
                };
                let pos = |a: HitAction| order.iter().position(|x| *x == a);
                let on = pos(way_on).unwrap_or_else(|| panic!("{step:?}: no {way_on:?}"));
                let steps = pos(HitAction::SelectStep(step)).expect("step list");
                let quit = pos(HitAction::QuitInstaller).expect("quit");
                assert!(on < steps && steps < quit, "{step:?}: {order:?}");
                assert_eq!(quit, order.len() - 1);
            }
        }
    }

    #[test]
    fn tab_walks_the_user_page_field_by_field() {
        let mut state = WizardState::new(sample_probe(), "catppuccin-frappe".into(), false, false);
        state.step = WizardStep::User;
        // The reveal buttons only exist once something is typed.
        state.user_pass_input.set_text("secret-123");
        state.user_pass_confirm_input.set_text("secret-123");
        let (_, order) = tab_order(&mut state);
        let field = HitAction::FocusField;
        let expected = [
            field(ActiveField::Hostname),
            field(ActiveField::Username),
            field(ActiveField::FullName),
            field(ActiveField::UserPass),
            field(ActiveField::UserPassConfirm),
        ];
        assert_eq!(order[..expected.len()], expected, "{order:?}");
        let pos = |a: HitAction| order.iter().position(|x| *x == a).unwrap();
        // Reveal buttons and the auto-login switch come after the fields, then Next.
        assert!(pos(HitAction::TogglePasswordEye(ActiveField::UserPass)) > 4);
        assert!(pos(HitAction::ToggleAutoLogin) < pos(HitAction::Next));
        assert!(pos(HitAction::Next) < pos(HitAction::Back));

        // A text field and a button never hold the focus together.
        state.set_keyboard_target(HitAction::Next);
        assert_eq!(state.active_field, None);
        assert!(!state.hostname_input.focused);
        state.set_keyboard_target(field(ActiveField::Username));
        assert_eq!(state.kbd_focus, None);
        assert!(state.username_input.focused);
    }

    #[test]
    fn arrow_keys_move_inside_lists_and_radio_groups() {
        let mut state = WizardState::new(sample_probe(), "catppuccin-frappe".into(), false, false);
        state.step = WizardStep::Region;
        let (hits, order) = tab_order(&mut state);
        // Tab enters the theme cards at the selected theme, as one stop.
        assert_eq!(
            order
                .iter()
                .filter(|a| matches!(a, HitAction::SetTheme(_)))
                .count(),
            1
        );
        state.set_keyboard_target(HitAction::SetTheme(0));
        assert!(state.move_focus_in_group(&hits, true));
        assert_eq!(state.kbd_focus, Some(HitAction::SetTheme(1)));
        for _ in 0..10 {
            state.move_focus_in_group(&hits, true);
        }
        assert_eq!(
            state.kbd_focus,
            Some(HitAction::SetTheme(THEME_PRESETS.len() - 1)),
            "stops at the last card"
        );
        for _ in 0..10 {
            state.move_focus_in_group(&hits, false);
        }
        assert_eq!(state.kbd_focus, Some(HitAction::SetTheme(0)));
        // Moving the focus selects nothing; Enter or Space does.
        assert_eq!(state.plan.theme, "catppuccin-frappe");

        // A plain button is no group: the arrows are not consumed.
        state.set_keyboard_target(HitAction::Next);
        assert!(!state.move_focus_in_group(&hits, true));
        assert_eq!(state.kbd_focus, Some(HitAction::Next));

        // The step list is one stop that starts at the current page.
        state.step = WizardStep::Disk;
        let (hits, order) = tab_order(&mut state);
        assert!(order.contains(&HitAction::SelectStep(WizardStep::Disk)));
        state.set_keyboard_target(HitAction::SelectStep(WizardStep::Disk));
        state.move_focus_in_group(&hits, false);
        assert_eq!(
            state.kbd_focus,
            Some(HitAction::SelectStep(WizardStep::SystemCheck))
        );
    }

    #[test]
    fn arrow_keys_scroll_the_app_list_to_keep_the_focus_in_view() {
        let mut state = WizardState::new(sample_probe(), "catppuccin-frappe".into(), false, false);
        state.step = WizardStep::HardwareProfiles;
        let (hits, _) = tab_order(&mut state);
        let rows = state.app_list_visible_rows;
        assert!(rows >= 1 && rows < OPTIONAL_APPS.len(), "the list scrolls");
        let first = hits
            .iter()
            .find_map(|(_, a)| matches!(a, HitAction::ToggleExtraApp(_)).then_some(*a))
            .expect("an app row");
        state.set_keyboard_target(first);
        let mut last = first;
        for _ in 0..OPTIONAL_APPS.len() * 2 {
            assert!(state.move_focus_in_group(&hits, true));
            let HitAction::ToggleExtraApp(idx) = state.kbd_focus.unwrap() else {
                panic!("focus left the list");
            };
            assert!(
                idx >= state.app_list_scroll && idx < state.app_list_scroll + rows,
                "row {idx} is out of view (scroll {})",
                state.app_list_scroll
            );
            last = HitAction::ToggleExtraApp(idx);
        }
        assert!(
            state.app_list_scroll > 0,
            "reaching the end scrolled the list"
        );
        // The row is drawn (and hit-testable) on the next frame.
        let (hits, _) = tab_order(&mut state);
        assert!(hits.iter().any(|(_, a)| *a == last));
    }
}
