mod generator;
mod probe;
mod runner;
mod ui;

use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use clap::Parser;
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_compositor, delegate_keyboard, delegate_output, delegate_pointer, delegate_registry,
    delegate_seat, delegate_shm, delegate_xdg_shell, delegate_xdg_window,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers},
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
        Capability, SeatHandler, SeatState,
    },
    shell::{
        xdg::{
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
            XdgShell,
        },
        WaylandSurface,
    },
    shm::{slot::SlotPool, Shm, ShmHandler},
};
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;
use vexel_protocol::ipc::default_socket_path;
use vexel_protocol::{IpcMethod, IpcRequest, IpcResponse, Theme, VexelConfig};
use vexel_ui::{
    AxisInput, Canvas, InputKey, KeyRepeater, ScrollAccumulator, TextEngine, TextInputEvent, UiRect,
};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, QueueHandle,
};

use crate::generator::OPTIONAL_APPS;
use crate::generator::{
    generate_config, installed_flake_lock, FilesystemChoice, InstallPlan, PartitionMode,
};
use crate::probe::{
    connect_wifi_network, detect_network, scan_wifi_networks, spawn_network_monitor, NetworkState,
    SystemProbe, WifiNetwork,
};
use crate::runner::{spawn_installation, CancelToken, InstallPhase, RunnerEvent};
use crate::ui::{
    render_installer, ActiveField, CancelOutcome, Dialog, DropdownKind, HitAction, KbSessionState,
    WizardState, WizardStep, KB_PRESETS, LOCALE_OPTIONS, THEME_PRESETS,
};

const BTN_LEFT: u32 = 0x110;

const FALLBACK_THEME_TOML: &str = r##"
[meta]
id = "catppuccin-frappe"
name = "Catppuccin Frappé"
appearance = "dark"
icon_theme = "Colloid-Purple-Catppuccin-Dark"
cursor_theme = "catppuccin-mocha-mauve-cursors"

[typography]
ui_font = "Inter"
mono_font = "JetBrains Mono"
base_size = 13.0
mono_size = 12.5
ui_scale = 1.15
density = "comfortable"

[geometry]
taskbar_height = 44
titlebar_height = 31
window_radius = 8
popover_radius = 8
border_width = 1

[effects]
blur_radius = 0
shadow_strength = 0.42
animation_ms = 140

[colors]
bg = "#303446"
surface = "#383c4e"
titlebar = "#292c3c"
titlebar_inactive = "#232634"
taskbar = "#232634"
border = "#51576d"
border_active = "#ca9ee6"
accent = "#ca9ee6"
accent_text = "#232634"
text_primary = "#c6d0f5"
text_secondary = "#b5bde3"
text_muted = "#aeb6d6"
ok = "#a6d189"
warn = "#e5c890"
err = "#f28f91"
info = "#85c1dc"
"##;

#[derive(Debug, Parser)]
#[command(
    name = "vexel-install",
    version,
    about = "Native Wayland NixOS installer for VEXEL OS"
)]
struct Cli {
    /// Override theme name (e.g. catppuccin-frappe, catppuccin-mocha, catppuccin-latte)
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
    #[arg(long, default_value = "user")]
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

    /// Dual boot into this partition instead of erasing the disk (for CLI dry-run)
    #[arg(long, requires = "esp")]
    root: Option<String>,

    /// Existing EFI partition of a dual boot (for CLI dry-run)
    #[arg(long, requires = "root")]
    esp: Option<String>,
}

struct InstallerApp {
    registry_state: RegistryState,
    #[allow(dead_code)]
    compositor_state: CompositorState,
    output_state: OutputState,
    seat_state: SeatState,
    shm: Shm,
    #[allow(dead_code)]
    xdg_shell: XdgShell,

    window: Window,
    pool: SlotPool,
    width: u32,
    height: u32,
    buf_scale: u32,
    configured: bool,
    dirty: bool,
    exit: bool,

    theme: Theme,
    wizard: WizardState,
    hits: Vec<(UiRect, HitAction)>,
    hovered: Option<HitAction>,
    runner_rx: Option<Receiver<RunnerEvent>>,
    wifi_tx: Sender<WifiEvent>,
    wifi_rx: Receiver<WifiEvent>,
    /// A scan or connect is running on a worker thread (nmcli blocks for seconds).
    wifi_busy: bool,
    /// The running "Re-scan".
    rescan_rx: Option<Receiver<SystemProbe>>,
    network_rx: Receiver<NetworkState>,
    /// Makes the network monitor check right away.
    network_wake: Sender<()>,

    text_engine: TextEngine,
    canvas: Option<Canvas>,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    modifiers: Modifiers,
    last_layout_group: u32,
    scroll: ScrollAccumulator,
    key_repeater: KeyRepeater<(u32, Keysym, Option<String>)>,
}

/// Results of nmcli work done off the UI thread.
enum WifiEvent {
    Scanned(Vec<WifiNetwork>),
    Connected {
        result: Result<String, String>,
        networks: Option<Vec<WifiNetwork>>,
    },
}

