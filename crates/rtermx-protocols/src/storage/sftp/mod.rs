//! Built-in SFTP client for saved connections and authenticated OpenSSH channels.
use std::{
    io::{Read, Seek, SeekFrom, Write},
    net::{TcpStream, ToSocketAddrs},
    path::{Path, PathBuf},
    time::Duration,
};

use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
};
use directories::BaseDirs;
use rtermx_core::{
    CopyEndpoint, DirectCopy, FileEntry, FileKind, ProtocolError as Error, ProtocolKind, RemoteFs,
    SessionAuth, SftpConfig, SshAuth,
};
use sha2::{Digest, Sha256};
use ssh2::{
    CheckResult, ErrorCode, FileStat, KnownHostFileKind, OpenFlags, OpenType, RenameFlags, Session,
    Sftp,
};

type Result<T> = std::result::Result<T, Error>;

mod edit;
#[cfg(unix)]
mod mux;
#[cfg(unix)]
pub use mux::PendingSftp;

pub(super) fn open(config: SftpConfig, auth: &SessionAuth) -> Result<Box<dyn RemoteFs>> {
    #[cfg(unix)]
    if let Some(socket) = &auth.ssh_control {
        return Ok(Box::new(mux::MuxStorage::connect(config, socket.clone())?));
    }
    Ok(Box::new(Storage::connect(config, auth)?))
}

fn io(e: impl std::fmt::Display) -> Error {
    Error::Io(e.to_string())
}

fn remote(e: ssh2::Error) -> Error {
    match e.code() {
        ErrorCode::SFTP(2 | 10) => Error::NotFound(e.to_string()),
        ErrorCode::SFTP(3) => Error::PermissionDenied(e.to_string()),
        _ => io(e),
    }
}

struct Storage {
    sftp: Sftp,
    session: Session,
    root: String,
    endpoint: CopyEndpoint,
}

impl Storage {
    fn connect(config: SftpConfig, auth: &SessionAuth) -> Result<Self> {
        let addrs = (config.host.as_str(), config.port)
            .to_socket_addrs()
            .map_err(io)?;
        let stream = addrs
            .into_iter()
            .find_map(|addr| TcpStream::connect_timeout(&addr, Duration::from_secs(6)).ok())
            .ok_or_else(|| Error::Io("无法连接 SFTP 服务器，请检查主机和端口".into()))?;
        let mut session = Session::new().map_err(io)?;
        session.set_timeout(25_000);
        session.set_tcp_stream(stream);
        session.handshake().map_err(remote)?;
        let (key, _) = session
            .host_key()
            .ok_or_else(|| Error::PermissionDenied("服务器未提供主机公钥".into()))?;
        let mut known = session.known_hosts().map_err(remote)?;
        let home = BaseDirs::new().map(|b| b.home_dir().to_owned());
        if let Some(path) = home
            .as_ref()
            .map(|p| p.join(".ssh/known_hosts"))
            .filter(|p| p.exists())
        {
            known
                .read_file(&path, KnownHostFileKind::OpenSSH)
                .map_err(remote)?;
        }
        let fingerprint = format!("SHA256:{}", STANDARD_NO_PAD.encode(Sha256::digest(key)));
        match known.check_port(&config.host, config.port, key) {
            CheckResult::Match => (),
            CheckResult::NotFound if auth.trusted_fingerprint == fingerprint => (),
            CheckResult::NotFound => return Err(Error::UntrustedHost(fingerprint)),
            _ => {
                return Err(Error::PermissionDenied(
                    "SSH 主机密钥与已知记录不匹配，已停止连接".into(),
                ));
            }
        }
        // The key blob starts with an SSH string identifying the public-key algorithm.
        let len = key
            .get(..4)
            .map(|n| u32::from_be_bytes(n.try_into().unwrap()) as usize)
            .unwrap_or(0);
        let algorithm = key
            .get(4..4usize.saturating_add(len))
            .and_then(|s| std::str::from_utf8(s).ok())
            .unwrap_or("");
        let host_key = format!("{algorithm} {}", STANDARD.encode(key));
        let username = &config.username;
        match &config.auth {
            SshAuth::PrivateKey { key_path, .. } => {
                let path = key_path
                    .strip_prefix("~/")
                    .ok()
                    .and_then(|p| home.as_ref().map(|h| h.join(p)))
                    .unwrap_or_else(|| key_path.clone());
                if !path.is_file() {
                    return Err(Error::InvalidConfig("SFTP 私钥路径无效".into()));
                }
                let pass = (!auth.password.is_empty()).then_some(auth.password.as_str());
                session
                    .userauth_pubkey_file(username, None, &path, pass)
                    .map_err(|_| {
                        Error::AuthRequired("请确认私钥与账户匹配，并输入私钥口令".into())
                    })?;
            }
            _ if !auth.password.is_empty() => {
                session
                    .userauth_password(username, &auth.password)
                    .map_err(|_| Error::AuthRequired("SFTP 密码认证失败，请重试".into()))?;
            }
            SshAuth::PasswordRef { .. } => {
                return Err(Error::AuthRequired("请输入 SFTP 密码".into()));
            }
            _ => {
                if let Ok(mut agent) = session.agent()
                    && agent.connect().is_ok()
                    && agent.list_identities().is_ok()
                    && let Ok(keys) = agent.identities()
                {
                    for key in keys {
                        if agent.userauth(username, &key).is_ok() {
                            break;
                        }
                    }
                }
                if !session.authenticated() {
                    return Err(Error::AuthRequired(
                        "SSH 代理未能登录，请输入 SFTP 密码或在连接中指定私钥".into(),
                    ));
                }
            }
        }
        let sftp = session.sftp().map_err(remote)?;
        let root = path_text(
            sftp.realpath(Path::new(&config.remote_path))
                .map_err(remote)?,
        )?;
        Ok(Self {
            sftp,
            session,
            root,
            endpoint: CopyEndpoint::Sftp {
                host: config.host,
                port: config.port,
                username: config.username,
                host_key,
            },
        })
    }
}

