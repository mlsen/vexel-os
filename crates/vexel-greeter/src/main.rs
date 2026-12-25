#[path = "../../animation.rs"]
mod animation;
mod greetd;

use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

use clap::Parser;
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_compositor, delegate_keyboard, delegate_layer, delegate_output, delegate_pointer,
    delegate_registry, delegate_seat, delegate_shm,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers},
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
        Capability, SeatHandler, SeatState,
    },
    shell::{
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
        WaylandSurface,
    },
    shm::{slot::SlotPool, Shm, ShmHandler},
};
use tracing::{error, info, warn};
use tracing_subscriber::EnvFilter;
use vexel_protocol::ipc::default_socket_path;
use vexel_protocol::{Appearance, IpcMethod, IpcRequest, IpcResponse, Theme, VexelConfig};
use vexel_ui::{
    draw_spinner, render_theme_wallpaper, Canvas, Color, InputKey, KeyRepeater, TextAlign,
    TextEngine, TextInput, TextInputEvent, TextStyle, UiRect,
};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, QueueHandle,
};

use crate::greetd::{
    asks_for_finger, authenticate_and_start_with_info, current_hostname, discover_users,
    discover_wayland_sessions, save_last_username, typed_user_name, user_has_enrolled_fingerprints,
    AuthOutcome, AuthProgress, Denial, LoginCancel, PowerAction, UserAccount, WaylandSession,
};

const BTN_LEFT: u32 = 0x110;

/// How long pam_fprintd waits for a finger; greetd takes no other login meanwhile.
const READER_WAIT: Duration = Duration::from_secs(30);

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
    name = "vexel-greeter",
    version,
    about = "Native Wayland greetd login greeter for VEXEL OS"
)]
struct Cli {
    /// Override theme name (catppuccin-frappe, catppuccin-macchiato, catppuccin-mocha, catppuccin-latte)
    #[arg(long)]
    theme: Option<String>,

    /// Command that starts the VEXEL session after a successful login (default: the
    /// installed VEXEL DE session entry, else `vexel-wm`)
    #[arg(long)]
    session_cmd: Option<String>,

    /// Optional demo password for testing outside greetd (when GREETD_SOCK is unset)
    #[arg(long)]
    demo_password: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HoverTarget {
    LoginBtn,
    EyeBtn,
    LayoutBtn,
    UserPrev,
    UserNext,
    SessionBtn,
    Power(PowerAction),
    /// "Other user": the fields of a login by typed name, and the way there.
    UsernameField,
    PasswordField,
    OtherUserLink,
}

struct GreeterSurface {
    wl_output: wl_output::WlOutput,
    layer: LayerSurface,
    pool: SlotPool,
    width: u32,
    height: u32,
    buf_scale: u32,
    configured: bool,
    dirty: bool,
    canvas: Option<Canvas>,
    wallpaper_cache: Option<Canvas>,

    login_btn_rect: Option<UiRect>,
    eye_btn_rect: Option<UiRect>,
    layout_btn_rect: Option<UiRect>,
    user_prev_rect: Option<UiRect>,
    user_next_rect: Option<UiRect>,
    session_btn_rect: Option<UiRect>,
    power_rects: Vec<(PowerAction, UiRect)>,
    username_field_rect: Option<UiRect>,
    password_field_rect: Option<UiRect>,
    other_user_link_rect: Option<UiRect>,
}

/// Keep the clock, account switcher and power buttons in separate rows on
/// short outputs, including a 600-pixel VM display or a scaled laptop panel.
struct LoginLayout {
    scale: f32,
    clock_y: f32,
    card_y: f32,
    card_h: f32,
    power_y: f32,
}

impl LoginLayout {
    fn new(width: f32, height: f32, requested_scale: f32) -> Self {
        let header = 54.0;
        let clock = 132.0;
        let card = 312.0;
        let switcher = 10.0 + 26.0 + 10.0;
        let power = 30.0 + 18.0;
        let below_clock = clock + card + switcher + power;
        let scale = requested_scale
            .min(height / (header + below_clock))
            .min(width / 480.0);
        let clock_y = (height * 0.14).min(height - below_clock * scale);
        Self {
            scale,
            clock_y,
            card_y: clock_y + clock * scale,
            card_h: card * scale,
            power_y: height - power * scale,
        }
    }
}

struct GreeterApp {
    registry_state: RegistryState,
    compositor_state: CompositorState,
    output_state: OutputState,
    seat_state: SeatState,
    shm: Shm,
    layer_shell: LayerShell,

    surfaces: Vec<GreeterSurface>,
    active_surface_idx: usize,
    theme: Theme,
    hostname: String,
    greetd_sock: Option<PathBuf>,
    demo_password: Option<String>,

    users: Vec<UserAccount>,
    /// An index into `users`, or `users.len()` for "other user": the login by a
    /// typed name, for accounts the list does not show (hidden, system, LDAP).
    selected_user: usize,
    username_input: TextInput,
    /// "Other user" only: the name field has the keyboard, not the password.
    name_field_focused: bool,
    /// The attempt in flight (or just answered) used a typed name.
    login_with_typed_name: bool,
    sessions: Vec<WaylandSession>,
    selected_session: usize,

    password_input: TextInput,
    modifiers: Modifiers,
    last_layout_group: u32,
    kb_layout_short: String,
    battery_label: Option<String>,

    checking: bool,
    checking_since: Option<Instant>,
    /// Gives up the running login attempt.
    auth_cancel: LoginCancel,
    /// Until then greetd may still wait for the finger of an attempt that was given up.
    reader_free_at: Option<Instant>,
    auth_rx: Option<Receiver<AuthProgress>>,
    info_msg: String,
    user_has_fprint: bool,
    /// Pending off-thread `fprintd-list` lookup: (username, has prints).
    fprint_rx: Option<Receiver<(String, bool)>>,
    error_msg: String,
    error_until: Option<Instant>,
    error_shake_start: Option<Instant>,
    confirm_power: Option<(PowerAction, Instant)>,
    hovered: Option<HoverTarget>,
    logged_in: bool,

    clock_hm: String,
    clock_date: String,
    last_clock_tick: Instant,

    text_engine: TextEngine,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    key_repeater: KeyRepeater<(u32, Keysym, Option<String>)>,
}

/// A reveal applies to a single password entry. The next account or login
/// attempt must start masked even when the previous user clicked the eye.
fn clear_password(input: &mut TextInput) {
    input.clear();
    input.revealed = false;
}

/// A slow D-Bus activation can take 25 seconds. Keep one lookup in flight,
/// even if the user cycles through many accounts before it finishes.
fn request_fingerprint_hint(
    pending: &mut Option<Receiver<(String, bool)>>,
    listed_user: Option<&str>,
    lookup: fn(&str) -> bool,
) {
    let Some(user) = listed_user else { return };
    if pending.is_some() {
        return;
    }
    let user = user.to_owned();
    let (tx, rx) = mpsc::channel();
    if thread::Builder::new()
        .name("vexel-greeter-fprint".into())
        .spawn(move || {
            let has = lookup(&user);
            let _ = tx.send((user, has));
        })
        .is_ok()
    {
        *pending = Some(rx);
    }
}

/// Keep the login card on the same physical output when an earlier output
/// disappears. A replacement screen must never inherit a revealed password.
fn active_after_removal(
    active: usize,
    removed: usize,
    remaining: usize,
    password: &mut TextInput,
) -> usize {
    if remaining == 0 {
        clear_password(password);
        return 0;
    }
    if active == removed {
        password.revealed = false;
        return active.min(remaining - 1);
    }
    active - usize::from(removed < active)
}

impl GreeterApp {
    fn is_german(&self) -> bool {
        vexel_i18n::current_locale()
            .to_ascii_lowercase()
            .starts_with("de")
    }

    fn other_user_selected(&self) -> bool {
        self.selected_user >= self.users.len()
    }

    /// The field the keyboard types into.
    fn focused_input_mut(&mut self) -> &mut TextInput {
        if self.other_user_selected() && self.name_field_focused {
            &mut self.username_input
        } else {
            &mut self.password_input
        }
    }

    /// Selects a known user or (`users.len()`) "other user" with empty fields.
    fn select_user_slot(&mut self, slot: usize, focus_name: bool) {
        let slot = slot.min(self.users.len());
        if slot != self.selected_user {
            self.key_repeater.clear();
            clear_password(&mut self.password_input);
            self.username_input.clear();
            self.error_msg.clear();
            self.info_msg.clear();
        }
        self.selected_user = slot;
        self.name_field_focused = slot >= self.users.len() && focus_name;
        self.confirm_power = None;
        self.refresh_fprint_hint();
        self.mark_primary_dirty();
    }

    /// Moves the keyboard between the two fields of "other user".
    fn focus_name_field(&mut self, name: bool) {
        if self.other_user_selected() && self.name_field_focused != name {
            self.name_field_focused = name;
            self.key_repeater.clear();
            self.mark_primary_dirty();
        }
    }

    fn show_error(&mut self, msg: String) {
        self.error_msg = msg;
        self.error_until = Some(Instant::now() + Duration::from_secs(5));
        self.error_shake_start = Some(Instant::now());
        self.mark_primary_dirty();
    }

