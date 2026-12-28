//! Hardware identity for the connection list. No utilization counters, polling or
//! background channel. Remote metadata travels with the one OS identification request.
use rift_core::HostHardware;
use std::{
    process::{Command, Stdio},
    sync::OnceLock,
    time::{Duration, Instant},
};

#[derive(Debug, Default)]
pub struct Identification {
    pub system: Option<crate::host_system::HostSystem>,
    pub hardware: HostHardware,
    /// One round trip after login; never persisted or presented as live data.
    pub initial_rtt: Option<Duration>,
}

fn label(s: &str) -> Option<String> {
    if s.len() > 160 || s.chars().any(|c| {
        c.is_control() && c != '\t'
            || matches!(c, '\u{200b}'..='\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
    }) {
        return None;
    }
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if matches!(
        s.to_ascii_lowercase().as_str(),
        "" | "unknown"
            | "n/a"
            | "none"
            | "not specified"
            | "to be filled by o.e.m."
            | "default string"
    ) {
        return None;
    }
    Some(s)
}

fn capacity(n: u64, memory: bool) -> String {
    if n == 0 {
        return String::new();
    }
    let unit = if memory { 1024. } else { 1000. };
    let mut value = n as f64;
    let mut suffix = "B";
    for name in ["KB", "MB", "GB", "TB", "PB"] {
        if value < unit {
            break;
        }
        suffix = name;
        value /= unit;
    }
    let digits = format!("{value:.1}");
    format!("{} {suffix}", digits.trim_end_matches(".0"))
}

fn parse(text: &str) -> HostHardware {
    let mut data = HostHardware::default();
    let mut gpu_models: Vec<(String, usize)> = vec![];
    let mut ram = 0;
    let mut ram_type = String::new();
    let mut ram_part = String::new();
    let mut cores = None;
    let (mut bytes, mut volume) = (0, 0);
    for (key, raw) in text.lines().take(48).filter_map(|s| s.split_once(' ')) {
        let Some(value) = label(raw) else { continue };
        let count = || value.parse::<u64>().ok().filter(|n| *n > 0);
        match key {
            "cpu" if data.cpu.is_empty() => data.cpu = value,
            "gpu" => {
                if let Some((_, n)) = gpu_models.iter_mut().find(|(s, _)| s == &value) {
                    *n += 1;
                } else if gpu_models.len() < 4 {
                    gpu_models.push((value, 1));
                }
            }
            "gpu-cores" => cores = count().filter(|v| *v < 4096),
            "ram" => ram = count().unwrap_or(ram),
            "ram-type" => ram_type = value,
            "ram-model" => ram_part = value,
            "disk" => data.disk = value,
            "bytes" => bytes = count().unwrap_or(0),
            "volume" => volume = count().unwrap_or(0),
            _ => {}
        }
    }
    if data.cpu.starts_with("Apple M") && ram_type.is_empty() {
        ram_type = "统一内存".into();
    }
    data.gpu = gpu_models
        .into_iter()
        .map(|(name, n)| {
            if n > 1 {
                format!("{name} ×{n}")
            } else if let Some(cores) = cores
                && name == data.cpu
                && name.starts_with("Apple M")
            {
                format!("{cores} 核集成图形")
            } else {
                name
            }
        })
        .collect::<Vec<_>>()
        .join(" / ");
    data.memory = [capacity(ram, true), ram_type, ram_part]
        .into_iter()
        .filter(|v| !v.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    if bytes != 0 {
        if !data.disk.is_empty() {
            data.disk.push_str(" · ");
        }
        data.disk.push_str(&capacity(bytes, false));
    } else if data.disk.is_empty() && volume > 0 {
        data.disk = format!("系统卷 · {}", capacity(volume, false));
    }
    data
}

/// Launch from a worker thread on first showing the list, never during painting.
pub fn local() -> &'static HostHardware {
    static LOCAL: OnceLock<HostHardware> = OnceLock::new();
    LOCAL.get_or_init(|| read_local().unwrap_or_default())
}

#[cfg(unix)]
const SCRIPT: &str = include_str!("host_hardware.sh");

#[cfg(unix)]
fn read_local() -> Option<HostHardware> {
    let mut command = Command::new("/bin/sh");
    command.args(["-c", SCRIPT, "rift"]);
    identify(command, false).map(|result| result.hardware)
}

#[cfg(windows)]
fn read_local() -> Option<HostHardware> {
    use std::{os::windows::process::CommandExt, path::PathBuf};
    let exe = PathBuf::from(std::env::var_os("SystemRoot")?)
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut child = Command::new(exe)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            include_str!("host_hardware.ps1"),
        ])
        .creation_flags(0x08000000)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                let result = child.wait_with_output().ok()?;
                return Some(parse(&String::from_utf8_lossy(&result.stdout)));
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[cfg(unix)]
pub fn from_ssh_master(socket: &std::path::Path) -> Option<Identification> {
    let mut command = crate::host_system::master_command(socket);
    // Only fixed code is sent. A disappearing control socket cannot trigger a new login.
    command.arg(format!(
        "/bin/sh -c '{}' rift login || ver",
        SCRIPT.replace('\'', "'\\''")
    ));
    identify(command, true)
}

