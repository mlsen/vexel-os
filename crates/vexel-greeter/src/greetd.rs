use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{compiler_fence, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Maximum JSON IPC frame size accepted from greetd (1 MiB safety cap).
const MAX_FRAME_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GreetdRequest {
    CreateSession {
        username: String,
    },
    PostAuthMessageResponse {
        #[serde(skip_serializing_if = "Option::is_none")]
        response: Option<String>,
    },
    StartSession {
        cmd: Vec<String>,
        env: Vec<String>,
    },
    CancelSession,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ErrorType {
    AuthError,
    Error,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AuthMessageType {
    Visible,
    Secret,
    Info,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GreetdResponse {
    Success,
    Error {
        error_type: ErrorType,
        description: String,
    },
    AuthMessage {
        auth_message_type: AuthMessageType,
        auth_message: String,
    },
}

fn zeroize_bytes(bytes: &mut [u8]) {
    unsafe {
        for b in bytes {
            std::ptr::write_volatile(b, 0);
        }
    }
    compiler_fence(Ordering::SeqCst);
}

/// Writes one length-prefixed greetd JSON frame (native-endian `u32` length + UTF-8 JSON).
pub fn write_frame<W: Write, T: Serialize>(writer: &mut W, msg: &T) -> Result<(), String> {
    let mut payload = serde_json::to_vec(msg).map_err(|e| format!("JSON encode error: {e}"))?;
    let res = (|| {
        let len = u32::try_from(payload.len()).map_err(|_| "IPC payload too large".to_string())?;
        writer
            .write_all(&len.to_ne_bytes())
            .map_err(|e| format!("IPC write length failed: {e}"))?;
        writer
            .write_all(&payload)
            .map_err(|e| format!("IPC write payload failed: {e}"))?;
        writer.flush().map_err(|e| format!("IPC flush failed: {e}"))
    })();
    zeroize_bytes(&mut payload);
    res
}

/// Reads one length-prefixed greetd JSON frame.
pub fn read_frame<R: Read, T: for<'de> Deserialize<'de>>(reader: &mut R) -> Result<T, String> {
    let mut len_buf = [0u8; 4];
    reader
        .read_exact(&mut len_buf)
        .map_err(|e| format!("IPC read length failed: {e}"))?;
    let len = u32::from_ne_bytes(len_buf) as usize;
    if len == 0 || len > MAX_FRAME_BYTES {
        return Err(format!("invalid greetd IPC frame length: {len}"));
    }
    let mut payload = vec![0u8; len];
    reader
        .read_exact(&mut payload)
        .map_err(|e| format!("IPC read payload failed: {e}"))?;
    serde_json::from_slice(&payload).map_err(|e| format!("JSON decode error: {e}"))
}

fn roundtrip(stream: &mut UnixStream, req: &GreetdRequest) -> Result<GreetdResponse, String> {
    write_frame(stream, req)?;
    read_frame(stream)
}

/// Why PAM turned a login down, as far as greetd tells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Denial {
    WrongPassword,
    TooManyTries,
    AccountExpired,
    NotPermitted,
}

impl Denial {
    /// greetd describes an auth error only as `<pam function>: <PAM return code>`
    /// (e.g. `pam_authenticate: AUTH_ERR`): nothing to show a user, but enough to
    /// tell the cases apart.
    fn from_greetd_description(description: &str) -> Self {
        let code = description.rsplit(':').next().unwrap_or("").trim();
        match code {
            "MAXTRIES" => Denial::TooManyTries,
            "ACCT_EXPIRED" => Denial::AccountExpired,
            "PERM_DENIED" | "CRED_EXPIRED" | "CRED_INSUFFICIENT" | "SERVICE_ERR" => {
                Denial::NotPermitted
            }
            _ => Denial::WrongPassword,
        }
    }

    /// Whether the password had been accepted when the login was turned down:
    /// PAM checks the account (`pam_acct_mgmt`: expired, not permitted) only
    /// after `pam_authenticate` went through. Anything before that must not be
    /// told apart on screen for a typed user name, see [`typed_user_name`].
    fn after_authentication(description: &str) -> bool {
        description.trim_start().starts_with("pam_acct_mgmt")
    }
}

/// The login name from the "other user" field, as it is handed to greetd: what
/// was typed, without the blanks around it. `None` for nothing, for control
/// characters and for more than any name service accepts. Deliberately no
/// further rules: LDAP and AD names (`user@realm`, `DOMAIN\user`) are not
/// POSIX account names, and whether a name exists is for PAM to say.
pub fn typed_user_name(raw: &str) -> Option<String> {
    let name = raw.trim();
    (!name.is_empty() && name.chars().count() <= 255 && !name.chars().any(char::is_control))
        .then(|| name.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthOutcome {
    Started,
    /// PAM rejected the login. `pam_message` is the last text a PAM module sent
    /// (e.g. pam_faillock's lock notice or pam_fprintd's "Failed to match fingerprint").
    Denied {
        reason: Denial,
        pam_message: Option<String>,
        /// The password was right; the account itself may not log in.
        authenticated: bool,
    },
    /// [`LoginCancel::request`] came first.
    Cancelled,
    /// Anything else: greetd unreachable, session could not be started, …
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthProgress {
    Info(String),
    Done(AuthOutcome),
}

/// Lets the UI give up a login attempt while the attempt waits for greetd, which itself
/// may be waiting half a minute for a finger.
#[derive(Debug, Clone, Default)]
pub struct LoginCancel(Arc<Mutex<LoginCancelState>>);

#[derive(Debug, Default)]
struct LoginCancelState {
    requested: bool,
    /// The session is being started: greetd ends the greeter for it, no way back.
    starting: bool,
    stream: Option<UnixStream>,
}

impl LoginCancel {
    fn lock(&self) -> MutexGuard<'_, LoginCancelState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `false`: too late, the login went through.
    pub fn request(&self) -> bool {
        let mut state = self.lock();
        if state.starting {
            return false;
        }
        state.requested = true;
        // Wakes the attempt up. greetd notices when it next has something to say, and
        // then drops the attempt itself.
        if let Some(stream) = state.stream.take() {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
        true
    }

    fn is_requested(&self) -> bool {
        self.lock().requested
    }

    /// `false` when the cancel came first.
    fn enter_start(&self) -> bool {
        let mut state = self.lock();
        state.starting = !state.requested;
        state.starting
    }
}

/// pam_fprintd's request for a finger, e.g. "Place your finger on the fingerprint reader".
/// PAM only sends texts, and greetd's PAM stack does not translate them.
pub fn asks_for_finger(pam_message: &str) -> bool {
    pam_message.to_ascii_lowercase().contains("finger")
}

/// What greetd says as long as an attempt that was given up is still pending.
fn attempt_still_pending(resp: &GreetdResponse) -> bool {
    matches!(resp, GreetdResponse::Error { error_type: ErrorType::Error, description }
        if description.contains("already being configured"))
}

/// Checks whether the given user has enrolled fingerprints in `fprintd`.
pub fn user_has_enrolled_fingerprints(username: &str) -> bool {
    let Ok(out) = Command::new("fprintd-list")
        .arg(username)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    String::from_utf8_lossy(&out.stdout).lines().any(|line| {
        let t = line.trim();
        t.starts_with("- ") && !t.eq_ignore_ascii_case("- none")
    })
}

/// Performs the full greetd login handshake over `sock_path`:
/// `create_session` -> PAM `post_auth_message_response` loop -> `start_session`.
#[allow(dead_code)]
pub fn authenticate_and_start(
    sock_path: &Path,
    username: &str,
    password: &str,
    session_cmd: &[String],
    session_env: &[String],
) -> AuthOutcome {
    authenticate_and_start_with_info(
        sock_path,
        username,
        password,
        session_cmd,
        session_env,
        &LoginCancel::default(),
        |_| {},
    )
}

/// Variant of `authenticate_and_start` that invokes `on_info` whenever PAM emits an informational
/// prompt (e.g. `pam_fprintd`: "Place your finger on the fingerprint reader").
pub fn authenticate_and_start_with_info<F: FnMut(&str)>(
    sock_path: &Path,
    username: &str,
    password: &str,
    session_cmd: &[String],
    session_env: &[String],
    cancel: &LoginCancel,
    on_info: F,
) -> AuthOutcome {
    let outcome = run_login(
        sock_path,
        username,
        password,
        session_cmd,
        session_env,
        cancel,
        on_info,
    );
    // The second handle would keep the connection open.
    cancel.lock().stream = None;
    // Whatever the attempt stumbled over once the cancel had closed its connection.
    if outcome != AuthOutcome::Started && cancel.is_requested() {
        AuthOutcome::Cancelled
    } else {
        outcome
    }
}

fn run_login<F: FnMut(&str)>(
    sock_path: &Path,
    username: &str,
    password: &str,
    session_cmd: &[String],
    session_env: &[String],
    cancel: &LoginCancel,
    mut on_info: F,
) -> AuthOutcome {
    let mut stream = match UnixStream::connect(sock_path) {
        Ok(s) => s,
        Err(e) => {
            return AuthOutcome::Failed(format!(
                "Cannot connect to greetd socket ({}): {e}",
                sock_path.display()
            ));
        }
    };
    // pam_fprintd waits up to 30 s per attempt for a finger; leave headroom.
    let _ = stream.set_read_timeout(Some(Duration::from_secs(65)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    {
        let mut state = cancel.lock();
        if state.requested {
            return AuthOutcome::Cancelled;
        }
        state.stream = stream.try_clone().ok();
    }

    let create = GreetdRequest::CreateSession {
        username: username.to_string(),
    };
    let first = roundtrip(&mut stream, &create).and_then(|resp| {
        if !attempt_still_pending(&resp) {
            return Ok(resp);
        }
        // An attempt that was given up earlier: clear it away, then this one.
        roundtrip(&mut stream, &GreetdRequest::CancelSession)?;
        roundtrip(&mut stream, &create)
    });
    let mut resp = match first {
        Ok(r) => r,
        Err(e) => return AuthOutcome::Failed(e),
    };

    let mut sent_secret = false;
    let mut last_pam_msg: Option<String> = None;
    // Password prompt + up to 3 fingerprint attempts with info/error messages each.
    for _ in 0..16 {
        match resp {
            GreetdResponse::Success => {
                if !cancel.enter_start() {
                    return AuthOutcome::Cancelled;
                }
                let start_req = GreetdRequest::StartSession {
                    cmd: session_cmd.to_vec(),
                    env: session_env.to_vec(),
                };
                return match roundtrip(&mut stream, &start_req) {
                    Ok(GreetdResponse::Success) => AuthOutcome::Started,
                    Ok(GreetdResponse::Error { description, .. }) => {
                        let _ = roundtrip(&mut stream, &GreetdRequest::CancelSession);
                        AuthOutcome::Failed(if description.is_empty() {
                            "Failed to start session".into()
                        } else {
                            description
                        })
                    }
                    Ok(other) => {
                        let _ = roundtrip(&mut stream, &GreetdRequest::CancelSession);
                        AuthOutcome::Failed(format!("Unexpected start_session reply: {other:?}"))
                    }
                    Err(e) => AuthOutcome::Failed(e),
                };
            }
            GreetdResponse::AuthMessage {
                auth_message_type,
                auth_message,
            } => {
                let answer = match auth_message_type {
                    AuthMessageType::Secret => {
                        if sent_secret {
                            let _ = roundtrip(&mut stream, &GreetdRequest::CancelSession);
                            return AuthOutcome::Failed(if auth_message.trim().is_empty() {
                                "Authentication failed".into()
                            } else {
                                auth_message
                            });
                        }
                        sent_secret = true;
                        Some(password.to_string())
                    }
                    AuthMessageType::Visible => {
                        // Never transmit a password in response to a non-secret visible PAM prompt
                        let _ = roundtrip(&mut stream, &GreetdRequest::CancelSession);
                        return AuthOutcome::Failed(if auth_message.trim().is_empty() {
                            "Interactive PAM prompt is not supported".into()
                        } else {
                            auth_message
                        });
                    }
                    AuthMessageType::Info | AuthMessageType::Error => {
                        let trimmed = auth_message.trim();
                        // The PAM stack asks for a finger once the password was wrong. Who
                        // typed one wants to hear that now, not after the reader has given
                        // up; the fingerprint login is the one with an empty password. As
                        // long as the request is not answered greetd can still cancel.
                        if sent_secret && !password.is_empty() && asks_for_finger(trimmed) {
                            let _ = roundtrip(&mut stream, &GreetdRequest::CancelSession);
                            return AuthOutcome::Denied {
                                reason: Denial::WrongPassword,
                                pam_message: last_pam_msg.take(),
                                authenticated: false,
                            };
                        }
                        if !trimmed.is_empty() {
                            last_pam_msg = Some(trimmed.to_string());
                            if auth_message_type == AuthMessageType::Info {
                                on_info(trimmed);
                            }
                        }
                        None
                    }
                };
                let mut post_req = GreetdRequest::PostAuthMessageResponse { response: answer };
                let reply = roundtrip(&mut stream, &post_req);
                if let GreetdRequest::PostAuthMessageResponse {
                    response: Some(ref mut secret_buf),
                } = post_req
                {
                    unsafe {
                        zeroize_bytes(secret_buf.as_bytes_mut());
                    }
                }
                resp = match reply {
                    Ok(r) => r,
                    Err(e) => return AuthOutcome::Failed(e),
                };
            }
            GreetdResponse::Error {
                error_type,
                description,
            } => {
                let _ = roundtrip(&mut stream, &GreetdRequest::CancelSession);
                if error_type == ErrorType::AuthError {
                    return AuthOutcome::Denied {
                        reason: Denial::from_greetd_description(&description),
                        pam_message: last_pam_msg.take(),
                        authenticated: Denial::after_authentication(&description),
                    };
                }
                let msg = if !description.trim().is_empty() {
                    description
                } else if let Some(pam_msg) = last_pam_msg.take() {
                    pam_msg
                } else {
                    "Authentication error".into()
                };
                return AuthOutcome::Failed(msg);
            }
        }
    }

    let _ = roundtrip(&mut stream, &GreetdRequest::CancelSession);
    AuthOutcome::Failed("Too many authentication prompts".into())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserAccount {
    pub username: String,
    pub display_name: String,
    pub uid: u32,
}

pub fn parse_passwd_users(content: &str) -> Vec<UserAccount> {
    let mut users = Vec::new();
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let parts: Vec<&str> = trimmed.split(':').collect();
        if parts.len() < 7 {
            continue;
        }
        let username = parts[0].trim();
        let Ok(uid) = parts[2].trim().parse::<u32>() else {
            continue;
        };
        let gecos = parts[4].split(',').next().unwrap_or("").trim();
        let shell = parts[6].trim();

        if !(1000..60000).contains(&uid) || username == "nobody" || username == "greeter" {
            continue;
        }
        if shell.ends_with("/nologin") || shell.ends_with("/false") || shell.is_empty() {
            continue;
        }
        let display_name = if gecos.is_empty() {
            username.to_string()
        } else {
            gecos.to_string()
        };
        users.push(UserAccount {
            username: username.to_string(),
            display_name,
            uid,
        });
    }
    users.sort_by(|a, b| a.uid.cmp(&b.uid).then_with(|| a.username.cmp(&b.username)));
    users
}

pub fn discover_users() -> Vec<UserAccount> {
    let raw = fs::read_to_string("/etc/passwd").unwrap_or_default();
    let mut users = parse_passwd_users(&raw);

    if let Some(last) = load_last_username() {
        if let Some(pos) = users.iter().position(|u| u.username == last) {
            let entry = users.remove(pos);
            users.insert(0, entry);
        }
    }
    users
}

fn last_user_cache_path() -> Option<PathBuf> {
    let var_dir = Path::new("/var/lib/vexel-greeter");
    if var_dir.is_dir() {
        return Some(var_dir.join("last-user"));
    }
    if let Ok(home) = std::env::var("HOME") {
        let trimmed = home.trim();
        if !trimmed.is_empty() && trimmed != "/var/empty" {
            return Some(PathBuf::from(trimmed).join(".cache/vexel-greeter/last-user"));
        }
    }
    if let Ok(xdg_runtime) = std::env::var("XDG_RUNTIME_DIR") {
        let trimmed = xdg_runtime.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed).join("vexel-greeter-last-user"));
        }
    }
    None
}

pub fn load_last_username() -> Option<String> {
    let path = last_user_cache_path()?;
    fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn save_last_username(username: &str) {
    let Some(path) = last_user_cache_path() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::write(path, format!("{username}\n"));
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaylandSession {
    pub name: String,
    pub cmd: Vec<String>,
}

fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path)
        .map(|m| m.is_file() && (m.permissions().mode() & 0o111) != 0)
        .unwrap_or(false)
}

fn try_exec_available(program: &str) -> bool {
    let p = Path::new(program);
    if p.is_absolute() || program.contains('/') {
        return is_executable_file(p);
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if is_executable_file(&dir.join(program)) {
                return true;
            }
        }
    }
    false
}

pub fn parse_session_desktop(content: &str) -> Option<WaylandSession> {
    let mut in_entry = false;
    let mut name: Option<String> = None;
    let mut exec: Option<String> = None;
    let mut try_exec: Option<String> = None;
    let mut hidden = false;

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_entry = trimmed == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            match k.trim() {
                "Name" if name.is_none() => name = Some(v.trim().to_string()),
                "Exec" => exec = Some(v.trim().to_string()),
                "TryExec" => try_exec = Some(v.trim().to_string()),
                "Hidden" | "NoDisplay" if v.trim().eq_ignore_ascii_case("true") => {
                    hidden = true;
                }
                _ => {}
            }
        }
    }

    if hidden {
        return None;
    }
    if let Some(te) = try_exec.filter(|s| !s.is_empty()) {
        if !try_exec_available(&te) {
            return None;
        }
    }
    let name = name?;
    let exec_raw = exec?;
    let cmd = split_exec_command(&exec_raw);
    if cmd.is_empty() {
        return None;
    }
    Some(WaylandSession { name, cmd })
}

pub fn split_exec_command(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escape = false;

    for ch in raw.chars() {
        if escape {
            cur.push(ch);
            escape = false;
            continue;
        }
        match ch {
            '\\' if !in_single => escape = true,
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            c if c.is_whitespace() && !in_single && !in_double => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }

    // Strip Freedesktop Exec field codes (%f, %F, %u, %U, etc.) and unescape `%%` -> `%`
    let mut cleaned = Vec::with_capacity(out.len());
    for tok in out {
        if tok == "%%" {
            cleaned.push("%".to_string());
        } else if tok.starts_with('%') && tok.len() == 2 {
            continue;
        } else if tok.contains("%%") {
            cleaned.push(tok.replace("%%", "%"));
        } else {
            cleaned.push(tok);
        }
    }
    cleaned
}

/// `session_cmd` is the command the distribution configured for the VEXEL session
/// (`--session-cmd`, on VEXEL OS a wrapper honouring `vexelOs.greeter.sessionCommand`).
pub fn discover_wayland_sessions(session_cmd: Option<&str>) -> Vec<WaylandSession> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(env_dirs) = std::env::var("VEXEL_SESSIONS_DIRS") {
        for part in env_dirs.split(':') {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                dirs.push(PathBuf::from(trimmed));
            }
        }
    }
    for default_dir in [
        "/run/current-system/sw/share/wayland-sessions",
        "/usr/share/wayland-sessions",
    ] {
        let p = PathBuf::from(default_dir);
        if !dirs.contains(&p) {
            dirs.push(p);
        }
    }
    discover_wayland_sessions_in(&dirs, session_cmd)
}

fn discover_wayland_sessions_in(
    dirs: &[PathBuf],
    session_cmd: Option<&str>,
) -> Vec<WaylandSession> {
    let mut sessions = Vec::new();
    let configured_cmd = session_cmd
        .map(split_exec_command)
        .filter(|parts| !parts.is_empty());

    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("desktop"))
            .collect();
        paths.sort();

        for path in paths {
            if let Ok(content) = fs::read_to_string(&path) {
                if let Some(sess) = parse_session_desktop(&content) {
                    if !sessions
                        .iter()
                        .any(|s: &WaylandSession| s.name == sess.name)
                    {
                        sessions.push(sess);
                    }
                }
            }
        }
    }

    // Ensure VEXEL DE is always first & available. A configured session command wins
    // over the Exec line of the installed vexel.desktop, which always is plain
    // vexel-wm: otherwise the setting only ever applied to auto-login.
    if let Some(pos) = sessions
        .iter()
        .position(|s| s.name.to_ascii_lowercase().contains("vexel"))
    {
        let mut vexel = sessions.remove(pos);
        if let Some(cmd) = configured_cmd {
            vexel.cmd = cmd;
        }
        sessions.insert(0, vexel);
    } else {
        sessions.insert(
            0,
            WaylandSession {
                name: "VEXEL DE".into(),
                cmd: configured_cmd.unwrap_or_else(|| vec!["vexel-wm".to_string()]),
            },
        );
    }

    sessions
}