fn path_text(path: PathBuf) -> Result<String> {
    path.into_os_string()
        .into_string()
        .map(|p| {
            if cfg!(windows) {
                p.replace('\\', "/")
            } else {
                p
            }
        })
        .map_err(|_| Error::Io("文件名不是有效的 UTF-8".into()))
}

fn entry(path: String, info: FileStat) -> FileEntry {
    let kind = if info.is_dir() {
        FileKind::Directory
    } else if info.is_file() || info.perm.is_none() {
        FileKind::File
    } else {
        FileKind::Symlink
    };
    FileEntry {
        name: path.rsplit('/').next().unwrap_or(&path).into(),
        path,
        kind,
        size: info.size.unwrap_or(0),
        modified_epoch_secs: info.mtime,
        readonly: info.perm.is_some_and(|p| p & 0o222 == 0),
        mode: info.perm,
    }
}

impl RemoteFs for Storage {
    fn protocol(&self) -> ProtocolKind {
        ProtocolKind::Sftp
    }
    fn root_path(&self) -> String {
        self.root.clone()
    }
    fn copy_endpoint(&self) -> Option<CopyEndpoint> {
        Some(self.endpoint.clone())
    }
    fn list_dir(&self, path: &str) -> Result<Vec<FileEntry>> {
        self.sftp
            .readdir(path)
            .map_err(remote)?
            .into_iter()
            .map(|(p, stat)| Ok(entry(path_text(p)?, stat)))
            .collect()
    }
    fn stat(&self, path: &str) -> Result<FileEntry> {
        Ok(entry(
            path.into(),
            self.sftp.lstat(Path::new(path)).map_err(remote)?,
        ))
    }
    fn read_bytes(&self, path: &str, max_bytes: usize) -> Result<Vec<u8>> {
        self.read_range(path, 0, max_bytes)
    }
    fn read_range(&self, path: &str, offset: u64, len: usize) -> Result<Vec<u8>> {
        let mut file = self.sftp.open(Path::new(path)).map_err(remote)?;
        file.seek(SeekFrom::Start(offset)).map_err(io)?;
        let mut data = Vec::with_capacity(len.min(1024 * 1024));
        file.take(len as u64).read_to_end(&mut data).map_err(io)?;
        Ok(data)
    }
    fn write_bytes(&self, path: &str, bytes: &[u8]) -> Result<()> {
        let mut file = self.sftp.create(Path::new(path)).map_err(remote)?;
        file.write_all(bytes).map_err(io)?;
        file.close().map_err(remote)
    }
    fn write_chunk(
        &self,
        path: &str,
        _target: &str,
        offset: u64,
        bytes: &[u8],
        _: u64,
    ) -> Result<()> {
        let flags = if offset == 0 {
            OpenFlags::WRITE | OpenFlags::EXCLUSIVE
        } else {
            OpenFlags::WRITE
        };
        let mut file = self
            .sftp
            .open_mode(Path::new(path), flags, 0o600, OpenType::File)
            .map_err(remote)?;
        if offset > 0 && file.stat().map_err(remote)?.size != Some(offset) {
            return Err(Error::Io("SFTP 临时文件大小不匹配".into()));
        }
        let written = file
            .seek(SeekFrom::Start(offset))
            .and_then(|_| file.write_all(bytes))
            .map_err(io);
        let result = written.and(file.close().map_err(remote));
        // The caller only owns the path after its first successful chunk.
        // Clean up errors after exclusive creation, never an existing file.
        if offset == 0 && result.is_err() {
            self.sftp.unlink(Path::new(path)).map_err(remote)?;
        }
        result
    }
    fn mkdir(&self, path: &str) -> Result<()> {
        self.sftp.mkdir(Path::new(path), 0o755).map_err(remote)
    }
    fn remove(&self, path: &str) -> Result<()> {
        if self.stat(path)?.kind.is_container() {
            self.sftp.rmdir(Path::new(path)).map_err(remote)
        } else {
            self.sftp.unlink(Path::new(path)).map_err(remote)
        }
    }
    fn rename(&self, from: &str, to: &str) -> Result<()> {
        self.sftp
            .rename(Path::new(from), Path::new(to), Some(RenameFlags::empty()))
            .map_err(remote)
    }
    fn commit_edit(&self, change: &rtermx_core::EditCommit) -> Result<rtermx_core::EditResult> {
        edit::commit(self, change)
    }
    fn direct_copy(&self, request: &DirectCopy) -> Result<bool> {
        let Some(command) = direct_command(request) else {
            return Ok(false);
        };
        let mut channel = self.session.channel_session().map_err(remote)?;
        // The SSH server may only permit the SFTP subsystem.
        if channel.exec(&command).is_err() {
            return Ok(false);
        }
        channel.send_eof().map_err(remote)?;
        channel
            .handle_extended_data(ssh2::ExtendedData::Ignore)
            .map_err(remote)?;
        std::io::copy(&mut channel, &mut std::io::sink()).map_err(io)?;
        channel.wait_close().map_err(remote)?;
        if channel.exit_status().map_err(remote)? == 0 {
            Ok(true)
        } else {
            Err(Error::Io("远端无法直接完成复制".into()))
        }
    }
}

