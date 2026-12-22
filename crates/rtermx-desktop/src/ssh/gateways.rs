//! Saved SSH hops. Only validated host literals, numeric indices and
//! application-owned paths enter a ProxyCommand. Private keys are referenced
//! as OpenSSH config values. No password is part of an argument or file.
use rtermx_core::{ConnectionConfig, ConnectionProfile, LocalTerminalConfig, SshAuth, SshConfig};
use std::{fmt::Write, path::Path};

#[cfg(unix)]
const HOP: &str = r#""$SSH_ASKPASS" --rtermx-ssh-hop"#;

fn ssh(profile: &ConnectionProfile) -> Result<&SshConfig, String> {
    let ConnectionConfig::Ssh(c) = &profile.config else {
        return Err("只能通过 SSH 主机中转".into());
    };
    Ok(c)
}

fn host(config: &SshConfig) -> Result<&str, String> {
    let raw = config.host.trim();
    let name = raw
        .strip_prefix('[')
        .and_then(|n| n.strip_suffix(']'))
        .unwrap_or(raw);
    if name.is_empty()
        || name.starts_with('-')
        || !name
            .chars()
            .all(|c| c.is_alphanumeric() || "._-:".contains(c))
        || name.contains(':') && name.parse::<std::net::Ipv6Addr>().is_err()
    {
        return Err("跳板路径需要有效的主机名或 IP 地址".into());
    }
    Ok(name)
}

fn quoted(value: &str) -> Result<String, String> {
    if value.chars().any(char::is_control) || value.contains("${") {
        return Err("SSH 配置中包含不支持的字符".into());
    }
    Ok(format!(
        "\"{}\"",
        value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
    ))
}

pub(super) fn apply(config: &mut LocalTerminalConfig, route: &[String]) {
    if route.is_empty() {
        return;
    }
    if config
        .args
        .first()
        .is_some_and(|arg| arg == "-oProxyCommand=false")
    {
        config.args.remove(0);
    } else if let Some(index) = config.args.windows(2).rposition(|pair| pair[0] == "-J") {
        // A literal jump chain is now carried by the isolated proxy below.
        config.args.drain(index..index + 2);
    }
    config.args.splice(0..0, route.iter().cloned());
}

/// The caller owns this private directory for the lifetime of the SSH master.
pub(super) fn configure(
    dir: &Path,
    hops: &[ConnectionProfile],
    target: &ConnectionProfile,
    isolated: bool,
    #[cfg(unix)] has_helper: bool,
) -> Result<Vec<String>, String> {
    let file = dir.join("gateways.conf");
    let mut contents = String::new();
    #[cfg(unix)]
    let root = {
        let root = dir.to_str().ok_or("无法读取 SSH 临时目录")?;
        if !root.starts_with("/tmp/rtx-")
            || !root
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"/-_.".contains(&c))
        {
            return Err("SSH 临时目录无效".into());
        }
        root
    };
    if hops.is_empty() {
        #[cfg(unix)]
        if has_helper && let Some(chain) = &ssh(target)?.jump_host {
            // The final hop owns -W. Let OpenSSH handle any earlier hops via
            // -J in that same isolated session. The store validates every
            // literal before it can become part of the proxy command.
            let target = ssh(target)?;
            let chain = chain.trim();
            let (prefix, last) = chain
                .rsplit_once(',')
                .map_or((String::new(), chain), |(prefix, last)| {
                    (format!(" -J '{prefix}'"), last)
                });
            let options = if isolated {
                std::fs::write(&file, format!("Host *\n  IdentityFile none\n  IdentityAgent none\n  UserKnownHostsFile {root}/known_hosts\n  GlobalKnownHostsFile none\n  StrictHostKeyChecking ask\n"))
                    .map_err(|_| "无法保存临时跳板路径")?;
                format!(" -F {root}/gateways.conf")
            } else {
                String::new()
            };
            return Ok(vec![format!(
                "-oProxyCommand={HOP}{options}{prefix} -W '[{}]:{}' -- 'ssh://{last}'",
                host(target)?,
                target.port
            )]);
        }
        return Ok(Vec::new());
    }
    #[cfg(unix)]
    let command = |index: usize, dest: &SshConfig| -> Result<String, String> {
        // A different ASKPASS socket per hop also disambiguates two hosts
        // with exactly the same user and IP but different SSH ports.
        let program = if has_helper { HOP } else { "ssh" };
        Ok(format!(
            "env {}={root}/ask-{index} {program} -F {root}/gateways.conf -W '[{}]:{}' -- rtermx-hop-{index}",
            super::unix::BRIDGE,
            host(dest)?,
            dest.port
        ))
    };
    for (index, hop) in hops.iter().enumerate() {
        let c = ssh(hop)?;
        writeln!(contents, "Host rtermx-hop-{index}").unwrap();
        writeln!(contents, "  HostName {}", host(c)?).unwrap();
        writeln!(contents, "  User {}", quoted(c.username.trim())?).unwrap();
        writeln!(contents, "  Port {}", c.port).unwrap();
        contents.push_str(
            "  ForwardAgent no\n  ForwardX11 no\n  ControlMaster no\n  ControlPath none\n",
        );
        if let SshAuth::PrivateKey { key_path, .. } = &c.auth {
            let key = key_path.to_str().ok_or("无法识别跳板机私钥路径")?;
            writeln!(
                contents,
                "  IdentityFile {}\n  IdentitiesOnly yes",
                quoted(key)?
            )
            .unwrap();
        } else if isolated {
            contents.push_str("  IdentityFile none\n");
        }
        if isolated {
            writeln!(
                contents,
                "  UserKnownHostsFile {}/known_hosts",
                dir.display()
            )
            .unwrap();
            contents.push_str(
                "  GlobalKnownHostsFile none\n  IdentityAgent none\n  StrictHostKeyChecking ask\n",
            );
        }
        if c.keepalive_secs != 0 {
            writeln!(contents, "  ServerAliveInterval {}", c.keepalive_secs).unwrap();
        }
        #[cfg(unix)]
        if index > 0 {
            writeln!(contents, "  ProxyCommand {}", command(index - 1, c)?).unwrap();
        } else if let Some(manual) = &c.jump_host {
            writeln!(contents, "  ProxyJump {}", manual.trim()).unwrap();
        }
    }
    if !isolated {
        contents.push_str("Host *\n  Include ~/.ssh/config\n");
    }
    std::fs::write(&file, contents).map_err(|_| "无法保存临时跳板路径")?;
    #[cfg(unix)]
    return Ok(vec![format!(
        "-oProxyCommand={}",
        command(hops.len() - 1, ssh(target)?)?
    )]);
    #[cfg(not(unix))]
    {
        host(ssh(target)?)?;
        let mut chain: Vec<String> = ssh(&hops[0])?.jump_host.iter().cloned().collect();
        chain.extend((0..hops.len()).map(|n| format!("rtermx-hop-{n}")));
        Ok(vec![
            "-F".into(),
            file.to_string_lossy().into_owned(),
            "-J".into(),
            chain.join(","),
        ])
    }
}
