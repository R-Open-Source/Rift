//! Desktop credential and UI adapters. The transport is shared with mobile.
//! The SSH client never starts a local executable or writes an askpass script.
use crate::{CredentialVault, LoginKey};
use rift_core::{ConnectionConfig, ConnectionProfile, ForwardRule, ProfileStore, TerminalSize};
use rift_ssh::{
    Challenge, Connection, Error, Interaction, KnownHosts, Login, SecretKind, SessionRef, Terminal,
};
use rift_terminal::WakeCallback;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock, Weak},
};
use tokio::sync::oneshot;
use zeroize::Zeroizing;

pub(crate) mod keys;

pub struct SshPrompt {
    pub message: String,
    pub confirm: bool,
    pub can_save: bool,
    pub gateway: Option<ConnectionProfile>,
    address: Option<String>,
    answer: oneshot::Sender<(Zeroizing<String>, bool)>,
}
impl SshPrompt {
    pub fn host_challenge(&self) -> Option<&str> {
        self.address.as_deref()
    }
    pub fn submit(self, value: String, remember: bool) {
        let secret = Zeroizing::new(if self.confirm { "yes".into() } else { value });
        let _ = self.answer.send((secret, self.can_save && remember));
    }
}

#[derive(Clone, Default)]
pub struct SshOptions {
    /// Tests must never read the user's host records, default keys or agent.
    pub isolated_hosts: Option<PathBuf>,
}
#[derive(Default)]
struct State {
    session: OnceLock<SessionRef>,
    prompt: Mutex<Option<SshPrompt>>,
    warning: Mutex<Option<String>>,
}

#[derive(Clone)]
struct Hop {
    profile: ConnectionProfile,
    saved: bool,
}
#[derive(Clone)]
pub struct SshLink {
    route: Vec<Hop>,
    options: SshOptions,
    state: Arc<State>,
    wake: WakeCallback,
    vault: CredentialVault,
}

impl SshLink {
    pub fn new(
        profile: ConnectionProfile,
        vault: CredentialVault,
        options: SshOptions,
        wake: WakeCallback,
    ) -> Result<Self, String> {
        Self::from_store(
            profile,
            &ProfileStore::new_in_memory(),
            vault,
            options,
            wake,
        )
    }
    pub fn from_store(
        profile: ConnectionProfile,
        store: &ProfileStore,
        vault: CredentialVault,
        options: SshOptions,
        wake: WakeCallback,
    ) -> Result<Self, String> {
        let gateways = store.ssh_gateways(&profile).map_err(|e| e.to_string())?;
        let mut route = Vec::new();
        for profile in gateways.into_iter().chain([profile]) {
            let ConnectionConfig::Ssh(config) = &profile.config else {
                return Err("请选择 SSH 主机".into());
            };
            if let Some(manual) = &config.jump_host {
                for address in manual.trim().split(',') {
                    if !address.contains('@') {
                        return Err("请为跳板机指定用户名，例如 user@host:22".into());
                    }
                    let profile = rift_core::parse_quick_uri(&format!("ssh://{address}"))
                        .map_err(|_| "无法识别跳板机地址")?;
                    route.push(Hop {
                        profile,
                        saved: false,
                    });
                }
            }
            route.push(Hop {
                profile,
                saved: true,
            });
        }
        Ok(Self {
            route,
            options,
            state: Default::default(),
            wake,
            vault,
        })
    }
    pub fn restart(&self, wake: WakeCallback) -> Result<Self, String> {
        Ok(Self {
            state: Default::default(),
            wake,
            ..self.clone()
        })
    }
    async fn login(self) -> rift_ssh::Result<Arc<Connection>> {
        let mut connection = None;
        let hosts = match self.options.isolated_hosts.clone() {
            Some(file) => KnownHosts::new(file),
            None => KnownHosts::desktop()?,
        };
        let count = self.route.len();
        for (index, hop) in self.route.into_iter().enumerate() {
            let ConnectionConfig::Ssh(config) = hop.profile.config.clone() else {
                return Err(Error::Invalid("请选择 SSH 主机".into()));
            };
            let interactive = DesktopAuth {
                state: Arc::downgrade(&self.state),
                vault: self.vault.clone(),
                wake: self.wake.clone(),
                hop,
                proxy: index + 1 < count,
                pending: Default::default(),
            };
            let login = Login {
                config,
                known_hosts: hosts.clone(),
                use_system_identities: self.options.isolated_hosts.is_none(),
                interaction: Arc::new(interactive),
            };
            connection = Some(Connection::connect(login, connection).await?);
        }
        let connection = connection.ok_or(Error::Closed)?;
        self.state
            .session
            .set(connection.reference())
            .map_err(|_| Error::Closed)?;
        Ok(connection)
    }
    pub fn terminal(&self, size: TerminalSize) -> Result<Terminal, String> {
        Terminal::start(size, self.wake.clone(), self.clone().login()).map_err(|e| e.to_string())
    }
    pub fn start_files(&self) -> Result<PendingLogin, String> {
        let link = self.clone();
        let result = Arc::new(OnceLock::new());
        let slot = result.clone();
        let wake = self.wake.clone();
        let task = rift_ssh::runtime()
            .map_err(|e| e.to_string())?
            .spawn(async move {
                let _ = slot.set(link.login().await.map_err(|e| e.to_string()));
                wake();
            });
        Ok(PendingLogin { task, result })
    }
    pub fn session(&self) -> Option<&SessionRef> {
        self.state.session.get().filter(|s| s.is_open())
    }
    pub fn take_prompt(&self) -> Option<SshPrompt> {
        self.state.prompt.lock().ok()?.take()
    }
    pub fn take_warning(&self) -> Option<String> {
        self.state.warning.lock().ok()?.take()
    }
}

