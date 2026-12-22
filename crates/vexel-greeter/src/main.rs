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
use vexel_protocol::{IpcMethod, IpcRequest, IpcResponse, Theme, VexelConfig};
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
    authenticate_and_start_with_info, current_hostname, discover_users, discover_wayland_sessions,
    save_last_username, user_has_enrolled_fingerprints, AuthOutcome, AuthProgress, Denial,
    PowerAction, UserAccount, WaylandSession,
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
    selected_user: usize,
    sessions: Vec<WaylandSession>,
    selected_session: usize,

    password_input: TextInput,
    modifiers: Modifiers,
    last_layout_group: u32,
    kb_layout_short: String,
    battery_label: Option<String>,

    checking: bool,
    checking_since: Option<Instant>,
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

impl GreeterApp {
    fn is_german(&self) -> bool {
        vexel_i18n::current_locale()
            .to_ascii_lowercase()
            .starts_with("de")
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

    fn cycle_user(&mut self, delta: isize) {
        if self.users.len() <= 1 || self.checking {
            return;
        }
        let n = self.users.len() as isize;
        self.selected_user = ((self.selected_user as isize + delta).rem_euclid(n)) as usize;
        self.password_input.clear();
        self.error_msg.clear();
        self.info_msg.clear();
        self.refresh_fprint_hint();
        self.mark_primary_dirty();
    }

    /// fprintd may need D-Bus activation (and up to the 25 s D-Bus timeout when it
    /// hangs), so the lookup never runs on the UI thread.
    fn refresh_fprint_hint(&mut self) {
        self.user_has_fprint = false;
        let (uname, _) = self.current_user();
        let uname = uname.to_string();
        let (tx, rx) = mpsc::channel();
        self.fprint_rx = Some(rx);
        std::thread::spawn(move || {
            let has = user_has_enrolled_fingerprints(&uname);
            let _ = tx.send((uname, has));
        });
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
        });
    }

    fn submit_login(&mut self) {
        if self.checking {
            return;
        }
        let (username, _) = self.current_user();
        let username = username.to_string();
        let session_cmd = self.current_session().cmd.clone();
        let mut password = self.password_input.text().to_string();
        self.password_input.clear();

        self.checking = true;
        self.checking_since = Some(Instant::now());
        self.error_msg.clear();
        self.info_msg.clear();
        self.error_until = None;
        self.confirm_power = None;
        self.mark_primary_dirty();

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

                if res == AuthOutcome::Started {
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
        let scale = vexel_ui::ui_layout_scale(buf_scale as f32);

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
        let h = phys_h as f32;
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
            if let Some(mut wp_canvas) = Canvas::new(phys_w, phys_h) {
                if let Some(wp) = render_theme_wallpaper(
                    (w_log / 2).max(160),
                    (h_log / 2).max(100),
                    &self.theme.meta.id,
                    c_bg,
                    c_accent,
                    0.80,
                ) {
                    wp_canvas.draw_rgba_scaled(
                        wp.as_rgba_bytes(),
                        wp.width(),
                        wp.height(),
                        0,
                        0,
                        phys_w as i32,
                        phys_h as i32,
                    );
                    wp_canvas.fill_rect_fast(
                        0,
                        0,
                        phys_w as i32,
                        phys_h as i32,
                        Color::rgba(6, 9, 14, 88),
                    );
                } else {
                    wp_canvas.clear(c_bg);
                }
                self.surfaces[idx].wallpaper_cache = Some(wp_canvas);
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
        let clock_y = h * 0.14;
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
            let card_h = 312.0 * scale;
            let card_x = (w - card_w) * 0.5 + shake_dx;
            let card_y = (clock_y + 132.0 * scale).min(h - card_h - 68.0 * scale);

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

            let initials: String = username
                .chars()
                .take(2)
                .collect::<String>()
                .to_ascii_uppercase();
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
            if self.users.len() > 1 {
                let arrow_w = 28.0 * scale;
                let prev_r = UiRect::new(card_x + 24.0 * scale, name_y, arrow_w, name_h);
                let next_r = UiRect::new(
                    card_x + card_w - 24.0 * scale - arrow_w,
                    name_y,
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
            } else if !self.info_msg.is_empty() {
                self.text_engine.draw_text_ellipsized(
                    &mut canvas,
                    &self.info_msg,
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

            // Bottom-right Power Actions bar (Suspend / Reboot / Power Off)
            let p_h = 30.0 * scale;
            let p_y = h - p_h - 18.0 * scale;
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
                let p_w = ((lbl.chars().count() as f32 * 7.6 + 26.0).max(88.0)) * scale;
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
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        self.surfaces.retain(|s| s.wl_output != output);
        if self.active_surface_idx >= self.surfaces.len() {
            self.active_surface_idx = self.surfaces.len().saturating_sub(1);
        }
        self.mark_all_dirty();
    }
}

impl LayerShellHandler for GreeterApp {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        self.surfaces.retain(|s| &s.layer != layer);
        if self.active_surface_idx >= self.surfaces.len() {
            self.active_surface_idx = self.surfaces.len().saturating_sub(1);
        }
        if self.surfaces.is_empty() {
            self.logged_in = true;
        } else {
            self.mark_all_dirty();
        }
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
            return;
        }
        if matches!(event.keysym, Keysym::Tab | Keysym::ISO_Left_Tab) {
            let reverse = self.modifiers.shift || event.keysym == Keysym::ISO_Left_Tab;
            self.cycle_user(if reverse { -1 } else { 1 });
            return;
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
        match self.password_input.handle_key(
            key,
            event.utf8.as_deref(),
            self.modifiers.ctrl,
            self.modifiers.shift,
            self.modifiers.alt,
        ) {
            TextInputEvent::Submitted => {
                self.key_repeater.clear();
                self.submit_login();
            }
            TextInputEvent::Cancelled => {
                self.key_repeater.clear();
                self.password_input.clear();
                self.error_msg.clear();
                self.confirm_power = None;
                self.mark_primary_dirty();
            }
            TextInputEvent::Changed => {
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
        sessions,
        selected_session: 0,

        password_input: TextInput::new_password(),
        modifiers: Modifiers::default(),
        last_layout_group: 0,
        kb_layout_short: query_wm_keyboard_layout().unwrap_or_else(|| "US".into()),
        battery_label: read_battery_label(),

        checking: false,
        checking_since: None,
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
                    app.password_input
                        .handle_key(key, utf8.as_deref(), false, false, false),
                    TextInputEvent::Changed
                ) {
                    app.error_msg.clear();
                    app.mark_primary_dirty();
                }
            }
        } else {
            app.mark_primary_dirty();
        }

        if let Some(st) = app.error_shake_start {
            if st.elapsed() < Duration::from_millis(360) {
                app.mark_primary_dirty();
            } else {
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
                    if app.current_user().0 == uname {
                        app.user_has_fprint = has;
                        app.mark_primary_dirty();
                    }
                    app.fprint_rx = None;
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
                    } => {
                        app.error_msg = pam_message
                            .unwrap_or_else(|| denial_message(reason, app.is_german()).into());
                        app.error_until = Some(Instant::now() + Duration::from_secs(5));
                        app.error_shake_start = Some(Instant::now());
                        app.mark_primary_dirty();
                    }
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
            let idle_ms = if app.checking || app.error_shake_start.is_some() {
                16
            } else if app.fprint_rx.is_some() {
                100
            } else {
                1000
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

    #[test]
    fn embedded_fallback_theme_parses_cleanly() {
        let theme = Theme::from_toml_str(FALLBACK_THEME_TOML).expect("valid embedded theme");
        assert_eq!(theme.meta.id, "catppuccin-frappe");
    }
}
