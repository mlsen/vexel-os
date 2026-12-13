use std::time::Instant;

use vexel_protocol::Theme;
use vexel_ui::{draw_spinner, render_theme_wallpaper, Canvas, Color, TextAlign, TextEngine, TextInput, TextStyle, UiRect};

use crate::generator::{
    generate_config, validate_hostname, validate_password_pair, validate_username,
    FilesystemChoice, InstallPlan, OPTIONAL_APPS,
};
use crate::probe::{format_bytes, GpuVendor, SystemProbe};
use crate::runner::InstallPhase;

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
pub enum ActiveField {
    KbTest,
    LuksPass,
    LuksConfirm,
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

    // Step 1: Region & Keyboard
    SetLocaleDe,
    SetLocaleEn,
    SetTimezone(usize),
    SetKeyboardPreset(usize),
    SwitchLiveKbLayout,
    SetTheme(usize),

    // Step 2: System check
    ToggleOfflineMode,

    // Step 3: Disk
    SelectDisk(usize),
    SetFsBtrfs,
    SetFsExt4,
    ToggleEncrypt,

    // Step 4: User
    ToggleAutoLogin,

    // Step 5: Hardware & Profiles
    SetGpu(GpuVendor),
    ToggleLaptop,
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

pub const TIMEZONE_PRESETS: &[&str] = &[
    "Europe/Berlin",
    "Europe/Vienna",
    "Europe/Zurich",
    "UTC",
    "America/New_York",
];

pub const KB_PRESETS: &[(&str, &str, &str)] = &[
    ("US AltGr-Intl + DE", "us,de", "altgr-intl,"),
    ("Deutsch (DE)", "de,us", ",altgr-intl"),
    ("US Standard", "us", ""),
    ("Schweiz (CH-DE)", "ch", "de_nodeadkeys"),
];

pub const THEME_PRESETS: &[(&str, &str)] = &[
    ("catppuccin-frappe", "Catppuccin Frappé"),
    ("catppuccin-macchiato", "Catppuccin Macchiato"),
    ("catppuccin-mocha", "Catppuccin Mocha"),
    ("catppuccin-latte", "Catppuccin Latte"),
];

pub struct WizardState {
    pub step: WizardStep,
    pub german: bool,
    pub probe: SystemProbe,
    pub plan: InstallPlan,

    pub selected_disk_idx: Option<usize>,
    pub selected_kb_preset: usize,
    pub live_kb_short: String,

    pub active_field: Option<ActiveField>,
    pub kb_test_input: TextInput,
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
    pub install_error: Option<String>,
    pub validation_error: Option<String>,
}

impl WizardState {
    pub fn new(probe: SystemProbe, theme_id: String, show_welcome: bool, force_offline: bool) -> Self {
        let mut plan = InstallPlan {
            theme: theme_id,
            gpu: probe.gpu_vendor,
            laptop: probe.is_laptop,
            offline_mode: force_offline || (probe.offline_ready && !probe.network_online),
            ..Default::default()
        };

        let selected_disk_idx = probe
            .disks
            .iter()
            .position(|d| !d.is_boot_medium);
        if let Some(idx) = selected_disk_idx {
            plan.disk_device = probe.disks[idx].path.clone();
        }

        let german = vexel_i18n::current_locale()
            .to_ascii_lowercase()
            .starts_with("de");
        plan.locale = if german {
            "de_DE.UTF-8".into()
        } else {
            "en_US.UTF-8".into()
        };

        let mut luks_pass = TextInput::new_password();
        luks_pass.focused = false;
        let mut luks_confirm = TextInput::new_password();
        luks_confirm.focused = false;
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

        Self {
            step: if show_welcome {
                WizardStep::Welcome
            } else {
                WizardStep::Region
            },
            german,
            probe,
            plan,
            selected_disk_idx,
            selected_kb_preset: 0,
            live_kb_short: "US".into(),
            active_field: None,
            kb_test_input: kb_test,
            luks_pass_input: luks_pass,
            luks_confirm_input: luks_confirm,
            hostname_input,
            username_input,
            fullname_input,
            user_pass_input: user_pass,
            user_pass_confirm_input: user_pass_confirm,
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
            validation_error: None,
        }
    }

    pub fn sync_inputs_to_plan(&mut self) {
        self.plan.host_name = self.hostname_input.text().trim().to_string();
        self.plan.username = self.username_input.text().trim().to_string();
        self.plan.full_name = self.fullname_input.text().trim().to_string();
        if let Some(idx) = self.selected_disk_idx {
            if let Some(d) = self.probe.disks.get(idx) {
                self.plan.disk_device = d.path.clone();
            }
        }
    }

    pub fn focus_field(&mut self, target: Option<ActiveField>) {
        self.active_field = target;
        self.kb_test_input.focused = target == Some(ActiveField::KbTest);
        self.luks_pass_input.focused = target == Some(ActiveField::LuksPass);
        self.luks_confirm_input.focused = target == Some(ActiveField::LuksConfirm);
        self.hostname_input.focused = target == Some(ActiveField::Hostname);
        self.username_input.focused = target == Some(ActiveField::Username);
        self.fullname_input.focused = target == Some(ActiveField::FullName);
        self.user_pass_input.focused = target == Some(ActiveField::UserPass);
        self.user_pass_confirm_input.focused = target == Some(ActiveField::UserPassConfirm);
    }

    pub fn active_input_mut(&mut self) -> Option<&mut TextInput> {
        match self.active_field? {
            ActiveField::KbTest => Some(&mut self.kb_test_input),
            ActiveField::LuksPass => Some(&mut self.luks_pass_input),
            ActiveField::LuksConfirm => Some(&mut self.luks_confirm_input),
            ActiveField::Hostname => Some(&mut self.hostname_input),
            ActiveField::Username => Some(&mut self.username_input),
            ActiveField::FullName => Some(&mut self.fullname_input),
            ActiveField::UserPass => Some(&mut self.user_pass_input),
            ActiveField::UserPassConfirm => Some(&mut self.user_pass_confirm_input),
        }
    }

    pub fn cycle_focus_in_step(&mut self, reverse: bool) {
        let fields: &[ActiveField] = match self.step {
            WizardStep::Region => &[ActiveField::KbTest],
            WizardStep::Disk if self.plan.encrypt_luks => {
                &[ActiveField::LuksPass, ActiveField::LuksConfirm]
            }
            WizardStep::User => &[
                ActiveField::Hostname,
                ActiveField::Username,
                ActiveField::FullName,
                ActiveField::UserPass,
                ActiveField::UserPassConfirm,
            ],
            _ => &[],
        };
        if fields.is_empty() {
            return;
        }
        let next = match self.active_field.and_then(|f| fields.iter().position(|&x| x == f)) {
            Some(pos) => {
                let n = fields.len() as isize;
                let idx = (pos as isize + if reverse { -1 } else { 1 }).rem_euclid(n) as usize;
                fields[idx]
            }
            None => fields[0],
        };
        self.focus_field(Some(next));
    }

