//! Built-in storage clients. The synchronous RemoteFs API is used on
//! background workers. Async protocols share a single I/O runtime across tabs.
mod s3;
mod sftp;
pub(crate) use sftp::connect as connect_ssh;
pub use sftp::open_sftp;
mod smb;

use std::sync::OnceLock;

use rift_core::{ConnectionConfig, ConnectionProfile, ProtocolError, RemoteFs, SessionAuth};
use tokio::runtime::{Builder, Runtime};

fn runtime() -> Result<&'static Runtime, ProtocolError> {
    static RUNTIME: OnceLock<std::io::Result<Runtime>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("rift-storage")
                .enable_all()
                .build()
        })
        .as_ref()
        .map_err(|e| ProtocolError::Io(format!("启动文件服务失败，{e}")))
}

/// Open a new file connection. Existing SSH logins use open_sftp.
pub fn open_storage(
    profile: &ConnectionProfile,
    auth: &SessionAuth,
) -> Result<Box<dyn RemoteFs>, ProtocolError> {
    profile
        .validate()
        .map_err(|e| ProtocolError::InvalidConfig(e.to_string()))?;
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
