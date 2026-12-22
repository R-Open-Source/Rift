//! SFTP over a dedicated OpenSSH subsystem or an authenticated terminal's
//! control socket. Never fall back to another login if a selected master exits.
use super::*;
use russh_sftp::{
    client::{SftpSession, error::Error as SftpError},
    protocol::{FileAttributes, OpenFlags as Flags, SftpString, StatusCode},
};
use std::process::Stdio;
use tokio::{
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    process::{Child, Command},
    runtime::Runtime,
    time::timeout,
};

pub(super) struct MuxStorage {
    sftp: SftpSession,
    child: Child,
    runtime: &'static Runtime,
    socket: PathBuf,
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

fn channel(socket: &Path) -> Command {
    let mut cmd = Command::new("ssh");
    cmd.args(["-F", "/dev/null", "-S"])
        .arg(socket)
        .args([
            "-oControlMaster=no",
            "-oBatchMode=yes",
            "-oProxyCommand=false",
            "-oForwardAgent=no",
            "-T",
        ])
        .stderr(Stdio::null())
        .kill_on_drop(true);
    cmd
}

/// Only advertise a peer when it has a unique known host key. Do not guess
/// between multiple identities or trust an unverified key from the network.
fn pinned_peer(config: &SftpConfig, socket: &Path) -> Option<CopyEndpoint> {
    let host = if config.port == 22 {
        config.host.clone()
    } else {
        format!("[{}]:{}", config.host, config.port)
    };
    let mut cmd = std::process::Command::new("ssh-keygen");
    let isolated = socket.parent()?.join("known_hosts");
    if isolated.is_symlink() {
        cmd.arg("-f").arg(isolated);
    }
    let out = cmd.arg("-F").arg(host).stdin(Stdio::null()).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let data = String::from_utf8(out.stdout).ok()?;
    let mut key = None;
    for line in data
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        if line.starts_with('@') {
            return None;
        }
        let mut parts = line.split_whitespace().skip(1);
        let current = format!("{} {}", parts.next()?, parts.next()?);
        if key.as_ref().is_some_and(|k| *k != current) {
            return None;
        }
        key = Some(current);
    }
    Some(CopyEndpoint::Sftp {
        host: config.host.clone(),
        port: config.port,
        username: config.username.clone(),
        host_key: key?,
    })
}
impl MuxStorage {
    pub(super) fn connect(config: SftpConfig, socket: PathBuf) -> Result<Self> {
        use std::os::unix::fs::FileTypeExt;
        if !std::fs::symlink_metadata(&socket).is_ok_and(|m| m.file_type().is_socket()) {
            return Err(Error::Io("SSH 会话已断开，请重新连接".into()));
        }
        let mut cmd = channel(&socket);
        cmd.args(["-s", "--", "rtermx-session", "sftp"]);
        let pending = PendingSftp::spawn(cmd)?;
        Self::attach(config, socket, pending.0)
    }

    fn attach(config: SftpConfig, socket: PathBuf, mut child: Child) -> Result<Self> {
        let runtime = super::super::runtime()?;
        let (child, sftp, root) = runtime.block_on(async {
            let input = child
                .stdout
                .take()
                .ok_or_else(|| io("无法读取 SFTP 通道"))?;
            let output = child.stdin.take().ok_or_else(|| io("无法写入 SFTP 通道"))?;
            let sftp = timeout(
                Duration::from_secs(12),
                SftpSession::new(tokio::io::join(input, output)),
            )
            .await
            .map_err(|_| io("打开 SFTP 通道超时"))?
            .map_err(|_| io("无法打开 SFTP 通道，请确认 SSH 会话在线且服务器已启用 SFTP"))?;
            sftp.set_timeout(25);
            let root = text(
                sftp.canonicalize(config.remote_path.as_str())
                    .await
                    .map_err(parse_error)?,
            )?;
            Ok::<_, Error>((child, sftp, root))
        })?;
        let endpoint = pinned_peer(&config, &socket);
        Ok(Self {
            child,
            sftp,
            runtime,
            socket,
            root,
            endpoint,
        })
    }
}

/// Keep the pipes intact while OpenSSH waits for host verification or a
/// password. Only start the protocol timeout once authentication has finished.
pub struct PendingSftp(Child);

impl PendingSftp {
    pub fn start(command: std::process::Command) -> Result<Self> {
        Self::spawn(Command::from(command))
    }

    fn spawn(mut command: Command) -> Result<Self> {
        let _guard = super::super::runtime()?.enter();
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map(Self)
            .map_err(|e| io(format!("无法启动 SFTP 客户端，{e}")))
    }

    pub fn exited(&mut self) -> bool {
        !matches!(self.0.try_wait(), Ok(None))
    }

    pub fn finish(self, config: SftpConfig, socket: PathBuf) -> Result<Box<dyn RemoteFs>> {
        Ok(Box::new(MuxStorage::attach(config, socket, self.0)?))
    }
}

impl Drop for MuxStorage {
    fn drop(&mut self) {
        self.runtime.block_on(async {
            let _ = timeout(Duration::from_millis(400), self.sftp.close()).await;
            let _ = self.child.kill().await;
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
    fn commit_edit(&self, change: &rtermx_core::EditCommit) -> Result<rtermx_core::EditResult> {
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
        self.runtime.block_on(async {
            let mut child = channel(&self.socket)
                .args(["--", "rtermx-session", &command])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .spawn()
                .map_err(io)?;
            let mut output = child
                .stdout
                .take()
                .ok_or_else(|| io("无法读取远端复制状态"))?;
            let mut chunk = [0; 256];
            while timeout(Duration::from_secs(25), output.read(&mut chunk))
                .await
                .map_err(|_| io("远端复制超时"))?
                .map_err(io)?
                > 0
            {}
            let status = timeout(Duration::from_secs(10), child.wait())
                .await
                .map_err(|_| io("等待远端复制超时"))?
                .map_err(io)?;
            if status.success() {
                Ok(true)
            } else {
                Err(io("远端无法直接完成复制"))
            }
        })
    }
}