#[cfg(unix)]
fn identify(mut command: Command, remote: bool) -> Option<Identification> {
    use std::{
        io::{Read, Write},
        os::{fd::OwnedFd, unix::net::UnixStream},
    };
    let (mut reader, writer) = UnixStream::pair().ok()?;
    let mut child = command
        .stdin(if remote {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::from(OwnedFd::from(writer)))
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    drop(command);
    let deadline = Instant::now() + Duration::from_secs(6);
    let mut buffer = [0u8; 8192];
    let mut len = 0;
    let mut request = None;
    let mut initial_rtt = None;
    // Drain this single bounded reply while the client is alive. Don't wait on
    // a full pipe or retain a subprocess if a remote command stalls.
    while len < buffer.len() {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        if reader.set_read_timeout(Some(remaining)).is_err() {
            break;
        }
        let Ok(n) = reader.read(&mut buffer[len..]) else {
            break;
        };
        if n == 0 {
            break;
        }
        len += n;
        let body = &buffer[..len];
        if remote && request.is_none() && body.ends_with(b"rift-ready\n") {
            let Some(mut input) = child.stdin.take() else {
                break;
            };
            request = Some((Instant::now(), len));
            if input.write_all(b"info\n").is_err() {
                break;
            }
        } else if let Some((start, offset)) = request
            && initial_rtt.is_none()
            && body[offset..].starts_with(b"rift-ack\n")
        {
            initial_rtt = Some(start.elapsed());
        }
        if body.ends_with(b"rift-end\n") {
            break;
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    let reply = String::from_utf8_lossy(&buffer[..len]);
    let (os, raw) = reply.split_once("rift-hardware\n").unwrap_or((&reply, ""));
    let system = crate::host_system::system_reply(os);
    if system.is_none() && remote {
        return None;
    }
    let hardware = raw
        .strip_suffix("rift-end\n")
        .map(parse)
        .unwrap_or_default();
    Some(Identification {
        system,
        hardware,
        initial_rtt,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn product_names_and_capacities_not_utilization() {
        let info = parse(
            "cpu AMD Ryzen 9 9950X 16-Core Processor\ngpu NVIDIA GeForce RTX 4090\ngpu NVIDIA GeForce RTX 4090\nram 68719476736\nram-type DDR5\nram-model HX-6000\ndisk Samsung SSD 990 PRO\nbytes 2000398934016\n",
        );
        assert_eq!(info.cpu, "AMD Ryzen 9 9950X 16-Core Processor");
        assert_eq!(info.gpu, "NVIDIA GeForce RTX 4090 ×2");
        assert_eq!(info.memory, "64 GB · DDR5 · HX-6000");
        assert_eq!(info.disk, "Samsung SSD 990 PRO · 2 TB");
        let mac = parse(
            "cpu Apple M4 Pro\ngpu Apple M4 Pro\ngpu-cores 20\nram 25769803776\ndisk APPLE SSD AP1024Z\nbytes 1000555581440\n",
        );
        assert_eq!(mac.memory, "24 GB · 统一内存");
        assert_eq!(mac.gpu, "20 核集成图形");
        assert_eq!(mac.disk, "APPLE SSD AP1024Z · 1 TB");
    }

    #[test]
    fn missing_and_invalid_fields_are_not_made_up() {
        let info = parse(
            "cpu \x1b[31mignored\ngpu unknown\nram 0\nbytes -2\nram-model To be filled by O.E.M.\nserial private\n",
        );
        assert_eq!(info, HostHardware::default());
        assert_eq!(
            parse("cpu VM\ngpu Arc A770\nvolume 90000000000\n").disk,
            "系统卷 · 90 GB"
        );
        assert!(parse(&format!("gpu {}", "X".repeat(257))).gpu.is_empty());
        assert!(parse("cpu \u{202e}text").cpu.is_empty());
    }

    #[test]
    #[cfg(unix)]
    fn failed_socket_cannot_reconnect() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(from_ssh_master(&tmp.path().join("gone")).is_none());
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn single_login_echo_exits_and_local_models_are_cached() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", SCRIPT, "rift", "login"]);
        let result = identify(command, true).expect("system reply");
        assert!(result.initial_rtt.is_some());
        assert!(!result.hardware.memory.is_empty(), "{result:?}");
        assert!(!result.hardware.disk.is_empty(), "{result:?}");
        let cached = local();
        assert!(std::ptr::eq(cached, local()));
        assert_eq!(result.hardware.cpu, cached.cpu);
    }
}