pub fn current_hostname() -> String {
    fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "vexel-os".into())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerAction {
    Suspend,
    Reboot,
    PowerOff,
}

impl PowerAction {
    pub fn execute(self) -> Result<(), String> {
        let arg = match self {
            PowerAction::Suspend => "suspend",
            PowerAction::Reboot => "reboot",
            PowerAction::PowerOff => "poweroff",
        };
        let out = Command::new("systemctl")
            .args(["--no-ask-password", arg])
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("systemctl {arg} failed: {e}"))?;
        if out.status.success() {
            Ok(())
        } else {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            if stderr.is_empty() {
                Err(format!("systemctl {arg} exited with {}", out.status))
            } else {
                Err(format!("systemctl {arg}: {stderr}"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::thread;

    #[test]
    fn greetd_ipc_roundtrip_success_flow() {
        let sock_path =
            std::env::temp_dir().join(format!("vexel-greetd-ok-{}.sock", std::process::id()));
        let _ = fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).unwrap();

        let server = thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let req1: GreetdRequest = read_frame(&mut conn).unwrap();
            assert_eq!(
                req1,
                GreetdRequest::CreateSession {
                    username: "alice".into()
                }
            );
            write_frame(
                &mut conn,
                &GreetdResponse::AuthMessage {
                    auth_message_type: AuthMessageType::Secret,
                    auth_message: "Password:".into(),
                },
            )
            .unwrap();

            let req2: GreetdRequest = read_frame(&mut conn).unwrap();
            assert_eq!(
                req2,
                GreetdRequest::PostAuthMessageResponse {
                    response: Some("s3cr3t".into())
                }
            );
            write_frame(&mut conn, &GreetdResponse::Success).unwrap();

            let req3: GreetdRequest = read_frame(&mut conn).unwrap();
            assert_eq!(
                req3,
                GreetdRequest::StartSession {
                    cmd: vec!["vexel-wm".into()],
                    env: vec!["XDG_SESSION_TYPE=wayland".into()],
                }
            );
            write_frame(&mut conn, &GreetdResponse::Success).unwrap();
        });

        let outcome = authenticate_and_start(
            &sock_path,
            "alice",
            "s3cr3t",
            &["vexel-wm".into()],
            &["XDG_SESSION_TYPE=wayland".into()],
        );
        server.join().unwrap();
        let _ = fs::remove_file(&sock_path);

        assert_eq!(outcome, AuthOutcome::Started);
    }

    #[test]
    fn greetd_ipc_handles_auth_error_and_cancels() {
        let sock_path =
            std::env::temp_dir().join(format!("vexel-greetd-fail-{}.sock", std::process::id()));
        let _ = fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).unwrap();

        let server = thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let _: GreetdRequest = read_frame(&mut conn).unwrap();
            write_frame(
                &mut conn,
                &GreetdResponse::AuthMessage {
                    auth_message_type: AuthMessageType::Secret,
                    auth_message: "Password:".into(),
                },
            )
            .unwrap();

            let _: GreetdRequest = read_frame(&mut conn).unwrap();
            write_frame(
                &mut conn,
                &GreetdResponse::Error {
                    error_type: ErrorType::AuthError,
                    // What greetd really sends for a wrong password.
                    description: "pam_authenticate: AUTH_ERR".into(),
                },
            )
            .unwrap();

            let cancel: GreetdRequest = read_frame(&mut conn).unwrap();
            assert_eq!(cancel, GreetdRequest::CancelSession);
            write_frame(&mut conn, &GreetdResponse::Success).unwrap();
        });

        let outcome =
            authenticate_and_start(&sock_path, "alice", "wrong", &["vexel-wm".into()], &[]);
        server.join().unwrap();
        let _ = fs::remove_file(&sock_path);

        // The raw "pam_authenticate: AUTH_ERR" never reaches the screen.
        assert_eq!(
            outcome,
            AuthOutcome::Denied {
                reason: Denial::WrongPassword,
                pam_message: None,
                authenticated: false,
            }
        );
    }

    /// Plays greetd for one login attempt: asks for the password, then turns the
    /// login down with `description`.
    fn denied_login(tag: &str, username: &str, description: &'static str) -> AuthOutcome {
        let sock_path =
            std::env::temp_dir().join(format!("vexel-greetd-{tag}-{}.sock", std::process::id()));
        let _ = fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).unwrap();
        let expected = username.to_string();
        let server = thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let create: GreetdRequest = read_frame(&mut conn).unwrap();
            assert_eq!(create, GreetdRequest::CreateSession { username: expected });
            write_frame(
                &mut conn,
                &GreetdResponse::AuthMessage {
                    auth_message_type: AuthMessageType::Secret,
                    auth_message: "Password:".into(),
                },
            )
            .unwrap();
            let _: GreetdRequest = read_frame(&mut conn).unwrap();
            write_frame(
                &mut conn,
                &GreetdResponse::Error {
                    error_type: ErrorType::AuthError,
                    description: description.into(),
                },
            )
            .unwrap();
            let cancel: GreetdRequest = read_frame(&mut conn).unwrap();
            assert_eq!(cancel, GreetdRequest::CancelSession);
            write_frame(&mut conn, &GreetdResponse::Success).unwrap();
        });
        let outcome = authenticate_and_start(&sock_path, username, "pw", &["vexel-wm".into()], &[]);
        server.join().unwrap();
        let _ = fs::remove_file(&sock_path);
        outcome
    }

    #[test]
    fn unknown_user_and_wrong_password_end_the_same_way() {
        // pam_unix asks for the password of an account that does not exist as
        // well; greetd then reports USER_UNKNOWN (or AUTH_ERR, depending on the
        // stack). Both must come out exactly like a wrong password.
        let wrong_password =
            denied_login("typed-wrong", "svc-backup", "pam_authenticate: AUTH_ERR");
        let unknown_user = denied_login(
            "typed-unknown",
            "no-such-user",
            "pam_authenticate: USER_UNKNOWN",
        );
        assert_eq!(unknown_user, wrong_password);
        assert_eq!(
            unknown_user,
            AuthOutcome::Denied {
                reason: Denial::WrongPassword,
                pam_message: None,
                authenticated: false,
            }
        );
        // A name with a realm is passed on as typed.
        assert_eq!(
            denied_login(
                "typed-realm",
                "anna@example.org",
                "pam_authenticate: AUTH_ERR"
            ),
            wrong_password
        );
        // Turned down after the password was accepted: that may be said.
        assert_eq!(
            denied_login("typed-expired", "svc-backup", "pam_acct_mgmt: ACCT_EXPIRED"),
            AuthOutcome::Denied {
                reason: Denial::AccountExpired,
                pam_message: None,
                authenticated: true,
            }
        );
    }

    /// Starts a fake greetd that runs `script` on every connection it accepts, in turn.
    fn fake_greetd(
        tag: &str,
        scripts: Vec<Box<dyn FnOnce(UnixStream) + Send>>,
    ) -> (PathBuf, thread::JoinHandle<()>) {
        let sock_path =
            std::env::temp_dir().join(format!("vexel-greetd-{tag}-{}.sock", std::process::id()));
        let _ = fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).unwrap();
        let server = thread::spawn(move || {
            for script in scripts {
                script(listener.accept().unwrap().0);
            }
        });
        (sock_path, server)
    }

    fn message(auth_message_type: AuthMessageType, text: &str) -> GreetdResponse {
        GreetdResponse::AuthMessage {
            auth_message_type,
            auth_message: text.into(),
        }
    }

    const FINGER: &str = "Place your finger on the fingerprint reader";

    #[test]
    fn a_wrong_password_is_reported_without_waiting_for_a_finger() {
        let (sock_path, server) = fake_greetd(
            "finger-pw",
            vec![Box::new(|mut conn| {
                let _: GreetdRequest = read_frame(&mut conn).unwrap();
                write_frame(&mut conn, &message(AuthMessageType::Secret, "Password: ")).unwrap();
                let _: GreetdRequest = read_frame(&mut conn).unwrap();
                write_frame(&mut conn, &message(AuthMessageType::Info, FINGER)).unwrap();
                // Not an answer: that would start the reader and block greetd.
                let req: GreetdRequest = read_frame(&mut conn).unwrap();
                assert_eq!(req, GreetdRequest::CancelSession);
                write_frame(&mut conn, &GreetdResponse::Success).unwrap();
            })],
        );
        let outcome = authenticate_and_start(&sock_path, "alice", "wrong", &["wm".into()], &[]);
        server.join().unwrap();
        let _ = fs::remove_file(&sock_path);
        assert_eq!(
            outcome,
            AuthOutcome::Denied {
                reason: Denial::WrongPassword,
                pam_message: None,
                authenticated: false,
            }
        );
    }

    #[test]
    fn other_notices_and_the_fingerprint_login_go_on() {
        // An empty password means the finger; a notice after an accepted password (it
        // expires soon) must not end the login either.
        for (tag, password, notice) in [
            ("finger-empty", "", FINGER),
            (
                "expiry",
                "right",
                "Warning: your password will expire in 5 days.",
            ),
        ] {
            let (sock_path, server) = fake_greetd(
                tag,
                vec![Box::new(move |mut conn| {
                    let _: GreetdRequest = read_frame(&mut conn).unwrap();
                    write_frame(&mut conn, &message(AuthMessageType::Secret, "Password: "))
                        .unwrap();
                    let _: GreetdRequest = read_frame(&mut conn).unwrap();
                    write_frame(&mut conn, &message(AuthMessageType::Info, notice)).unwrap();
                    let req: GreetdRequest = read_frame(&mut conn).unwrap();
                    assert_eq!(
                        req,
                        GreetdRequest::PostAuthMessageResponse { response: None }
                    );
                    write_frame(&mut conn, &GreetdResponse::Success).unwrap();
                    let req: GreetdRequest = read_frame(&mut conn).unwrap();
                    assert!(matches!(req, GreetdRequest::StartSession { .. }));
                    write_frame(&mut conn, &GreetdResponse::Success).unwrap();
                })],
            );
            let outcome =
                authenticate_and_start(&sock_path, "alice", password, &["wm".into()], &[]);
            server.join().unwrap();
            let _ = fs::remove_file(&sock_path);
            assert_eq!(outcome, AuthOutcome::Started, "{tag}");
        }
    }

    #[test]
    fn a_login_waiting_for_a_finger_can_be_given_up() {
        let (sock_path, server) = fake_greetd(
            "finger-cancel",
            vec![
                Box::new(|mut conn| {
                    let _: GreetdRequest = read_frame(&mut conn).unwrap();
                    write_frame(&mut conn, &message(AuthMessageType::Info, FINGER)).unwrap();
                    // (The cancel can come before the answer has gone out.)
                    let _ = read_frame::<_, GreetdRequest>(&mut conn);
                    // greetd waits for the reader now and reads nothing; only the end of
                    // the connection arrives.
                    assert!(read_frame::<_, GreetdRequest>(&mut conn).is_err());
                }),
                Box::new(|mut conn| {
                    // The next login finds the old attempt still there.
                    let create: GreetdRequest = read_frame(&mut conn).unwrap();
                    write_frame(
                        &mut conn,
                        &GreetdResponse::Error {
                            error_type: ErrorType::Error,
                            description: "a session is already being configured".into(),
                        },
                    )
                    .unwrap();
                    let req: GreetdRequest = read_frame(&mut conn).unwrap();
                    assert_eq!(req, GreetdRequest::CancelSession);
                    write_frame(&mut conn, &GreetdResponse::Success).unwrap();
                    let again: GreetdRequest = read_frame(&mut conn).unwrap();
                    assert_eq!(again, create);
                    write_frame(&mut conn, &GreetdResponse::Success).unwrap();
                    let _: GreetdRequest = read_frame(&mut conn).unwrap();
                    write_frame(&mut conn, &GreetdResponse::Success).unwrap();
                }),
            ],
        );

        let cancel = LoginCancel::default();
        let (asked_tx, asked_rx) = std::sync::mpsc::channel();
        let attempt = {
            let (cancel, sock_path) = (cancel.clone(), sock_path.clone());
            thread::spawn(move || {
                authenticate_and_start_with_info(
                    &sock_path,
                    "alice",
                    "",
                    &["wm".into()],
                    &[],
                    &cancel,
                    move |_| asked_tx.send(()).unwrap(),
                )
            })
        };
        asked_rx.recv().unwrap();
        let start = std::time::Instant::now();
        assert!(cancel.request());
        assert_eq!(attempt.join().unwrap(), AuthOutcome::Cancelled);
        assert!(start.elapsed() < Duration::from_secs(2));

        let outcome = authenticate_and_start(&sock_path, "alice", "pw", &["wm".into()], &[]);
        assert_eq!(outcome, AuthOutcome::Started);
        server.join().unwrap();
        let _ = fs::remove_file(&sock_path);
    }

    #[test]
    fn a_login_that_went_through_cannot_be_given_up() {
        let cancel = LoginCancel::default();
        assert!(cancel.enter_start());
        assert!(!cancel.request());
        assert!(!cancel.is_requested());
        let cancel = LoginCancel::default();
        assert!(cancel.request());
        assert!(!cancel.enter_start());
    }

    #[test]
    fn typed_user_names_are_trimmed_and_otherwise_left_alone() {
        assert_eq!(typed_user_name("  root "), Some("root".into()));
        assert_eq!(
            typed_user_name("anna@example.org"),
            Some("anna@example.org".into())
        );
        assert_eq!(typed_user_name("CORP\\anna"), Some("CORP\\anna".into()));
        assert_eq!(typed_user_name(""), None);
        assert_eq!(typed_user_name("   "), None);
        assert_eq!(typed_user_name("an\na"), None);
        assert_eq!(typed_user_name(&"x".repeat(256)), None);
        assert_eq!(
            typed_user_name(&"x".repeat(255)).map(|n| n.len()),
            Some(255)
        );
    }

    #[test]
    fn auth_error_keeps_the_text_a_pam_module_sent() {
        let sock_path =
            std::env::temp_dir().join(format!("vexel-greetd-locked-{}.sock", std::process::id()));
        let _ = fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).unwrap();

        let server = thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let _: GreetdRequest = read_frame(&mut conn).unwrap();
            write_frame(
                &mut conn,
                &GreetdResponse::AuthMessage {
                    auth_message_type: AuthMessageType::Info,
                    auth_message: "The account is locked due to 3 failed logins.".into(),
                },
            )
            .unwrap();
            let ack: GreetdRequest = read_frame(&mut conn).unwrap();
            assert_eq!(
                ack,
                GreetdRequest::PostAuthMessageResponse { response: None }
            );
            write_frame(
                &mut conn,
                &GreetdResponse::Error {
                    error_type: ErrorType::AuthError,
                    description: "pam_authenticate: MAXTRIES".into(),
                },
            )
            .unwrap();
            let _: GreetdRequest = read_frame(&mut conn).unwrap();
            write_frame(&mut conn, &GreetdResponse::Success).unwrap();
        });

        let outcome = authenticate_and_start(&sock_path, "alice", "pw", &["vexel-wm".into()], &[]);
        server.join().unwrap();
        let _ = fs::remove_file(&sock_path);

        assert_eq!(
            outcome,
            AuthOutcome::Denied {
                reason: Denial::TooManyTries,
                pam_message: Some("The account is locked due to 3 failed logins.".into()),
                authenticated: false,
            }
        );
        assert_eq!(
            Denial::from_greetd_description("pam_acct_mgmt: ACCT_EXPIRED"),
            Denial::AccountExpired
        );
        assert_eq!(
            Denial::from_greetd_description("pam_acct_mgmt: PERM_DENIED"),
            Denial::NotPermitted
        );
    }

    #[test]
    fn configured_session_command_replaces_the_desktop_entry_exec() {
        let dir =
            std::env::temp_dir().join(format!("vexel-greeter-sessions-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("vexel.desktop"),
            "[Desktop Entry]\nName=VEXEL DE\nExec=/nix/store/abc-vexel-de/bin/vexel-wm\n",
        )
        .unwrap();
        fs::write(
            dir.join("other.desktop"),
            "[Desktop Entry]\nName=Other\nExec=/bin/other-wm --flag\n",
        )
        .unwrap();
        let dirs = vec![dir.clone()];

        // The distribution's wrapper is what starts the VEXEL session…
        let with_cmd =
            discover_wayland_sessions_in(&dirs, Some("/nix/store/xyz-vexel-user-session"));
        assert_eq!(with_cmd[0].name, "VEXEL DE");
        assert_eq!(with_cmd[0].cmd, vec!["/nix/store/xyz-vexel-user-session"]);
        // …other sessions keep their own command.
        assert_eq!(with_cmd[1].cmd, vec!["/bin/other-wm", "--flag"]);
        assert_eq!(with_cmd.len(), 2);

        // Without one, the desktop entry (or plain vexel-wm) is used.
        let plain = discover_wayland_sessions_in(&dirs, None);
        assert_eq!(plain[0].cmd, vec!["/nix/store/abc-vexel-de/bin/vexel-wm"]);
        let none = discover_wayland_sessions_in(&[], None);
        assert_eq!(none[0].cmd, vec!["vexel-wm"]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn passwd_parser_filters_system_and_greeter_accounts() {
        let sample = "\
root:x:0:0:root:/root:/bin/bash
greeter:x:997:997:greetd greeter:/var/empty:/sbin/nologin
nobody:x:65534:65534:Nobody:/var/empty:/sbin/nologin
ml:x:1000:100:ML User,Room 1:/home/ml:/run/current-system/sw/bin/fish
bob:x:1001:100::/home/bob:/bin/bash
svc:x:1002:100:Disabled:/home/svc:/usr/sbin/nologin
";
        let users = parse_passwd_users(sample);
        assert_eq!(users.len(), 2);
        assert_eq!(users[0].username, "ml");
        assert_eq!(users[0].display_name, "ML User");
        assert_eq!(users[1].username, "bob");
        assert_eq!(users[1].display_name, "bob");
    }

    #[test]
    fn session_desktop_parser_extracts_name_and_exec() {
        let desktop = "\
[Desktop Entry]
Name=VEXEL DE
Comment=Lightweight Wayland DE
Exec=/nix/store/abc-vexel-de/bin/vexel-wm --theme slate-carbon %u
Type=Application
";
        let sess = parse_session_desktop(desktop).unwrap();
        assert_eq!(sess.name, "VEXEL DE");
        assert_eq!(
            sess.cmd,
            vec![
                "/nix/store/abc-vexel-de/bin/vexel-wm",
                "--theme",
                "slate-carbon"
            ]
        );
    }

    #[test]
    fn split_exec_unescapes_double_percent_and_try_exec_filters_missing() {
        assert_eq!(
            split_exec_command("my-wm --fmt 100%% %% %F"),
            vec!["my-wm", "--fmt", "100%", "%"]
        );
        let missing = "\
[Desktop Entry]
Name=Missing
TryExec=/nonexistent/vexel-missing-bin-xyz
Exec=/nonexistent/vexel-missing-bin-xyz
";
        assert!(parse_session_desktop(missing).is_none());
    }

    #[test]
    fn greetd_does_not_send_password_to_visible_prompt() {
        let sock_path =
            std::env::temp_dir().join(format!("vexel-greetd-visible-{}.sock", std::process::id()));
        let _ = fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).unwrap();

        let server = thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let _: GreetdRequest = read_frame(&mut conn).unwrap();
            write_frame(
                &mut conn,
                &GreetdResponse::AuthMessage {
                    auth_message_type: AuthMessageType::Visible,
                    auth_message: "OTP code:".into(),
                },
            )
            .unwrap();
            let cancel: GreetdRequest = read_frame(&mut conn).unwrap();
            assert_eq!(cancel, GreetdRequest::CancelSession);
            write_frame(&mut conn, &GreetdResponse::Success).unwrap();
        });

        let outcome =
            authenticate_and_start(&sock_path, "alice", "top-secret", &["vexel-wm".into()], &[]);
        server.join().unwrap();
        let _ = fs::remove_file(&sock_path);
        assert_eq!(outcome, AuthOutcome::Failed("OTP code:".into()));
    }
}
