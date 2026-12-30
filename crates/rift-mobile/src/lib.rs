//! A single SSH login and terminal emulator for Kotlin and Swift.
//! The platform supplies credentials and owns its protected application directory.
//! No PTY, external executable, relay, or desktop service is required.
#[cfg(feature = "online")]
mod account;
mod render;

#[uniffi::export]
pub fn online_edition() -> bool {
    cfg!(feature = "online")
}

use rift_core::{ConnectionConfig, ShellSession, SshConfig, TerminalSize};
use rift_ssh::{Challenge, Connection, Interaction, KnownHosts, Login, SecretKind, Terminal};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use tokio::sync::oneshot;
use zeroize::Zeroizing;

uniffi::setup_scaffolding!();

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum MobileError {
    #[error("{detail}")]
    Failed { detail: String },
}
fn fail(e: impl ToString) -> MobileError {
    MobileError::Failed {
        detail: e.to_string(),
    }
}

#[derive(uniffi::Record)]
pub struct SshTarget {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    /// The picker reads only the selected file. No path is interpreted by SSH.
    pub private_key: String,
    pub passphrase: String,
    pub certificate: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Phase {
    Connecting,
    ConfirmHost,
    Password,
    KeyPassphrase,
    Interactive,
    Connected,
    Disconnected,
}

#[derive(uniffi::Record)]
pub struct TextSpan {
    pub row: u16,
    pub col: u16,
    pub width: u16,
    pub text: String,
    pub ink: i32,
    pub paper: i32,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
}

#[derive(uniffi::Record)]
pub struct TerminalFrame {
    pub revision: u64,
    pub phase: Phase,
    pub prompt_id: u64,
    pub message: String,
    pub fingerprint: String,
    pub spans: Vec<TextSpan>,
    pub cols: u16,
    pub rows: u16,
    pub cursor_col: u16,
    pub cursor_row: u16,
    pub cursor_visible: bool,
    pub scrolled: bool,
}

struct Request {
    id: u64,
    phase: Phase,
    message: String,
    fingerprint: String,
    sender: oneshot::Sender<Zeroizing<String>>,
}
struct Events {
    revision: u64,
    request: Option<Request>,
}
struct Signal {
    state: Mutex<Events>,
    wake: Condvar,
}
impl Signal {
    fn changed(&self) {
        self.state.lock().unwrap().revision += 1;
        self.wake.notify_all();
    }
}
struct MobileAuth {
    signal: std::sync::Weak<Signal>,
    password: Mutex<Zeroizing<String>>,
    passphrase: Mutex<Zeroizing<String>>,
    key: Option<Arc<Zeroizing<String>>>,
    certificate: String,
}
#[async_trait::async_trait]
impl Interaction for MobileAuth {
    fn private_key(&self) -> Option<Arc<Zeroizing<String>>> {
        self.key.clone()
    }
    fn user_certificate(&self) -> Option<&str> {
        (!self.certificate.is_empty()).then_some(&self.certificate)
    }
    async fn answer(&self, challenge: Challenge) -> rift_ssh::Result<Zeroizing<String>> {
        let (phase, message, fingerprint) = match challenge {
            Challenge::HostKey {
                address,
                algorithm,
                fingerprint,
            } => (
                Phase::ConfirmHost,
                format!("{address} · {algorithm}"),
                fingerprint,
            ),
            Challenge::Secret { kind, retry, .. } => {
                let (phase, slot, label) = match kind {
                    SecretKind::Password => (
                        Phase::Password,
                        &self.password,
                        if retry {
                            "登录失败，请重新输入密码"
                        } else {
                            "请输入登录密码"
                        },
                    ),
                    SecretKind::KeyPassphrase => (
                        Phase::KeyPassphrase,
                        &self.passphrase,
                        if retry {
                            "私钥口令不正确，请重试"
                        } else {
                            "请输入私钥口令"
                        },
                    ),
                };
                if !retry {
                    let secret = std::mem::take(&mut *slot.lock().unwrap());
                    if !secret.is_empty() {
                        return Ok(secret);
                    }
                }
                (phase, label.to_string(), String::new())
            }
            Challenge::Interactive(text) => (
                Phase::Interactive,
                format!("服务器验证 · {text}"),
                String::new(),
            ),
        };
        let (sender, rx) = oneshot::channel();
        {
            let signal = self.signal.upgrade().ok_or(rift_ssh::Error::Closed)?;
            let mut events = signal.state.lock().unwrap();
            events.revision += 1;
            events.request = Some(Request {
                id: events.revision,
                phase,
                message,
                fingerprint,
                sender,
            });
            signal.wake.notify_all();
        }
        rx.await.map_err(|_| rift_ssh::Error::Cancelled)
    }
}

#[derive(uniffi::Object)]
pub struct MobileTerminal {
    terminal: Terminal,
    signal: Arc<Signal>,
}

#[uniffi::export]
impl MobileTerminal {
    #[uniffi::constructor]
    pub fn new(
        target: SshTarget,
        private_directory: String,
        cols: u16,
        rows: u16,
    ) -> Result<Arc<Self>, MobileError> {
        let config = SshConfig {
            host: target.host.trim().into(),
            port: target.port,
            username: target.user.trim().into(),
            ..Default::default()
        };
        ConnectionConfig::Ssh(config.clone())
            .validate()
            .map_err(fail)?;
        let directory = std::path::PathBuf::from(private_directory);
        if !directory.is_absolute() {
            return Err(fail("需要应用专用的主机密钥目录"));
        }
        let key = Zeroizing::new(target.private_key);
        if key.len() > 1024 * 1024 {
            return Err(fail("请选择小于 1 MB 的 SSH 私钥"));
        }
        let signal = Arc::new(Signal {
            state: Mutex::new(Events {
                revision: 1,
                request: None,
            }),
            wake: Condvar::new(),
        });
        let login = Login {
            config,
            known_hosts: KnownHosts::new(directory.join("known_hosts")),
            use_system_identities: false,
            interaction: Arc::new(MobileAuth {
                signal: Arc::downgrade(&signal),
                password: Mutex::new(Zeroizing::new(target.password)),
                passphrase: Mutex::new(Zeroizing::new(target.passphrase)),
                key: (!key.trim().is_empty()).then(|| Arc::new(key)),
                certificate: target.certificate,
            }),
        };
        let notify = signal.clone();
        let terminal = Terminal::start(
            TerminalSize::clamped(cols, rows),
            Arc::new(move || notify.changed()),
            Connection::connect(login, None),
        )
        .map_err(fail)?;
        Ok(Arc::new(Self { terminal, signal }))
    }