impl InstallerApp {
    fn start_wifi_scan(&mut self) {
        if self.wifi_busy {
            return;
        }
        self.wifi_busy = true;
        self.wizard.wifi_status = Some(if self.wizard.german {
            "Suche WLAN-Netzwerke …".into()
        } else {
            "Scanning for Wi-Fi networks …".into()
        });
        let tx = self.wifi_tx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(WifiEvent::Scanned(scan_wifi_networks()));
        });
    }

    fn start_wifi_connect(&mut self, net: WifiNetwork, password: Option<String>) {
        if self.wifi_busy {
            return;
        }
        self.wifi_busy = true;
        self.wizard.wifi_status = Some(if self.wizard.german {
            format!("Verbinde mit {} …", net.ssid)
        } else {
            format!("Connecting to {} …", net.ssid)
        });
        let tx = self.wifi_tx.clone();
        std::thread::spawn(move || {
            let mut password = password;
            let result = connect_wifi_network(&net.ssid, &net.security, password.as_deref());
            if let Some(ref mut pw) = password {
                // Best effort: wipe the passphrase copy held by this thread.
                unsafe {
                    for b in pw.as_bytes_mut() {
                        std::ptr::write_volatile(b, 0);
                    }
                }
            }
            let networks = if result.is_ok() {
                Some(scan_wifi_networks())
            } else {
                None
            };
            let _ = tx.send(WifiEvent::Connected { result, networks });
        });
    }

    fn handle_wifi_event(&mut self, ev: WifiEvent) {
        self.wifi_busy = false;
        match ev {
            WifiEvent::Scanned(nets) => {
                self.wizard.probe.wifi_networks = nets;
                self.wizard.wifi_status = None;
            }
            WifiEvent::Connected { result, networks } => match result {
                Ok(msg) => {
                    self.wizard.wifi_status = Some(msg);
                    // Connected is not online yet (login page, no line): the monitor tells.
                    self.wizard.wifi_connected();
                    let _ = self.network_wake.send(());
                    if let Some(nets) = networks {
                        self.wizard.probe.wifi_networks = nets;
                    }
                    self.wizard.selected_wifi_ssid = None;
                    self.wizard.focus_field(None);
                }
                Err(err) => self.wizard.wifi_status = Some(err),
            },
        }
        self.dirty = true;
    }
    /// The passwords of the new system are typed in this session: it has to use
    /// the layout picked for the installation right away, not just after reboot.
    fn apply_keyboard_to_session(&mut self, layout: &str, variant: &str) {
        self.wizard.kb_session = if !self.wizard.probe.is_live_medium {
            KbSessionState::NotLive
        } else {
            match set_session_keyboard_layout(layout, variant) {
                Ok(()) => KbSessionState::Applied,
                Err(err) => {
                    warn!(layout, variant, error = %err, "could not apply the keyboard layout to the session");
                    KbSessionState::Failed(err)
                }
            }
        };
        if let Some(short) = query_wm_keyboard_layout() {
            self.wizard.set_live_keyboard(short);
        }
        // What was typed with the old layout says nothing about the new one.
        self.wizard.kb_test_input.clear();
    }

    /// The text of the active field has changed; `typed`: by a character, not by deleting.
    fn note_typing(&mut self, typed: bool) {
        if let Some(field) = self.wizard.active_field {
            self.wizard.note_luks_typing(field, typed);
        }
    }

    fn handle_action(&mut self, action: HitAction) {
        self.wizard.validation_error = None;
        // An open dialog is answered first; nothing else reacts.
        if self.wizard.dialog.is_some()
            && !matches!(
                action,
                HitAction::DialogConfirm | HitAction::DialogDismiss | HitAction::DialogBackdrop
            )
        {
            return;
        }
        match action {
            HitAction::WelcomeTry | HitAction::CloseApp => {
                self.exit = true;
            }
            HitAction::QuitInstaller => {
                if !self.wizard.installing {
                    self.wizard.open_dialog(Dialog::Quit);
                    self.dirty = true;
                }
            }
            HitAction::CancelInstall => {
                if self.wizard.can_cancel_install() {
                    self.wizard.open_dialog(Dialog::CancelInstall);
                    self.dirty = true;
                }
            }
            HitAction::DialogBackdrop => {}
            HitAction::DialogDismiss => {
                self.wizard.dialog = None;
                self.dirty = true;
            }
            HitAction::DialogConfirm => {
                match self.wizard.dialog.take() {
                    Some(Dialog::Quit) if !self.wizard.installing => self.exit = true,
                    Some(Dialog::ReplaceNixosBoot) => {
                        self.wizard.plan.replace_nixos_on_esp =
                            self.wizard.plan.esp_identity.clone();
                        self.handle_action(HitAction::StartInstall);
                    }
                    Some(Dialog::CancelInstall) => {
                        // Refused once the boot loader is being installed: the footer
                        // then says that it is too late.
                        let accepted = self.wizard.installing
                            && self
                                .wizard
                                .cancel
                                .as_ref()
                                .is_some_and(CancelToken::request);
                        if accepted {
                            self.wizard.cancelling = true;
                            self.wizard.show_live_log = true;
                        }
                    }
                    _ => {}
                }
                self.dirty = true;
            }
            HitAction::WelcomeInstall => {
                self.wizard.step = WizardStep::Region;
                self.wizard.kbd_focus = None;
                self.dirty = true;
            }
            HitAction::SelectStep(step) => {
                if !self.wizard.installing {
                    self.wizard.close_dropdown();
                    self.wizard.sync_inputs_to_plan();
                    self.wizard.step = step;
                    self.wizard.focus_field(None);
                    self.wizard.phase = None;
                    self.wizard.install_error = None;
                    self.dirty = true;
                }
            }
            HitAction::Back => {
                self.wizard.close_dropdown();
                if let Some(idx) = self.wizard.step.index() {
                    if idx > 0 {
                        self.wizard.sync_inputs_to_plan();
                        self.wizard.step = WizardStep::ORDERED[idx - 1];
                        // A new page: Tab starts at its top again.
                        self.wizard.kbd_focus = None;
                        self.wizard.focus_field(None);
                        self.wizard.phase = None;
                        self.wizard.install_error = None;
                        self.dirty = true;
                    }
                }
            }
            HitAction::Next => {
                self.wizard.close_dropdown();
                if let Err(err) = self.wizard.validate_current_step() {
                    self.wizard.validation_error = Some(err);
                    self.dirty = true;
                    return;
                }
                if let Some(idx) = self.wizard.step.index() {
                    if idx + 1 < WizardStep::ORDERED.len() {
                        self.wizard.step = WizardStep::ORDERED[idx + 1];
                        self.wizard.kbd_focus = None;
                        if self.wizard.step == WizardStep::User {
                            self.wizard.focus_field(Some(ActiveField::Hostname));
                        } else {
                            self.wizard.focus_field(None);
                        }
                        self.dirty = true;
                    }
                }
            }
            HitAction::StartInstall => {
                if self.wizard.installing {
                    return;
                }
                if let Err(err) = self.wizard.validate_all_before_install() {
                    self.wizard.validation_error = Some(err);
                    self.dirty = true;
                    return;
                }
                let (tx, rx) = mpsc::channel();
                self.runner_rx = Some(rx);
                let cancel = CancelToken::new();
                self.wizard.cancel = Some(cancel.clone());
                self.wizard.cancelling = false;
                self.wizard.cancel_outcome = None;
                self.wizard.installing = true;
                self.wizard.install_started_at = Some(Instant::now());
                self.wizard.install_logs.clear();
                self.wizard.install_error = None;
                self.wizard.log_scroll = 0;

                let plan = self.wizard.plan.clone();
                // The password fields are wiped once the installation has succeeded (see
                // RunnerEvent::Finished): after a failure they are needed for the retry.
                let user_pw = self.wizard.user_pass_input.text().to_string();
                let luks_pw = self.wizard.luks_pass_input.text().to_string();
                let offline_dir = self.wizard.probe.offline_inputs_dir.clone();
                spawn_installation(plan, user_pw, luks_pw, offline_dir, None, cancel, tx);
                self.dirty = true;
            }
            HitAction::Reboot => {
                let _ = Command::new("systemctl").arg("reboot").spawn();
            }
            HitAction::RescanHardware => {
                if self.rescan_rx.is_none() {
                    // lsblk and lspci can hang on a dying disk or a sleeping device.
                    let (tx, rx) = mpsc::channel();
                    std::thread::spawn(move || {
                        let _ = tx.send(SystemProbe::detect());
                    });
                    self.rescan_rx = Some(rx);
                    self.wizard.rescanning = true;
                    let _ = self.network_wake.send(());
                    self.start_wifi_scan();
                    self.dirty = true;
                }
            }
            HitAction::MoreWifi
            | HitAction::MoreDisks
            | HitAction::MoreEsp
            | HitAction::MoreRoot => {
                self.wizard.show_more(action);
                self.dirty = true;
            }
            HitAction::ToggleDropdown(kind) => {
                self.wizard.open_dropdown_menu(kind);
                self.dirty = true;
            }
            HitAction::CloseDropdown => {
                self.wizard.close_dropdown();
                self.dirty = true;
            }
            HitAction::SelectDropdownItem(kind, idx) => {
                match kind {
                    DropdownKind::Locale => {
                        if let Some(&(code, _, is_de)) = LOCALE_OPTIONS.get(idx) {
                            self.wizard.german = is_de;
                            self.window.set_title(window_title(is_de));
                            self.wizard.plan.locale = code.into();
                            vexel_i18n::init_with_config(Some(if is_de { "de" } else { "en" }));
                        }
                    }
                    DropdownKind::Timezone => {
                        if let Some(tz) = self.wizard.timezones.get(idx) {
                            self.wizard.plan.time_zone = tz.clone();
                        }
                    }
                    DropdownKind::Keyboard => {
                        if let Some(&(_, layout, variant)) = KB_PRESETS.get(idx) {
                            let before = self.wizard.boot_keyboard();
                            self.wizard.selected_kb_preset = idx;
                            self.wizard.plan.kb_layout = layout.into();
                            self.wizard.plan.kb_variant = variant.into();
                            self.apply_keyboard_to_session(layout, variant);
                            // The keys of the passphrase give other characters at boot
                            // now. The short names do not tell US from US Dvorak.
                            if self.wizard.kb_session == KbSessionState::Applied
                                && self.wizard.boot_keyboard() != before
                            {
                                self.wizard.clear_luks_passphrase();
                            }
                        }
                    }
                }
                self.wizard.close_dropdown();
                self.dirty = true;
            }
            HitAction::SwitchLiveKbLayout => {
                self.wizard.close_dropdown();
                if let Some(short) = switch_wm_keyboard_layout() {
                    self.wizard.set_live_keyboard(short);
                    self.dirty = true;
                }
            }
            HitAction::SetTheme(idx) => {
                self.wizard.close_dropdown();
                if let Some(swatch) = THEME_PRESETS.get(idx) {
                    self.wizard.plan.theme = swatch.id.into();
                    self.theme = load_theme_by_id(swatch.id);
                    set_wm_theme(swatch.id);
                    self.dirty = true;
                }
            }
            HitAction::ToggleOfflineMode => {
                self.wizard.toggle_offline_mode();
                self.dirty = true;
            }
            HitAction::RescanWifi => {
                self.start_wifi_scan();
                self.dirty = true;
            }
            HitAction::SelectWifi(idx) => {
                if let Some(net) = self.wizard.probe.wifi_networks.get(idx).cloned() {
                    if !net.secured {
                        self.start_wifi_connect(net, None);
                        self.wizard.selected_wifi_ssid = None;
                    } else {
                        self.wizard.selected_wifi_ssid = Some(net.ssid);
                        self.wizard.wifi_pass_input.set_text("");
                        self.wizard.focus_field(Some(ActiveField::WifiPass));
                    }
                    self.dirty = true;
                }
            }
            HitAction::ConnectWifi => {
                let net = self.wizard.selected_wifi_ssid.as_deref().and_then(|ssid| {
                    self.wizard
                        .probe
                        .wifi_networks
                        .iter()
                        .find(|n| n.ssid == ssid)
                        .cloned()
                });
                if let Some(net) = net {
                    let pw = self.wizard.wifi_pass_input.text().to_string();
                    self.wizard.wifi_pass_input.clear();
                    self.start_wifi_connect(net, Some(pw));
                    self.dirty = true;
                }
            }
            HitAction::SetPartModeErase => {
                self.wizard.plan.partition_mode = PartitionMode::EraseDisk;
                self.dirty = true;
            }
            HitAction::SetPartModeDualBoot => {
                self.wizard.plan.encrypt_luks = false;
                self.wizard.plan.enable_tpm2 = false;
                self.wizard.clear_luks_passphrase();
                self.wizard.focus_field(None);
                self.wizard.revalidate_dual_boot_selection();
                self.wizard.sync_dual_boot_partitions();
                self.dirty = true;
            }
            HitAction::SelectEspPart(idx) => {
                self.wizard.select_esp_choice(idx);
                self.dirty = true;
            }
            HitAction::SelectRootPart(idx) => {
                self.wizard.select_root_choice(idx);
                self.dirty = true;
            }
            HitAction::ToggleSnapshots => {
                self.wizard.plan.enable_snapshots = !self.wizard.plan.enable_snapshots;
                self.dirty = true;
            }
            HitAction::ToggleHibernation => {
                self.wizard.plan.enable_hibernation = !self.wizard.plan.enable_hibernation;
                self.dirty = true;
            }
            HitAction::ToggleTpm2
                if self.wizard.plan.encrypt_luks && !self.wizard.is_dual_boot() =>
            {
                self.wizard.plan.enable_tpm2 = !self.wizard.plan.enable_tpm2;
                self.dirty = true;
            }
            HitAction::SelectDisk(idx) => {
                if let Some(d) = self.wizard.probe.disks.get(idx) {
                    if !d.is_boot_medium {
                        self.wizard.selected_disk_idx = Some(idx);
                        self.wizard.plan.disk_device = d.path.clone();
                        self.dirty = true;
                    }
                }
            }
            HitAction::SetFsBtrfs => {
                self.wizard.plan.filesystem = FilesystemChoice::Btrfs;
                self.dirty = true;
            }
            HitAction::SetFsExt4 => {
                self.wizard.plan.filesystem = FilesystemChoice::Ext4;
                self.dirty = true;
            }
            HitAction::ToggleEncrypt if !self.wizard.is_dual_boot() => {
                self.wizard.plan.encrypt_luks = !self.wizard.plan.encrypt_luks;
                if self.wizard.plan.encrypt_luks {
                    self.wizard.plan.enable_tpm2 = self.wizard.probe.has_tpm2;
                    self.wizard.focus_field(Some(ActiveField::LuksPass));
                } else {
                    self.wizard.plan.enable_tpm2 = false;
                    self.wizard.focus_field(None);
                }
                self.dirty = true;
            }
            // Encryption and TPM2 are locked in dual-boot mode / without LUKS.
            HitAction::ToggleEncrypt | HitAction::ToggleTpm2 => {}
            HitAction::ToggleAutoLogin => {
                self.wizard.plan.auto_login = !self.wizard.plan.auto_login;
                self.dirty = true;
            }
            HitAction::SetGpu(gpu) => {
                self.wizard.select_gpu(gpu);
                self.dirty = true;
            }
            HitAction::ToggleLaptop => {
                self.wizard.plan.laptop = !self.wizard.plan.laptop;
                self.dirty = true;
            }
            HitAction::ToggleFingerprint => {
                self.wizard.plan.enable_fingerprint = !self.wizard.plan.enable_fingerprint;
                self.dirty = true;
            }
            HitAction::ToggleNixosHwProfile => {
                if self.wizard.plan.nixos_hardware_profile.is_some() {
                    self.wizard.plan.nixos_hardware_profile = None;
                } else {
                    self.wizard.plan.nixos_hardware_profile =
                        self.wizard.probe.detected_hw_profile.clone();
                }
                self.dirty = true;
            }
            HitAction::ToggleProfileDev => {
                self.wizard.plan.profile_dev = !self.wizard.plan.profile_dev;
                self.dirty = true;
            }
            HitAction::ToggleProfileGaming => {
                self.wizard.plan.profile_gaming = !self.wizard.plan.profile_gaming;
                self.dirty = true;
            }
            HitAction::ToggleExtraApp(idx) => {
                if let Some(app) = OPTIONAL_APPS.get(idx) {
                    if let Some(pos) = self
                        .wizard
                        .plan
                        .extra_packages
                        .iter()
                        .position(|p| p == app.attr)
                    {
                        self.wizard.plan.extra_packages.remove(pos);
                    } else {
                        self.wizard.plan.extra_packages.push(app.attr.to_string());
                    }
                    self.dirty = true;
                }
            }
            HitAction::ToggleConfigPreview => {
                self.wizard.sync_inputs_to_plan();
                self.wizard.show_config_preview = !self.wizard.show_config_preview;
                self.wizard.preview_scroll = 0;
                self.dirty = true;
            }
            HitAction::ToggleLiveLog => {
                self.wizard.show_live_log = !self.wizard.show_live_log;
                self.dirty = true;
            }
            HitAction::FocusField(field) => {
                self.wizard.focus_field(Some(field));
                self.dirty = true;
            }
            HitAction::TogglePasswordEye(field) => {
                match field {
                    ActiveField::WifiPass => self.wizard.wifi_pass_input.toggle_reveal(),
                    ActiveField::LuksPass => self.wizard.luks_pass_input.toggle_reveal(),
                    ActiveField::LuksConfirm => self.wizard.luks_confirm_input.toggle_reveal(),
                    ActiveField::UserPass => self.wizard.user_pass_input.toggle_reveal(),
                    ActiveField::UserPassConfirm => {
                        self.wizard.user_pass_confirm_input.toggle_reveal()
                    }
                    _ => {}
                }
                self.dirty = true;
            }
        }
    }

    fn render(&mut self) {
        if !self.configured || self.width < 64 || self.height < 64 {
            return;
        }
        let buf_scale = self.buf_scale.clamp(1, 3);
        let phys_w = self.width * buf_scale;
        let phys_h = self.height * buf_scale;
        let scale = vexel_ui::ui_layout_scale(buf_scale as f32);

        let need_new = self
            .canvas
            .as_ref()
            .map(|c| c.width() != phys_w || c.height() != phys_h)
            .unwrap_or(true);
        if need_new {
            self.canvas = Canvas::new(phys_w, phys_h);
        }
        let Some(mut canvas) = self.canvas.take() else {
            return;
        };

        let frame = render_installer(
            &mut canvas,
            &mut self.text_engine,
            &self.theme,
            &mut self.wizard,
            self.hovered,
            scale,
        );
        self.hits = frame.hits;
        // A control that is gone (other page, list rescanned) cannot keep the focus.
        if let Some(focus) = self.wizard.kbd_focus {
            if !self.hits.iter().any(|(_, action)| *action == focus) {
                self.wizard.kbd_focus = None;
            }
        }

        let stride = (phys_w * 4) as i32;
        if let Ok((buffer, shm_slice)) = self.pool.create_buffer(
            phys_w as i32,
            phys_h as i32,
            stride,
            wl_shm::Format::Xrgb8888,
        ) {
            canvas.write_wl_shm_argb8888(shm_slice);
            let surf = self.window.wl_surface();
            surf.set_buffer_scale(buf_scale as i32);
            let _ = buffer.attach_to(surf);
            surf.damage_buffer(0, 0, phys_w as i32, phys_h as i32);
            surf.commit();
        }
        self.canvas = Some(canvas);
        self.dirty = false;
    }

    fn hit_test(&self, px: f32, py: f32) -> Option<HitAction> {
        for &(rect, action) in self.hits.iter().rev() {
            if rect.contains(px, py) {
                return Some(action);
            }
        }
        None
    }
}

