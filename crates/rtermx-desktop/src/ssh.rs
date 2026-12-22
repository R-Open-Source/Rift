//! One private OpenSSH master per terminal or standalone SFTP login. Neither the mux socket
//! nor the askpass socket is part of the saved profile or terminal history.
use crate::CredentialVault;
use rtermx_core::{ConnectionProfile, ForwardRule, LocalTerminalConfig, ProfileStore};
mod gateways;
pub(crate) mod keys;
use rtermx_terminal::WakeCallback;
use std::path::{Path, PathBuf};

pub struct SshPrompt {
    pub message: String,
    pub confirm: bool,
    pub can_save: bool,
    pub gateway: Option<ConnectionProfile>,
    answer: std::sync::mpsc::Sender<(String, bool)>,
}
impl SshPrompt {
    pub fn host_challenge(&self) -> Option<&str> {
        let (_, rest) = self.message.split_once("authenticity of host '")?;
        let (label, _) = rest.split_once('\'')?;
        (!label.is_empty() && !label.chars().any(char::is_control)).then_some(label)
    }
    pub fn submit(self, value: String, remember: bool) {
        let _ = self.answer.send((
            if self.confirm { "yes".into() } else { value },
            self.can_save && remember,
        ));
    }
}

#[derive(Clone)]
pub struct SshOptions {
    pub helper: Option<PathBuf>,
    /// An isolated known_hosts file for integration tests. Do not read the
    /// workstation's SSH configuration, keys or authentication agent there.
    pub isolated_hosts: Option<PathBuf>,
}
impl Default for SshOptions {
    fn default() -> Self {
        Self {
            helper: std::env::current_exe()
                .ok()
                .filter(|p| p.file_stem().is_some_and(|s| s == "rtermx")),
            isolated_hosts: None,
        }
    }
}
#[cfg(unix)]
mod unix;
#[cfg(not(unix))]
pub use fallback::{SshLink, change_forward, handle_askpass};
#[cfg(unix)]
pub use unix::{SshLink, change_forward, handle_askpass};

#[cfg(not(unix))]
mod fallback {
    use super::*;
    pub struct SshLink {
        profile: ConnectionProfile,
        hops: Vec<ConnectionProfile>,
        _dir: Option<tempfile::TempDir>,
        route: Vec<String>,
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
            _: CredentialVault,
            _: SshOptions,
            _: WakeCallback,
        ) -> Result<Self, String> {
            let hops = store.ssh_gateways(&profile).map_err(|e| e.to_string())?;
            Self::prepare(profile, hops)
        }
        fn prepare(
            profile: ConnectionProfile,
            hops: Vec<ConnectionProfile>,
        ) -> Result<Self, String> {
            let mut route = vec![];
            let mut dir = None;
            if !hops.is_empty() {
                let tmp = tempfile::tempdir().map_err(|_| "无法准备 SSH 会话")?;
                route = gateways::configure(tmp.path(), &hops, &profile, false)?;
                dir = Some(tmp);
            }
            Ok(Self {
                profile,
                hops,
                _dir: dir,
                route,
            })
        }
        pub fn restart(&self, _: WakeCallback) -> Result<Self, String> {
            Self::prepare(self.profile.clone(), self.hops.clone())
        }
        pub fn command(&self, original: &LocalTerminalConfig) -> LocalTerminalConfig {
            let mut config = original.clone();
            gateways::apply(&mut config, &self.route);
            config
        }
        pub fn socket(&self) -> Option<&Path> {
            None
        }
        pub fn ended(&self) {}
        pub fn take_prompt(&self) -> Option<SshPrompt> {
            None
        }
        pub fn take_warning(&self) -> Option<String> {
            None
        }
    }
    pub fn handle_askpass() -> Option<i32> {
        None
    }
    pub fn change_forward(_: &Path, _: &ForwardRule, _: bool) -> Result<(), String> {
        Err("此平台的 OpenSSH 不支持会话复用".into())
    }
}