    fn current_user(&self) -> (&str, &str) {
        if let Some(u) = self.users.get(self.selected_user) {
            (&u.username, &u.display_name)
        } else {
            ("vexel", "VEXEL User")
        }
    }

    fn current_session(&self) -> &WaylandSession {
        &self.sessions[self
            .selected_session
            .min(self.sessions.len().saturating_sub(1))]
    }

    fn mark_all_dirty(&mut self) {
        for s in &mut self.surfaces {
            s.dirty = true;
        }
    }

    fn mark_primary_dirty(&mut self) {
        let idx = self
            .active_surface_idx
            .min(self.surfaces.len().saturating_sub(1));
        if let Some(s) = self.surfaces.get_mut(idx) {
            s.dirty = true;
        }
    }

    fn remove_surface(&mut self, index: usize) {
        self.surfaces.remove(index);
        let active = self.active_surface_idx;
        self.active_surface_idx =
            active_after_removal(active, index, self.surfaces.len(), &mut self.password_input);
        if active == index {
            self.key_repeater.clear();
            self.hovered = None;
            self.confirm_power = None;
            self.mark_primary_dirty();
        }
    }

    /// The arrows next to the name: through the known users and "other user".
    fn cycle_user(&mut self, delta: isize) {
        if self.users.is_empty() || self.checking {
            return;
        }
        let n = self.users.len() as isize + 1;
        let slot = ((self.selected_user as isize + delta).rem_euclid(n)) as usize;
        self.select_user_slot(slot, true);
    }

    /// Tab and Shift+Tab: like the arrows, with the two fields of "other user" as
    /// stops of their own (see [`tab_stop`]).
    fn tab(&mut self, reverse: bool) {
        if self.checking {
            return;
        }
        let (slot, focus_name) = tab_stop(
            self.users.len(),
            self.selected_user,
            self.name_field_focused,
            reverse,
        );
        if slot == self.selected_user {
            self.focus_name_field(focus_name);
        } else {
            self.select_user_slot(slot, focus_name);
        }
    }

    /// Only listed accounts get a hint. Looking up typed names would disclose
    /// whether a hidden account exists.
    fn refresh_fprint_hint(&mut self) {
        self.user_has_fprint = false;
        request_fingerprint_hint(
            &mut self.fprint_rx,
            self.users
                .get(self.selected_user)
                .map(|u| u.username.as_str()),
            user_has_enrolled_fingerprints,
        );
    }

    fn cycle_session(&mut self) {
        if self.sessions.len() <= 1 || self.checking {
            return;
        }
        self.selected_session = (self.selected_session + 1) % self.sessions.len();
        self.mark_primary_dirty();
    }

    fn switch_kb_layout(&mut self) {
        if let Some(short) = switch_wm_keyboard_layout() {
            self.kb_layout_short = short;
            self.mark_primary_dirty();
        }
    }

    fn trigger_power(&mut self, action: PowerAction) {
        if let Some((pending, ts)) = self.confirm_power {
            if pending == action && ts.elapsed() <= Duration::from_secs(4) {
                self.confirm_power = None;
                if let Err(err) = action.execute() {
                    self.error_msg = err;
                    self.error_until = Some(Instant::now() + Duration::from_secs(4));
                }
                self.mark_primary_dirty();
                return;
            }
        }
        self.confirm_power = Some((action, Instant::now()));
        self.mark_primary_dirty();
    }

    fn spawn_surface_for_output(&mut self, output: wl_output::WlOutput, qh: &QueueHandle<Self>) {
        if self.surfaces.iter().any(|s| s.wl_output == output) {
            return;
        }
        let wl_surface = self.compositor_state.create_surface(qh);
        let layer = self.layer_shell.create_layer_surface(
            qh,
            wl_surface,
            Layer::Overlay,
            Some("vexel-greeter"),
            Some(&output),
        );
        layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
        layer.set_exclusive_zone(-1);
        layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
        layer.set_size(0, 0);
        layer.commit();

        let buf_scale = self
            .output_state
            .info(&output)
            .map(|i| i.scale_factor.clamp(1, 3) as u32)
            .unwrap_or(1);

        let Ok(pool) = SlotPool::new(1920 * 1080 * 4, &self.shm) else {
            warn!("failed to create shm pool for greeter surface");
            return;
        };

        self.surfaces.push(GreeterSurface {
            wl_output: output,
            layer,
            pool,
            width: 1280,
            height: 720,
            buf_scale,
            configured: false,
            dirty: true,
            canvas: None,
            wallpaper_cache: None,
            login_btn_rect: None,
            eye_btn_rect: None,
            layout_btn_rect: None,
            user_prev_rect: None,
            user_next_rect: None,
            session_btn_rect: None,
            power_rects: Vec::new(),
            username_field_rect: None,
            password_field_rect: None,
            other_user_link_rect: None,
        });
    }

    fn submit_login(&mut self) {
        if self.checking {
            return;
        }
        let typed_name = self.other_user_selected();
        let username = if typed_name {
            match typed_user_name(self.username_input.text()) {
                Some(name) => name,
                None => {
                    self.name_field_focused = true;
                    self.show_error(vexel_i18n::t("greeter.err_username_missing"));
                    return;
                }
            }
        } else {
            self.current_user().0.to_string()
        };
        self.login_with_typed_name = typed_name;
        // After a failed attempt the password is what gets typed again.
        self.name_field_focused = false;
        let session_cmd = self.current_session().cmd.clone();
        let mut password = self.password_input.text().to_string();
        self.key_repeater.clear();
        clear_password(&mut self.password_input);

        self.checking = true;
        self.checking_since = Some(Instant::now());
        self.error_msg.clear();
        self.info_msg.clear();
        self.error_until = None;
        self.confirm_power = None;
        if self.reader_free_at.is_some_and(|t| t > Instant::now()) {
            self.info_msg = vexel_i18n::t("greeter.reader_busy");
        }
        self.mark_primary_dirty();
        self.auth_cancel = LoginCancel::default();
        let cancel = self.auth_cancel.clone();

        let sock = self.greetd_sock.clone();
        let demo = self.demo_password.clone();
        let (tx, rx) = mpsc::channel();
        self.auth_rx = Some(rx);

        if let Err(e) = thread::Builder::new()
            .name("vexel-greeter-auth".into())
            .spawn(move || {
                let res = if let Some(sock_path) = sock {
                    let env = vec![
                        "XDG_CURRENT_DESKTOP=VEXEL".to_string(),
                        "XDG_SESSION_TYPE=wayland".to_string(),
                    ];
                    let tx_info = tx.clone();
                    authenticate_and_start_with_info(
                        &sock_path,
                        &username,
                        &password,
                        &session_cmd,
                        &env,
                        &cancel,
                        move |msg| {
                            let _ = tx_info.send(AuthProgress::Info(msg.to_string()));
                        },
                    )
                } else if let Some(ref expected) = demo {
                    if password == *expected {
                        AuthOutcome::Started
                    } else {
                        AuthOutcome::Denied {
                            reason: Denial::WrongPassword,
                            pam_message: None,
                            authenticated: false,
                        }
                    }
                } else {
                    AuthOutcome::Failed(
                        "GREETD_SOCK is not set (pass --demo-password for local testing)".into(),
                    )
                };

                // Zeroize password heap buffer immediately after auth check
                unsafe {
                    for b in password.as_bytes_mut() {
                        std::ptr::write_volatile(b, 0);
                    }
                }
                std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
                drop(password);

                // Only names the list shows are remembered: the next start opens on
                // the last listed user, and a hidden account stays hidden.
                if res == AuthOutcome::Started && !typed_name {
                    save_last_username(&username);
                }
                let _ = tx.send(AuthProgress::Done(res));
            })
        {
            self.checking = false;
            self.checking_since = None;
            self.auth_rx = None;
            self.error_msg = format!("Authentication worker error: {e}");
            self.error_until = Some(Instant::now() + Duration::from_secs(5));
            self.error_shake_start = Some(Instant::now());
            self.mark_primary_dirty();
        }
    }

    /// Esc while a login runs: back to the password.
    fn give_up_login(&mut self) {
        if self.auth_rx.is_some() && self.auth_cancel.request() {
            self.auth_rx = None;
            self.checking = false;
            self.checking_since = None;
            // Only a login that was waiting for a finger keeps greetd busy; giving up the
            // next one while it waits for that reader does not start the wait again.
            if self.reader_free_at.is_none_or(|t| t <= Instant::now())
                && asks_for_finger(&self.info_msg)
            {
                self.reader_free_at = Some(Instant::now() + READER_WAIT);
            }
            self.info_msg.clear();
            self.mark_primary_dirty();
        }
    }