    pub fn validate_current_step(&mut self) -> Result<(), String> {
        self.sync_inputs_to_plan();
        match self.step {
            WizardStep::Disk => {
                let Some(idx) = self.selected_disk_idx else {
                    return Err(if self.german {
                        "Bitte ein Ziel-Laufwerk auswählen.".into()
                    } else {
                        "Please select a target disk.".into()
                    });
                };
                if let Some(d) = self.probe.disks.get(idx) {
                    if d.is_boot_medium {
                        return Err(if self.german {
                            "Das Boot-Medium kann nicht überschrieben werden.".into()
                        } else {
                            "Cannot install onto the active boot medium.".into()
                        });
                    }
                }
                if self.plan.encrypt_luks {
                    validate_password_pair(
                        self.luks_pass_input.text(),
                        self.luks_confirm_input.text(),
                    )?;
                }
                Ok(())
            }
            WizardStep::User => {
                validate_hostname(&self.plan.host_name)?;
                validate_username(&self.plan.username)?;
                validate_password_pair(
                    self.user_pass_input.text(),
                    self.user_pass_confirm_input.text(),
                )?;
                Ok(())
            }
            _ => Ok(()),
        }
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
    let de = state.german;

    let c_bg = Color::from_hex_or(&theme.colors.bg, Color::rgba(20, 23, 31, 255));
    let c_surface = Color::from_hex_or(&theme.colors.surface, Color::rgba(26, 30, 40, 255));
    let c_surface_alt = Color::from_hex_or(&theme.colors.titlebar, Color::rgba(32, 37, 49, 255));
    let c_border = Color::from_hex_or(&theme.colors.border, Color::rgba(46, 52, 68, 255));
    let c_accent = Color::from_hex_or(&theme.colors.accent, Color::rgba(76, 139, 245, 255));
    let c_accent_txt = Color::from_hex_or(&theme.colors.accent_text, Color::WHITE);
    let c_text = Color::from_hex_or(&theme.colors.text_primary, Color::rgba(232, 236, 244, 255));
    let c_text_sec = Color::from_hex_or(&theme.colors.text_secondary, Color::rgba(164, 174, 194, 255));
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
        canvas.fill_rounded_rect(cx, cy, card_w, card_h, 16.0 * scale, c_surface.with_alpha(244));
        canvas.stroke_rounded_rect(cx, cy, card_w, card_h, 16.0 * scale, 1.5 * scale, c_border);

        text_engine.draw_text(
            canvas,
            if de { "Willkommen bei VEXEL OS" } else { "Welcome to VEXEL OS" },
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

        // Try card
        let try_bg = if hovered == Some(HitAction::WelcomeTry) {
            c_surface_alt
        } else {
            c_bg.with_alpha(210)
        };
        canvas.fill_rounded_rect(try_r.x, try_r.y, try_r.w, try_r.h, 12.0 * scale, try_bg);
        canvas.stroke_rounded_rect(try_r.x, try_r.y, try_r.w, try_r.h, 12.0 * scale, 1.5 * scale, c_border);
        text_engine.draw_text(
            canvas,
            if de { "VEXEL OS ausprobieren" } else { "Try VEXEL OS" },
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
        text_engine.draw_text(
            canvas,
            if de {
                "Live-Desktop testen ohne Änderungen an deinen Festplatten."
            } else {
                "Explore the live desktop without modifying any drives."
            },
            (try_r.x + 18.0 * scale) as i32,
            (try_r.y + 82.0 * scale) as i32,
            (try_r.w - 36.0 * scale) as i32,
            (46.0 * scale) as i32,
            TextStyle {
                font_family: ui_font,
                size: 12.5 * scale,
                color: c_text_sec,
                align: TextAlign::Center,
                ..Default::default()
            },
        );
        hits.push((try_r, HitAction::WelcomeTry));

        // Install card (accent highlight)
        let inst_bg = if hovered == Some(HitAction::WelcomeInstall) {
            c_accent
        } else {
            c_accent.with_alpha(225)
        };
        canvas.fill_rounded_rect(inst_r.x, inst_r.y, inst_r.w, inst_r.h, 12.0 * scale, inst_bg);
        text_engine.draw_text(
            canvas,
            if de { "VEXEL OS installieren" } else { "Install VEXEL OS" },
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
        text_engine.draw_text(
            canvas,
            if de {
                "Geführter 6-Schritt-Assistent (Btrfs, LUKS2, Offline-fähig)."
            } else {
                "Guided 6-step wizard (Btrfs, LUKS2, offline capable)."
            },
            (inst_r.x + 18.0 * scale) as i32,
            (inst_r.y + 82.0 * scale) as i32,
            (inst_r.w - 36.0 * scale) as i32,
            (46.0 * scale) as i32,
            TextStyle {
                font_family: ui_font,
                size: 12.5 * scale,
                color: c_accent_txt.with_alpha(230),
                align: TextAlign::Center,
                ..Default::default()
            },
        );
        hits.push((inst_r, HitAction::WelcomeInstall));

        return RenderedFrame { hits };
    }

    // ── Sidebar (left 224px) ──
    let side_w = (224.0 * scale).min(w * 0.28);
    let foot_h = 62.0 * scale;
    canvas.fill_rect_fast(0, (3.0 * scale) as i32, side_w as i32, h as i32, c_surface);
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
        if de { "System-Installer" } else { "System Installer" },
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
            canvas.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, 8.0 * scale, c_accent.with_alpha(45));
            canvas.stroke_rounded_rect(rect.x, rect.y, rect.w, rect.h, 8.0 * scale, 1.0 * scale, c_accent);
        } else if is_hover && !state.installing {
            canvas.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, 8.0 * scale, c_surface_alt);
        }

        // Step number badge
        let b_d = 22.0 * scale;
        let bx = rect.x + 8.0 * scale;
        let by = rect.y + (rect.h - b_d) * 0.5;
        let badge_bg = if is_active {
            c_accent
        } else if is_done {
            c_ok
        } else {
            c_border
        };
        canvas.fill_rounded_rect(bx, by, b_d, b_d, b_d * 0.5, badge_bg);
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
                font_family: ui_font,
                size: 11.5 * scale,
                bold: true,
                color: if is_active || is_done { c_accent_txt } else { c_text_sec },
                align: TextAlign::Center,
                ..Default::default()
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

        if !state.installing && i <= current_step_idx {
            hits.push((rect, HitAction::SelectStep(step)));
        }
    }