impl CompositorHandler for InstallerApp {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        let s = new_factor.clamp(1, 3) as u32;
        if self.buf_scale != s {
            self.buf_scale = s;
            self.dirty = true;
        }
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for InstallerApp {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl WindowHandler for InstallerApp {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        if !self.wizard.installing {
            self.exit = true;
        } else if self.wizard.dialog.is_none() {
            // Closing the window while it installs is a cancel, and asks first.
            self.handle_action(HitAction::CancelInstall);
        }
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &Window,
        configure: WindowConfigure,
        _: u32,
    ) {
        if let Some(w) = configure.new_size.0 {
            self.width = w.get();
        }
        if let Some(h) = configure.new_size.1 {
            self.height = h.get();
        }
        self.configured = true;
        self.dirty = true;
    }
}

impl SeatHandler for InstallerApp {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}

    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            if let Ok(kb) = self.seat_state.get_keyboard(qh, &seat, None) {
                self.keyboard = Some(kb);
            }
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            if let Ok(ptr) = self.seat_state.get_pointer(qh, &seat) {
                self.pointer = Some(ptr);
            }
        }
    }

    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard {
            if let Some(kb) = self.keyboard.take() {
                kb.release();
            }
        }
        if capability == Capability::Pointer {
            if let Some(ptr) = self.pointer.take() {
                ptr.release();
            }
        }
    }

    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for InstallerApp {
    vexel_ui::follow_keyboard_repeat!(key_repeater);

    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
    }
    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
    ) {
        self.key_repeater.clear();
    }

    fn press_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        if self.wizard.dialog.is_some() {
            match event.keysym {
                Keysym::Escape => self.handle_action(HitAction::DialogDismiss),
                Keysym::Tab
                | Keysym::ISO_Left_Tab
                | Keysym::Left
                | Keysym::Right
                | Keysym::Up
                | Keysym::Down => {
                    self.wizard.dialog_focus_confirm = !self.wizard.dialog_focus_confirm;
                    self.dirty = true;
                }
                Keysym::Return | Keysym::KP_Enter | Keysym::space => {
                    self.handle_action(if self.wizard.dialog_focus_confirm {
                        HitAction::DialogConfirm
                    } else {
                        HitAction::DialogDismiss
                    });
                }
                _ => {}
            }
            return;
        }

        if let Some(kind) = self.wizard.open_dropdown {
            match event.keysym {
                Keysym::Escape => {
                    self.wizard.close_dropdown();
                    self.wizard.kbd_focus = Some(HitAction::ToggleDropdown(kind));
                    self.dirty = true;
                    return;
                }
                Keysym::Down => {
                    let count = self.wizard.filtered_dropdown_items(kind).len();
                    if count > 0 {
                        self.wizard.dropdown_highlight =
                            (self.wizard.dropdown_highlight + 1).min(count - 1);
                        let max_vis = 6usize;
                        if self.wizard.dropdown_highlight >= self.wizard.dropdown_scroll + max_vis {
                            self.wizard.dropdown_scroll =
                                self.wizard.dropdown_highlight + 1 - max_vis;
                        }
                        self.dirty = true;
                    }
                    return;
                }
                Keysym::Up => {
                    self.wizard.dropdown_highlight =
                        self.wizard.dropdown_highlight.saturating_sub(1);
                    if self.wizard.dropdown_highlight < self.wizard.dropdown_scroll {
                        self.wizard.dropdown_scroll = self.wizard.dropdown_highlight;
                    }
                    self.dirty = true;
                    return;
                }
                Keysym::Return | Keysym::KP_Enter => {
                    let items = self.wizard.filtered_dropdown_items(kind);
                    if let Some(&(orig_idx, _)) = items.get(self.wizard.dropdown_highlight) {
                        self.handle_action(HitAction::SelectDropdownItem(kind, orig_idx));
                    } else {
                        self.wizard.close_dropdown();
                        self.dirty = true;
                    }
                    // Back to where the keyboard came from.
                    self.wizard.kbd_focus = Some(HitAction::ToggleDropdown(kind));
                    return;
                }
                _ => {}
            }
        }

        // Tab / Shift+Tab walk through everything on the page (see ui::focus_stops).
        if matches!(event.keysym, Keysym::Tab | Keysym::ISO_Left_Tab) {
            let reverse = self.modifiers.shift || event.keysym == Keysym::ISO_Left_Tab;
            if let Some(kind) = self.wizard.open_dropdown {
                self.wizard.close_dropdown();
                self.wizard.kbd_focus = Some(HitAction::ToggleDropdown(kind));
            }
            self.wizard.move_focus(&self.hits, reverse);
            self.dirty = true;
            return;
        }

        // Esc goes back: out of the config preview, else one page. What was typed
        // stays in its fields. Not while it installs (that takes the cancel
        // button and its confirmation) and not once it is done.
        if event.keysym == Keysym::Escape {
            if self.wizard.step == WizardStep::Summary && self.wizard.show_config_preview {
                self.handle_action(HitAction::ToggleConfigPreview);
            } else if !self.wizard.installing && self.wizard.phase != Some(InstallPhase::Completed)
            {
                self.handle_action(HitAction::Back);
            }
            return;
        }

        // A focused control: Enter and Space press it, the arrows move inside its
        // list or radio group.
        if let Some(action) = self.wizard.kbd_focus {
            match event.keysym {
                Keysym::Return | Keysym::KP_Enter | Keysym::space => {
                    self.handle_action(action);
                    self.dirty = true;
                    return;
                }
                Keysym::Up | Keysym::Left | Keysym::Down | Keysym::Right => {
                    let forward = matches!(event.keysym, Keysym::Down | Keysym::Right);
                    if self.wizard.move_focus_in_group(&self.hits, forward) {
                        self.dirty = true;
                        return;
                    }
                }
                _ => {}
            }
        }

        if matches!(event.keysym, Keysym::Return | Keysym::KP_Enter) && !self.wizard.installing {
            // Enter in the Wi-Fi password field connects; it must not skip to the next step.
            if self.wizard.active_field == Some(ActiveField::WifiPass) {
                self.handle_action(HitAction::ConnectWifi);
                return;
            }
            match self.wizard.step {
                WizardStep::Welcome => {
                    self.handle_action(HitAction::WelcomeInstall);
                    return;
                }
                WizardStep::Region
                | WizardStep::SystemCheck
                | WizardStep::Disk
                | WizardStep::User
                | WizardStep::HardwareProfiles => {
                    self.handle_action(HitAction::Next);
                    return;
                }
                WizardStep::Summary => {
                    // Never trigger destructive disk formatting on stray Enter
                    return;
                }
            }
        }
        if self.wizard.step == WizardStep::Summary && self.wizard.show_config_preview {
            match event.keysym {
                Keysym::Down | Keysym::j => {
                    self.wizard.preview_scroll = self.wizard.preview_scroll.saturating_add(3);
                    self.dirty = true;
                    return;
                }
                Keysym::Up | Keysym::k => {
                    self.wizard.preview_scroll = self.wizard.preview_scroll.saturating_sub(3);
                    self.dirty = true;
                    return;
                }
                Keysym::Page_Down => {
                    self.wizard.preview_scroll = self.wizard.preview_scroll.saturating_add(15);
                    self.dirty = true;
                    return;
                }
                Keysym::Page_Up => {
                    self.wizard.preview_scroll = self.wizard.preview_scroll.saturating_sub(15);
                    self.dirty = true;
                    return;
                }
                _ => {}
            }
        }

        // The installation log scrolls with the page keys.
        if self.wizard.step == WizardStep::Summary
            && self.wizard.phase.is_some()
            && self.wizard.show_live_log
        {
            match event.keysym {
                Keysym::Page_Up => {
                    self.wizard.log_scroll = self.wizard.log_scroll.saturating_add(10);
                    self.dirty = true;
                    return;
                }
                Keysym::Page_Down => {
                    self.wizard.log_scroll = self.wizard.log_scroll.saturating_sub(10);
                    self.dirty = true;
                    return;
                }
                _ => {}
            }
        }

        let key = match event.keysym {
            Keysym::Return | Keysym::KP_Enter => InputKey::Return,
            Keysym::Escape => InputKey::Escape,
            Keysym::BackSpace => InputKey::BackSpace,
            Keysym::Delete => InputKey::Delete,
            Keysym::Left => InputKey::Left,
            Keysym::Right => InputKey::Right,
            Keysym::Home => InputKey::Home,
            Keysym::End => InputKey::End,
            _ => event
                .keysym
                .key_char()
                .map(InputKey::Char)
                .unwrap_or(InputKey::Other),
        };

        let typed = matches!(key, InputKey::Char(_)) && !self.modifiers.ctrl;
        if let Some(input) = self.wizard.active_input_mut() {
            match input.handle_key(
                key,
                event.utf8.as_deref(),
                self.modifiers.ctrl,
                self.modifiers.shift,
                self.modifiers.alt,
            ) {
                TextInputEvent::Changed => {
                    self.wizard.validation_error = None;
                    self.note_typing(typed);
                    if self.wizard.open_dropdown.is_some() {
                        self.wizard.dropdown_highlight = 0;
                        self.wizard.dropdown_scroll = 0;
                    }
                    self.dirty = true;
                    if matches!(event.keysym, Keysym::BackSpace | Keysym::Delete)
                        || event.utf8.is_some()
                    {
                        self.key_repeater
                            .on_press((event.raw_code, event.keysym, event.utf8));
                    }
                }
                TextInputEvent::Moved => {
                    self.dirty = true;
                }
                TextInputEvent::Submitted => {
                    if self.wizard.step != WizardStep::Summary && !self.wizard.installing {
                        self.handle_action(HitAction::Next);
                    }
                }
                TextInputEvent::Cancelled => {
                    self.wizard.focus_field(None);
                    self.dirty = true;
                }
                TextInputEvent::Ignored => {}
            }
        }
    }

    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        self.key_repeater
            .on_release_if(|(code, _, _)| *code == event.raw_code);
    }

    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        modifiers: Modifiers,
        layout: u32,
    ) {
        self.modifiers = modifiers;
        // Super+K, wherever it was pressed.
        if layout != self.last_layout_group {
            self.last_layout_group = layout;
            if let Some(short) = query_wm_keyboard_layout() {
                self.wizard.set_live_keyboard(short);
                self.dirty = true;
            }
        }
    }
}

