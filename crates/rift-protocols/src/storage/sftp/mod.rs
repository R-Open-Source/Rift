//! SFTP uses the same native SSH transport for a standalone file session and a
//! shell's additional channel. A supplied session never falls back to a new login.
use base64::{Engine, engine::general_purpose::STANDARD};
use rift_core::{
    ConnectionConfig, ConnectionProfile, CopyEndpoint, DirectCopy, FileEntry, FileKind,
    ProtocolError as Error, ProtocolKind, RemoteFs, SessionAuth, SftpConfig, SshConfig,
};
use rift_ssh::{Challenge, Connection, Interaction, KnownHosts, Login, SessionRef};
use std::{io::SeekFrom, sync::Arc, time::Duration};
use zeroize::Zeroizing;

mod edit;
mod mux;
type Result<T> = std::result::Result<T, Error>;
fn io(e: impl std::fmt::Display) -> Error {
    Error::Io(e.to_string())
}

pub fn open_sftp(profile: &ConnectionProfile, session: &SessionRef) -> Result<Box<dyn RemoteFs>> {
    let ConnectionConfig::Sftp(config) = &profile.config else {
        return Err(Error::InvalidConfig("仅 SFTP 可以复用 SSH 会话".into()));
    };
    let connection = session.upgrade().map_err(io)?;
    if !connection.matches(&config.host, config.port, &config.username) {
        return Err(Error::PermissionDenied("SSH 会话与文件连接不匹配".into()));
    }
    mux::attach(config, connection)
}

struct Credentials {
    fingerprint: String,
    password: Zeroizing<String>,
}

#[async_trait::async_trait]
impl Interaction for Credentials {
    async fn answer(&self, challenge: Challenge) -> rift_ssh::Result<Zeroizing<String>> {
        match challenge {
            Challenge::HostKey { fingerprint, .. }
                if !self.fingerprint.is_empty() && fingerprint == self.fingerprint =>
            {
                Ok(Zeroizing::new("once".into()))
            }
            Challenge::HostKey { fingerprint, .. } => {
                Err(rift_ssh::Error::UnknownHost(fingerprint))
            }
            Challenge::Secret {
                retry: false,
                can_save: true,
                ..
            } if !self.password.is_empty() => Ok(self.password.clone()),
            _ => Err(rift_ssh::Error::Authentication),
        }
    }
}

pub(super) fn open(config: SftpConfig, auth: &SessionAuth) -> Result<Box<dyn RemoteFs>> {
    let login = SshConfig {
        host: config.host.clone(),
        port: config.port,
        username: config.username.clone(),
        auth: config.auth.clone(),
        ..Default::default()
    };
    mux::attach(&config, connect(login, auth)?)
}

pub(crate) fn connect(config: SshConfig, auth: &SessionAuth) -> Result<Arc<Connection>> {
    let login = Login {
        config,
        known_hosts: KnownHosts::desktop().map_err(io)?,
        use_system_identities: auth.password.is_empty(),
        interaction: Arc::new(Credentials {
            fingerprint: auth.trusted_fingerprint.clone(),
            password: Zeroizing::new(auth.password.clone()),
        }),
    };
    rift_ssh::runtime()
        .map_err(io)?
        .block_on(Connection::connect(login, None))
        .map_err(|err| match err {
            rift_ssh::Error::UnknownHost(pin) => Error::UntrustedHost(pin),
            rift_ssh::Error::Changed => Error::PermissionDenied(err.to_string()),
            rift_ssh::Error::Authentication | rift_ssh::Error::Key => {
                Error::AuthRequired("请确认 SSH 用户名、密码或私钥口令".into())
            }
            _ => io(err),
        })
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
    let known = quote(&format!("rift-peer {host_key}"));
    // Emit a heartbeat while scp is copying so a long transfer doesn't hit the
    // SSH channel's idle timeout. Failure to start scp is an ordinary fallback.
    Some(format!(
        r#"umask 077
k=$(mktemp) || exit 1
trap 'rm -f "$k"' EXIT
printf '%s\n' {known} > "$k" || exit 1
scp -s -q -B -F /dev/null -o ConnectTimeout=5 -o ConnectionAttempts=1 -o ForwardAgent=no -o ClearAllForwardings=yes -o StrictHostKeyChecking=yes -o HostKeyAlias=rift-peer -o "UserKnownHostsFile=$k" -o GlobalKnownHostsFile=/dev/null -o ServerAliveInterval=8 -o ServerAliveCountMax=2 -P {port} -- {source} {target} </dev/null >/dev/null 2>&1 &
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
