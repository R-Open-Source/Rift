//! Built-in storage clients. The synchronous RemoteFs API is used on
//! background workers. Async protocols share a single I/O runtime across tabs.
mod s3;
mod sftp;
#[cfg(unix)]
pub use sftp::PendingSftp;
mod smb;

use std::sync::OnceLock;

use rtermx_core::{
    ConnectionConfig, ConnectionProfile, ProtocolError, ProtocolKind, RemoteFs, SessionAuth,
};
use tokio::runtime::{Builder, Runtime};

fn runtime() -> Result<&'static Runtime, ProtocolError> {
    static RUNTIME: OnceLock<std::io::Result<Runtime>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("rtermx-storage")
                .enable_all()
                .build()
        })
        .as_ref()
        .map_err(|e| ProtocolError::Io(format!("启动文件服务失败，{e}")))
}

/// Only trusted, in-memory session state can supply a master socket.
pub fn open_storage(
    profile: &ConnectionProfile,
    auth: &SessionAuth,
) -> Result<Box<dyn RemoteFs>, ProtocolError> {
    profile
        .validate()
        .map_err(|e| ProtocolError::InvalidConfig(e.to_string()))?;
    if auth.ssh_control.is_some() && (profile.kind() != ProtocolKind::Sftp || !cfg!(unix)) {
        return Err(ProtocolError::PermissionDenied(
            "仅 SFTP 支持复用当前 SSH 会话".into(),
        ));
    }
    match &profile.config {
        ConnectionConfig::Sftp(config) => sftp::open(config.clone(), auth),
        ConnectionConfig::Smb(config) => smb::open(config.clone(), auth),
        ConnectionConfig::S3(config) => s3::open(config.clone(), auth),
        _ => Err(ProtocolError::InvalidConfig(format!(
            "{} 不是远程文件系统协议",
            profile.kind()
        ))),
    }
}