/// Keep a file-only transport alive until its SFTP channel takes ownership.
pub struct PendingLogin {
    task: tokio::task::JoinHandle<()>,
    result: Arc<OnceLock<Result<Arc<Connection>, String>>>,
}
impl PendingLogin {
    pub fn error(&self) -> Option<String> {
        self.result.get()?.as_ref().err().cloned()
    }
}
impl Drop for PendingLogin {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct DesktopAuth {
    state: Weak<State>,
    vault: CredentialVault,
    wake: WakeCallback,
    hop: Hop,
    proxy: bool,
    pending: Mutex<HashMap<SecretKind, (LoginKey, Zeroizing<String>)>>,
}
impl DesktopAuth {
    fn warn(&self, text: String) {
        if let Some(state) = self.state.upgrade() {
            *state.warning.lock().unwrap() = Some(text);
            (self.wake)();
        }
    }
}
#[async_trait::async_trait]
impl Interaction for DesktopAuth {
    async fn answer(&self, challenge: Challenge) -> rift_ssh::Result<Zeroizing<String>> {
        let mut key = None;
        let mut address = None;
        let message = match challenge {
            Challenge::HostKey {
                address: host,
                algorithm,
                fingerprint,
            } => {
                address = Some(host);
                format!("{algorithm} {fingerprint}")
            }
            Challenge::Interactive(text) => format!("SSH 交互验证 · {text}"),
            Challenge::Secret {
                kind,
                retry,
                can_save,
            } => {
                self.pending.lock().unwrap().remove(&kind);
                if self.hop.saved && can_save {
                    let id = match kind {
                        SecretKind::KeyPassphrase => LoginKey::ssh_passphrase(&self.hop.profile),
                        SecretKind::Password => LoginKey::ssh_password(&self.hop.profile),
                    };
                    if let Some(id) = id {
                        if !retry {
                            let vault = self.vault.clone();
                            let item = id.clone();
                            match tokio::task::spawn_blocking(move || vault.read_password(&item))
                                .await
                                .map_err(|_| Error::Closed)?
                            {
                                Ok(Some(value)) if !value.is_empty() => return Ok(value),
                                Err(warning) => self.warn(warning),
                                _ => (),
                            }
                        }
                        key = Some((kind, id));
                    }
                }
                match (kind, retry) {
                    (SecretKind::Password, false) => "请输入 SSH 登录密码",
                    (SecretKind::Password, true) => "登录失败，请重新输入 SSH 密码",
                    (SecretKind::KeyPassphrase, false) => "请输入 SSH 私钥口令",
                    (SecretKind::KeyPassphrase, true) => "私钥口令不正确，请重新输入",
                }
                .into()
            }
        };
        let (answer, rx) = oneshot::channel();
        let prompt = SshPrompt {
            message,
            confirm: address.is_some(),
            can_save: key.is_some(),
            gateway: self.proxy.then(|| self.hop.profile.clone()),
            address,
            answer,
        };
        {
            let state = self.state.upgrade().ok_or(Error::Closed)?;
            *state.prompt.lock().unwrap() = Some(prompt);
        }
        (self.wake)();
        let (value, remember) = rx.await.map_err(|_| Error::Cancelled)?;
        if remember && let Some((kind, key)) = key {
            self.pending
                .lock()
                .unwrap()
                .insert(kind, (key, value.clone()));
        }
        Ok(value)
    }
    async fn accepted(&self, kind: SecretKind) {
        let Some((key, secret)) = self.pending.lock().unwrap().remove(&kind) else {
            return;
        };
        let vault = self.vault.clone();
        match tokio::task::spawn_blocking(move || vault.set_password(&key, &secret)).await {
            Ok(Err(e)) => self.warn(e),
            Err(_) => self.warn("凭据保存失败".into()),
            Ok(Ok(())) => {}
        }
    }
}
pub fn change_forward(session: &SessionRef, rule: &ForwardRule, start: bool) -> Result<(), String> {
    let connection = session.upgrade().map_err(|e| e.to_string())?;
    rift_ssh::runtime()
        .map_err(|e| e.to_string())?
        .block_on(connection.change_forward(rule, start))
        .map_err(|e| e.to_string())
}