    fn render_surface(&mut self, idx: usize) {
        let primary = idx
            == self
                .active_surface_idx
                .min(self.surfaces.len().saturating_sub(1));
        let (w_log, h_log, buf_scale) = {
            let s = &self.surfaces[idx];
            if !s.configured || s.width < 16 || s.height < 16 {
                return;
            }
            (s.width, s.height, s.buf_scale.clamp(1, 3))
        };

        let phys_w = w_log * buf_scale;
        let phys_h = h_log * buf_scale;
        let layout = LoginLayout::new(
            phys_w as f32,
            phys_h as f32,
            vexel_ui::ui_layout_scale(buf_scale as f32),
        );
        let scale = layout.scale;

        let need_new = self.surfaces[idx]
            .canvas
            .as_ref()
            .map(|c| c.width() != phys_w || c.height() != phys_h)
            .unwrap_or(true);
        if need_new {
            self.surfaces[idx].canvas = Canvas::new(phys_w, phys_h);
        }

        let Some(mut canvas) = self.surfaces[idx].canvas.take() else {
            return;
        };

        let w = phys_w as f32;
        let de = self.is_german();

        let c_bg = Color::from_hex_or(&self.theme.colors.bg, Color::rgba(20, 23, 31, 255));
        let c_surface =
            Color::from_hex_or(&self.theme.colors.surface, Color::rgba(30, 34, 45, 255));
        let c_surface_alt =
            Color::from_hex_or(&self.theme.colors.titlebar, Color::rgba(38, 43, 56, 255));
        let c_border = Color::from_hex_or(&self.theme.colors.border, Color::rgba(53, 60, 79, 255));
        let c_accent =
            Color::from_hex_or(&self.theme.colors.accent, Color::rgba(76, 139, 245, 255));
        let c_accent_txt = Color::from_hex_or(&self.theme.colors.accent_text, Color::WHITE);
        let c_text = Color::from_hex_or(
            &self.theme.colors.text_primary,
            Color::rgba(238, 242, 248, 255),
        );
        let c_text_sec = Color::from_hex_or(
            &self.theme.colors.text_secondary,
            Color::rgba(162, 172, 192, 255),
        );
        let c_muted = Color::from_hex_or(
            &self.theme.colors.text_muted,
            Color::rgba(115, 126, 150, 255),
        );
        let c_warn = Color::from_hex_or(&self.theme.colors.warn, Color::rgba(229, 160, 67, 255));
        let c_err = Color::from_hex_or(&self.theme.colors.err, Color::rgba(229, 91, 105, 255));

        let ui_font = Some(self.theme.typography.ui_font.as_str());
        let mono_font = Some(self.theme.typography.mono_font.as_str());

        // Cached dimmed theme wallpaper per monitor
        let wp_stale = self.surfaces[idx]
            .wallpaper_cache
            .as_ref()
            .map(|c| c.width() != phys_w || c.height() != phys_h)
            .unwrap_or(true);
        if wp_stale {
            if let Some(background) =
                render_background(&self.theme, (w_log, h_log), (phys_w, phys_h))
            {
                self.surfaces[idx].wallpaper_cache = Some(background);
            }
        }
        if let Some(ref wp_cached) = self.surfaces[idx].wallpaper_cache {
            canvas
                .as_rgba_bytes_mut()
                .copy_from_slice(wp_cached.as_rgba_bytes());
        } else {
            canvas.clear(c_bg);
        }

        // Top 4px VEXEL accent bar
        canvas.fill_rect_fast(0, 0, phys_w as i32, (4.0 * scale) as i32, c_accent);

        // Top-left VEXEL OS branding pill
        {
            let bx = 20.0 * scale;
            let by = 18.0 * scale;
            let bh = 26.0 * scale;
            let label = format!("VEXEL OS  ·  {}", self.hostname);
            let bw = (110.0 + self.hostname.len() as f32 * 7.5).min(280.0) * scale;
            canvas.fill_rounded_rect(bx, by, bw, bh, 6.0 * scale, c_surface.with_alpha(200));
            canvas.stroke_rounded_rect(bx, by, bw, bh, 6.0 * scale, 1.0 * scale, c_border);
            self.text_engine.draw_text(
                &mut canvas,
                &label,
                bx as i32,
                by as i32,
                bw as i32,
                bh as i32,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 11.0 * scale,
                    bold: true,
                    color: c_text_sec,
                    align: TextAlign::Center,
                },
            );
        }

        let mut layout_btn_rect = None;
        let mut login_btn_rect = None;
        let mut eye_btn_rect = None;
        let mut user_prev_rect = None;
        let mut user_next_rect = None;
        let mut session_btn_rect = None;
        let mut username_field_rect = None;
        let mut password_field_rect = None;
        let mut other_user_link_rect = None;
        let mut power_rects = Vec::new();

        // Top-right status pills: Battery + Keyboard Layout switcher
        if primary {
            let pill_h = 26.0 * scale;
            let pill_y = 18.0 * scale;
            let mut right_x = w - 20.0 * scale;

            let kb_w = 54.0 * scale;
            let kb_x = right_x - kb_w;
            let hover_kb = self.hovered == Some(HoverTarget::LayoutBtn);
            canvas.fill_rounded_rect(
                kb_x,
                pill_y,
                kb_w,
                pill_h,
                6.0 * scale,
                if hover_kb {
                    c_accent.with_alpha(110)
                } else {
                    c_surface.with_alpha(210)
                },
            );
            canvas.stroke_rounded_rect(
                kb_x,
                pill_y,
                kb_w,
                pill_h,
                6.0 * scale,
                1.0 * scale,
                c_border,
            );
            self.text_engine.draw_text(
                &mut canvas,
                &self.kb_layout_short,
                kb_x as i32,
                pill_y as i32,
                kb_w as i32,
                pill_h as i32,
                TextStyle {
                    font_family: mono_font,
                    monospace: true,
                    size: 11.5 * scale,
                    bold: true,
                    color: c_text,
                    align: TextAlign::Center,
                },
            );
            layout_btn_rect = Some(UiRect::new(kb_x, pill_y, kb_w, pill_h));
            right_x = kb_x - 8.0 * scale;

            if let Some(ref bat) = self.battery_label {
                let bat_w = 74.0 * scale;
                let bat_x = right_x - bat_w;
                canvas.fill_rounded_rect(
                    bat_x,
                    pill_y,
                    bat_w,
                    pill_h,
                    6.0 * scale,
                    c_surface.with_alpha(210),
                );
                canvas.stroke_rounded_rect(
                    bat_x,
                    pill_y,
                    bat_w,
                    pill_h,
                    6.0 * scale,
                    1.0 * scale,
                    c_border,
                );
                self.text_engine.draw_text(
                    &mut canvas,
                    bat,
                    bat_x as i32,
                    pill_y as i32,
                    bat_w as i32,
                    pill_h as i32,
                    TextStyle {
                        font_family: mono_font,
                        monospace: true,
                        size: 11.0 * scale,
                        bold: true,
                        color: c_text_sec,
                        align: TextAlign::Center,
                    },
                );
            }
        }

        // Hero Clock & Date (all monitors)
        let clock_y = layout.clock_y;
        self.text_engine.draw_text(
            &mut canvas,
            &self.clock_hm,
            0,
            clock_y as i32,
            phys_w as i32,
            (84.0 * scale) as i32,
            TextStyle {
                font_family: ui_font,
                size: 68.0 * scale,
                bold: true,
                color: c_text,
                align: TextAlign::Center,
                ..Default::default()
            },
        );
        self.text_engine.draw_text(
            &mut canvas,
            &self.clock_date,
            0,
            (clock_y + 82.0 * scale) as i32,
            phys_w as i32,
            (28.0 * scale) as i32,
            TextStyle {
                font_family: ui_font,
                size: 17.0 * scale,
                color: c_text_sec,
                align: TextAlign::Center,
                ..Default::default()
            },
        );

        // Centered Login Card (active monitor only)
        if primary {
            let shake_dx = self
                .error_shake_start
                .map(|st| {
                    let t = st.elapsed().as_secs_f32();
                    if t < 0.34 {
                        let decay = 1.0 - (t / 0.34);
                        (t * 42.0).sin() * 12.0 * decay * scale
                    } else {
                        0.0
                    }
                })
                .unwrap_or(0.0);

            let card_w = (396.0 * scale).min(w - 40.0 * scale);
            let card_h = layout.card_h;
            let card_x = (w - card_w) * 0.5 + shake_dx;
            let card_y = layout.card_y;

            canvas.fill_rounded_rect(
                card_x,
                card_y,
                card_w,
                card_h,
                14.0 * scale,
                c_surface.with_alpha(244),
            );
            canvas.stroke_rounded_rect(
                card_x,
                card_y,
                card_w,
                card_h,
                14.0 * scale,
                (1.5 * scale).max(1.0),
                if !self.error_msg.is_empty() {
                    c_err
                } else {
                    c_border
                },
            );

            let (username, display_name) = self.current_user();
            let username = username.to_string();
            let display_name = display_name.to_string();

            // Avatar badge
            let av_d = 56.0 * scale;
            let av_x = card_x + (card_w - av_d) * 0.5;
            let av_y = card_y + 20.0 * scale;
            canvas.fill_rounded_rect(av_x, av_y, av_d, av_d, av_d * 0.5, c_accent);

            let other_user = self.other_user_selected();
            let initials: String = if other_user {
                "?".into()
            } else {
                username
                    .chars()
                    .take(2)
                    .collect::<String>()
                    .to_ascii_uppercase()
            };
            self.text_engine.draw_text(
                &mut canvas,
                &initials,
                av_x as i32,
                av_y as i32,
                av_d as i32,
                av_d as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 20.0 * scale,
                    bold: true,
                    color: c_accent_txt,
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );

            // User selector row (< Display Name > when multiple users exist)
            let name_y = av_y + av_d + 10.0 * scale;
            let name_h = 26.0 * scale;
            // (With "other user" as one more entry, a single known user suffices.)
            if !self.users.is_empty() {
                let arrow_w = 28.0 * scale;
                // Next to the name field of "other user" the arrows sit a bit lower.
                let arrow_y = if other_user {
                    name_y + 6.0 * scale
                } else {
                    name_y
                };
                let prev_r = UiRect::new(card_x + 24.0 * scale, arrow_y, arrow_w, name_h);
                let next_r = UiRect::new(
                    card_x + card_w - 24.0 * scale - arrow_w,
                    arrow_y,
                    arrow_w,
                    name_h,
                );

                for (rect, lbl, target) in [
                    (prev_r, "‹", HoverTarget::UserPrev),
                    (next_r, "›", HoverTarget::UserNext),
                ] {
                    let bg = if self.hovered == Some(target) {
                        c_accent.with_alpha(90)
                    } else {
                        c_surface_alt
                    };
                    canvas.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, 6.0 * scale, bg);
                    self.text_engine.draw_text(
                        &mut canvas,
                        lbl,
                        rect.x as i32,
                        rect.y as i32,
                        rect.w as i32,
                        rect.h as i32,
                        TextStyle {
                            font_family: ui_font,
                            size: 16.0 * scale,
                            bold: true,
                            color: c_text,
                            align: TextAlign::Center,
                            ..Default::default()
                        },
                    );
                }
                user_prev_rect = Some(prev_r);
                user_next_rect = Some(next_r);
            }