    // Mode pill at bottom-left of sidebar
    {
        let mode_y = h - 42.0 * scale;
        let mode_lbl = if state.plan.offline_mode {
            if de { "● Offline-Modus" } else { "● Offline Mode" }
        } else if state.probe.network_online {
            if de { "● Online bereit" } else { "● Online Ready" }
        } else if de {
            "● Kein Netzwerk"
        } else {
            "● No Network"
        };
        let mode_col = if state.plan.offline_mode || state.probe.network_online {
            c_ok
        } else {
            c_warn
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

    // ── Main content area ──
    let pad = 26.0 * scale;
    let cx = side_w + pad;
    let cw = (w - side_w - pad * 2.0).max(200.0);
    let cy_top = 24.0 * scale;
    let content_bottom = h - foot_h - 10.0 * scale;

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
                if de { "Willkommen & Region" } else { "Welcome & Region" },
                if de {
                    "Sprache, Zeitzone, Tastaturlayout und Erscheinungsbild festlegen."
                } else {
                    "Choose language, time zone, keyboard layout, and desktop theme."
                },
            );

            let mut y = cy_top + 66.0 * scale;
            // Language pills
            draw_section_label(canvas, text_engine, cx, y, cw, scale, ui_font, c_muted, if de { "Sprache" } else { "Language" });
            y += 22.0 * scale;
            let lang_w = 180.0 * scale;
            let lang_h = 34.0 * scale;
            draw_choice_pill(canvas, text_engine, UiRect::new(cx, y, lang_w, lang_h), "Deutsch (de_DE)", de, hovered == Some(HitAction::SetLocaleDe), scale, ui_font, c_surface, c_surface_alt, c_border, c_accent, c_text, c_accent_txt);
            hits.push((UiRect::new(cx, y, lang_w, lang_h), HitAction::SetLocaleDe));

            let en_r = UiRect::new(cx + lang_w + 10.0 * scale, y, lang_w, lang_h);
            draw_choice_pill(canvas, text_engine, en_r, "English (en_US)", !de, hovered == Some(HitAction::SetLocaleEn), scale, ui_font, c_surface, c_surface_alt, c_border, c_accent, c_text, c_accent_txt);
            hits.push((en_r, HitAction::SetLocaleEn));
            y += lang_h + 18.0 * scale;

            // Timezone pills
            draw_section_label(canvas, text_engine, cx, y, cw, scale, ui_font, c_muted, if de { "Zeitzone" } else { "Time Zone" });
            y += 22.0 * scale;
            let mut tx = cx;
            for (i, &tz) in TIMEZONE_PRESETS.iter().enumerate() {
                let tw = (tz.len() as f32 * 7.6 + 22.0) * scale;
                let r = UiRect::new(tx, y, tw, 30.0 * scale);
                let active = state.plan.time_zone == tz;
                draw_choice_pill(canvas, text_engine, r, tz, active, hovered == Some(HitAction::SetTimezone(i)), scale, ui_font, c_surface, c_surface_alt, c_border, c_accent, c_text, c_accent_txt);
                hits.push((r, HitAction::SetTimezone(i)));
                tx += tw + 8.0 * scale;
            }
            y += 46.0 * scale;

            // Keyboard presets + live switch + test input
            draw_section_label(canvas, text_engine, cx, y, cw, scale, ui_font, c_muted, if de { "Tastaturlayout" } else { "Keyboard Layout" });
            y += 22.0 * scale;
            let mut kx = cx;
            for (i, &(lbl, _, _)) in KB_PRESETS.iter().enumerate() {
                let kw = (lbl.len() as f32 * 7.4 + 22.0) * scale;
                let r = UiRect::new(kx, y, kw, 30.0 * scale);
                draw_choice_pill(canvas, text_engine, r, lbl, state.selected_kb_preset == i, hovered == Some(HitAction::SetKeyboardPreset(i)), scale, ui_font, c_surface, c_surface_alt, c_border, c_accent, c_text, c_accent_txt);
                hits.push((r, HitAction::SetKeyboardPreset(i)));
                kx += kw + 8.0 * scale;
            }
            y += 40.0 * scale;

            // Live layout switch pill + test text field
            let live_btn_w = 148.0 * scale;
            let live_r = UiRect::new(cx, y, live_btn_w, 34.0 * scale);
            let live_lbl = format!("Live: {}  ↻", state.live_kb_short);
            draw_choice_pill(canvas, text_engine, live_r, &live_lbl, false, hovered == Some(HitAction::SwitchLiveKbLayout), scale, mono_font, c_surface, c_surface_alt, c_border, c_accent, c_text, c_accent_txt);
            hits.push((live_r, HitAction::SwitchLiveKbLayout));

            let test_r = UiRect::new(cx + live_btn_w + 10.0 * scale, y, (cw - live_btn_w - 10.0 * scale).max(160.0), 34.0 * scale);
            let test_ph = if de { "Hier Tastatur testen (z. B. äöüß @ €)…" } else { "Type here to test keyboard layout…" };
            let _ = state.kb_test_input.render(canvas, text_engine, test_r.x, test_r.y, test_r.w, test_r.h, scale, theme, test_ph, 13.0 * scale, None);
            hits.push((test_r, HitAction::FocusField(ActiveField::KbTest)));
            y += 52.0 * scale;

            // Theme selector
            draw_section_label(canvas, text_engine, cx, y, cw, scale, ui_font, c_muted, "VEXEL Theme");
            y += 22.0 * scale;
            let th_w = ((cw - 24.0 * scale) / 4.0).max(110.0 * scale);
            for (i, &(id, lbl)) in THEME_PRESETS.iter().enumerate() {
                let r = UiRect::new(cx + i as f32 * (th_w + 8.0 * scale), y, th_w, 48.0 * scale);
                let active = state.plan.theme == id;
                draw_choice_pill(canvas, text_engine, r, lbl, active, hovered == Some(HitAction::SetTheme(i)), scale, ui_font, c_surface, c_surface_alt, c_border, c_accent, c_text, c_accent_txt);
                hits.push((r, HitAction::SetTheme(i)));
            }
        }

        WizardStep::SystemCheck => {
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
                if de { "System-Check" } else { "System Check" },
                if de {
                    "Automatische Prüfung von UEFI, Stromversorgung, Netzwerk und Hardware."
                } else {
                    "Automatic verification of UEFI firmware, power, network, and hardware."
                },
            );

            let rescan_r = UiRect::new(cx + cw - 120.0 * scale, cy_top + 4.0 * scale, 120.0 * scale, 30.0 * scale);
            draw_choice_pill(canvas, text_engine, rescan_r, if de { "↻ Neu prüfen" } else { "↻ Re-scan" }, false, hovered == Some(HitAction::RescanHardware), scale, ui_font, c_surface, c_surface_alt, c_border, c_accent, c_text, c_accent_txt);
            hits.push((rescan_r, HitAction::RescanHardware));

            let mut y = cy_top + 72.0 * scale;
            let row_h = 54.0 * scale;
            let gap = 10.0 * scale;

