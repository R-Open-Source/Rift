//! Display hints only. Never use a system label as evidence of identity or trust.
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HostSystem {
    Mac,
    Windows,
    Linux,
    Ubuntu,
    Debian,
    Fedora,
    RedHat,
    CentOs,
    Rocky,
    Alpine,
    Arch,
    Suse,
    Bsd,
}

impl HostSystem {
    pub fn id(self) -> &'static str {
        match self {
            Self::Mac => "macos",
            Self::Windows => "windows",
            Self::Linux => "linux",
            Self::Ubuntu => "ubuntu",
            Self::Debian => "debian",
            Self::Fedora => "fedora",
            Self::RedHat => "rhel",
            Self::CentOs => "centos",
            Self::Rocky => "rocky",
            Self::Alpine => "alpine",
            Self::Arch => "arch",
            Self::Suse => "suse",
            Self::Bsd => "bsd",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Some(match id {
            "darwin" | "macos" => Self::Mac,
            "windows" => Self::Windows,
            "linux" => Self::Linux,
            "ubuntu" => Self::Ubuntu,
            "debian" => Self::Debian,
            "fedora" => Self::Fedora,
            "rhel" | "redhat" => Self::RedHat,
            "centos" => Self::CentOs,
            "rocky" => Self::Rocky,
            "alpine" => Self::Alpine,
            // Some Arch derivatives, including older CachyOS releases, omit ID_LIKE.
            "arch" | "archlinux" | "cachyos" | "manjaro" | "endeavouros" | "garuda" | "artix" => {
                Self::Arch
            }
            "suse" | "sles" | "opensuse" | "opensuse-leap" | "opensuse-tumbleweed" => Self::Suse,
            "bsd" | "freebsd" | "openbsd" | "netbsd" | "dragonfly" => Self::Bsd,
            _ => return None,
        })
    }

    pub fn local() -> Option<Self> {
        static NATIVE: OnceLock<Option<HostSystem>> = OnceLock::new();
        *NATIVE.get_or_init(|| {
            #[cfg(target_os = "linux")]
            if let Ok(release) = std::fs::read_to_string("/etc/os-release") {
                return Some(linux(&release));
            }
            Self::from_id(std::env::consts::OS)
        })
    }

    /// Some servers permit only interactive shells. Use conservative banner
    /// matches, never a profile name, IP address, or a word in a shell prompt.
    pub fn login_banner(text: &str) -> Option<Self> {
        text.lines().take(24).find_map(|line| {
            let line = line.trim_start();
            if line.starts_with("Welcome to Ubuntu ") {
                Some(Self::Ubuntu)
            } else if line.starts_with("Microsoft Windows [") {
                Some(Self::Windows)
            } else if line.starts_with("Debian GNU/Linux ") {
                Some(Self::Debian)
            } else if line.starts_with("Welcome to Alpine Linux") {
                Some(Self::Alpine)
            } else if line == "Welcome to CachyOS"
                || ["Arch Linux", "CachyOS Linux"].iter().any(|name| {
                    let greeting = line.strip_prefix("Welcome to ").unwrap_or(line);
                    greeting
                        .strip_prefix(name)
                        .is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))
                })
            {
                Some(Self::Arch)
            } else if line.starts_with("FreeBSD ") {
                Some(Self::Bsd)
            } else if line.starts_with("Linux ") && line.contains(" GNU/Linux") {
                Some(Self::Linux)
            } else {
                None
            }
        })
    }
}

#[cfg(any(unix, test))]
fn linux(text: &str) -> HostSystem {
    // Keep the most specific known icon. ID_LIKE lists the closest family first.
    fn distro(id: &str) -> Option<HostSystem> {
        match HostSystem::from_id(&id.to_ascii_lowercase())? {
            HostSystem::Linux | HostSystem::Mac | HostSystem::Windows | HostSystem::Bsd => None,
            distro => Some(distro),
        }
    }

    distro(release_ids(text, "ID="))
        .or_else(|| {
            release_ids(text, "ID_LIKE=")
                .split_ascii_whitespace()
                .find_map(distro)
        })
        .unwrap_or(HostSystem::Linux)
}

// Read literal os-release identifiers only, including a quoted list of parents.
// Later definitions override earlier ones. Never evaluate shell expressions.
#[cfg(any(unix, test))]
fn release_ids<'a>(text: &'a str, prefix: &str) -> &'a str {
    let Some(value) = text
        .lines()
        .rev()
        .find_map(|line| line.trim_start().strip_prefix(prefix))
    else {
        return "";
    };
    let value = value.trim();
    let ids = ['"', '\'']
        .into_iter()
        .find_map(|q| value.strip_prefix(q)?.strip_suffix(q))
        .unwrap_or(value);
    if ids
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b' ' | b'\t'))
    {
        ids
    } else {
        ""
    }
}

#[cfg(any(unix, test))]
fn system_reply(text: &str) -> Option<HostSystem> {
    for line in text.lines().map(str::trim) {
        match line {
            "Linux" => return Some(linux(text)),
            "Darwin" => return Some(HostSystem::Mac),
            "FreeBSD" | "OpenBSD" | "NetBSD" | "DragonFly" => return Some(HostSystem::Bsd),
            _ if line.starts_with("Microsoft Windows [")
                || line.starts_with("MINGW")
                || line.starts_with("CYGWIN_NT") =>
            {
                return Some(HostSystem::Windows);
            }
            _ => {}
        }
    }
    None
}