            if other_user {
                // The name is typed instead of picked.
                self.username_input.focused = self.name_field_focused && !self.checking;
                let name_r = UiRect::new(
                    card_x + 58.0 * scale,
                    name_y + 2.0 * scale,
                    card_w - 116.0 * scale,
                    34.0 * scale,
                );
                let _ = self.username_input.render(
                    &mut canvas,
                    &mut self.text_engine,
                    name_r.x,
                    name_r.y,
                    name_r.w,
                    name_r.h,
                    scale,
                    &self.theme,
                    &vexel_i18n::t("greeter.username_placeholder"),
                    13.5 * scale,
                    None,
                );
                username_field_rect = Some(name_r);
            } else {
                self.text_engine.draw_text_ellipsized(
                    &mut canvas,
                    &display_name,
                    (card_x + 58.0 * scale) as i32,
                    name_y as i32,
                    (card_w - 116.0 * scale) as i32,
                    name_h as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 16.0 * scale,
                        bold: true,
                        color: c_text,
                        align: TextAlign::Center,
                        ..Default::default()
                    },
                );

                let sub = format!("{username}@{}", self.hostname);
                self.text_engine.draw_text(
                    &mut canvas,
                    &sub,
                    (card_x + 20.0 * scale) as i32,
                    (name_y + 25.0 * scale) as i32,
                    (card_w - 40.0 * scale) as i32,
                    (18.0 * scale) as i32,
                    TextStyle {
                        font_family: mono_font,
                        monospace: true,
                        size: 11.0 * scale,
                        color: c_muted,
                        align: TextAlign::Center,
                        ..Default::default()
                    },
                );
            }

            // Password field
            let inp_x = card_x + 24.0 * scale;
            let inp_y = card_y + 144.0 * scale;
            let inp_w = card_w - 48.0 * scale;
            let inp_h = 38.0 * scale;