            let checks = [
                (
                    state.probe.is_uefi,
                    "UEFI Firmware",
                    if state.probe.is_uefi {
                        if de { "UEFI-Boot erkannt (systemd-boot + GPT bereit)" } else { "UEFI boot detected (systemd-boot + GPT ready)" }.to_string()
                    } else {
                        if de { "Kein /sys/firmware/efi gefunden — UEFI wird für disko benötigt!" } else { "No /sys/firmware/efi detected — UEFI is required!" }.to_string()
                    },
                ),
                (
                    state.probe.on_ac_power,
                    if de { "Stromversorgung" } else { "Power Supply" },
                    if state.probe.is_laptop {
                        let pct = state.probe.battery_percent.map(|p| format!(" ({p}%)")).unwrap_or_default();
                        if state.probe.on_ac_power {
                            if de { format!("Laptop am Netzteil angeschlossen{pct}") } else { format!("Laptop plugged into AC power{pct}") }
                        } else {
                            if de { format!("Akkubetrieb{pct} — Netzteil empfohlen") } else { format!("Running on battery{pct} — AC power recommended") }
                        }
                    } else {
                        if de { "Desktop-Netzteil (AC)" } else { "Desktop AC power" }.to_string()
                    },
                ),
                (
                    state.probe.network_online || state.probe.offline_ready,
                    if de { "Netzwerk & Offline-Closure" } else { "Network & Offline Closure" },
                    match (state.probe.network_online, state.probe.offline_ready) {
                        (true, true) => if de { "Online + Offline-Closure im ISO verfügbar" } else { "Online + Offline ISO closure available" }.into(),
                        (true, false) => if de { "Online (Pakete werden via Nix-Cache geladen)" } else { "Online (packages fetched via Nix cache)" }.into(),
                        (false, true) => if de { "Offline — Base Desktop kann 100 % offline installiert werden!" } else { "Offline — Base Desktop can be installed 100% offline!" }.into(),
                        (false, false) => if de { "Offline und kein Offline-ISO-Closure gefunden" } else { "Offline and no offline ISO closure detected" }.into(),
                    },
                ),
                (
                    true,
                    if de { "Hardware-Erkennung" } else { "Detected Hardware" },
                    format!(
                        "{} · {:.0} GiB RAM · GPU: {}",
                        state.probe.cpu_model, state.probe.memory_gib, state.probe.gpu_description
                    ),
                ),
            ];

            for (ok, title, detail) in checks {
                canvas.fill_rounded_rect(cx, y, cw, row_h, 10.0 * scale, c_surface);
                canvas.stroke_rounded_rect(cx, y, cw, row_h, 10.0 * scale, 1.0 * scale, c_border);
                let dot_col = if ok { c_ok } else { c_warn };
                canvas.fill_rounded_rect(cx + 14.0 * scale, y + (row_h - 14.0 * scale) * 0.5, 14.0 * scale, 14.0 * scale, 7.0 * scale, dot_col);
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
                y += row_h + gap;
            }