/// A separate, non-interactive channel on a proven active master. If it
/// disappears, ProxyCommand=false prevents a fresh connection or login.
#[cfg(unix)]
pub(crate) fn master_command(socket: &std::path::Path) -> std::process::Command {
    let mut cmd = std::process::Command::new("ssh");
    cmd.args(["-F", "/dev/null", "-S"])
        .arg(socket)
        .args([
            "-T",
            "-oControlMaster=no",
            "-oBatchMode=yes",
            "-oProxyCommand=false",
            "-oForwardAgent=no",
            "-oForwardX11=no",
            "-oClearAllForwardings=yes",
            "--",
            "rift-session",
        ])
        .stderr(std::process::Stdio::null());
    cmd
}

#[cfg(unix)]
pub fn from_ssh_master(socket: &std::path::Path) -> Option<HostSystem> {
    use std::{
        io::Read,
        process::Stdio,
        time::{Duration, Instant},
    };
    let mut child = master_command(socket)
        .arg("uname -s && cat /etc/os-release || ver")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(35)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let mut buffer = Vec::new();
    child
        .stdout
        .take()?
        .take(8192)
        .read_to_end(&mut buffer)
        .ok()?;
    system_reply(&String::from_utf8_lossy(&buffer))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arch_family_uses_exact_ids_and_ordered_parent_ids() {
        for release in [
            "NAME=\"CachyOS Linux\"\nID=cachyos\nID_LIKE=arch\nLOGO=cachyos",
            "ID=cachyos",
            "ID='arch'",
            "ID=archlinux",
            "ID=manjaro\nID_LIKE=arch",
            "ID_LIKE=\"unknown arch linux\"\r\nID=new-distro\r\n",
            "ID_LIKE='arch\tdebian'",
            "ID=unknown\nID_LIKE=archlinux",
        ] {
            assert_eq!(linux(release), HostSystem::Arch, "{release}");
            assert_eq!(
                system_reply(&format!("Linux\n{release}")),
                Some(HostSystem::Arch)
            );
        }
        assert_eq!(HostSystem::from_id("cachyos"), Some(HostSystem::Arch));
    }

    #[test]
    fn distro_precedence_avoids_false_matches() {
        for (release, expected) in [
            ("ID_LIKE=arch\nID=ubuntu", HostSystem::Ubuntu),
            ("ID=rocky\nID_LIKE=\"rhel fedora\"", HostSystem::Rocky),
            ("ID=unknown\nID_LIKE=\"rhel fedora\"", HostSystem::RedHat),
            ("ID=ubuntu\nID=debian\nID_LIKE=arch", HostSystem::Debian),
            (
                "ID=linux\nID_LIKE=\"unsupported debian\"",
                HostSystem::Debian,
            ),
            (
                "ID=unknown\nID_LIKE=\"windows bsd darwin\"",
                HostSystem::Linux,
            ),
            (
                "# ID_LIKE=arch\nVARIANT_ID=cachyos\nNAME=Arch",
                HostSystem::Linux,
            ),
            (
                "ID=notarch\nID_LIKE=\"archived anarchic\"",
                HostSystem::Linux,
            ),
            ("ID=unknown\nID_LIKE=$(echo arch )", HostSystem::Linux),
            ("ID=cachyos-user\nID_LIKE=\"arch", HostSystem::Linux),
        ] {
            assert_eq!(linux(release), expected, "{release}");
        }
    }

    #[test]
    fn recognises_arch_login_greetings_but_not_prompt_names() {
        for line in [
            "Welcome to CachyOS",
            "CachyOS Linux x86_64",
            "Welcome to Arch Linux",
            "Arch Linux 6.16.0-arch1-1 (tty1)",
        ] {
            assert_eq!(
                HostSystem::login_banner(line),
                Some(HostSystem::Arch),
                "{line}"
            );
        }
        for line in [
            "user@cachyos:~$",
            "CachyOS:~ #",
            "Welcome to CachyOS-lab",
            "my Arch Linux",
        ] {
            assert_eq!(HostSystem::login_banner(line), None, "{line}");
        }
    }

    #[test]
    fn recognises_kernel_and_literal_release_id_only() {
        for (raw, expected) in [
            ("Linux\nID=\"ubuntu\"\nID_LIKE=debian", HostSystem::Ubuntu),
            ("motd\r\nLinux\r\nID='debian'\r\n", HostSystem::Debian),
            ("Linux\nID=other\nID_LIKE=debian\n", HostSystem::Debian),
            ("Linux\nID=macos\n", HostSystem::Linux),
            ("Linux\nID=$(echo ubuntu)", HostSystem::Linux),
            ("Darwin\n", HostSystem::Mac),
            ("FreeBSD\n", HostSystem::Bsd),
            (
                "Microsoft Windows [Version 10.0.22631]",
                HostSystem::Windows,
            ),
        ] {
            assert_eq!(system_reply(raw), Some(expected));
            assert_eq!(HostSystem::from_id(expected.id()), Some(expected));
        }
        assert!(system_reply("ID=ubuntu\n").is_none());
        assert!(HostSystem::login_banner("root@ubuntu:~# cat /etc/os-release").is_none());
        assert_eq!(
            HostSystem::login_banner("Welcome to Ubuntu 24.04 LTS"),
            Some(HostSystem::Ubuntu)
        );
    }

    #[cfg(unix)]
    #[test]
    fn missing_mux_is_not_a_new_login() {
        let dir = tempfile::tempdir().unwrap();
        assert!(from_ssh_master(&dir.path().join("missing")).is_none());
    }
}