            if self.checking {
                canvas.fill_rounded_rect(
                    inp_x,
                    inp_y,
                    inp_w,
                    inp_h,
                    8.0 * scale,
                    c_surface_alt.with_alpha(230),
                );
                canvas.stroke_rounded_rect(
                    inp_x,
                    inp_y,
                    inp_w,
                    inp_h,
                    8.0 * scale,
                    (1.5 * scale).max(1.0),
                    c_border,
                );
                let elapsed = self
                    .checking_since
                    .map(|t| t.elapsed().as_secs_f32())
                    .unwrap_or(0.0);
                draw_spinner(
                    &mut canvas,
                    inp_x + 22.0 * scale,
                    inp_y + inp_h * 0.5,
                    8.0 * scale,
                    2.2 * scale,
                    elapsed,
                    c_accent,
                );
                let chk = if de {
                    "Anmeldung wird geprüft…"
                } else {
                    "Signing in…"
                };
                self.text_engine.draw_text(
                    &mut canvas,
                    chk,
                    (inp_x + 38.0 * scale) as i32,
                    inp_y as i32,
                    (inp_w - 48.0 * scale) as i32,
                    inp_h as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 13.0 * scale,
                        color: c_muted,
                        align: TextAlign::Left,
                        ..Default::default()
                    },
                );
            } else {
                let placeholder = if de { "Passwort" } else { "Password" };
                let caps_opt = if self.modifiers.caps_lock {
                    Some("CAPS")
                } else {
                    None
                };
                self.password_input.focused = !(other_user && self.name_field_focused);
                password_field_rect = Some(UiRect::new(inp_x, inp_y, inp_w, inp_h));
                let draw_res = self.password_input.render(
                    &mut canvas,
                    &mut self.text_engine,
                    inp_x,
                    inp_y,
                    inp_w,
                    inp_h,
                    scale,
                    &self.theme,
                    placeholder,
                    14.0 * scale,
                    caps_opt,
                );
                if !self.error_msg.is_empty() {
                    canvas.stroke_rounded_rect(
                        inp_x,
                        inp_y,
                        inp_w,
                        inp_h,
                        (5.0 * scale).min(inp_h * 0.35),
                        1.5 * scale,
                        c_err,
                    );
                }
                eye_btn_rect = draw_res.action_rect;
            }

            // Sign-in button
            let btn_y = inp_y + inp_h + 12.0 * scale;
            let btn_h = 36.0 * scale;
            let btn_bg = if self.checking {
                c_border
            } else if self.hovered == Some(HoverTarget::LoginBtn) {
                c_accent
            } else {
                c_accent.with_alpha(225)
            };
            canvas.fill_rounded_rect(inp_x, btn_y, inp_w, btn_h, 8.0 * scale, btn_bg);
            let login_lbl = if self.checking {
                if de {
                    "Wird angemeldet…"
                } else {
                    "Signing in…"
                }
            } else if de {
                "Anmelden"
            } else {
                "Sign In"
            };
            self.text_engine.draw_text(
                &mut canvas,
                login_lbl,
                inp_x as i32,
                btn_y as i32,
                inp_w as i32,
                btn_h as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 13.5 * scale,
                    bold: true,
                    color: if self.checking { c_muted } else { c_accent_txt },
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
            login_btn_rect = Some(UiRect::new(inp_x, btn_y, inp_w, btn_h));

            // Session selector pill inside card footer
            let sess_y = btn_y + btn_h + 14.0 * scale;
            let sess_h = 26.0 * scale;
            let sess_r = UiRect::new(inp_x, sess_y, inp_w, sess_h);
            let sess_bg = if self.hovered == Some(HoverTarget::SessionBtn) {
                c_surface_alt
            } else {
                Color::rgba(0, 0, 0, 48)
            };
            canvas.fill_rounded_rect(sess_r.x, sess_r.y, sess_r.w, sess_r.h, 6.0 * scale, sess_bg);
            canvas.stroke_rounded_rect(
                sess_r.x,
                sess_r.y,
                sess_r.w,
                sess_r.h,
                6.0 * scale,
                1.0 * scale,
                c_border.with_alpha(150),
            );
            let sess_prefix = if de { "Sitzung" } else { "Session" };
            let sess_name = self.current_session().name.clone();
            let sess_lbl = if self.sessions.len() > 1 {
                format!("{sess_prefix}: {sess_name}  ▾")
            } else {
                format!("{sess_prefix}: {sess_name}")
            };
            self.text_engine.draw_text(
                &mut canvas,
                &sess_lbl,
                sess_r.x as i32,
                sess_r.y as i32,
                sess_r.w as i32,
                sess_r.h as i32,
                TextStyle {
                    font_family: ui_font,
                    size: 11.5 * scale,
                    color: c_text_sec,
                    align: TextAlign::Center,
                    ..Default::default()
                },
            );
            session_btn_rect = Some(sess_r);

            // Error, live PAM info (e.g. fprintd prompt), or fingerprint ready hint below session row
            if !self.error_msg.is_empty() {
                self.text_engine.draw_text_ellipsized(
                    &mut canvas,
                    &self.error_msg,
                    (card_x + 16.0 * scale) as i32,
                    (sess_y + sess_h + 8.0 * scale) as i32,
                    (card_w - 32.0 * scale) as i32,
                    (22.0 * scale) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 11.5 * scale,
                        bold: true,
                        color: c_err,
                        align: TextAlign::Center,
                        ..Default::default()
                    },
                );
            } else if self.checking || !self.info_msg.is_empty() {
                let mut status = self.info_msg.clone();
                // Most logins are through before there is anything to give up.
                if self
                    .checking_since
                    .is_some_and(|t| t.elapsed() > Duration::from_secs(1))
                {
                    if !status.is_empty() {
                        status.push_str(" · ");
                    }
                    status.push_str(&vexel_i18n::t("greeter.esc_cancels"));
                }
                self.text_engine.draw_text_ellipsized(
                    &mut canvas,
                    &status,
                    (card_x + 16.0 * scale) as i32,
                    (sess_y + sess_h + 8.0 * scale) as i32,
                    (card_w - 32.0 * scale) as i32,
                    (22.0 * scale) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 11.5 * scale,
                        bold: true,
                        color: c_accent,
                        align: TextAlign::Center,
                        ..Default::default()
                    },
                );
            } else if self.user_has_fprint {
                let fp_hint = if self.is_german() {
                    "Fingerabdruck verfügbar · Enter für Biometrie"
                } else {
                    "Fingerprint ready · press Enter for biometrics"
                };
                self.text_engine.draw_text_ellipsized(
                    &mut canvas,
                    fp_hint,
                    (card_x + 16.0 * scale) as i32,
                    (sess_y + sess_h + 8.0 * scale) as i32,
                    (card_w - 32.0 * scale) as i32,
                    (22.0 * scale) as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 11.0 * scale,
                        color: c_muted,
                        align: TextAlign::Center,
                        ..Default::default()
                    },
                );
            }

            // Below the card: the way to a login by typed name, and back. Without
            // known users "other user" is all there is.
            if !self.users.is_empty() {
                let link_lbl = vexel_i18n::t(if other_user {
                    "greeter.back_to_users"
                } else {
                    "greeter.other_user_link"
                });
                let link_style = TextStyle {
                    font_family: ui_font,
                    size: 12.0 * scale,
                    color: if self.hovered == Some(HoverTarget::OtherUserLink) {
                        c_text
                    } else {
                        c_text_sec
                    },
                    align: TextAlign::Center,
                    ..Default::default()
                };
                let link_w = (self.text_engine.measure_width(&link_lbl, link_style) + 28.0 * scale)
                    .min(card_w);
                let link_r = UiRect::new(
                    (w - link_w) * 0.5,
                    card_y + card_h + 10.0 * scale,
                    link_w,
                    26.0 * scale,
                );
                canvas.fill_rounded_rect(
                    link_r.x,
                    link_r.y,
                    link_r.w,
                    link_r.h,
                    6.0 * scale,
                    if self.hovered == Some(HoverTarget::OtherUserLink) {
                        c_surface_alt.with_alpha(235)
                    } else {
                        c_surface.with_alpha(205)
                    },
                );
                self.text_engine.draw_text(
                    &mut canvas,
                    &link_lbl,
                    link_r.x as i32,
                    link_r.y as i32,
                    link_r.w as i32,
                    link_r.h as i32,
                    link_style,
                );
                other_user_link_rect = Some(link_r);
            }

            // Bottom-right Power Actions bar (Suspend / Reboot / Power Off)
            let p_h = 30.0 * scale;
            let p_y = layout.power_y;
            let mut right_x = w - 20.0 * scale;

            let actions = [
                (
                    PowerAction::PowerOff,
                    if de { "Herunterfahren" } else { "Shut Down" },
                    if de { "Bestätigen?" } else { "Confirm?" },
                ),
                (
                    PowerAction::Reboot,
                    if de { "Neu starten" } else { "Restart" },
                    if de { "Bestätigen?" } else { "Confirm?" },
                ),
                (
                    PowerAction::Suspend,
                    if de { "Energie sparen" } else { "Suspend" },
                    if de { "Bestätigen?" } else { "Confirm?" },
                ),
            ];

            for (action, normal_lbl, confirm_lbl) in actions {
                let confirming = self
                    .confirm_power
                    .map(|(a, ts)| a == action && ts.elapsed() <= Duration::from_secs(4))
                    .unwrap_or(false);
                let lbl = if confirming { confirm_lbl } else { normal_lbl };
                // The second click must land on the same action as the first.
                let characters = normal_lbl.chars().count().max(confirm_lbl.chars().count());
                let p_w = ((characters as f32 * 7.6 + 26.0).max(88.0)) * scale;
                let p_x = right_x - p_w;
                let rect = UiRect::new(p_x, p_y, p_w, p_h);

                let bg = if confirming {
                    if action == PowerAction::PowerOff {
                        c_err.with_alpha(220)
                    } else {
                        c_warn.with_alpha(220)
                    }
                } else if self.hovered == Some(HoverTarget::Power(action)) {
                    c_surface_alt.with_alpha(235)
                } else {
                    c_surface.with_alpha(205)
                };

                canvas.fill_rounded_rect(rect.x, rect.y, rect.w, rect.h, 7.0 * scale, bg);
                canvas.stroke_rounded_rect(
                    rect.x,
                    rect.y,
                    rect.w,
                    rect.h,
                    7.0 * scale,
                    1.0 * scale,
                    if confirming {
                        c_accent_txt.with_alpha(120)
                    } else {
                        c_border
                    },
                );
                self.text_engine.draw_text(
                    &mut canvas,
                    lbl,
                    rect.x as i32,
                    rect.y as i32,
                    rect.w as i32,
                    rect.h as i32,
                    TextStyle {
                        font_family: ui_font,
                        size: 11.5 * scale,
                        bold: confirming,
                        color: if confirming { c_accent_txt } else { c_text_sec },
                        align: TextAlign::Center,
                        ..Default::default()
                    },
                );
                power_rects.push((action, rect));
                right_x = p_x - 8.0 * scale;
            }
        }

        let surf_slot = &mut self.surfaces[idx];
        surf_slot.login_btn_rect = login_btn_rect;
        surf_slot.eye_btn_rect = eye_btn_rect;
        surf_slot.layout_btn_rect = layout_btn_rect;
        surf_slot.user_prev_rect = user_prev_rect;
        surf_slot.user_next_rect = user_next_rect;
        surf_slot.session_btn_rect = session_btn_rect;
        surf_slot.power_rects = power_rects;
        surf_slot.username_field_rect = username_field_rect;
        surf_slot.password_field_rect = password_field_rect;
        surf_slot.other_user_link_rect = other_user_link_rect;

        let stride = (phys_w * 4) as i32;
        if let Ok((buffer, shm_slice)) = surf_slot.pool.create_buffer(
            phys_w as i32,
            phys_h as i32,
            stride,
            wl_shm::Format::Xrgb8888,
        ) {
            canvas.write_wl_shm_argb8888(shm_slice);
            let wl_surf = surf_slot.layer.wl_surface();
            wl_surf.set_buffer_scale(buf_scale as i32);
            let _ = buffer.attach_to(wl_surf);
            wl_surf.damage_buffer(0, 0, phys_w as i32, phys_h as i32);
            wl_surf.commit();
        }
        surf_slot.canvas = Some(canvas);
        surf_slot.dirty = false;
    }

    fn hit_test(&self, idx: usize, px: f32, py: f32) -> Option<HoverTarget> {
        let s = self.surfaces.get(idx)?;
        if s.eye_btn_rect.map(|r| r.contains(px, py)).unwrap_or(false) {
            return Some(HoverTarget::EyeBtn);
        }
        if s.login_btn_rect
            .map(|r| r.contains(px, py))
            .unwrap_or(false)
        {
            return Some(HoverTarget::LoginBtn);
        }
        if s.layout_btn_rect
            .map(|r| r.contains(px, py))
            .unwrap_or(false)
        {
            return Some(HoverTarget::LayoutBtn);
        }
        if s.user_prev_rect
            .map(|r| r.contains(px, py))
            .unwrap_or(false)
        {
            return Some(HoverTarget::UserPrev);
        }
        if s.user_next_rect
            .map(|r| r.contains(px, py))
            .unwrap_or(false)
        {
            return Some(HoverTarget::UserNext);
        }
        if s.session_btn_rect
            .map(|r| r.contains(px, py))
            .unwrap_or(false)
        {
            return Some(HoverTarget::SessionBtn);
        }
        for &(action, rect) in &s.power_rects {
            if rect.contains(px, py) {
                return Some(HoverTarget::Power(action));
            }
        }
        for (rect, target) in [
            (s.username_field_rect, HoverTarget::UsernameField),
            (s.password_field_rect, HoverTarget::PasswordField),
            (s.other_user_link_rect, HoverTarget::OtherUserLink),
        ] {
            if rect.is_some_and(|r| r.contains(px, py)) {
                return Some(target);
            }
        }
        None
    }
}

impl CompositorHandler for GreeterApp {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        let scale = new_factor.clamp(1, 3) as u32;
        for s in &mut self.surfaces {
            if s.layer.wl_surface() == surface && s.buf_scale != scale {
                s.buf_scale = scale;
                s.dirty = true;
            }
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

impl OutputHandler for GreeterApp {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, qh: &QueueHandle<Self>, output: wl_output::WlOutput) {
        self.spawn_surface_for_output(output, qh);
    }
    fn update_output(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        // Nothing to do with a surface on it; one that was closed comes back.
        self.spawn_surface_for_output(output, qh);
    }
    fn output_destroyed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        if let Some(index) = self.surfaces.iter().position(|s| s.wl_output == output) {
            self.remove_surface(index);
        }
    }
}