    /// Called on a native worker. Idle sessions sleep until output, authentication
    /// or a resize. Only the latest state crosses the FFI when output is fast.
    pub fn next_frame(&self, after: u64, wait_ms: u32) -> Option<TerminalFrame> {
        let (revision, request) = {
            let (events, _) = self
                .signal
                .wake
                .wait_timeout_while(
                    self.signal.state.lock().unwrap(),
                    Duration::from_millis(u64::from(wait_ms.min(5000))),
                    |s| s.revision == after,
                )
                .unwrap();
            if events.revision == after {
                return None;
            }
            (
                events.revision,
                events
                    .request
                    .as_ref()
                    .map(|r| (r.id, r.phase, r.message.clone(), r.fingerprint.clone())),
            )
        };
        let snapshot = self.terminal.snapshot();
        let (prompt_id, phase, message, fingerprint) = if !snapshot.alive {
            (
                0,
                Phase::Disconnected,
                snapshot.exit_status.clone().unwrap_or_default(),
                String::new(),
            )
        } else if let Some(prompt) = request {
            prompt
        } else {
            (
                0,
                if self.terminal.ready() {
                    Phase::Connected
                } else {
                    Phase::Connecting
                },
                String::new(),
                String::new(),
            )
        };
        Some(TerminalFrame {
            revision,
            phase,
            prompt_id,
            message,
            fingerprint,
            spans: render::spans(&snapshot),
            cols: snapshot.cols,
            rows: snapshot.rows,
            cursor_col: snapshot.cursor_col,
            cursor_row: snapshot.cursor_row,
            cursor_visible: phase == Phase::Connected
                && snapshot.cursor_visible
                && snapshot.scrollback_offset == 0,
            scrolled: snapshot.scrollback_offset != 0,
        })
    }
    /// An answer must be for the currently displayed prompt and challenge kind.
    pub fn answer(&self, id: u64, confirm_host: bool, text: String) -> bool {
        let mut state = self.signal.state.lock().unwrap();
        if !state
            .request
            .as_ref()
            .is_some_and(|r| r.id == id && (r.phase == Phase::ConfirmHost) == confirm_host)
        {
            return false;
        }
        let request = state.request.take().unwrap();
        state.revision += 1;
        self.signal.wake.notify_all();
        request
            .sender
            .send(Zeroizing::new(if confirm_host {
                "yes".into()
            } else {
                text
            }))
            .is_ok()
    }
    pub fn write(&self, text: String) -> Result<(), MobileError> {
        self.terminal.write_bytes(text.as_bytes()).map_err(fail)
    }
    pub fn paste(&self, text: String) -> Result<(), MobileError> {
        let text = text
            .replace("\r\n", "\n")
            .replace('\r', "\n")
            .replace(['\x1b', '\0', '\u{9b}'], "");
        let pasted = if self.terminal.snapshot().bracketed_paste {
            format!("\x1b[200~{text}\x1b[201~")
        } else {
            text.replace('\n', "\r")
        };
        self.write(pasted)
    }
    pub fn key(&self, key: String) -> Result<(), MobileError> {
        let s = match key.as_str() {
            "esc" => "\x1b",
            "tab" => "\t",
            "enter" => "\r",
            "backspace" => "\x7f",
            "delete" => "\x1b[3~",
            "interrupt" => "\x03",
            "eof" => "\x04",
            "home" => "\x1b[H",
            "end" => "\x1b[F",
            "up" | "down" | "left" | "right" => {
                let final_byte = match key.as_str() {
                    "up" => 'A',
                    "down" => 'B',
                    "right" => 'C',
                    _ => 'D',
                };
                let prefix = if self.terminal.snapshot().application_cursor {
                    'O'
                } else {
                    '['
                };
                return self.write(format!("\x1b{prefix}{final_byte}"));
            }
            _ => return Err(fail("未知按键")),
        };
        self.write(s.into())
    }
    pub fn resize(&self, cols: u16, rows: u16) {
        let _ = self.terminal.resize(TerminalSize::clamped(cols, rows));
        self.signal.changed();
    }
    pub fn scroll(&self, lines: i32) {
        self.terminal.scroll(lines.clamp(-10_000, 10_000));
    }
    pub fn copy_screen(&self) -> String {
        self.terminal
            .snapshot()
            .lines
            .join("\n")
            .trim_end()
            .to_owned()
    }
    pub fn disconnect(&self) {
        self.signal.state.lock().unwrap().request.take();
        let _ = self.terminal.close();
        self.signal.changed();
    }
}
impl Drop for MobileTerminal {
    fn drop(&mut self) {
        self.disconnect();
    }
}
