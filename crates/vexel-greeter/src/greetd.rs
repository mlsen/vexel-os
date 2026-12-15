use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{compiler_fence, Ordering};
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthOutcome {
    Started,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthProgress {
    Info(String),
    Done(AuthOutcome),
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
    authenticate_and_start_with_info(sock_path, username, password, session_cmd, session_env, |_| {})
}

/// Variant of `authenticate_and_start` that invokes `on_info` whenever PAM emits an informational
/// prompt (e.g. `pam_fprintd`: "Place your finger on the fingerprint reader").
pub fn authenticate_and_start_with_info<F: FnMut(&str)>(
    sock_path: &Path,
    username: &str,
    password: &str,
    session_cmd: &[String],
    session_env: &[String],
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

    let mut resp = match roundtrip(
        &mut stream,
        &GreetdRequest::CreateSession {
            username: username.to_string(),
        },
    ) {
        Ok(r) => r,
        Err(e) => return AuthOutcome::Failed(e),
    };

    let mut sent_secret = false;
    let mut last_pam_msg: Option<String> = None;
    // Password prompt + up to 3 fingerprint attempts with info/error messages each.
    for _ in 0..16 {
        match resp {
            GreetdResponse::Success => {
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
                let msg = if !description.trim().is_empty() {
                    description
                } else if let Some(pam_msg) = last_pam_msg.take() {
                    pam_msg
                } else if error_type == ErrorType::AuthError {
                    "Incorrect password".into()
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

pub fn discover_wayland_sessions(default_cmd: &str) -> Vec<WaylandSession> {
    let mut sessions = Vec::new();
    let default_parts = split_exec_command(default_cmd);
    let fallback_cmd = if default_parts.is_empty() {
        vec!["vexel-wm".to_string()]
    } else {
        default_parts
    };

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

    for dir in dirs {
        let Ok(entries) = fs::read_dir(&dir) else {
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
                    if !sessions.iter().any(|s: &WaylandSession| s.name == sess.name) {
                        sessions.push(sess);
                    }
                }
            }
        }
    }

    // Ensure VEXEL DE is always first & available
    if let Some(pos) = sessions
        .iter()
        .position(|s| s.name.to_ascii_lowercase().contains("vexel"))
    {
        let vexel = sessions.remove(pos);
        sessions.insert(0, vexel);
    } else {
        sessions.insert(
            0,
            WaylandSession {
                name: "VEXEL DE".into(),
                cmd: fallback_cmd,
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
        let sock_path = std::env::temp_dir().join(format!(
            "vexel-greetd-ok-{}.sock",
            std::process::id()
        ));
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
        let sock_path = std::env::temp_dir().join(format!(
            "vexel-greetd-fail-{}.sock",
            std::process::id()
        ));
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
                    description: "Authentication failure".into(),
                },
            )
            .unwrap();

            let cancel: GreetdRequest = read_frame(&mut conn).unwrap();
            assert_eq!(cancel, GreetdRequest::CancelSession);
            write_frame(&mut conn, &GreetdResponse::Success).unwrap();
        });

        let outcome = authenticate_and_start(
            &sock_path,
            "alice",
            "wrong",
            &["vexel-wm".into()],
            &[],
        );
        server.join().unwrap();
        let _ = fs::remove_file(&sock_path);

        assert_eq!(
            outcome,
            AuthOutcome::Failed("Authentication failure".into())
        );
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
        let sock_path = std::env::temp_dir().join(format!(
            "vexel-greetd-visible-{}.sock",
            std::process::id()
        ));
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

        let outcome = authenticate_and_start(
            &sock_path,
            "alice",
            "top-secret",
            &["vexel-wm".into()],
            &[],
        );
        server.join().unwrap();
        let _ = fs::remove_file(&sock_path);
        assert_eq!(outcome, AuthOutcome::Failed("OTP code:".into()));
    }
}
