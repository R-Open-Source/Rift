//! SFTP v3 over an authenticated in-process SSH subsystem.
use super::*;
use russh_sftp::{
    client::{SftpSession, error::Error as SftpError},
    protocol::{FileAttributes, OpenFlags as Flags, SftpString, StatusCode},
};
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    runtime::Runtime,
    time::timeout,
};

pub(super) struct MuxStorage {
    sftp: Arc<SftpSession>,
    connection: Arc<Connection>,
    runtime: &'static Runtime,
    root: String,
    endpoint: Option<CopyEndpoint>,
}
fn parse_error(error: SftpError) -> Error {
    match &error {
        SftpError::Status(s) if s.status_code == StatusCode::NoSuchFile => {
            Error::NotFound(error.to_string())
        }
        SftpError::Status(s) if s.status_code == StatusCode::PermissionDenied => {
            Error::PermissionDenied("没有权限访问此文件".into())
        }
        SftpError::Timeout => Error::Io("SFTP 请求超时".into()),
        _ => io(error),
    }
}
fn text(value: SftpString) -> Result<String> {
    value
        .into_string()
        .map_err(|_| Error::Io("文件名不是有效的 UTF-8".into()))
}
fn metadata(path: String, attrs: FileAttributes) -> FileEntry {
    let kind = if attrs.is_dir() {
        FileKind::Directory
    } else if attrs.is_regular() || attrs.permissions.is_none() {
        FileKind::File
    } else {
        FileKind::Symlink
    };
    FileEntry {
        name: path.rsplit('/').next().unwrap_or(&path).into(),
        path,
        kind,
        size: attrs.size.unwrap_or(0),
        modified_epoch_secs: attrs.mtime.map(u64::from),
        readonly: attrs.permissions.is_some_and(|p| p & 0o222 == 0),
        mode: attrs.permissions,
    }
}

pub(super) fn attach(
    config: &SftpConfig,
    connection: Arc<Connection>,
) -> Result<Box<dyn RemoteFs>> {
    let runtime = rift_ssh::runtime().map_err(io)?;
    let (sftp, root) = runtime.block_on(async {
        let channel = connection
            .sftp()
            .await
            .map_err(|_| io("无法打开 SFTP 通道，请确认服务器已启用 SFTP"))?;
        let sftp = timeout(
            Duration::from_secs(12),
            SftpSession::new(channel.into_stream()),
        )
        .await
        .map_err(|_| io("打开 SFTP 通道超时"))?
        .map_err(parse_error)?;
        sftp.set_timeout(25);
        let root = text(
            sftp.canonicalize(config.remote_path.as_str())
                .await
                .map_err(parse_error)?,
        )?;
        Ok::<_, Error>((sftp, root))
    })?;
    let endpoint = Some(CopyEndpoint::Sftp {
        host: config.host.clone(),
        port: config.port,
        username: config.username.clone(),
        host_key: connection.host_key().to_owned(),
    });
    Ok(Box::new(MuxStorage {
        sftp: Arc::new(sftp),
        connection,
        runtime,
        root,
        endpoint,
    }))
}