impl LayerShellHandler for GreeterApp {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        if let Some(index) = self.surfaces.iter().position(|s| &s.layer == layer) {
            self.remove_surface(index);
        }
        // Also without any surface left the greeter stays: with the last monitor unplugged
        // or switched off, greetd would have to start everything anew. The next monitor
        // gets its surface in `new_output`.
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _: u32,
    ) {
        if let Some(s) = self.surfaces.iter_mut().find(|s| &s.layer == layer) {
            if configure.new_size.0 > 0 {
                s.width = configure.new_size.0;
            }
            if configure.new_size.1 > 0 {
                s.height = configure.new_size.1;
            }
            s.configured = true;
            s.dirty = true;
        }
    }
}

impl SeatHandler for GreeterApp {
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

impl KeyboardHandler for GreeterApp {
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
        if self.checking {
            if event.keysym == Keysym::Escape {
                self.give_up_login();
            }
            return;
        }
        if matches!(event.keysym, Keysym::Tab | Keysym::ISO_Left_Tab) {
            let reverse = self.modifiers.shift || event.keysym == Keysym::ISO_Left_Tab;
            self.key_repeater.clear();
            self.tab(reverse);
            return;
        }
        let other_user = self.other_user_selected();
        if other_user {
            match event.keysym {
                // Up and down move between the name and the password.
                Keysym::Up => return self.focus_name_field(true),
                Keysym::Down => return self.focus_name_field(false),
                // Esc leaves "other user" for the list, if there is one.
                Keysym::Escape if !self.users.is_empty() => {
                    self.key_repeater.clear();
                    return self.select_user_slot(0, false);
                }
                _ => {}
            }
        }
        let in_name_field = other_user && self.name_field_focused;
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
        let (ctrl, shift, alt) = (
            self.modifiers.ctrl,
            self.modifiers.shift,
            self.modifiers.alt,
        );
        match self
            .focused_input_mut()
            .handle_key(key, event.utf8.as_deref(), ctrl, shift, alt)
        {
            // Enter in the name field goes on to the password; a missing name is
            // reported by the login itself.
            TextInputEvent::Submitted if in_name_field => {
                self.key_repeater.clear();
                if typed_user_name(self.username_input.text()).is_some() {
                    self.focus_name_field(false);
                } else {
                    self.submit_login();
                }
            }
            TextInputEvent::Submitted => {
                self.key_repeater.clear();
                self.submit_login();
            }
            TextInputEvent::Cancelled => {
                self.key_repeater.clear();
                self.username_input.clear();
                clear_password(&mut self.password_input);
                self.error_msg.clear();
                self.confirm_power = None;
                self.mark_primary_dirty();
            }
            TextInputEvent::Changed => {
                if in_name_field {
                    clear_password(&mut self.password_input);
                }
                self.error_msg.clear();
                self.confirm_power = None;
                self.mark_primary_dirty();
                if matches!(event.keysym, Keysym::BackSpace | Keysym::Delete)
                    || event.utf8.is_some()
                {
                    self.key_repeater
                        .on_press((event.raw_code, event.keysym, event.utf8));
                }
            }
            TextInputEvent::Moved => {
                self.mark_primary_dirty();
            }
            TextInputEvent::Ignored => {}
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
        let caps_changed = self.modifiers.caps_lock != modifiers.caps_lock;
        let layout_changed = layout != self.last_layout_group;
        self.modifiers = modifiers;
        if layout_changed {
            self.last_layout_group = layout;
            if let Some(short) = query_wm_keyboard_layout() {
                self.kb_layout_short = short;
            }
        }
        if caps_changed || layout_changed {
            self.mark_primary_dirty();
        }
    }
}

impl PointerHandler for GreeterApp {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        for ev in events {
            let Some(surf_idx) = self
                .surfaces
                .iter()
                .position(|s| s.layer.wl_surface() == &ev.surface)
            else {
                continue;
            };
            if surf_idx != self.active_surface_idx
                && matches!(
                    ev.kind,
                    PointerEventKind::Enter { .. } | PointerEventKind::Press { .. }
                )
            {
                let old_idx = self.active_surface_idx;
                self.active_surface_idx = surf_idx;
                self.password_input.revealed = false;
                self.confirm_power = None;
                if let Some(s) = self.surfaces.get_mut(old_idx) {
                    s.dirty = true;
                }
                if let Some(s) = self.surfaces.get_mut(surf_idx) {
                    s.dirty = true;
                }
            }
            let active_idx = self
                .active_surface_idx
                .min(self.surfaces.len().saturating_sub(1));
            if surf_idx != active_idx {
                continue;
            }
            let buf_scale = self.surfaces[active_idx].buf_scale.clamp(1, 3) as f64;
            let px = (ev.position.0 * buf_scale) as f32;
            let py = (ev.position.1 * buf_scale) as f32;
            let hit = self.hit_test(active_idx, px, py);

            match ev.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    if hit != self.hovered {
                        self.hovered = hit;
                        self.mark_primary_dirty();
                    }
                }
                PointerEventKind::Leave { .. } => {
                    if self.hovered.is_some() {
                        self.hovered = None;
                        self.mark_primary_dirty();
                    }
                }
                PointerEventKind::Press { button, .. } if button == BTN_LEFT => match hit {
                    Some(HoverTarget::EyeBtn) if !self.checking => {
                        self.password_input.toggle_reveal();
                        self.mark_primary_dirty();
                    }
                    Some(HoverTarget::LoginBtn) if !self.checking => self.submit_login(),
                    Some(HoverTarget::LayoutBtn) => self.switch_kb_layout(),
                    Some(HoverTarget::UserPrev) => self.cycle_user(-1),
                    Some(HoverTarget::UserNext) => self.cycle_user(1),
                    Some(HoverTarget::SessionBtn) => self.cycle_session(),
                    Some(HoverTarget::Power(action)) => self.trigger_power(action),
                    Some(HoverTarget::UsernameField) if !self.checking => {
                        self.focus_name_field(true)
                    }
                    Some(HoverTarget::PasswordField) if !self.checking => {
                        self.focus_name_field(false)
                    }
                    Some(HoverTarget::OtherUserLink) if !self.checking => {
                        let slot = if self.other_user_selected() {
                            0
                        } else {
                            self.users.len()
                        };
                        self.select_user_slot(slot, true);
                    }
                    _ => {
                        if self.confirm_power.take().is_some() {
                            self.mark_primary_dirty();
                        }
                    }
                },
                _ => {}
            }
        }
    }
}

impl ShmHandler for GreeterApp {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

delegate_compositor!(GreeterApp);
delegate_output!(GreeterApp);
delegate_shm!(GreeterApp);
delegate_seat!(GreeterApp);
delegate_keyboard!(GreeterApp);
delegate_pointer!(GreeterApp);
delegate_layer!(GreeterApp);
delegate_registry!(GreeterApp);

impl ProvidesRegistryState for GreeterApp {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

fn load_theme(cli_theme: Option<&str>) -> Theme {
    if let Some(name) = cli_theme {
        if let Ok(dir) = std::env::var("VEXEL_THEMES_DIR") {
            let p = PathBuf::from(dir).join(format!("{name}.toml"));
            if let Ok(t) = Theme::from_file(&p) {
                return t;
            }
        }
    }
    if let Some(t) = query_wm_theme() {
        return t;
    }
    let name = cli_theme
        .map(str::to_string)
        .or_else(|| std::env::var("VEXEL_DEFAULT_THEME").ok())
        .unwrap_or_else(|| VexelConfig::default().theme);
    if let Ok(dir) = std::env::var("VEXEL_THEMES_DIR") {
        let p = PathBuf::from(dir).join(format!("{name}.toml"));
        if let Ok(t) = Theme::from_file(&p) {
            return t;
        }
    }
    Theme::from_toml_str(FALLBACK_THEME_TOML).expect("valid embedded theme")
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

fn denial_message(reason: Denial, german: bool) -> &'static str {
    match (reason, german) {
        (Denial::WrongPassword, true) => "Falsches Passwort",
        (Denial::WrongPassword, false) => "Incorrect password",
        (Denial::TooManyTries, true) => "Zu viele Fehlversuche – bitte später erneut versuchen",
        (Denial::TooManyTries, false) => "Too many failed attempts – try again later",
        (Denial::AccountExpired, true) => "Dieses Konto ist abgelaufen",
        (Denial::AccountExpired, false) => "This account has expired",
        (Denial::NotPermitted, true) => "Anmeldung für dieses Konto nicht erlaubt",
        (Denial::NotPermitted, false) => "Sign-in is not permitted for this account",
    }
}

/// What a turned-down login says on screen. For a typed name nothing may tell
/// whether the account exists: an unknown name, a wrong password and a locked
/// account read the same, and no PAM module's own text is shown (pam_faillock
/// and others only speak up for accounts that exist). Once the password was
/// accepted there is nothing left to give away.
fn denial_text(
    reason: Denial,
    pam_message: Option<String>,
    authenticated: bool,
    typed_name: bool,
    german: bool,
) -> String {
    if typed_name && !authenticated {
        return vexel_i18n::t("greeter.err_credentials");
    }
    pam_message.unwrap_or_else(|| denial_message(reason, german).into())
}

/// Where Tab (or Shift+Tab) leads: `(slot, name field focused)`. The stops are
/// the known users, then the name field and the password field of "other user"
/// (slot `known`), wrapping around.
fn tab_stop(known: usize, slot: usize, name_focused: bool, reverse: bool) -> (usize, bool) {
    let stops = known + 2;
    let pos = if slot < known {
        slot
    } else if name_focused {
        known
    } else {
        known + 1
    };
    let next = if reverse {
        (pos + stops - 1) % stops
    } else {
        (pos + 1) % stops
    };
    (next.min(known), next == known)
}

fn current_clock_strings() -> (String, String) {
    let mut now: libc::time_t = 0;
    unsafe { libc::time(&mut now) };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&now, &mut tm) };