fn quote(arg: &str) -> String {
    format!("'{}'", arg.replace('\'', "'\\''"))
}

/// Run scp on the initiating server, using only identities already on that server.
/// Pin the other end's exact host key from its authenticated connection. No local
/// agent forwarding, passwords, private keys or permissive known-hosts settings.
fn direct_command(r: &DirectCopy) -> Option<String> {
    let CopyEndpoint::Sftp {
        host,
        port,
        username,
        host_key,
    } = &r.peer
    else {
        return None;
    };
    let valid = |s: &str| {
        !s.is_empty()
            && !s.starts_with('-')
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
    };
    let (alg, data) = host_key.split_once(' ')?;
    if !valid(username)
        || !(valid(host) || host.parse::<std::net::Ipv6Addr>().is_ok())
        || !valid(alg)
        || STANDARD.decode(data).ok()?.is_empty()
        || *port == 0
        || [&r.from, &r.to]
            .iter()
            .any(|path| !path.starts_with('/') || path.chars().any(char::is_control))
    {
        return None;
    }
    let peer_path = if r.push { &r.to } else { &r.from };
    // Remote scp sources expand globs, even when the local shell argument is quoted.
    if peer_path.contains(['*', '?', '[', ']', '\\', '{', '}']) {
        return None;
    }
    let addr = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.clone()
    };
    let other = format!("{username}@{addr}:{peer_path}");
    let (src, dst) = if r.push {
        (&r.from, &other)
    } else {
        (&other, &r.to)
    };
    let source = quote(src);
    let target = quote(dst);
    let known = quote(&format!("rtermx-peer {host_key}"));
    // Emit a heartbeat while scp is copying so a long transfer doesn't hit the
    // SSH channel's idle timeout. Failure to start scp is an ordinary fallback.
    Some(format!(
        r#"umask 077
k=$(mktemp) || exit 1
trap 'rm -f "$k"' EXIT
printf '%s\n' {known} > "$k" || exit 1
scp -s -q -B -F /dev/null -o ConnectTimeout=5 -o ConnectionAttempts=1 -o ForwardAgent=no -o ClearAllForwardings=yes -o StrictHostKeyChecking=yes -o HostKeyAlias=rtermx-peer -o "UserKnownHostsFile=$k" -o GlobalKnownHostsFile=/dev/null -o ServerAliveInterval=8 -o ServerAliveCountMax=2 -P {port} -- {source} {target} </dev/null >/dev/null 2>&1 &
p=$!
while kill -0 "$p" 2>/dev/null; do printf .; sleep 0.25; done
wait "$p""#
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quotes_paths_pins_host_and_rejects_untrusted_arguments() {
        let mut req = DirectCopy {
            peer: CopyEndpoint::Sftp {
                host: "example.com".into(),
                port: 2022,
                username: "user".into(),
                host_key: "ssh-ed25519 YWJj".into(),
            },
            push: true,
            from: "/a $x/it's here".into(),
            to: "/.stage".into(),
            size: 5,
        };
        let cmd = direct_command(&req).unwrap();
        assert!(cmd.contains(r#"'/a $x/it'\''s here'"#));
        assert!(cmd.contains("StrictHostKeyChecking=yes") && cmd.contains("ForwardAgent=no"));
        req.push = false;
        req.from = "/file*".into();
        assert!(direct_command(&req).is_none());
        req.from = "/file".into();
        if let CopyEndpoint::Sftp { host, .. } = &mut req.peer {
            *host = "-oProxyCommand=x".into();
        }
        assert!(direct_command(&req).is_none());
    }
}