impl Drop for MuxStorage {
    fn drop(&mut self) {
        // Drop can happen on the render thread. Do not block it or nest runtimes.
        let sftp = self.sftp.clone();
        let connection = self.connection.clone();
        self.runtime.spawn(async move {
            let _ = timeout(Duration::from_millis(500), sftp.close()).await;
            drop(connection);
        });
    }
}
impl RemoteFs for MuxStorage {
    fn protocol(&self) -> ProtocolKind {
        ProtocolKind::Sftp
    }
    fn root_path(&self) -> String {
        self.root.clone()
    }
    fn copy_endpoint(&self) -> Option<CopyEndpoint> {
        self.endpoint.clone()
    }
    fn list_dir(&self, path: &str) -> Result<Vec<FileEntry>> {
        let entries = self
            .runtime
            .block_on(self.sftp.read_dir(path))
            .map_err(parse_error)?;
        entries
            .map(|e| {
                let name = text(e.file_name())?;
                if name.is_empty() || name.contains(['/', '\0']) {
                    return Err(io("SFTP 返回了无效文件名"));
                }
                Ok(metadata(text(e.path())?, e.metadata()))
            })
            .collect()
    }
    fn stat(&self, path: &str) -> Result<FileEntry> {
        let attrs = self
            .runtime
            .block_on(self.sftp.symlink_metadata(path))
            .map_err(parse_error)?;
        Ok(metadata(path.into(), attrs))
    }
    fn read_bytes(&self, path: &str, len: usize) -> Result<Vec<u8>> {
        self.read_range(path, 0, len)
    }
    fn read_range(&self, path: &str, offset: u64, len: usize) -> Result<Vec<u8>> {
        self.runtime.block_on(async {
            let mut file = self.sftp.open(path).await.map_err(parse_error)?;
            if offset > 0 {
                file.seek(SeekFrom::Start(offset)).await.map_err(io)?;
            }
            let mut data = Vec::with_capacity(len.min(1024 * 1024));
            (&mut file)
                .take(len as u64)
                .read_to_end(&mut data)
                .await
                .map_err(io)?;
            file.close().await.map_err(io)?;
            Ok(data)
        })
    }
    fn write_bytes(&self, path: &str, data: &[u8]) -> Result<()> {
        self.runtime.block_on(async {
            let mut file = self.sftp.create(path).await.map_err(parse_error)?;
            file.write_all(data).await.map_err(io)?;
            file.close().await.map_err(io)
        })
    }
    fn write_chunk(
        &self,
        path: &str,
        _target: &str,
        offset: u64,
        data: &[u8],
        _: u64,
    ) -> Result<()> {
        self.runtime.block_on(async {
            let flags = if offset == 0 {
                Flags::WRITE | Flags::CREATE | Flags::EXCLUDE
            } else {
                Flags::WRITE
            };
            let mut file = self
                .sftp
                .open_with_flags_and_attributes(
                    path,
                    flags,
                    FileAttributes {
                        permissions: Some(0o600),
                        ..Default::default()
                    },
                )
                .await
                .map_err(parse_error)?;
            if offset > 0 {
                if file.metadata().await.map_err(parse_error)?.size != Some(offset) {
                    return Err(io("SFTP 临时文件大小不匹配"));
                }
                file.seek(SeekFrom::Start(offset)).await.map_err(io)?;
            }
            let written = file.write_all(data).await.map_err(io);
            let result = written.and(file.close().await.map_err(io));
            // The path was exclusively created above. A failed first
            // chunk has not yet transferred cleanup to the caller.
            if offset == 0 && result.is_err() {
                self.sftp.remove_file(path).await.map_err(parse_error)?;
            }
            result
        })
    }
    fn mkdir(&self, path: &str) -> Result<()> {
        self.runtime
            .block_on(self.sftp.create_dir(path))
            .map_err(parse_error)
    }
    fn remove(&self, path: &str) -> Result<()> {
        if self.stat(path)?.kind.is_container() {
            self.runtime
                .block_on(self.sftp.remove_dir(path))
                .map_err(parse_error)
        } else {
            self.runtime
                .block_on(self.sftp.remove_file(path))
                .map_err(parse_error)
        }
    }
    fn rename(&self, from: &str, to: &str) -> Result<()> {
        self.runtime
            .block_on(self.sftp.rename(from, to))
            .map_err(parse_error)
    }
    fn commit_edit(&self, change: &rift_core::EditCommit) -> Result<rift_core::EditResult> {
        edit::checked_replace(self, change, |original, mode| {
            self.runtime.block_on(async {
                let target = change.target.as_str();
                let stage = change.staged.as_str();
                let prev = self
                    .sftp
                    .symlink_metadata(target)
                    .await
                    .map_err(parse_error)?;
                let new = self
                    .sftp
                    .symlink_metadata(stage)
                    .await
                    .map_err(parse_error)?;
                if !prev.is_regular() || !new.is_regular() {
                    return Err(io("只能回传普通文件"));
                }
                edit::same_owner((prev.uid, prev.gid), (new.uid, new.gid))?;
                self.sftp
                    .set_metadata(
                        stage,
                        FileAttributes {
                            permissions: Some(mode),
                            ..FileAttributes::empty()
                        },
                    )
                    .await
                    .map_err(parse_error)?;
                let live = self
                    .sftp
                    .symlink_metadata(target)
                    .await
                    .map_err(parse_error)?;
                if metadata(target.into(), live) != *original {
                    return Err(io("回传期间远端文件已改变"));
                }
                if !self
                    .sftp
                    .posix_rename(stage, target)
                    .await
                    .map_err(parse_error)?
                {
                    return Err(edit::unsupported());
                }
                Ok(())
            })
        })
    }
    fn direct_copy(&self, request: &DirectCopy) -> Result<bool> {
        let Some(command) = direct_command(request) else {
            return Ok(false);
        };
        self.runtime
            .block_on(self.connection.remote_copy(&command))
            .map_err(io)
    }
}