    let hm = vexel_i18n::format_time(tm.tm_hour.max(0) as u32, tm.tm_min.max(0) as u32);
    let weekday_mon0 = ((tm.tm_wday + 6) % 7) as u32;
    let date = vexel_i18n::format_long_date(
        tm.tm_year + 1900,
        (tm.tm_mon + 1).max(1) as u32,
        tm.tm_mday.max(1) as u32,
        weekday_mon0,
    );
    (hm, date)
}

fn read_battery_label() -> Option<String> {
    let entries = std::fs::read_dir("/sys/class/power_supply").ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        let kind = std::fs::read_to_string(path.join("type")).unwrap_or_default();
        if kind.trim() != "Battery" {
            continue;
        }
        if let Ok(p) = std::fs::read_to_string(path.join("present")) {
            if p.trim() == "0" {
                continue;
            }
        }
        if let Ok(scope) = std::fs::read_to_string(path.join("scope")) {
            if scope.trim().eq_ignore_ascii_case("Device") {
                continue;
            }
        }
        let Ok(cap) = std::fs::read_to_string(path.join("capacity")).and_then(|s| {
            s.trim()
                .parse::<u8>()
                .map_err(|_| std::io::Error::other("parse"))
        }) else {
            continue;
        };
        let status = std::fs::read_to_string(path.join("status")).unwrap_or_default();
        let st = status.trim();
        let prefix = if st.eq_ignore_ascii_case("Charging") {
            "CHG "
        } else if st.eq_ignore_ascii_case("Full") || st.eq_ignore_ascii_case("Not charging") {
            "AC "
        } else {
            "BAT "
        };
        return Some(format!("{prefix}{cap}%"));
    }
    None
}