impl PointerHandler for InstallerApp {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        let buf_scale = self.buf_scale.clamp(1, 3) as f64;
        for ev in events {
            let px = (ev.position.0 * buf_scale) as f32;
            let py = (ev.position.1 * buf_scale) as f32;
            match ev.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    let hit = self.hit_test(px, py);
                    if hit != self.hovered {
                        self.hovered = hit;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Leave { .. } => {
                    if self.hovered.is_some() {
                        self.hovered = None;
                        self.dirty = true;
                    }
                }
                PointerEventKind::Press { button, .. } if button == BTN_LEFT => {
                    // The pointer took over: no keyboard ring on what it did not pick.
                    if self.wizard.kbd_focus.take().is_some() {
                        self.dirty = true;
                    }
                    if let Some(action) = self.hit_test(px, py) {
                        self.handle_action(action);
                    } else if self.wizard.active_field.is_some() {
                        self.wizard.focus_field(None);
                        self.dirty = true;
                    }
                }
                PointerEventKind::Axis {
                    vertical, source, ..
                } => {
                    let axis =
                        AxisInput::new(vertical.absolute, vertical.discrete, vertical.stop, source);
                    if self.wizard.open_dropdown.is_none() && self.wizard.step == WizardStep::Disk {
                        let row_h = if self.wizard.is_dual_boot() {
                            32.0
                        } else {
                            62.0
                        };
                        let rows = self.scroll.rows(axis, row_h, 1.0);
                        if rows != 0 {
                            self.wizard.scroll_disks(rows, px);
                            self.dirty = true;
                        }
                        continue;
                    }
                    // Lines of the log and the preview; the lists below move by one entry.
                    let delta = self.scroll.rows(axis, 16.0, 3.0);
                    if delta != 0 && self.wizard.open_dropdown.is_some() {
                        if delta > 0 {
                            self.wizard.dropdown_scroll =
                                self.wizard.dropdown_scroll.saturating_add(1);
                        } else {
                            self.wizard.dropdown_scroll =
                                self.wizard.dropdown_scroll.saturating_sub(1);
                        }
                        self.dirty = true;
                    } else if delta != 0 && self.wizard.step == WizardStep::HardwareProfiles {
                        if delta > 0 {
                            self.wizard.app_list_scroll = self
                                .wizard
                                .app_list_scroll
                                .saturating_add(1)
                                .min(OPTIONAL_APPS.len().saturating_sub(1));
                        } else {
                            self.wizard.app_list_scroll =
                                self.wizard.app_list_scroll.saturating_sub(1);
                        }
                        self.dirty = true;
                    } else if delta != 0 && self.wizard.step == WizardStep::Summary {
                        if self.wizard.show_config_preview {
                            if delta > 0 {
                                self.wizard.preview_scroll =
                                    self.wizard.preview_scroll.saturating_add(delta as usize);
                            } else {
                                self.wizard.preview_scroll =
                                    self.wizard.preview_scroll.saturating_sub((-delta) as usize);
                            }
                            self.dirty = true;
                        } else if self.wizard.show_live_log {
                            if delta < 0 {
                                self.wizard.log_scroll =
                                    self.wizard.log_scroll.saturating_add((-delta) as usize);
                            } else {
                                self.wizard.log_scroll =
                                    self.wizard.log_scroll.saturating_sub(delta as usize);
                            }
                            self.dirty = true;
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

impl ShmHandler for InstallerApp {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

delegate_compositor!(InstallerApp);
delegate_output!(InstallerApp);
delegate_shm!(InstallerApp);
delegate_seat!(InstallerApp);
delegate_keyboard!(InstallerApp);
delegate_pointer!(InstallerApp);
delegate_xdg_shell!(InstallerApp);
delegate_xdg_window!(InstallerApp);
delegate_registry!(InstallerApp);

impl ProvidesRegistryState for InstallerApp {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

fn load_theme_by_id(id: &str) -> Theme {
    if let Ok(dir) = std::env::var("VEXEL_THEMES_DIR") {
        let p = PathBuf::from(dir).join(format!("{id}.toml"));
        if let Ok(t) = Theme::from_file(&p) {
            return t;
        }
    }
    Theme::from_toml_str(FALLBACK_THEME_TOML).expect("valid embedded theme")
}

fn set_wm_theme(name: &str) {
    let Ok(mut stream) = UnixStream::connect(default_socket_path()) else {
        return;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(120)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(120)));
    let req = IpcRequest::new(
        4,
        IpcMethod::SetTheme {
            name: name.to_string(),
        },
    );
    if let Ok(line) = serde_json::to_string(&req) {
        let _ = writeln!(stream, "{line}");
    }
}

fn query_wm_theme() -> Option<Theme> {
    let mut stream = UnixStream::connect(default_socket_path()).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(120)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(120)));
    let req = IpcRequest::new(1, IpcMethod::GetTheme);
    let line = serde_json::to_string(&req).ok()?;
    writeln!(stream, "{line}").ok()?;
    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    reader.read_line(&mut resp_line).ok()?;
    let resp: IpcResponse = serde_json::from_str(&resp_line).ok()?;
    resp.result.and_then(|v| serde_json::from_value(v).ok())
}

fn query_wm_keyboard_layout() -> Option<String> {
    let mut stream = UnixStream::connect(default_socket_path()).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(120)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(120)));
    let req = IpcRequest::new(2, IpcMethod::GetKeyboardLayout);
    let mut line = serde_json::to_string(&req).ok()?;
    line.push('\n');
    stream.write_all(line.as_bytes()).ok()?;
    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    reader.read_line(&mut resp_line).ok()?;
    let resp: IpcResponse = serde_json::from_str(&resp_line).ok()?;
    let info: vexel_protocol::KeyboardLayoutInfo = serde_json::from_value(resp.result?).ok()?;
    Some(info.active_short)
}

/// Switches the running VEXEL session to `layout`/`variant` the way Settings does:
/// the user's layer of `vexel.kdl` gets the new values, then the compositor is told
/// to reload. It hands the new keymap to every client, this window included.
fn set_session_keyboard_layout(layout: &str, variant: &str) -> Result<(), String> {
    // Without a compositor to reload there is no point in writing its config.
    UnixStream::connect(default_socket_path()).map_err(|e| format!("vexel-wm: {e}"))?;
    let layered = VexelConfig::load_layered();
    let path = layered
        .user_path
        .ok_or_else(|| "no config directory (HOME unset)".to_string())?;
    if let Some(err) = layered.user_error {
        // Saving would throw away a file the user has to repair first.
        return Err(format!("{}: {err}", path.display()));
    }
    let mut config = layered.config;
    config.input.keyboard.layout = layout.to_string();
    config.input.keyboard.variant = variant.to_string();
    config
        .save_to_file_over(&path, &layered.base)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    reload_wm_config()
}

fn reload_wm_config() -> Result<(), String> {
    let mut stream =
        UnixStream::connect(default_socket_path()).map_err(|e| format!("vexel-wm: {e}"))?;
    // A reload re-reads themes and re-applies outputs: give it more than a query gets.
    let _ = stream.set_read_timeout(Some(Duration::from_millis(2000)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    let mut line =
        serde_json::to_string(&IpcRequest::new(5, IpcMethod::Reload)).map_err(|e| e.to_string())?;
    line.push('\n');
    stream
        .write_all(line.as_bytes())
        .map_err(|e| format!("vexel-wm: {e}"))?;
    let mut resp_line = String::new();
    BufReader::new(stream)
        .read_line(&mut resp_line)
        .map_err(|e| format!("vexel-wm: {e}"))?;
    let resp: IpcResponse =
        serde_json::from_str(&resp_line).map_err(|e| format!("vexel-wm: {e}"))?;
    match resp.error {
        Some(err) => Err(err.message),
        None => Ok(()),
    }
}

fn switch_wm_keyboard_layout() -> Option<String> {
    let mut stream = UnixStream::connect(default_socket_path()).ok()?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(120)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(120)));
    let req = IpcRequest::new(3, IpcMethod::SwitchKeyboardLayout);
    let mut line = serde_json::to_string(&req).ok()?;
    line.push('\n');
    stream.write_all(line.as_bytes()).ok()?;
    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    reader.read_line(&mut resp_line).ok()?;
    let resp: IpcResponse = serde_json::from_str(&resp_line).ok()?;
    let info: vexel_protocol::KeyboardLayoutInfo = serde_json::from_value(resp.result?).ok()?;
    Some(info.active_short)
}

fn run_dry_run(cli: Cli, mut probe: SystemProbe, theme_id: String) {
    probe.network = detect_network(Duration::from_secs(5));
    let mut plan = InstallPlan {
        host_name: cli.hostname,
        username: cli.username,
        theme: theme_id,
        gpu: probe.gpu_vendor,
        gpu_prime: probe.gpu_prime.clone(),
        nvidia_driver: probe.nvidia_driver,
        laptop: probe.is_laptop,
        encrypt_luks: cli.encrypt,
        offline_mode: cli.offline || probe.falls_back_to_offline(),
        filesystem: if cli.fs.eq_ignore_ascii_case("ext4") {
            FilesystemChoice::Ext4
        } else {
            FilesystemChoice::Btrfs
        },
        password_hash: "$y$j9T$dryrunplaceholder$dryrunhash".into(),
        ..Default::default()
    };
    if let Some(disk) = cli
        .disk
        .or_else(|| probe.first_installable_disk().map(|d| d.path.clone()))
    {
        plan.disk_device = disk;
    }
    if let (Some(esp_partition), Some(root_partition)) = (cli.esp, cli.root) {
        plan.partition_mode = PartitionMode::ExistingPartitions {
            esp_partition,
            root_partition,
        };
    }

    let dry_dir = cli.dry_run_dir.expect("checked by caller");
    match generate_config(&plan) {
        Ok(generated) => {
            if let Err(err) = installed_flake_lock(&plan, &probe.offline_inputs_dir)
                .and_then(|lock| generated.write_to_dir(&dry_dir, lock.as_deref()))
            {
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
}

fn window_title(german: bool) -> &'static str {
    if german {
        "VEXEL OS installieren"
    } else {
        "Install VEXEL OS"
    }
}

fn main() {
    vexel_ui::mem::tune_allocator();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    let cfg = VexelConfig::default();
    vexel_i18n::init_with_config(cfg.locale.as_deref());
    let theme_id = cli.theme.clone().unwrap_or(cfg.theme);

    let probe = SystemProbe::detect();
    info!(
        uefi = probe.is_uefi,
        laptop = probe.is_laptop,
        offline_ready = probe.offline_ready,
        gpu = ?probe.gpu_vendor,
        disks = probe.disks.len(),
        "system probe completed"
    );

    if cli.dry_run_dir.is_some() {
        run_dry_run(cli, probe, theme_id);
        return;
    }

    let conn = match Connection::connect_to_env() {
        Ok(c) => c,
        Err(e) => {
            error!("Failed to connect to Wayland display: {e}");
            std::process::exit(1);
        }
    };

    let (globals, mut event_queue) =
        registry_queue_init(&conn).expect("failed to init wayland registry");
    let qh = event_queue.handle();

    let compositor_state = CompositorState::bind(&globals, &qh).expect("wl_compositor unavailable");
    let xdg_shell = XdgShell::bind(&globals, &qh).expect("xdg_wm_base unavailable");
    let shm = Shm::bind(&globals, &qh).expect("wl_shm unavailable");

    let surface = compositor_state.create_surface(&qh);
    let window = xdg_shell.create_window(surface, WindowDecorations::RequestServer, &qh);
    window.set_title(window_title(vexel_i18n::current_locale().starts_with("de")));
    window.set_app_id("vexel-install");
    window.set_min_size(Some(ui::MIN_WINDOW));
    window.commit();

    let pool = SlotPool::new(1024 * 720 * 4, &shm).expect("failed to create wl_shm pool");
    let theme = if let Some(ref cli_theme) = cli.theme {
        load_theme_by_id(cli_theme)
    } else {
        query_wm_theme().unwrap_or_else(|| load_theme_by_id(&theme_id))
    };
    let mut wizard = WizardState::new(probe, theme.meta.id.clone(), cli.welcome, cli.offline);
    if let Some(short) = query_wm_keyboard_layout() {
        wizard.set_live_keyboard(short);
    }

    let (wifi_tx, wifi_rx) = mpsc::channel();
    let (network_tx, network_rx) = mpsc::channel();
    let network_wake = spawn_network_monitor(network_tx);

    let mut app = InstallerApp {
        registry_state: RegistryState::new(&globals),
        compositor_state,
        output_state: OutputState::new(&globals, &qh),
        seat_state: SeatState::new(&globals, &qh),
        shm,
        xdg_shell,

        window,
        pool,
        width: 980,
        height: 680,
        buf_scale: 1,
        configured: false,
        dirty: true,
        exit: false,

        theme,
        wizard,
        hits: Vec::new(),
        hovered: None,
        runner_rx: None,
        wifi_tx,
        wifi_rx,
        wifi_busy: false,
        rescan_rx: None,
        network_rx,
        network_wake,

        text_engine: TextEngine::new(),
        canvas: None,
        pointer: None,
        keyboard: None,
        modifiers: Modifiers::default(),
        last_layout_group: 0,
        scroll: ScrollAccumulator::default(),
        key_repeater: KeyRepeater::desktop_default(),
    };

    app.start_wifi_scan();

    while !app.exit {
        if let Err(e) = event_queue.dispatch_pending(&mut app) {
            error!("Wayland dispatch error: {e}");
            break;
        }

        // Drain streaming runner events
        let mut runner_done = false;
        if let Some(ref rx) = app.runner_rx {
            loop {
                match rx.try_recv() {
                    Ok(ev) => match ev {
                        RunnerEvent::Phase(p) => {
                            app.wizard.phase = Some(p);
                            app.dirty = true;
                        }
                        RunnerEvent::Log(line) => {
                            app.wizard.install_logs.push(line);
                            if app.wizard.install_logs.len() > 2000 {
                                app.wizard.install_logs.drain(..400);
                            }
                            app.dirty = true;
                        }
                        RunnerEvent::Cancelled {
                            disk_touched,
                            released,
                        } => {
                            app.wizard.end_installation();
                            app.wizard.cancel_outcome = Some(CancelOutcome {
                                disk_touched,
                                released,
                            });
                            runner_done = true;
                            app.dirty = true;
                        }
                        RunnerEvent::EspHasNixos => {
                            app.wizard.ask_to_replace_nixos_boot();
                            runner_done = true;
                            app.dirty = true;
                        }
                        RunnerEvent::Finished(res) => {
                            app.wizard.end_installation();
                            match res {
                                Ok(()) => {
                                    app.wizard.user_pass_input.clear();
                                    app.wizard.user_pass_confirm_input.clear();
                                    app.wizard.clear_luks_passphrase();
                                }
                                Err(err) => app.wizard.install_error = Some(err),
                            }
                            runner_done = true;
                            app.dirty = true;
                        }
                    },
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        if app.wizard.installing {
                            app.wizard.end_installation();
                            app.wizard.phase = Some(InstallPhase::Failed);
                            app.wizard.install_error = Some(if app.wizard.german {
                                "Installations-Thread wurde unerwartet beendet.".into()
                            } else {
                                "Installer worker exited unexpectedly.".into()
                            });
                            app.dirty = true;
                        }
                        runner_done = true;
                        break;
                    }
                }
            }
        }
        if runner_done {
            app.runner_rx = None;
        }

        if app.wizard.installing {
            app.dirty = true;
        }

        while let Ok(ev) = app.wifi_rx.try_recv() {
            app.handle_wifi_event(ev);
        }
        if let Some(rx) = &app.rescan_rx {
            match rx.try_recv() {
                Ok(probe) => {
                    app.wizard.apply_rescan(probe);
                    app.rescan_rx = None;
                    app.dirty = true;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    app.wizard.rescanning = false;
                    app.rescan_rx = None;
                    app.dirty = true;
                }
            }
        }
        while let Ok(network) = app.network_rx.try_recv() {
            if network != app.wizard.probe.network {
                app.wizard.set_network(network);
                app.dirty = true;
            }
        }

        if let Some((_, sym, utf8)) = app.key_repeater.poll() {
            let key = match sym {
                Keysym::BackSpace => InputKey::BackSpace,
                Keysym::Delete => InputKey::Delete,
                _ => InputKey::Other,
            };
            if let Some(input) = app.wizard.active_input_mut() {
                if matches!(
                    input.handle_key(key, utf8.as_deref(), false, false, false),
                    TextInputEvent::Changed
                ) {
                    app.dirty = true;
                    app.note_typing(key == InputKey::Other);
                }
            }
        }

        if app.dirty && app.configured {
            app.render();
        }
        let _ = conn.flush();

        if let Some(guard) = event_queue.prepare_read() {
            let mut pfd = libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let idle_ms = if app.wizard.installing {
                32
            } else if app.wifi_busy || app.rescan_rx.is_some() {
                100
            } else {
                250
            };
            let poll_ms = app.key_repeater.poll_timeout_ms(idle_ms);
            let ret = unsafe { libc::poll(&mut pfd, 1, poll_ms) };
            if ret > 0 {
                if (pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0 {
                    drop(guard);
                    break;
                }
                if (pfd.revents & libc::POLLIN) != 0 {
                    if guard.read().is_err() {
                        break;
                    }
                } else {
                    drop(guard);
                }
            } else {
                drop(guard);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The texts live in vexel-de's catalogs (vexel-i18n). A key missing there is
    /// shown to the user as the key itself, so a vexel-de that is older than this
    /// code (flake.lock not bumped) has to fail here, not on someone's screen.
    #[test]
    fn every_i18n_key_used_here_is_in_the_catalog() {
        let needle = format!("\"{}.", "install");
        let mut keys = std::collections::BTreeSet::new();
        for src in [
            include_str!("main.rs"),
            include_str!("ui.rs"),
            include_str!("runner.rs"),
            include_str!("probe.rs"),
            include_str!("generator.rs"),
        ] {
            for (at, _) in src.match_indices(&needle) {
                let rest = &src[at + 1..];
                let key = &rest[..rest.find('"').unwrap_or(0)];
                if !key.is_empty()
                    && key
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "._".contains(c))
                {
                    keys.insert(key);
                }
            }
        }
        assert!(!keys.is_empty(), "the scan found no keys at all");
        let missing: Vec<&str> = keys
            .into_iter()
            .filter(|key| vexel_i18n::t_en(key) == *key)
            .collect();
        assert!(
            missing.is_empty(),
            "not in vexel-i18n's en.toml: {missing:?}"
        );
    }

    #[test]
    fn embedded_fallback_theme_parses() {
        let t = Theme::from_toml_str(FALLBACK_THEME_TOML).expect("valid fallback theme");
        assert_eq!(t.meta.id, "catppuccin-frappe");
    }
}
