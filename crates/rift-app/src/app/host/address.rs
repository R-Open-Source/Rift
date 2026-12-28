//! Live suggestions for the SSH connection form only. The label is never
//! rewritten, and choosing an account, port or host pins just that field.
use super::*;

#[derive(Default)]
pub(super) struct AddressFill {
    host_edited: bool,
    user_edited: bool,
    port_edited: bool,
    defaults: Option<(String, String)>,
}

struct Address {
    user: Option<String>,
    host: String,
    port: Option<u16>,
}

fn parse(label: &str) -> Option<Address> {
    let mut words = label.split_whitespace();
    let first = words.next()?;
    let (raw, explicit_port, command) = if first == "ssh" {
        // Recognise only the simple SSH invocation. Never evaluate shell
        // syntax or forward arbitrary options from a connection label.
        let args: Vec<_> = words.take(4).collect();
        match args.as_slice() {
            [target] => (*target, None, true),
            ["-p", port, target] | [target, "-p", port] => (*target, Some(*port), true),
            _ => return None,
        }
    } else {
        if words.next().is_some() {
            return None;
        }
        (first, None, false)
    };
    let uri = raw.split_once("://");
    let authority = match uri {
        Some((kind, dest)) if kind.eq_ignore_ascii_case("ssh") => {
            dest.strip_suffix('/').unwrap_or(dest)
        }
        Some(_) => return None,
        None => raw,
    };
    if authority.contains(['/', '?', '#']) || authority.matches('@').count() > 1 {
        return None;
    }
    let (user, server) = authority
        .split_once('@')
        .map_or((None, authority), |(u, s)| (Some(u), s));
    if user.is_some_and(|u| {
        !u.chars()
            .all(|c| c.is_alphanumeric() || "_.-+\\".contains(c))
    }) {
        return None;
    }
    let has_port = if server.starts_with('[') {
        server.contains("]:")
    } else {
        server.contains(':')
    };
    if !command
        && uri.is_none()
        && user.is_none()
        && !has_port
        && server.parse::<std::net::Ipv4Addr>().is_err()
        && !server.starts_with('[')
    {
        return None;
    }
    let mut address = format!("ssh://{authority}");
    if let Some(port) = explicit_port {
        if has_port || !port.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        address.push(':');
        address.push_str(port);
    }
    let ConnectionConfig::Ssh(ssh) = parse_quick_uri(&address).ok()?.config else {
        return None;
    };
    let host = &ssh.host;
    if server.starts_with('[') {
        host.parse::<std::net::Ipv6Addr>().ok()?;
    } else if !host
        .chars()
        .all(|c| c.is_alphanumeric() || "._-".contains(c))
        || host.starts_with('.')
        || host.contains("..")
        || (host.bytes().all(|c| c.is_ascii_digit() || c == b'.')
            && host.parse::<std::net::Ipv4Addr>().is_err())
    {
        return None;
    }
    Some(Address {
        host: ssh.host,
        user: user.map(|_| ssh.username),
        port: (has_port || explicit_port.is_some()).then_some(ssh.port),
    })
}

impl RiftApp {
    pub(in crate::app) fn profile_field_edited(&mut self, field: FocusedTarget) {
        if !self.show_new_profile_modal
            || self.draft.protocol != ProtocolKind::Ssh
            || self.host_form.creating_key
            || self.host_form.identity.is_some()
        {
            return;
        }
        let draft = &mut self.draft;
        let fill = &mut self.host_form.address;
        match field {
            FocusedTarget::ProfileHost => fill.host_edited = !draft.host.trim().is_empty(),
            FocusedTarget::ProfileUsername => fill.user_edited = !draft.username.trim().is_empty(),
            FocusedTarget::ProfilePort => fill.port_edited = !draft.port.trim().is_empty(),
            FocusedTarget::ProfileName => {
                let Some(address) = parse(&draft.name) else {
                    // While typing an address, a partial IP or invalid port
                    // must not leave a previously inferred destination active.
                    let name = draft.name.trim();
                    if !fill.host_edited
                        && fill.defaults.is_some()
                        && !name.contains(char::is_whitespace)
                        && (name.contains('@') || name.starts_with("ssh://"))
                    {
                        draft.host.clear();
                    }
                    return;
                };
                let (user, port) = fill
                    .defaults
                    .get_or_insert_with(|| (draft.username.clone(), draft.port.clone()));
                if !fill.host_edited {
                    draft.host = address.host;
                }
                if !fill.user_edited && self.host_form.selected.is_none() {
                    draft.username = address.user.unwrap_or_else(|| user.clone());
                }
                if !fill.port_edited {
                    draft.port = address.port.map_or_else(|| port.clone(), |p| p.to_string());
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_only_standalone_ssh_destinations() {
        for (label, user, host, port) in [
            ("nova@192.0.2.103", Some("nova"), "192.0.2.103", None),
            ("user@host:2202", Some("user"), "host", Some(2202)),
            (
                "  ssh://git@[2001:db8::2]:2022/  ",
                Some("git"),
                "2001:db8::2",
                Some(2022),
            ),
            ("ssh -p 9922 admin@dev", Some("admin"), "dev", Some(9922)),
            (
                "ssh git@example.test -p 2022",
                Some("git"),
                "example.test",
                Some(2022),
            ),
            (
                "files.example.org:443",
                None,
                "files.example.org",
                Some(443),
            ),
            ("192.0.2.103", None, "192.0.2.103", None),
        ] {
            let parsed = parse(label).unwrap_or_else(|| panic!("missing address in {label}"));
            assert_eq!(
                (parsed.user.as_deref(), parsed.host.as_str(), parsed.port),
                (user, host, port)
            );
        }
        for raw in [
            "开发机",
            "production",
            "开发机 副本",
            "SSH",
            "foo@",
            "@host",
            "user:p@host",
            "wrong@@host",
            "foo@host:0",
            "foo@host:65536",
            "dev@10.2.3.999",
            "ops@[no]",
            "user@host/path",
            "s3://example",
            "ssh://user@host?terminal=tool",
            "ssh -p nope user@host",
            "ssh -p 2200 user@host:2233",
            "ssh user@host ls",
        ] {
            assert!(parse(raw).is_none(), "{raw}");
        }
    }
}