fn main() {
    vexel_ui::mem::tune_allocator();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    vexel_i18n::init();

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
    let layer_shell = LayerShell::bind(&globals, &qh).expect("zwlr_layer_shell_v1 unavailable");
    let shm = Shm::bind(&globals, &qh).expect("wl_shm unavailable");

    let theme = load_theme(cli.theme.as_deref());
    let (clock_hm, clock_date) = current_clock_strings();
    let users = discover_users();
    // Nobody to list (LDAP-only machine, hidden accounts): the name is typed.
    let name_field_focused = users.is_empty();
    let sessions = discover_wayland_sessions(cli.session_cmd.as_deref());
    let greetd_sock = std::env::var_os("GREETD_SOCK").map(PathBuf::from);

    let mut app = GreeterApp {
        registry_state: RegistryState::new(&globals),
        compositor_state,
        output_state: OutputState::new(&globals, &qh),
        seat_state: SeatState::new(&globals, &qh),
        shm,
        layer_shell,

        surfaces: Vec::new(),
        active_surface_idx: 0,
        theme,
        hostname: current_hostname(),
        greetd_sock,
        demo_password: cli.demo_password,

        users,
        selected_user: 0,
        username_input: TextInput::new(),
        name_field_focused,
        login_with_typed_name: false,
        sessions,
        selected_session: 0,

        password_input: TextInput::new_password(),
        modifiers: Modifiers::default(),
        last_layout_group: 0,
        kb_layout_short: query_wm_keyboard_layout().unwrap_or_else(|| "US".into()),
        battery_label: read_battery_label(),

        checking: false,
        checking_since: None,
        auth_cancel: LoginCancel::default(),
        reader_free_at: None,
        auth_rx: None,
        info_msg: String::new(),
        user_has_fprint: false,
        fprint_rx: None,
        error_msg: String::new(),
        error_until: None,
        error_shake_start: None,
        confirm_power: None,
        hovered: None,
        logged_in: false,

        clock_hm,
        clock_date,
        last_clock_tick: Instant::now(),

        text_engine: TextEngine::new(),
        pointer: None,
        keyboard: None,
        key_repeater: KeyRepeater::desktop_default(),
    };

    let _ = event_queue.roundtrip(&mut app);
    let existing_outputs: Vec<wl_output::WlOutput> = app.output_state.outputs().collect();
    for out in existing_outputs {
        app.spawn_surface_for_output(out, &qh);
    }

    info!(
        outputs = app.surfaces.len(),
        users = app.users.len(),
        sessions = app.sessions.len(),
        "vexel-greeter active"
    );

    app.refresh_fprint_hint();
    let mut animation = animation::AnimationTimer::default();

    while !app.logged_in {
        if let Err(e) = event_queue.dispatch_pending(&mut app) {
            error!("Wayland dispatch error: {e}");
            break;
        }

        if !app.checking {
            if let Some((_, sym, utf8)) = app.key_repeater.poll() {
                let key = match sym {
                    Keysym::BackSpace => InputKey::BackSpace,
                    Keysym::Delete => InputKey::Delete,
                    _ => InputKey::Other,
                };
                if matches!(
                    app.focused_input_mut()
                        .handle_key(key, utf8.as_deref(), false, false, false),
                    TextInputEvent::Changed
                ) {
                    app.error_msg.clear();
                    app.mark_primary_dirty();
                }
            }
        }

        if let Some(st) = app.error_shake_start {
            if st.elapsed() >= Duration::from_millis(360) {
                app.error_shake_start = None;
                app.mark_primary_dirty();
            }
        }

        if let Some((_, ts)) = app.confirm_power {
            if ts.elapsed() >= Duration::from_secs(4) {
                app.confirm_power = None;
                app.mark_primary_dirty();
            }
        }

        if let Some(rx) = &app.fprint_rx {
            match rx.try_recv() {
                Ok((uname, has)) => {
                    app.fprint_rx = None;
                    if app
                        .users
                        .get(app.selected_user)
                        .is_some_and(|u| u.username == uname)
                    {
                        app.user_has_fprint = has;
                        app.mark_primary_dirty();
                    } else {
                        // Only the most recently selected user still matters.
                        app.refresh_fprint_hint();
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => app.fprint_rx = None,
            }
        }

        if let Some(rx) = &app.auth_rx {
            let mut finished: Option<AuthOutcome> = None;
            let mut disconnected = false;
            let mut info_dirty = false;
            loop {
                match rx.try_recv() {
                    Ok(AuthProgress::Info(msg)) => {
                        app.info_msg = msg;
                        info_dirty = true;
                    }
                    Ok(AuthProgress::Done(res)) => {
                        finished = Some(res);
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
            if info_dirty {
                app.mark_primary_dirty();
            }
            if let Some(res) = finished {
                app.checking = false;
                app.checking_since = None;
                app.auth_rx = None;
                app.info_msg.clear();
                match res {
                    AuthOutcome::Started => {
                        info!("greetd session started — exiting vexel-greeter");
                        app.logged_in = true;
                        break;
                    }
                    AuthOutcome::Denied {
                        reason,
                        pam_message,
                        authenticated,
                    } => {
                        app.error_msg = denial_text(
                            reason,
                            pam_message,
                            authenticated,
                            app.login_with_typed_name,
                            app.is_german(),
                        );
                        app.error_until = Some(Instant::now() + Duration::from_secs(5));
                        app.error_shake_start = Some(Instant::now());
                        app.mark_primary_dirty();
                    }
                    AuthOutcome::Cancelled => app.mark_primary_dirty(),
                    AuthOutcome::Failed(msg) => {
                        app.error_msg = msg;
                        app.error_until = Some(Instant::now() + Duration::from_secs(5));
                        app.error_shake_start = Some(Instant::now());
                        app.mark_primary_dirty();
                    }
                }
            } else if disconnected {
                app.checking = false;
                app.checking_since = None;
                app.auth_rx = None;
                app.info_msg.clear();
                app.error_msg = if app.is_german() {
                    "Anmelde-Thread unerwartet beendet".into()
                } else {
                    "Authentication worker exited unexpectedly".into()
                };
                app.error_until = Some(Instant::now() + Duration::from_secs(5));
                app.error_shake_start = Some(Instant::now());
                app.mark_primary_dirty();
            }
        }

        if app.last_clock_tick.elapsed() >= Duration::from_secs(1) {
            app.last_clock_tick = Instant::now();
            let (hm, date) = current_clock_strings();
            if hm != app.clock_hm || date != app.clock_date {
                app.clock_hm = hm;
                app.clock_date = date;
                app.battery_label = read_battery_label();
                app.mark_all_dirty();
            }
        }

        if let Some(until) = app.error_until {
            if Instant::now() >= until {
                app.error_until = None;
                app.error_msg.clear();
                app.mark_all_dirty();
            }
        }

        let period = if app.error_shake_start.is_some() {
            Some(Duration::from_millis(16))
        } else if app.checking {
            Some(Duration::from_millis(32))
        } else {
            None
        };
        if animation.tick(Instant::now(), period) {
            app.mark_primary_dirty();
        }

        for idx in 0..app.surfaces.len() {
            if app.surfaces[idx].dirty && app.surfaces[idx].configured {
                app.render_surface(idx);
            }
        }

        let _ = conn.flush();

        if let Some(guard) = event_queue.prepare_read() {
            let mut pfd = libc::pollfd {
                fd: guard.connection_fd().as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let idle_ms = if app.fprint_rx.is_some() { 100 } else { 1000 };
            let idle_ms = animation.poll_timeout_ms(Instant::now(), idle_ms);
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

/// The wallpaper with a veil over it, so that the clock and the date stand out: a dark one
/// under the light text of dark themes, a light one under the dark text of light themes.
fn render_background(
    theme: &Theme,
    (w_log, h_log): (u32, u32),
    (phys_w, phys_h): (u32, u32),
) -> Option<Canvas> {
    let c_bg = Color::from_hex_or(&theme.colors.bg, Color::rgba(20, 23, 31, 255));
    let c_accent = Color::from_hex_or(&theme.colors.accent, Color::rgba(76, 139, 245, 255));
    let mut canvas = Canvas::new(phys_w, phys_h)?;
    if let Some(wp) = render_theme_wallpaper(
        (w_log / 2).max(160),
        (h_log / 2).max(100),
        &theme.meta.id,
        c_bg,
        c_accent,
        0.80,
    ) {
        canvas.draw_rgba_scaled(
            wp.as_rgba_bytes(),
            wp.width(),
            wp.height(),
            0,
            0,
            phys_w as i32,
            phys_h as i32,
        );
        let veil = match theme.meta.appearance {
            Appearance::Dark => Color::rgba(6, 9, 14, 88),
            Appearance::Light => Color::rgba(255, 255, 255, 88),
        };
        canvas.fill_rect_fast(0, 0, phys_w as i32, phys_h as i32, veil);
    } else {
        canvas.clear(c_bg);
    }
    Some(canvas)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switching_accounts_never_starts_parallel_fingerprint_queries() {
        let mut pending = None;
        request_fingerprint_hint(&mut pending, None, |_| true);
        assert!(pending.is_none());
        request_fingerprint_hint(&mut pending, Some("alice"), |_| true);
        for _ in 0..50 {
            request_fingerprint_hint(&mut pending, Some("bob"), |_| false);
            request_fingerprint_hint(&mut pending, None, |_| false);
        }
        assert_eq!(
            pending.take().unwrap().recv().unwrap(),
            ("alice".into(), true)
        );
        request_fingerprint_hint(&mut pending, Some("bob"), |_| false);
        assert_eq!(
            pending.take().unwrap().recv().unwrap(),
            ("bob".into(), false)
        );
    }

    #[test]
    fn login_rows_do_not_overlap_on_small_or_scaled_outputs() {
        for density in [1.0, 2.0, 3.0] {
            for (w, h) in [
                (640, 480),
                (800, 600),
                (1280, 720),
                (1920, 1080),
                (480, 800),
            ] {
                let layout = LoginLayout::new(
                    w as f32 * density,
                    h as f32 * density,
                    vexel_ui::ui_layout_scale(density),
                );
                let scale = layout.scale;
                assert!(layout.clock_y >= 44.0 * scale);
                assert!(layout.clock_y + 110.0 * scale < layout.card_y);
                assert!(layout.card_y + layout.card_h + 36.0 * scale < layout.power_y);
                assert!(layout.power_y + 30.0 * scale < h as f32 * density);
            }
        }
    }

    #[test]
    fn a_revealed_password_is_not_inherited_by_the_next_login() {
        let mut input = TextInput::new_password();
        input.set_text("previous");
        input.toggle_reveal();
        assert!(input.revealed);
        clear_password(&mut input);
        assert!(input.is_empty());
        assert!(!input.revealed);
        input.set_text("next");
        assert!(input.masked && !input.revealed);
    }

    #[test]
    fn unplugging_monitors_keeps_the_active_card_or_masks_its_replacement() {
        let mut password = TextInput::new_password();
        password.set_text("example");
        password.toggle_reveal();
        // A B C D, login on B. Removing D or A must not move the card to C.
        assert_eq!(active_after_removal(1, 3, 3, &mut password), 1);
        assert_eq!(active_after_removal(1, 0, 2, &mut password), 0);
        assert!(password.revealed);
        // B is unplugged, so C now shows the login.
        assert_eq!(active_after_removal(0, 0, 1, &mut password), 0);
        assert!(!password.revealed);
        assert_eq!(password.text(), "example");
        // No screen left. A later connection starts with an empty password.
        assert_eq!(active_after_removal(0, 0, 0, &mut password), 0);
        assert!(password.is_empty());
    }

    #[test]
    fn tab_walks_known_users_then_both_fields_of_other_user() {
        // Two known users (slots 0 and 1), "other user" is slot 2.
        let forward = |slot, name| tab_stop(2, slot, name, false);
        assert_eq!(forward(0, false), (1, false));
        assert_eq!(forward(1, false), (2, true), "into the name field");
        assert_eq!(forward(2, true), (2, false), "name -> password");
        assert_eq!(forward(2, false), (0, false), "and around");
        let back = |slot, name| tab_stop(2, slot, name, true);
        assert_eq!(back(0, false), (2, false));
        assert_eq!(back(2, false), (2, true), "password -> name");
        assert_eq!(back(2, true), (1, false));

        // Nobody listed: Tab only switches between the two fields.
        assert_eq!(tab_stop(0, 0, true, false), (0, false));
        assert_eq!(tab_stop(0, 0, false, false), (0, true));
        assert_eq!(tab_stop(0, 0, true, true), (0, false));
    }

    #[test]
    fn a_typed_name_never_learns_whether_the_account_exists() {
        vexel_i18n::init_with_config(Some("en"));
        let generic = vexel_i18n::t("greeter.err_credentials");
        assert_ne!(
            generic, "greeter.err_credentials",
            "the text is in the catalog"
        );

        // Unknown account, wrong password, locked account with pam_faillock's
        // notice, too many tries: one and the same text.
        let cases = [
            (Denial::WrongPassword, None),
            (
                Denial::WrongPassword,
                Some("The account is locked due to 3 failed logins.".to_string()),
            ),
            (Denial::TooManyTries, None),
            (Denial::NotPermitted, None),
        ];
        for (reason, pam_message) in cases {
            assert_eq!(
                denial_text(reason, pam_message.clone(), false, true, false),
                generic,
                "{reason:?} / {pam_message:?}"
            );
        }

        // The password was right: now the account's state may be named.
        assert_eq!(
            denial_text(Denial::AccountExpired, None, true, true, false),
            "This account has expired"
        );

        // A user picked from the list keeps the specific texts.
        assert_eq!(
            denial_text(Denial::WrongPassword, None, false, false, false),
            "Incorrect password"
        );
        assert_eq!(
            denial_text(
                Denial::TooManyTries,
                Some("The account is locked due to 3 failed logins.".into()),
                false,
                false,
                false
            ),
            "The account is locked due to 3 failed logins."
        );
    }

    /// See the test of the same name in vexel-install: a vexel-de older than this
    /// code must fail here instead of showing raw keys on the login screen.
    #[test]
    fn every_i18n_key_used_here_is_in_the_catalog() {
        let needle = format!("\"{}.", "greeter");
        let mut keys = std::collections::BTreeSet::new();
        for src in [include_str!("main.rs"), include_str!("greetd.rs")] {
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
    fn embedded_fallback_theme_parses_cleanly() {
        let theme = Theme::from_toml_str(FALLBACK_THEME_TOML).expect("valid embedded theme");
        assert_eq!(theme.meta.id, "catppuccin-frappe");
    }

    #[test]
    fn clock_and_date_are_readable_on_the_background_of_every_theme() {
        fn luminance(rgb: [u8; 3]) -> f32 {
            let [r, g, b] = rgb.map(|c| {
                let c = f32::from(c) / 255.0;
                if c <= 0.04045 {
                    c / 12.92
                } else {
                    ((c + 0.055) / 1.055).powf(2.4)
                }
            });
            0.2126 * r + 0.7152 * g + 0.0722 * b
        }
        fn contrast(a: f32, b: f32) -> f32 {
            (a.max(b) + 0.05) / (a.min(b) + 0.05)
        }

        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../vexel-de/themes");
        let mut checked = 0;
        for file in std::fs::read_dir(dir).unwrap().flatten() {
            let theme = Theme::from_file(file.path()).unwrap();
            let (w, h) = (640u32, 360u32);
            let background = render_background(&theme, (1920, 1080), (w, h)).unwrap();
            let pixels = background.as_rgba_bytes();
            for (name, hex) in [
                ("clock", &theme.colors.text_primary),
                ("date", &theme.colors.text_secondary),
            ] {
                let c = Color::from_hex_or(hex, Color::BLACK);
                let text = luminance([c.r, c.g, c.b]);
                // The band in the middle that holds both lines.
                let worst = (h * 14 / 100..h * 28 / 100)
                    .flat_map(|y| (w / 4..w * 3 / 4).map(move |x| ((y * w + x) * 4) as usize))
                    .map(|i| contrast(text, luminance([pixels[i], pixels[i + 1], pixels[i + 2]])))
                    .fold(f32::MAX, f32::min);
                assert!(worst >= 4.5, "{name} on {}: {worst}", theme.meta.id);
            }
            checked += 1;
        }
        assert!(checked >= 4);
    }
}