            if state.probe.offline_ready {
                let off_r = UiRect::new(cx, y + 8.0 * scale, cw, 38.0 * scale);
                draw_checkbox_row(
                    canvas,
                    text_engine,
                    off_r,
                    state.plan.offline_mode,
                    if de {
                        "Offline-Installation erzwingen (nutzt vorgebautes ISO-Closure ohne Downloads)"
                    } else {
                        "Force offline installation (uses bundled ISO closure without downloads)"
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
                if de { "Datenträger & Verschlüsselung" } else { "Target Disk & Encryption" },
                if de {
                    "Wähle das Ziel-Laufwerk. Das aktive Boot-Medium ist automatisch geschützt."
                } else {
                    "Choose target drive. The active boot medium is automatically protected."
                },
            );

            let mut y = cy_top + 66.0 * scale;
            if state.probe.disks.is_empty() {
                text_engine.draw_text(
                    canvas,
                    if de { "Keine Laufwerke gefunden." } else { "No storage disks detected." },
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
                for (i, disk) in state.probe.disks.iter().take(4).enumerate() {
                    let r = UiRect::new(cx, y, cw, 54.0 * scale);
                    let selected = state.selected_disk_idx == Some(i);
                    let bg = if disk.is_boot_medium {
                        c_surface.with_alpha(130)
                    } else if selected {
                        c_accent.with_alpha(40)
                    } else if hovered == Some(HitAction::SelectDisk(i)) {
                        c_surface_alt
                    } else {
                        c_surface
                    };
                    let border = if selected { c_accent } else { c_border };
                    canvas.fill_rounded_rect(r.x, r.y, r.w, r.h, 10.0 * scale, bg);
                    canvas.stroke_rounded_rect(r.x, r.y, r.w, r.h, 10.0 * scale, if selected { 2.0 * scale } else { 1.0 * scale }, border);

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
                        "{} · {} · {} Partition(en)",
                        format_bytes(disk.size_bytes),
                        disk.transport_badge(),
                        disk.partitions.len()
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
                        canvas.fill_rounded_rect(bx, by, badge_w, 24.0 * scale, 6.0 * scale, c_warn.with_alpha(40));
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

                    y += 62.0 * scale;
                }
            }

            y += 6.0 * scale;
            draw_section_label(canvas, text_engine, cx, y, cw, scale, ui_font, c_muted, if de { "Dateisystem" } else { "Filesystem" });
            y += 22.0 * scale;
            let fs_w = (cw - 12.0 * scale) * 0.5;
            let btrfs_r = UiRect::new(cx, y, fs_w, 36.0 * scale);
            let ext4_r = UiRect::new(cx + fs_w + 12.0 * scale, y, fs_w, 36.0 * scale);
            draw_choice_pill(canvas, text_engine, btrfs_r, FilesystemChoice::Btrfs.label(), state.plan.filesystem == FilesystemChoice::Btrfs, hovered == Some(HitAction::SetFsBtrfs), scale, ui_font, c_surface, c_surface_alt, c_border, c_accent, c_text, c_accent_txt);
            draw_choice_pill(canvas, text_engine, ext4_r, FilesystemChoice::Ext4.label(), state.plan.filesystem == FilesystemChoice::Ext4, hovered == Some(HitAction::SetFsExt4), scale, ui_font, c_surface, c_surface_alt, c_border, c_accent, c_text, c_accent_txt);
            hits.push((btrfs_r, HitAction::SetFsBtrfs));
            hits.push((ext4_r, HitAction::SetFsExt4));
            y += 48.0 * scale;

            let enc_r = UiRect::new(cx, y, cw, 38.0 * scale);
            draw_checkbox_row(
                canvas,
                text_engine,
                enc_r,
                state.plan.encrypt_luks,
                if de { "Festplatte verschlüsseln (LUKS2)" } else { "Encrypt disk (LUKS2)" },
                hovered == Some(HitAction::ToggleEncrypt),
                scale,
                ui_font,
                c_surface,
                c_surface_alt,
                c_border,
                c_accent,
                c_text,
                c_accent_txt,
            );
            hits.push((enc_r, HitAction::ToggleEncrypt));
            y += 46.0 * scale;

            if state.plan.encrypt_luks {
                let half = (cw - 12.0 * scale) * 0.5;
                let r1 = UiRect::new(cx, y, half, 36.0 * scale);
                let r2 = UiRect::new(cx + half + 12.0 * scale, y, half, 36.0 * scale);
                let d1 = state.luks_pass_input.render(canvas, text_engine, r1.x, r1.y, r1.w, r1.h, scale, theme, if de { "LUKS2-Passphrase" } else { "LUKS2 passphrase" }, 13.0 * scale, None);
                let d2 = state.luks_confirm_input.render(canvas, text_engine, r2.x, r2.y, r2.w, r2.h, scale, theme, if de { "Passphrase bestätigen" } else { "Confirm passphrase" }, 13.0 * scale, None);
                if let Some(eye) = d1.action_rect {
                    hits.push((eye, HitAction::TogglePasswordEye(ActiveField::LuksPass)));
                }
                if let Some(eye) = d2.action_rect {
                    hits.push((eye, HitAction::TogglePasswordEye(ActiveField::LuksConfirm)));
                }
                hits.push((r1, HitAction::FocusField(ActiveField::LuksPass)));
                hits.push((r2, HitAction::FocusField(ActiveField::LuksConfirm)));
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
                if de { "Benutzer & Computer" } else { "User & Computer" },
                if de {
                    "Das Passwort wird lokal per yescrypt/SHA-512 gehasht — niemals Klartext."
                } else {
                    "Password is hashed locally via yescrypt/SHA-512 — never stored in plaintext."
                },
            );

            let mut y = cy_top + 68.0 * scale;
            let half = (cw - 14.0 * scale) * 0.5;

            // Row 1: Hostname & Username
            draw_section_label(canvas, text_engine, cx, y, half, scale, ui_font, c_muted, if de { "Computername (Hostname)" } else { "Hostname" });
            draw_section_label(canvas, text_engine, cx + half + 14.0 * scale, y, half, scale, ui_font, c_muted, if de { "Benutzername" } else { "Username" });
            y += 22.0 * scale;
            let hr = UiRect::new(cx, y, half, 36.0 * scale);
            let ur = UiRect::new(cx + half + 14.0 * scale, y, half, 36.0 * scale);
            let _ = state.hostname_input.render(canvas, text_engine, hr.x, hr.y, hr.w, hr.h, scale, theme, "thinkpad", 13.5 * scale, None);
            let _ = state.username_input.render(canvas, text_engine, ur.x, ur.y, ur.w, ur.h, scale, theme, "ml", 13.5 * scale, None);
            hits.push((hr, HitAction::FocusField(ActiveField::Hostname)));
            hits.push((ur, HitAction::FocusField(ActiveField::Username)));
            y += 52.0 * scale;

            // Row 2: Full name
            draw_section_label(canvas, text_engine, cx, y, cw, scale, ui_font, c_muted, if de { "Vollständiger Name" } else { "Full Name" });
            y += 22.0 * scale;
            let fn_r = UiRect::new(cx, y, cw, 36.0 * scale);
            let _ = state.fullname_input.render(canvas, text_engine, fn_r.x, fn_r.y, fn_r.w, fn_r.h, scale, theme, "VEXEL User", 13.5 * scale, None);
            hits.push((fn_r, HitAction::FocusField(ActiveField::FullName)));
            y += 52.0 * scale;

            // Row 3: Password & Confirm
            draw_section_label(canvas, text_engine, cx, y, half, scale, ui_font, c_muted, if de { "Passwort" } else { "Password" });
            draw_section_label(canvas, text_engine, cx + half + 14.0 * scale, y, half, scale, ui_font, c_muted, if de { "Passwort bestätigen" } else { "Confirm Password" });
            y += 22.0 * scale;
            let pr1 = UiRect::new(cx, y, half, 36.0 * scale);
            let pr2 = UiRect::new(cx + half + 14.0 * scale, y, half, 36.0 * scale);
            let dp1 = state.user_pass_input.render(canvas, text_engine, pr1.x, pr1.y, pr1.w, pr1.h, scale, theme, if de { "Mind. 4 Zeichen" } else { "Min. 4 chars" }, 13.5 * scale, None);
            let dp2 = state.user_pass_confirm_input.render(canvas, text_engine, pr2.x, pr2.y, pr2.w, pr2.h, scale, theme, if de { "Wiederholen" } else { "Repeat password" }, 13.5 * scale, None);
            if let Some(eye) = dp1.action_rect {
                hits.push((eye, HitAction::TogglePasswordEye(ActiveField::UserPass)));
            }
            if let Some(eye) = dp2.action_rect {
                hits.push((eye, HitAction::TogglePasswordEye(ActiveField::UserPassConfirm)));
            }
            hits.push((pr1, HitAction::FocusField(ActiveField::UserPass)));
            hits.push((pr2, HitAction::FocusField(ActiveField::UserPassConfirm)));
            y += 54.0 * scale;

            let al_r = UiRect::new(cx, y, cw, 38.0 * scale);
            draw_checkbox_row(
                canvas,
                text_engine,
                al_r,
                state.plan.auto_login,
                if de { "Beim Systemstart automatisch anmelden" } else { "Log in automatically on boot" },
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

            // Row 1: Compact GPU preset (left) + Laptop toggle (right) on one clean line
            let hw_gap = 12.0 * scale;
            let gpu_area_w = (cw - hw_gap) * 0.56;
            let lap_area_x = cx + gpu_area_w + hw_gap;
            let lap_area_w = cw - gpu_area_w - hw_gap;

            draw_section_label(
                canvas,
                text_engine,
                cx,
                y,
                gpu_area_w,
                scale,
                ui_font,
                c_muted,
                if de { "Grafikkarte (GPU)" } else { "Graphics Driver" },
            );
            draw_section_label(
                canvas,
                text_engine,
                lap_area_x,
                y,
                lap_area_w,
                scale,
                ui_font,
                c_muted,
                if de { "Gerätetyp" } else { "Device Type" },
            );
            y += 18.0 * scale;

            let gpu_gap = 6.0 * scale;
            let gpu_w = (gpu_area_w - gpu_gap * 3.0) / 4.0;
            for (i, g) in [GpuVendor::Auto, GpuVendor::Amd, GpuVendor::Intel, GpuVendor::Nvidia].iter().enumerate() {
                let r = UiRect::new(cx + i as f32 * (gpu_w + gpu_gap), y, gpu_w, 32.0 * scale);
                let short = match g {
                    GpuVendor::Auto => "Auto",
                    GpuVendor::Amd => "AMD",
                    GpuVendor::Intel => "Intel",
                    GpuVendor::Nvidia => "NVIDIA",
                };
                draw_choice_pill(
                    canvas,
                    text_engine,
                    r,
                    short,
                    state.plan.gpu == *g,
                    hovered == Some(HitAction::SetGpu(*g)),
                    scale,
                    ui_font,
                    c_surface,
                    c_surface_alt,
                    c_border,
                    c_accent,
                    c_text,
                    c_accent_txt,
                );
                hits.push((r, HitAction::SetGpu(*g)));
            }

            let lap_r = UiRect::new(lap_area_x, y, lap_area_w, 32.0 * scale);
            draw_checkbox_row(
                canvas,
                text_engine,
                lap_r,
                state.plan.laptop,
                if de { "Laptop (Akku/Power)" } else { "Laptop (Battery/Power)" },
                hovered == Some(HitAction::ToggleLaptop),
                scale,
                ui_font,
                c_surface,
                c_surface_alt,
                c_border,
                c_accent,
                c_text,
                c_accent_txt,
            );
            hits.push((lap_r, HitAction::ToggleLaptop));
            y += 42.0 * scale;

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
                if de { "Software-Profile" } else { "Software Profiles" },
            );
            y += 18.0 * scale;

            let card_gap = 8.0 * scale;
            let card_w = (cw - card_gap * 2.0) / 3.0;
            let card_h = 72.0 * scale;
            let profile_cards = [
                (
                    "Base Desktop",
                    "VEXEL DE, Firefox, mpv",
                    "PipeWire, Flatpak (Offline)",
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
            for (idx, (title, line1, line2, checked, active_col, action)) in profile_cards.iter().enumerate() {
                let r = UiRect::new(cx + idx as f32 * (card_w + card_gap), y, card_w, card_h);
                let is_hov = action.is_some() && hovered == *action;
                let bg = if *checked {
                    active_col.with_alpha(28)
                } else if is_hov {
                    c_surface_alt
                } else {
                    c_surface
                };
                let border = if *checked { *active_col } else { c_border };
                canvas.fill_rounded_rect(r.x, r.y, r.w, r.h, 8.0 * scale, bg);
                canvas.stroke_rounded_rect(r.x, r.y, r.w, r.h, 8.0 * scale, if *checked { 1.6 * scale } else { 1.0 * scale }, border);

                let box_sz = 15.0 * scale;
                let bx = r.x + 10.0 * scale;
                let by = r.y + 10.0 * scale;
                canvas.fill_rounded_rect(bx, by, box_sz, box_sz, 4.0 * scale, if *checked { *active_col } else { c_bg });
                canvas.stroke_rounded_rect(bx, by, box_sz, box_sz, 4.0 * scale, 1.0 * scale, if *checked { *active_col } else { c_border });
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
                    color: if extra_selected_count > 0 { c_accent } else { c_muted },
                    align: TextAlign::Right,
                    ..Default::default()
                },
            );
            y += 20.0 * scale;

            let offline_warn_active = state.plan.offline_mode
                && (state.plan.profile_dev
                    || state.plan.profile_gaming
                    || extra_selected_count > 0);
            let bottom_reserve = if offline_warn_active { 24.0 * scale } else { 4.0 * scale };
            let list_h = (content_bottom - y - bottom_reserve).max(160.0 * scale);
            canvas.fill_rounded_rect(cx, y, cw, list_h, 8.0 * scale, c_surface.with_alpha(190));
            canvas.stroke_rounded_rect(cx, y, cw, list_h, 8.0 * scale, 1.0 * scale, c_border);

            let pad_in = 6.0 * scale;
            let sb_w = 6.0 * scale;
            let row_h = 44.0 * scale;
            let row_gap = 4.0 * scale;
            let stride = row_h + row_gap;
            let inner_h = (list_h - pad_in * 2.0).max(row_h);
            let visible_rows = ((inner_h + row_gap) / stride).floor().max(1.0) as usize;
            let total_apps = OPTIONAL_APPS.len();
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
                    c_ok.with_alpha(20)
                } else if manually_selected {
                    c_accent.with_alpha(30)
                } else if is_hov {
                    c_surface_alt
                } else {
                    c_bg.with_alpha(110)
                };
                let row_border = if included {
                    c_ok.with_alpha(110)
                } else if manually_selected {
                    c_accent
                } else {
                    c_border.with_alpha(120)
                };
                canvas.fill_rounded_rect(r.x, r.y, r.w, r.h, 6.0 * scale, row_bg);
                canvas.stroke_rounded_rect(r.x, r.y, r.w, r.h, 6.0 * scale, 1.0 * scale, row_border);

                // Checkbox
                let box_sz = 16.0 * scale;
                let bx = r.x + 10.0 * scale;
                let by = r.y + (r.h - box_sz) * 0.5;
                let check_col = if included { c_ok } else { c_accent };
                canvas.fill_rounded_rect(bx, by, box_sz, box_sz, 4.0 * scale, if checked { check_col } else { c_bg });
                canvas.stroke_rounded_rect(bx, by, box_sz, box_sz, 4.0 * scale, 1.0 * scale, if checked { check_col } else { c_border });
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
                let badge: Option<(String, Color)> = if let (true, Some(prof)) = (included, app.included_in) {
                    let lbl = prof.label(de);
                    Some((format!("In {lbl}"), c_ok))
                } else if let (true, Some(prof)) = (recommended, app.recommended_with) {
                    let lbl = prof.label(de);
                    Some((if de { format!("★ Tipp: {lbl}") } else { format!("★ Pairs w/ {lbl}") }, c_accent))
                } else if app.unfree {
                    Some(("Unfree".to_string(), c_muted))
                } else {
                    None
                };

                let badge_reserve = if let Some((ref btxt, bcol)) = badge {
                    let bw = ((btxt.chars().count() as f32 * 6.8 + 16.0) * scale).clamp(58.0 * scale, 136.0 * scale);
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
                text_engine.draw_text_ellipsized(
                    canvas,
                    app.label,
                    tx as i32,
                    (r.y + 5.0 * scale) as i32,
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
                    (r.y + 23.0 * scale) as i32,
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
                canvas.fill_rounded_rect(track_x, track_y, sb_w, track_h, sb_w * 0.5, c_bg.with_alpha(130));
                let thumb_h = (track_h * (visible_rows as f32 / total_apps as f32)).max(24.0 * scale);
                let frac = if max_scroll > 0 {
                    state.app_list_scroll as f32 / max_scroll as f32
                } else {
                    0.0
                };
                let thumb_y = track_y + (track_h - thumb_h) * frac;
                canvas.fill_rounded_rect(track_x, thumb_y, sb_w, thumb_h, sb_w * 0.5, c_accent.with_alpha(180));
            }

            if offline_warn_active {
                text_engine.draw_text(
                    canvas,
                    if de {
                        "Hinweis: Extra-Profile & Einzelpakete benötigen Internet; Base Desktop geht 100 % offline."
                    } else {
                        "Note: Extra profiles & individual packages require internet; Base Desktop installs 100% offline."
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
                    if de { "VEXEL OS Installation" } else { "Installing VEXEL OS" },
                    phase.label(de),
                );

                let mut y = cy_top + 70.0 * scale;
                // Progress bar
                let bar_h = 12.0 * scale;
                canvas.fill_rounded_rect(cx, y, cw, bar_h, 6.0 * scale, c_surface);
                let fill_col = match phase {
                    InstallPhase::Completed => c_ok,
                    InstallPhase::Failed => c_err,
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

                if let Some(ref err) = state.install_error {
                    let err_h = 38.0 * scale;
                    canvas.fill_rounded_rect(cx, y, cw, err_h, 8.0 * scale, c_err.with_alpha(38));
                    canvas.stroke_rounded_rect(cx, y, cw, err_h, 8.0 * scale, 1.0 * scale, c_err);
                    text_engine.draw_text_ellipsized(
                        canvas,
                        err,
                        (cx + 12.0 * scale) as i32,
                        y as i32,
                        (cw - 24.0 * scale) as i32,
                        err_h as i32,
                        TextStyle {
                            font_family: ui_font,
                            size: 12.0 * scale,
                            bold: true,
                            color: c_err,
                            align: TextAlign::Left,
                            ..Default::default()
                        },
                    );
                    y += err_h + 12.0 * scale;
                }

                // Live-Log toggle & scrollable monospace terminal box
                let log_toggle_r = UiRect::new(cx, y, 210.0 * scale, 26.0 * scale);
                draw_choice_pill(
                    canvas,
                    text_engine,
                    log_toggle_r,
                    if state.show_live_log {
                        if de { "▾ Live-Log ausblenden" } else { "▾ Hide Live Log" }
                    } else if de {
                        "▸ Live-Log anzeigen"
                    } else {
                        "▸ Show Live Log"
                    },
                    false,
                    hovered == Some(HitAction::ToggleLiveLog),
                    scale,
                    mono_font,
                    c_surface,
                    c_surface_alt,
                    c_border,
                    c_accent,
                    c_text_sec,
                    c_accent_txt,
                );
                hits.push((log_toggle_r, HitAction::ToggleLiveLog));
                y += 34.0 * scale;

                if state.show_live_log {
                    let log_h = (content_bottom - y).max(120.0 * scale);
                    canvas.fill_rounded_rect(cx, y, cw, log_h, 8.0 * scale, Color::rgba(10, 12, 17, 240));
                    canvas.stroke_rounded_rect(cx, y, cw, log_h, 8.0 * scale, 1.0 * scale, c_border);

                    let line_h = 16.5 * scale;
                    let visible = ((log_h - 16.0 * scale) / line_h).max(1.0) as usize;
                    let total = state.install_logs.len();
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
                                color: if line.starts_with("ERROR:") { c_err } else { c_text_sec },
                                align: TextAlign::Left,
                                ..Default::default()
                            },
                        );
                    }
                }
            } else {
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
                    if de { "Zusammenfassung & Vorschau" } else { "Summary & Config Preview" },
                    if de {
                        "Prüfe deine Einstellungen oder inspiziere die generierte NixOS-Flake."
                    } else {
                        "Review your choices or inspect the generated NixOS flake before installing."
                    },
                );

                let prev_btn_r = UiRect::new(cx + cw - 190.0 * scale, cy_top + 4.0 * scale, 190.0 * scale, 32.0 * scale);
                draw_choice_pill(
                    canvas,
                    text_engine,
                    prev_btn_r,
                    if state.show_config_preview {
                        if de { "Zurück zur Übersicht" } else { "Back to Summary" }
                    } else if de {
                        "Konfiguration anzeigen"
                    } else {
                        "Preview NixOS Config"
                    },
                    state.show_config_preview,
                    hovered == Some(HitAction::ToggleConfigPreview),
                    scale,
                    ui_font,
                    c_surface,
                    c_surface_alt,
                    c_border,
                    c_accent,
                    c_text,
                    c_accent_txt,
                );
                hits.push((prev_btn_r, HitAction::ToggleConfigPreview));

                let mut y = cy_top + 64.0 * scale;
                if state.show_config_preview {
                    let preview = state.preview_text();
                    let lines: Vec<&str> = preview.lines().collect();
                    let box_h = (content_bottom - y).max(160.0 * scale);
                    canvas.fill_rounded_rect(cx, y, cw, box_h, 8.0 * scale, Color::rgba(10, 12, 17, 245));
                    canvas.stroke_rounded_rect(cx, y, cw, box_h, 8.0 * scale, 1.0 * scale, c_border);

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
                                color: if line.trim_start().starts_with('#') { c_accent } else { c_text_sec },
                                align: TextAlign::Left,
                                ..Default::default()
                            },
                        );
                    }
                } else {
                    // Destructive disk warning banner
                    let warn_h = 46.0 * scale;
                    canvas.fill_rounded_rect(cx, y, cw, warn_h, 8.0 * scale, c_err.with_alpha(32));
                    canvas.stroke_rounded_rect(cx, y, cw, warn_h, 8.0 * scale, 1.2 * scale, c_err);
                    let warn_txt = if de {
                        format!("ACHTUNG: Alle Daten auf {} werden vollständig gelöscht!", state.plan.disk_device)
                    } else {
                        format!("WARNING: All data on {} will be permanently erased!", state.plan.disk_device)
                    };
                    text_engine.draw_text_ellipsized(
                        canvas,
                        &warn_txt,
                        (cx + 14.0 * scale) as i32,
                        y as i32,
                        (cw - 28.0 * scale) as i32,
                        warn_h as i32,
                        TextStyle {
                            font_family: ui_font,
                            size: 13.0 * scale,
                            bold: true,
                            color: c_err,
                            align: TextAlign::Left,
                            ..Default::default()
                        },
                    );
                    y += warn_h + 14.0 * scale;

                    // Summary rows
                    let fs_desc = format!(
                        "{}{}",
                        state.plan.filesystem.label(),
                        if state.plan.encrypt_luks { " + LUKS2" } else { "" }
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
                        (if de { "Ziel-Datenträger" } else { "Target Disk" }, state.plan.disk_device.clone()),
                        (if de { "Dateisystem" } else { "Filesystem" }, fs_desc),
                        (if de { "Computer & Benutzer" } else { "Host & User" }, format!("{} @ {} (Auto-Login: {})", state.plan.username, state.plan.host_name, if state.plan.auto_login { "On" } else { "Off" })),
                        (if de { "Region & Tastatur" } else { "Region & Keyboard" }, format!("{} · {} · {}", state.plan.locale, state.plan.time_zone, state.plan.kb_layout)),
                        ("Hardware & Theme", format!("GPU: {} · Laptop: {} · Theme: {}", state.plan.gpu.label(), state.plan.laptop, state.plan.theme)),
                        (if de { "Profile & Apps" } else { "Profiles & Apps" }, format!("{}{} · {}", profs.join(", "), extras_desc, if state.plan.offline_mode { "Offline ISO" } else { "Online" })),
                    ];

                    let card_h = summary_rows.len() as f32 * 38.0 * scale + 16.0 * scale;
                    canvas.fill_rounded_rect(cx, y, cw, card_h, 10.0 * scale, c_surface);
                    canvas.stroke_rounded_rect(cx, y, cw, card_h, 10.0 * scale, 1.0 * scale, c_border);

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
                                font_family: mono_font,
                                monospace: true,
                                size: 12.0 * scale,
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

    // ── Bottom footer bar ──
    let fy = h - foot_h;
    canvas.fill_rect_fast(side_w as i32, fy as i32, (w - side_w) as i32, foot_h as i32, c_surface);
    canvas.fill_rect_fast(side_w as i32, fy as i32, (w - side_w) as i32, 1, c_border);

    if let Some(ref verr) = state.validation_error {
        text_engine.draw_text_ellipsized(
            canvas,
            verr,
            cx as i32,
            (fy + 16.0 * scale) as i32,
            (cw - 260.0 * scale).max(120.0) as i32,
            (30.0 * scale) as i32,
            TextStyle {
                font_family: ui_font,
                size: 12.5 * scale,
                bold: true,
                color: c_err,
                align: TextAlign::Left,
                ..Default::default()
            },
        );
    }

    let btn_h = 36.0 * scale;
    let by = fy + (foot_h - btn_h) * 0.5;
    let right_edge = w - pad;

    if state.phase == Some(InstallPhase::Completed) {
        let rb_w = 170.0 * scale;
        let rb_r = UiRect::new(right_edge - rb_w, by, rb_w, btn_h);
        draw_primary_btn(canvas, text_engine, rb_r, if de { "Jetzt neu starten" } else { "Reboot Now" }, hovered == Some(HitAction::Reboot), scale, ui_font, c_ok, c_accent_txt);
        hits.push((rb_r, HitAction::Reboot));

        let cl_w = 110.0 * scale;
        let cl_r = UiRect::new(rb_r.x - cl_w - 10.0 * scale, by, cl_w, btn_h);
        draw_choice_pill(canvas, text_engine, cl_r, if de { "Schließen" } else { "Close" }, false, hovered == Some(HitAction::CloseApp), scale, ui_font, c_bg, c_surface_alt, c_border, c_accent, c_text, c_accent_txt);
        hits.push((cl_r, HitAction::CloseApp));
    } else if !state.installing {
        let primary_w = 160.0 * scale;
        let primary_r = UiRect::new(right_edge - primary_w, by, primary_w, btn_h);

        if state.step == WizardStep::Summary {
            draw_primary_btn(
                canvas,
                text_engine,
                primary_r,
                if de { "Jetzt installieren" } else { "Install Now" },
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
            draw_choice_pill(
                canvas,
                text_engine,
                back_r,
                if de { "← Zurück" } else { "← Back" },
                false,
                hovered == Some(HitAction::Back),
                scale,
                ui_font,
                c_bg,
                c_surface_alt,
                c_border,
                c_accent,
                c_text,
                c_accent_txt,
            );
            hits.push((back_r, HitAction::Back));
        }
    }

    RenderedFrame { hits }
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
        label,
        x as i32,
        y as i32,
        w as i32,
        (18.0 * scale) as i32,
        TextStyle {
            font_family: font,
            size: 11.5 * scale,
            bold: true,
            color,
            align: TextAlign::Left,
            ..Default::default()
        },
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_choice_pill(
    canvas: &mut Canvas,
    text_engine: &mut TextEngine,
    r: UiRect,
    label: &str,
    active: bool,
    hovered: bool,
    scale: f32,
    font: Option<&str>,
    c_surface: Color,
    c_surface_alt: Color,
    c_border: Color,
    c_accent: Color,
    c_text: Color,
    c_accent_txt: Color,
) {
    let bg = if active {
        c_accent
    } else if hovered {
        c_surface_alt
    } else {
        c_surface
    };
    canvas.fill_rounded_rect(r.x, r.y, r.w, r.h, 8.0 * scale, bg);
    canvas.stroke_rounded_rect(
        r.x,
        r.y,
        r.w,
        r.h,
        8.0 * scale,
        1.0 * scale,
        if active { c_accent } else { c_border },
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
            size: 12.5 * scale,
            bold: active,
            color: if active { c_accent_txt } else { c_text },
            align: TextAlign::Center,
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
    canvas.fill_rounded_rect(r.x, r.y, r.w, r.h, 8.0 * scale, bg);
    text_engine.draw_text(
        canvas,
        label,
        r.x as i32,
        r.y as i32,
        r.w as i32,
        r.h as i32,
        TextStyle {
            font_family: font,
            size: 13.5 * scale,
            bold: true,
            color: c_accent_txt,
            align: TextAlign::Center,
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
    c_surface_alt: Color,
    c_border: Color,
    c_accent: Color,
    c_text: Color,
    c_accent_txt: Color,
) {
    let bg = if hovered { c_surface_alt } else { c_surface };
    canvas.fill_rounded_rect(r.x, r.y, r.w, r.h, 8.0 * scale, bg);
    canvas.stroke_rounded_rect(
        r.x,
        r.y,
        r.w,
        r.h,
        8.0 * scale,
        1.0 * scale,
        if checked { c_accent } else { c_border },
    );

    let box_sz = 18.0 * scale;
    let bx = r.x + 12.0 * scale;
    let by = r.y + (r.h - box_sz) * 0.5;
    canvas.fill_rounded_rect(
        bx,
        by,
        box_sz,
        box_sz,
        4.0 * scale,
        if checked { c_accent } else { Color::rgba(0, 0, 0, 50) },
    );
    canvas.stroke_rounded_rect(bx, by, box_sz, box_sz, 4.0 * scale, 1.0 * scale, if checked { c_accent } else { c_border });
    if checked {
        text_engine.draw_text(
            canvas,
            "✓",
            bx as i32,
            by as i32,
            box_sz as i32,
            box_sz as i32,
            TextStyle {
                font_family: font,
                size: 12.0 * scale,
                bold: true,
                color: c_accent_txt,
                align: TextAlign::Center,
                ..Default::default()
            },
        );
    }

    text_engine.draw_text_ellipsized(
        canvas,
        label,
        (bx + box_sz + 10.0 * scale) as i32,
        r.y as i32,
        (r.w - box_sz - 34.0 * scale) as i32,
        r.h as i32,
        TextStyle {
            font_family: font,
            size: 12.5 * scale,
            color: c_text,
            align: TextAlign::Left,
            ..Default::default()
        },
    );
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
            network_online: true,
            offline_ready: true,
            offline_inputs_dir: PathBuf::from("/etc/vexel-os/offline-inputs"),
            gpu_vendor: GpuVendor::Intel,
            gpu_description: "Intel UHD Graphics 620".into(),
            memory_gib: 16.0,
            cpu_model: "Intel Core i7-8565U".into(),
            disks: vec![
                DiskInfo {
                    name: "nvme0n1".into(),
                    path: "/dev/nvme0n1".into(),
                    model: "Samsung 980 PRO".into(),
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
                    size_bytes: 16 * 1024 * 1024 * 1024,
                    transport: "usb".into(),
                    removable: true,
                    is_boot_medium: true,
                    partitions: vec![],
                },
            ],
        }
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
        assert!(frame.hits.iter().any(|(_, a)| *a == HitAction::WelcomeInstall));

        // Render every ordered step cleanly (including LUKS fields, config preview & live log)
        state.plan.encrypt_luks = true;
        state.luks_pass_input.set_text("luks-pass-123");
        state.luks_confirm_input.set_text("luks-pass-123");
        state.user_pass_input.set_text("user-pass-123");
        state.user_pass_confirm_input.set_text("user-pass-123");

        for &step in &WizardStep::ORDERED {
            state.step = step;
            assert!(state.validate_current_step().is_ok(), "step {step:?} should validate");
            let f = render_installer(&mut canvas, &mut text, &theme, &mut state, None, 1.0);
            assert!(!f.hits.is_empty(), "step {step:?} should emit interactive hit boxes");
            if step == WizardStep::HardwareProfiles {
                assert!(f.hits.iter().any(|(_, a)| *a == HitAction::ToggleExtraApp(0)));
            }
        }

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
        state.install_logs.push("$ nixos-install --root /mnt ...".into());
        let progress_frame = render_installer(&mut canvas, &mut text, &theme, &mut state, None, 1.0);
        assert!(progress_frame
            .hits
            .iter()
            .any(|(_, a)| *a == HitAction::ToggleLiveLog));
    }
}
