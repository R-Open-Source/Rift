use std::sync::Arc;

use rift_core::{
    ConnectionConfig, ConnectionProfile, ProtocolError, ProtocolKind, RemoteFs, ShellSession,
    TerminalSize,
};
/// A desktop runtime can register its own PTY implementation.
pub trait ShellProvider: Send + Sync {
    fn provider_name(&self) -> &'static str;
    fn supports_protocol(&self, kind: ProtocolKind) -> bool;
    fn open_shell(
        &self,
        profile: &ConnectionProfile,
        size: TerminalSize,
        wake: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<Box<dyn ShellSession>, ProtocolError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendStatus {
    BuiltInReady,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolDescriptor {
    pub kind: ProtocolKind,
    pub status: BackendStatus,
}

pub fn describe_protocol(kind: ProtocolKind) -> ProtocolDescriptor {
    let status = BackendStatus::BuiltInReady;
    ProtocolDescriptor { kind, status }
}

#[derive(Default)]
pub struct ProtocolRegistry {
    shell_providers: Vec<Arc<dyn ShellProvider>>,
}

impl ProtocolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_shell_provider(&mut self, provider: Arc<dyn ShellProvider>) {
        self.shell_providers.push(provider);
    }

    /// Opens an interactive shell session via a registered [`ShellProvider`].
    pub fn open_shell_session(
        &self,
        profile: &ConnectionProfile,
        size: TerminalSize,
        wake: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<Box<dyn ShellSession>, ProtocolError> {
        profile
            .validate()
            .map_err(|err| ProtocolError::InvalidConfig(err.to_string()))?;

        let kind = profile.kind();
        if !kind.supports_shell() {
            return Err(ProtocolError::InvalidConfig(format!(
                "{kind} 不支持交互式 Shell 会话"
            )));
        }

        for provider in &self.shell_providers {
            if provider.supports_protocol(kind) {
                return provider.open_shell(profile, size, wake);
            }
        }

        match &profile.config {
            ConnectionConfig::LocalTerminal(_) => {
                Err(ProtocolError::Other("此平台未注册本地 PTY 终端后端".into()))
            }
            ConnectionConfig::Ssh(config) => {
                let connection = crate::storage::connect_ssh(config.clone(), &Default::default())?;
                let terminal = rift_ssh::Terminal::start(
                    size,
                    wake.unwrap_or_else(|| Arc::new(|| {})),
                    async move { Ok(connection) },
                )
                .map_err(|e| ProtocolError::Io(e.to_string()))?;
                Ok(Box::new(terminal))
            }
            other => Err(ProtocolError::InvalidConfig(format!(
                "{} 不支持交互式 Shell 会话",
                other.kind()
            ))),
        }
    }

    /// Open without saved credentials. A host with a credential vault can
    /// instead pass the per-session login directly to open_storage.
    pub fn open_remote_fs(
        &self,
        profile: &ConnectionProfile,
    ) -> Result<Box<dyn RemoteFs>, ProtocolError> {
        crate::open_storage(profile, &rift_core::SessionAuth::default())
    }
}
