use std::path::PathBuf;

use thiserror::Error;

use crate::ProtocolKind;

/// Domain errors for profile management, custom terminal configuration, validation, URI parsing,
/// and persistence.
#[derive(Debug, Error)]
pub enum CoreError {
    #[error("配置校验失败：{0}")]
    Validation(String),

    #[error("连接标识重复：{0}")]
    DuplicateId(String),

    #[error("未找到连接：{0}")]
    ProfileNotFound(String),

    #[error("未找到终端配置：{0}")]
    TerminalNotFound(String),

    #[error("连接地址无效：{0}")]
    InvalidUri(String),

    #[error("读写 {path} 失败：{source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("配置文件解析失败：{0}")]
    TomlDeserialize(#[from] toml::de::Error),

    #[error("配置文件序列化失败：{0}")]
    TomlSerialize(#[from] toml::ser::Error),
}

/// Errors produced by terminal sessions, filesystem backends and protocol connectors.
#[derive(Debug, Error)]
pub enum ProtocolError {
    #[error("请核对首次连接的 SSH 主机指纹 {0}")]
    UntrustedHost(String),

    #[error("{0}")]
    AuthRequired(String),

    #[error("协议配置无效：{0}")]
    InvalidConfig(String),

    #[error("尚未实现 {protocol} 连接“{endpoint}”（计划使用 {planned_backend}）")]
    NotYetImplemented {
        protocol: ProtocolKind,
        endpoint: String,
        planned_backend: &'static str,
    },

    #[error("读写失败：{0}")]
    Io(String),

    #[error("连接超时：{0}")]
    Timeout(String),

    #[error("未找到路径或资源：{0}")]
    NotFound(String),

    #[error("权限不足：{0}")]
    PermissionDenied(String),

    #[error("{0}")]
    Other(String),
}
