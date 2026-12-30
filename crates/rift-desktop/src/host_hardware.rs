//! Hardware identity for the connection list. No utilization counters, polling or
//! background channel. Remote metadata travels with the one OS identification request.
use rift_core::{DriveKind, HostArray, HostDrive, HostHardware, RaidQuery};
use std::{
    process::{Command, Stdio},
    sync::OnceLock,
    time::{Duration, Instant},
};

#[derive(Debug, Default)]
pub struct Identification {
    pub system: Option<crate::host_system::HostSystem>,
    pub hardware: HostHardware,
    /// One round trip during this login. Not a live measurement.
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

fn capacity(n: u64) -> String {
    if n == 0 {
        return String::new();
    }
    let unit = 1024.;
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

// Linux reports the system-visible total in KiB. Keep enough precision for
// large servers and distinguish binary memory units from decimal disk sizes.
fn linux_memory(kib: u64) -> String {
    let mut value = kib as f64;
    let mut unit = "KiB";
    for next in ["MiB", "GiB", "TiB", "PiB", "EiB"] {
        // Promote a value that would otherwise round up to 1024.00.
        if value < 1024.0 - 0.005 {
            break;
        }
        value /= 1024.0;
        unit = next;
    }
    let number = format!("{value:.2}");
    format!(
        "{} {unit}",
        number.trim_end_matches('0').trim_end_matches('.')
    )
}

// lspci also lists the emulated framebuffers of virtual machines. A PCI ID
// or a software adapter is not a useful GPU model, even in a mixed system.
fn usable_gpu(model: &str) -> bool {
    let name = model
        .split(" ×")
        .next()
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    if name.is_empty()
        || matches!(
            name.as_str(),
            "unknown" | "n/a" | "vga" | "display" | "gpu" | "graphics" | "none"
        )
    {
        return false;
    }
    let placeholder = name.split_whitespace().any(|part| {
        let part = part.trim_matches(['[', ']', '(', ')']);
        part == "device"
            || part.split_once(':').is_some_and(|(vendor, device)| {
                [vendor, device]
                    .iter()
                    .all(|v| v.len() == 4 && v.bytes().all(|b| b.is_ascii_hexdigit()))
            })
    });
    !placeholder
        && ![
            "virtio",
            "qemu",
            "qxl",
            "bochs",
            "vmware",
            "virtualbox",
            "vbox",
            "virtual display",
            "virtual video",
            "virtual gpu",
            "parallels",
            "hyper-v",
            "hyperv",
            "aspeed",
            "mgag200",
            "basic display",
            "remote display",
            "basic render",
            "llvmpipe",
            "vgem",
            "cirrus logic gd",
            "虚拟显示",
            "基本显示",
            "远程显示",
            "基本呈现",
        ]
        .iter()
        .any(|s| name.contains(s))
}

fn generation(value: &str) -> Option<String> {
    let text = value.split_whitespace().next()?.to_ascii_uppercase();
    let kind = text.strip_prefix("LP").unwrap_or(&text);
    let suffix = kind.strip_prefix("DDR")?;
    (suffix.is_empty()
        || matches!(
            suffix.as_bytes(),
            [b'1'..=b'9'] | [b'1'..=b'9', b'X' | b'L' | b'U' | b'E']
        ))
    .then_some(text)
}

/// Some MegaRAID virtual drives report the controller SKU as their disk
/// model. The rotational bit of a virtual drive does not describe its members.
pub fn megaraid_model(model: &str) -> Option<&str> {
    model.split_ascii_whitespace().find(|token| {
        let Some((family, ports)) = token.split_once('-') else {
            return false;
        };
        matches!(
            family.as_bytes(),
            [
                b'M' | b'm',
                b'R' | b'r',
                b'8' | b'9',
                b'0'..=b'9',
                b'0'..=b'9',
                b'0'..=b'9'
            ]
        ) && ports.len() <= 8
            && ports.as_bytes().first().is_some_and(u8::is_ascii_digit)
            && ports.ends_with(['i', 'e', 'I', 'E'])
            && ports
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'i' | b'e' | b'I' | b'E'))
    })
}

fn normalize_volumes(drives: &mut rift_core::HostDrives) {
    for disk in &mut drives.devices {
        if megaraid_model(&disk.model).is_none() && disk.array.is_none() {
            continue;
        }
        drives.raid_controller = true;
        if let Some(array) = &disk.array {
            drives.raid.remove("RAID");
            drives.raid.insert(array.level.clone());
        }
        let (count, bytes) = match disk.kind {
            DriveKind::Ssd => (&mut drives.ssd, &mut drives.ssd_bytes),
            DriveKind::Hdd => (&mut drives.hdd, &mut drives.hdd_bytes),
            DriveKind::Unknown => (&mut drives.unknown, &mut drives.unknown_bytes),
            DriveKind::Logical | DriveKind::Virtual => continue,
        };
        // A partial or older cache may not have a byte breakdown. Never
        // synthesize extra capacity from the individual records.
        if *count > 0
            && *bytes >= disk.bytes
            && let Some(total) = drives
                .logical_bytes
                .checked_add(disk.bytes)
                .filter(|n| *n <= i64::MAX as u64)
        {
            *count -= 1;
            *bytes -= disk.bytes;
            drives.logical_bytes = total;
        }
        disk.kind = DriveKind::Logical;
    }
    if drives.devices.iter().any(|d| d.array.is_some())
        && !drives
            .devices
            .iter()
            .any(|d| d.kind == DriveKind::Logical && d.array.is_none())
    {
        drives.raid_query = None;
    }
}

/// Also applied to version 0.2.2 hints before the first paint. A hardware
/// refresh is not required just to hide a PCI placeholder or DIMM part number.
pub fn normalize_cache(data: &mut HostHardware) {
    normalize_volumes(&mut data.drives);
    data.gpu = data
        .gpu
        .split(" / ")
        .filter(|model| usable_gpu(model))
        .collect::<Vec<_>>()
        .join(" / ");
    let mut parts = data.memory.split('·').map(str::trim);
    let first = parts.next().unwrap_or_default();
    let size = first
        .split_once(' ')
        .filter(|(n, unit)| {
            matches!(
                *unit,
                "B" | "KB"
                    | "MB"
                    | "GB"
                    | "TB"
                    | "PB"
                    | "KiB"
                    | "MiB"
                    | "GiB"
                    | "TiB"
                    | "PiB"
                    | "EiB"
            ) && n.parse::<f32>().is_ok_and(|v| v.is_finite() && v > 0.)
        })
        .map(|_| first);
    let kind = generation(first).or_else(|| parts.find_map(generation));
    data.memory = [size, kind.as_deref()]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
}

fn array_level(raw: &str) -> Option<String> {
    let level = raw.to_ascii_lowercase();
    let name = level
        .strip_prefix("raid")
        .unwrap_or(&level)
        .trim()
        .trim_start_matches('-');
    Some(match name {
        n @ ("0" | "1" | "4" | "5" | "6" | "10" | "50" | "60" | "0+1" | "1+0") => {
            format!("RAID {n}")
        }
        "controller" => "RAID".to_string(),
        "mirror" => "镜像".to_string(),
        "parity" => "奇偶校验".to_string(),
        "dual-parity" => "双校验".to_string(),
        "stripe" => "条带".to_string(),
        _ => return None,
    })
}

fn device(raw: &str) -> Option<HostDrive> {
    let mut parts = raw.splitn(4, ' ');
    let mut description = parts.next()?.split(':');
    let kind = match description.next()? {
        "ssd" => DriveKind::Ssd,
        "hdd" => DriveKind::Hdd,
        "virtual" => DriveKind::Virtual,
        "logical" => DriveKind::Logical,
        "unknown" => DriveKind::Unknown,
        _ => return None,
    };
    let array = if kind == DriveKind::Logical {
        description.next().and_then(|tag| {
            let level = array_level(tag).filter(|level| level.starts_with("RAID "))?;
            let members = description.next()?.parse::<u16>().ok()?;
            (description.next().is_none() && members <= 256).then_some(HostArray { level, members })
        })
    } else {
        None
    };
    let system = match parts.next()? {
        "1" => true,
        "0" => false,
        _ => return None,
    };
    let bytes = parts
        .next()?
        .parse()
        .ok()
        .filter(|n| (1..=i64::MAX as u64).contains(n))?;
    let model = parts
        .next()
        .and_then(label)
        .filter(|s| s.len() <= 96)
        .unwrap_or_default();
    Some(HostDrive {
        kind,
        system,
        bytes,
        model,
        array,
    })
}

fn parse(text: &str) -> HostHardware {
    let mut data = HostHardware::default();
    let mut gpu_models: Vec<(String, usize)> = vec![];
    let mut ram = 0;
    let mut total_kib = None;
    let mut ram_type = String::new();
    let mut cores = None;
    for (key, raw) in text.lines().take(256).filter_map(|s| s.split_once(' ')) {
        let Some(value) = label(raw) else { continue };
        let count = || value.parse::<u64>().ok().filter(|n| *n > 0);
        match key {
            "cpu" if data.cpu.is_empty() => data.cpu = value,
            "cpu-cores" => data.cpu_cores = count().filter(|n| *n <= 1_048_576).map(|n| n as u32),
            "cpu-threads" => {
                data.cpu_threads = count().filter(|n| *n <= 1_048_576).map(|n| n as u32)
            }
            "cpu-sockets" => data.cpu_sockets = count().filter(|n| *n <= 4096).map(|n| n as u32),
            "drive" if data.drives.devices.len() < 128 => {
                if let Some(disk) = device(&value) {
                    data.drives.devices.push(disk);
                }
            }
            "raid-controller" => data.drives.raid_controller = value == "yes",
            "raid-query" => {
                data.drives.raid_query = match value.as_str() {
                    "denied" => Some(RaidQuery::Denied),
                    "missing" => Some(RaidQuery::Missing),
                    "incomplete" => Some(RaidQuery::Incomplete),
                    _ => None,
                }
            }
            "array" if data.drives.arrays.len() < 64 => {
                let mut info = value.split_whitespace();
                if let Some(level) = info.next().and_then(array_level) {
                    data.drives.raid.insert(level.clone());
                    let members = info.next().and_then(|s| s.parse().ok()).unwrap_or(0);
                    data.drives.arrays.push(HostArray { level, members });
                }
            }
            "gpu" if usable_gpu(&value) => {
                if let Some((_, n)) = gpu_models.iter_mut().find(|(s, _)| s == &value) {
                    *n += 1;
                } else if gpu_models.len() < 4 {
                    gpu_models.push((value, 1));
                }
            }
            "gpu-cores" => cores = count().filter(|v| *v < 4096),
            "ram-total-kib" if total_kib.is_none() => {
                total_kib = count().filter(|n| n.checked_mul(1024).is_some());
            }
            // macOS and Windows use bytes. Older Linux probes emitted this
            // key twice, first for MemTotal and then for the DIMM inventory.
            "ram" if ram == 0 => ram = count().unwrap_or_default(),
            "ram-type" => ram_type = generation(&value).unwrap_or_default(),
            "drives" => {
                let mut counts = value.split_whitespace().map(str::parse::<u16>);
                if let (Some(Ok(ssd)), Some(Ok(hdd)), Some(Ok(unknown)), None) =
                    (counts.next(), counts.next(), counts.next(), counts.next())
                {
                    data.drives.ssd = ssd;
                    data.drives.hdd = hdd;
                    data.drives.unknown = unknown;
                }
            }
            "drive-bytes" => {
                let mut sizes = value.split_whitespace().map(str::parse::<u64>);
                if let (Some(Ok(ssd)), Some(Ok(hdd)), Some(Ok(unknown)), Some(Ok(logical)), None) = (
                    sizes.next(),
                    sizes.next(),
                    sizes.next(),
                    sizes.next(),
                    sizes.next(),
                ) && [ssd, hdd, unknown, logical]
                    .iter()
                    .all(|v| *v <= i64::MAX as u64)
                {
                    data.drives.ssd_bytes = ssd;
                    data.drives.hdd_bytes = hdd;
                    data.drives.unknown_bytes = unknown;
                    data.drives.logical_bytes = logical;
                }
            }
            "raid" => {
                if let Some(level) = array_level(&value) {
                    data.drives.raid.insert(level);
                }
            }
            _ => {}
        }
    }
    if data.drives.raid.remove("RAID") {
        data.drives.raid_controller = true;
        if data.drives.raid.is_empty() {
            data.drives.raid.insert("RAID".into());
        }
    }
    normalize_volumes(&mut data.drives);
    if !data.drives.raid_controller && data.drives.raid_query == Some(RaidQuery::Missing) {
        data.drives.raid_query = None;
    }
    data.drives.devices.sort_by_key(|disk| !disk.system);
    data.gpu = gpu_models
        .into_iter()
        .filter_map(|(name, n)| {
            if n > 1 {
                Some(format!("{name} ×{n}"))
            } else if name == data.cpu && name.starts_with("Apple M") {
                cores.map(|count| format!("{count} 核集成图形"))
            } else {
                Some(name)
            }
        })
        .collect::<Vec<_>>()
        .join(" / ");
    let size = total_kib.map(linux_memory).unwrap_or_else(|| capacity(ram));
    data.memory = [size, ram_type]
        .into_iter()
        .filter(|v| !v.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    data
}

/// Launch from a worker thread on first showing the list, never during painting.
pub fn local() -> &'static HostHardware {
    static LOCAL: OnceLock<HostHardware> = OnceLock::new();
    LOCAL.get_or_init(|| read_local().unwrap_or_default())
}

const SCRIPT: &str = concat!(
    "# rift-host-info-v2\n",
    include_str!("host_megaraid.sh"),
    "\n",
    include_str!("host_raid.sh"),
    "\n",
    include_str!("host_hardware.sh"),
);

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
    let mut stdout = child.stdout.take()?;
    // Drain output while the process is running. A large inventory may
    // exceed the Windows anonymous pipe buffer before PowerShell exits.
    let reader = std::thread::spawn(move || {
        use std::io::Read;
        let mut bytes = Vec::new();
        (&mut stdout).take(32768).read_to_end(&mut bytes).ok()?;
        Some(bytes)
    });
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                let result = reader.join().ok()??;
                return Some(parse(&String::from_utf8_lossy(&result)));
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

/// The reference only upgrades an already authenticated connection. The fixed
/// script runs on the target; it never enters the visible terminal or history.
pub fn from_ssh(session: &rift_ssh::SessionRef) -> Option<Identification> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let connection = session.upgrade().ok()?;
    let command = format!(
        "/bin/sh -c '{}' rift login || ver",
        SCRIPT.replace('\'', "'\\''")
    );
    rift_ssh::runtime().ok()?.block_on(async {
        let mut buffer = vec![0u8; 32 * 1024];
        let mut len = 0;
        let mut initial_rtt = None;
        let mut sent = None;
        let receive = async {
            let mut stream = connection.exec(&command).await.ok()?.into_stream();
            while len < buffer.len() {
                let n = stream.read(&mut buffer[len..]).await.ok()?;
                if n == 0 {
                    break;
                }
                len += n;
                let body = &buffer[..len];
                if sent.is_none() && body.ends_with(b"rift-ready\n") {
                    sent = Some((Instant::now(), len));
                    stream.write_all(b"info\n").await.ok()?;
                    stream.flush().await.ok()?;
                } else if let Some((start, offset)) = sent
                    && initial_rtt.is_none()
                    && body[offset..].starts_with(b"rift-ack\n")
                {
                    initial_rtt = Some(start.elapsed());
                }
                if body.ends_with(b"rift-end\n") {
                    break;
                }
            }
            Some(())
        };
        let _ = tokio::time::timeout(Duration::from_secs(8), receive).await;
        reply(&buffer[..len], true, initial_rtt)
    })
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
    let mut buffer = vec![0u8; 32 * 1024];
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
    reply(&buffer[..len], remote, initial_rtt)
}

fn reply(buffer: &[u8], remote: bool, initial_rtt: Option<Duration>) -> Option<Identification> {
    let reply = String::from_utf8_lossy(buffer);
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

#[cfg(all(test, unix))]
#[path = "host_megaraid_tests.rs"]
mod megaraid_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use rift_core::HostDrives;

    #[test]
    fn hardware_uses_whole_disk_counts_and_memory_generation_only() {
        let info = parse(
            "cpu AMD Ryzen 9 9950X 16-Core Processor\ngpu NVIDIA GeForce RTX 4090\ngpu Device 1234:1111\ngpu NVIDIA GeForce RTX 4090\nram 68719476736\nram-type DDR5\nram-model HX-6000\ndrives 2 1 0\n",
        );
        assert_eq!(info.cpu, "AMD Ryzen 9 9950X 16-Core Processor");
        assert_eq!(info.gpu, "NVIDIA GeForce RTX 4090 ×2");
        assert_eq!(info.memory, "64 GB · DDR5");
        assert_eq!(info.drives.count(), 3);
        let mac = parse(
            "cpu Apple M5 Pro\ngpu Apple M5 Pro\ngpu-cores 16\nram 25769803776\nram-type LPDDR5X\ndrives 1 0 0\n",
        );
        assert_eq!(mac.memory, "24 GB · LPDDR5X");
        assert_eq!(mac.gpu, "16 核集成图形");
        assert_eq!(mac.drives.count(), 1);
        let vm = parse(
            "cpu AMD Ryzen 9 9950X\ngpu Device 1234:1111\nram 17179869184\nram-model MTC20C2085S1EC48BA1\ndisk QEMU HARDDISK\nbytes 299759390720\nvolume 18000000000\n",
        );
        assert!(vm.gpu.is_empty());
        assert_eq!(vm.memory, "16 GB");
        assert_eq!(vm.drives.count(), 0);
        for raw in ["0", "-1", "4294967296", "NaN"] {
            assert_eq!(parse(&format!("drives {raw} 0 0")).drives.count(), 0);
        }
    }

    #[test]
    fn linux_uses_the_kernel_total_with_binary_units_and_keeps_it_on_reload() {
        // Model an incomplete DIMM inventory and a larger alternative. Neither
        // order nor taking the larger of two values establishes MemTotal.
        for extra in ["ram 1236950581248", "ram 2199023255552", "ram 0", ""] {
            for input in [
                format!("ram-total-kib 2104533975\n{extra}\nram-type DDR4\n"),
                format!("{extra}\nram-type DDR4\nram-total-kib 2104533975\n"),
            ] {
                let mut data = parse(&input);
                assert_eq!(data.memory, "1.96 TiB · DDR4");
                normalize_cache(&mut data);
                assert_eq!(data.memory, "1.96 TiB · DDR4");
            }
        }
        for (kib, label) in [
            (131_584u64, "128.5 MiB"),
            (16_777_216, "16 GiB"),
            (134_217_728, "128 GiB"),
            (1_073_741_823, "1 TiB"),
            (2_147_483_648, "2 TiB"),
        ] {
            let mut data = parse(&format!("ram-total-kib {kib}"));
            assert_eq!(data.memory, label);
            normalize_cache(&mut data);
            assert_eq!(data.memory, label);
        }
        for bad in ["0", "NaN", "-1", "2.5", "18446744073709551615"] {
            assert!(parse(&format!("ram-total-kib {bad}")).memory.is_empty());
        }
        // Old replies used the same key for the kernel total and then the DIMMs.
        assert_eq!(parse("ram 68719476736\nram 34359738368\n").memory, "64 GB");
    }

    #[test]
    #[cfg(unix)]
    fn linux_ssh_ignores_partial_duplicate_and_overreported_firmware_memory() {
        let tmp = tempfile::tempdir().unwrap();
        let meminfo = tmp.path().join("meminfo");
        let script = SCRIPT
            .replace("/proc/meminfo", "\"$meminfo_fixture\"")
            .replace("/sys/", "\"$fixture\"/sys/")
            .replace("/proc/", "\"$fixture\"/proc/");
        let read = |input: &str, slots: u32, pages: &str, expected: &str| {
            std::fs::write(&meminfo, input).unwrap();
            let fixture = r#"
uname() { echo Linux; }
lscpu() { echo '0,0'; }
findmnt() { echo /dev/root; }
lsblk() { :; }
lspci() { :; }
getconf() {
    case "$1" in
        _PHYS_PAGES) printf '%s\n' "$pages";;
        PAGE_SIZE) echo 65536;;
        *) return 1;;
    esac
}
udevadm() {
    i=0
    while [ "$i" -lt "$slots" ]; do
        printf 'MEMORY_DEVICE_%s_SIZE=68719476736\nMEMORY_DEVICE_%s_TYPE=DDR4\n' "$i" "$i"
        i=$((i+1))
    done
}
"#;
            let mut command = Command::new("/bin/sh");
            command
                .env("meminfo_fixture", &meminfo)
                .env("fixture", tmp.path())
                .env("slots", slots.to_string())
                .env("pages", pages)
                .args(["-c", &format!("{fixture}\n{script}"), "rift", "login"]);
            let result = identify(command, true).expect("complete SSH inventory");
            assert!(result.initial_rtt.is_some());
            assert_eq!(result.hardware.memory, expected);
        };
        let input = "MemFree: 9000000 kB\nMemTotal:   2104533975 kB\nMemAvailable: 2000000000 kB\nSwapTotal: 8000000 kB\n";
        for slots in [18, 32, 64] {
            read(input, slots, "131072", "1.96 TiB · DDR4");
        }
        read(input, 0, "", "1.96 TiB");
        read("MemTotal: 0 kB\n", 18, "undefined", "DDR4");
        read("MemTotal: 1024 MB\n", 18, "", "DDR4");
        read("MemAvailable: 1234 kB\n", 0, "", "");
        // No mounted procfs. 131072 physical pages of 64 KiB each.
        read("", 18, "131072", "8 GiB · DDR4");
    }

    #[test]
    fn disk_types_and_raid_levels_are_orthogonal() {
        let host = parse(
            "drives 2 4 1\nraid raid1\nraid 1\nraid RAID5\nraid linear\nraid controller\nraid garbage\n",
        );
        assert_eq!(host.drives.count(), 7);
        assert_eq!(host.drives.ssd, 2);
        assert_eq!(host.drives.hdd, 4);
        assert_eq!(host.drives.unknown, 1);
        assert_eq!(
            host.drives.raid,
            ["RAID 1", "RAID 5"].into_iter().map(String::from).collect()
        );
        let ctl = parse("raid controller\n");
        assert_eq!(ctl.drives.count(), 0);
        assert!(ctl.drives.raid.contains("RAID"));
        let spaces = parse("drives 0 2 0\nraid mirror\nraid stripe\n");
        assert!(spaces.drives.raid.contains("镜像"));
        assert!(spaces.drives.raid.contains("条带"));
        assert!(!spaces.drives.raid.contains("RAID 1"));
    }

    #[test]
    #[cfg(unix)]
    fn shell_counts_members_without_mistaking_partitions_arrays_or_vms_for_ssds() {
        let fixture = r#"
uname() { echo Linux; }
udevadm() { :; }
lscpu() { printf '0,0\n0,0\n0,1\n0,1\n1,0\n1,0\n'; }
lsblk() {
   cat <<'DRIVES'
nvme0n1 disk 4096 0 NVMe
nvme0n1p1 part 4096 0 part
md0 raid1 4000 0
nvme0n1 disk 4096 0 NVMe
nvme1n1 disk 4096 0 NVMe
md0 raid1 4000 0
sda disk 16384 1 Sata
sdb disk 4096 1 QEMU\x20HARDDISK
sdc disk 4096 0 RAID\x2010
sdd disk 4096 1 MegaRAID\x209361
sde disk 4096 0 LOGICAL\x20VOLUME
vda disk 4096 0
loop0 loop 1024 0
zram0 disk 4096 0
sdf disk 0 1
DRIVES
}
"#;
        let mut command = Command::new("/bin/sh");
        command.args(["-c", &format!("{fixture}\n{SCRIPT}"), "rift"]);
        let hardware = identify(command, false).unwrap().hardware;
        assert_eq!(hardware.cpu_cores, Some(3));
        assert_eq!(hardware.cpu_sockets, Some(2));
        assert_eq!(hardware.cpu_threads, Some(6));
        let drives = hardware.drives;
        assert_eq!((drives.ssd, drives.hdd, drives.unknown), (2, 1, 2));
        assert_eq!(drives.ssd_bytes, 8192);
        assert_eq!(drives.hdd_bytes, 16384);
        assert_eq!(drives.unknown_bytes, 8192);
        assert_eq!(drives.logical_bytes, 3 * 4096);
        assert!(drives.raid_controller);
        for layout in ["RAID 1", "RAID 10"] {
            assert!(drives.raid.contains(layout), "{drives:?}");
        }
    }

    #[test]
    #[cfg(unix)]
    fn linux_root_and_two_data_disks_count_once_across_lvm_and_bind_mounts() {
        let fixture = r#"
uname() { echo Linux; }
udevadm() { :; }
lscpu() { awk 'BEGIN {for (s=0;s<2;s++) for (i=0;i<32;i++) for(j=0;j<2;j++) print s "," i}'; }
findmnt() { echo /dev/mapper/vg-root; }
lsblk() {
   case "$1" in
       -s*) [ "$3" = /dev/mapper/vg-root ] || return
            printf 'dm-0 lvm 475000000000 0\nsda3 part 477000000000 0\nsda disk 480000000000 0 System\\x20SSD\n'
            return;;
   esac
   cat <<'DRIVES'
loop0 loop 67108864 0
sdb disk 18000000000000 1 Data
sdb1 part 17999999990000 1
sdc disk 7680000000000 0 Data2
sdc1 part 7679999999000 0
sdc1 part 7679999999000 0
sdc1 part 7679999999000 0
sda disk 480000000000 0 System\x20SSD
sda1 part 1000000000 0
sda2 part 1000000000 0
sda3 part 477000000000 0
dm-0 lvm 475000000000 0
DRIVES
}
"#;
        let mut command = Command::new("/bin/sh");
        command.args(["-c", &format!("{fixture}\n{SCRIPT}"), "rift"]);
        let host = identify(command, false).unwrap().hardware;
        assert_eq!(
            (host.cpu_sockets, host.cpu_cores, host.cpu_threads),
            (Some(2), Some(64), Some(128))
        );
        let disks = host.drives;
        assert_eq!(disks.total_bytes(), 26_160_000_000_000);
        assert_eq!(disks.devices.len(), 3);
        assert_eq!(disks.devices.iter().filter(|d| d.system).count(), 1);
        assert_eq!(disks.devices[0].model, "System SSD");
        assert!(disks.devices[0].system);
        assert_eq!(disks.devices[0].bytes, 480_000_000_000);
    }

    #[cfg(unix)]
    fn controller_output(rows: &str) -> HostDrives {
        let script = format!(
            "{}\nrift_raid_table <<'CONTROLLER'\n{rows}\nCONTROLLER\n",
            include_str!("host_raid.sh")
        );
        let result = Command::new("/bin/sh")
            .args(["-c", &script])
            .output()
            .unwrap();
        assert!(result.status.success(), "{:?}", result.stderr);
        let out = String::from_utf8(result.stdout).unwrap();
        assert!(!out.contains("secret-label"));
        parse(&out).drives
    }

    #[test]
    #[cfg(unix)]
    fn array_members_are_scoped_by_controller_and_ignore_spares_and_virtual_volumes() {
        let d = controller_output(
            r#"Controller = 0
DG/VD TYPE State Access Name
0/0 RAID1 Optl RW secret-label
0/1 RAID1 Optl RW volume2
EID:Slt DID State DG Size
32:0 20 Onln 0 480GB
32:1 21 Onln 0 480GB
32:1 21 Onln 0 480GB
32:2 22 DHS 0 480GB
32:3 23 GHS - 480GB
Controller = 1
0/0 RAID5 Optl RW disk
32:0 20 Onln 0 6TB
32:1 21 Onln 0 6TB
32:2 22 Onln 0 6TB
32:3 23 Rbld 0 6TB"#,
        );
        let arrays = |d: HostDrives| {
            d.arrays
                .into_iter()
                .map(|a| (a.level, a.members))
                .collect::<Vec<_>>()
        };
        assert_eq!(arrays(d), [("RAID 1".into(), 2), ("RAID 5".into(), 4)]);
        let hp = controller_output(
            "Smart Array P440ar\n array A\n  logicaldrive 1 (500 GB, RAID 1, OK)\n  physicaldrive 1I:1:1\n  physicaldrive 1I:1:2\n  physicaldrive 1I:1:3 (spare)\n unassigned\n  physicaldrive 1I:1:4",
        );
        assert_eq!(arrays(hp), [("RAID 1".into(), 2)]);
        let mega = controller_output(
            "Virtual Drive: 0 (Target Id: 0)\nRAID Level : Primary-1, Secondary-0, RAID Level Qualifier-0\nNumber Of Drives per span: 2\nSpan Depth : 2",
        );
        assert_eq!(arrays(mega), [("RAID 10".into(), 4)]);
        assert_eq!(
            controller_output("Permission denied").raid_query,
            Some(RaidQuery::Denied)
        );
        assert_eq!(
            controller_output("not an inventory").raid_query,
            Some(RaidQuery::Incomplete)
        );
    }

    #[test]
    fn cached_labels_and_pci_fallbacks_do_not_expose_non_devices() {
        for value in [
            "Device 1234:1111",
            "Device 1111",
            "1234:1111",
            "Red Hat, Inc. Virtio GPU",
            "Red Hat, Inc. QXL paravirtual graphic card",
            "VMware SVGA II Adapter",
            "VirtualBox Graphics Adapter",
            "ASPEED Graphics Family",
            "Microsoft Basic Display Adapter",
            "Microsoft 基本显示适配器",
            "Bochs VGA",
            "Intel Corporation Device 46a6",
            "llvmpipe (LLVM 20)",
        ] {
            assert!(!usable_gpu(value), "{value}");
            let mut old = HostHardware {
                gpu: value.into(),
                memory: "16 GB · DDR4 · PART-NUMBER".into(),
                ..Default::default()
            };
            normalize_cache(&mut old);
            assert!(old.gpu.is_empty(), "{value}");
            assert_eq!(old.memory, "16 GB · DDR4");
        }
        let mut old = HostHardware {
            gpu: "Device 1234:1111 / NVIDIA RTX 5000 ×2".into(),
            memory: "24 GB · 统一内存".into(),
            ..Default::default()
        };
        normalize_cache(&mut old);
        assert_eq!(old.gpu, "NVIDIA RTX 5000 ×2");
        assert_eq!(old.memory, "24 GB");
        for value in [
            "AMD Radeon RX 7900 XTX",
            "16 核集成图形",
            "Intel UHD Graphics 770",
            "NVIDIA A100-SXM4-80GB",
            "Intel Arc B580",
        ] {
            assert!(usable_gpu(value), "{value}");
        }
    }

    #[test]
    fn upgrades_old_controller_hints_without_adding_capacity_or_guessing_the_level() {
        let drives = serde_json::from_str(
            r#"{
            "ssd":2,"hdd":1,"ssd_bytes":8158961467392,"hdd_bytes":17999671066624,
            "raid_query":"missing","raid_controller":true,
            "devices":[
                {"kind":"ssd","system":true,"bytes":479559942144,"model":"MR9560-8i"},
                {"kind":"hdd","system":false,"bytes":17999671066624,"model":"MR9560-8i"},
                {"kind":"ssd","system":false,"bytes":7679401525248,"model":"MR9560-8i"}
            ]}"#,
        )
        .unwrap();
        let mut data = HostHardware {
            drives,
            ..Default::default()
        };
        normalize_cache(&mut data);
        let d = &data.drives;
        assert_eq!(d.logical_bytes, 26_158_632_534_016);
        assert_eq!(d.total_bytes(), d.logical_bytes);
        assert_eq!(d.count(), 0);
        assert!(
            d.devices
                .iter()
                .all(|d| d.kind == DriveKind::Logical && d.array.is_none())
        );
        assert!(d.devices[0].system && d.raid.is_empty());
        let normalized = data.clone();
        normalize_cache(&mut data);
        assert_eq!(data, normalized);
        for name in [
            "SSD",
            "MR9560",
            "MR9560-8inches",
            "SSD-MR9560-8i",
            "MR1234-8i",
        ] {
            assert_eq!(megaraid_model(name), None);
        }
        assert_eq!(megaraid_model("Broadcom MR9460-16i"), Some("MR9460-16i"));
        for bad in [
            "logical:raid300:3",
            "logical:raid1:300",
            "logical:raid6:NaN",
            "logical:raid0:1:4",
        ] {
            let disk = device(&format!("{bad} 0 1000000000 Controller")).unwrap();
            assert!(disk.array.is_none());
        }
    }

    #[test]
    fn missing_and_invalid_fields_are_not_made_up() {
        let info = parse(
            "cpu \x1b[31mignored\ngpu unknown\nram 0\nbytes -2\nram-model To be filled by O.E.M.\nserial private\n",
        );
        assert_eq!(info, HostHardware::default());
        assert_eq!(parse("cpu VM\nvolume 90000000000\n").drives.count(), 0);
        assert!(parse(&format!("gpu {}", "X".repeat(257))).gpu.is_empty());
        assert!(parse("cpu \u{202e}text").cpu.is_empty());
    }

    #[test]
    fn partial_or_failed_ssh_reply_cannot_replace_hardware() {
        assert!(reply(b"", true, None).is_none());
        let result = reply(
            b"Linux\nID=ubuntu\nrift-hardware\ncpu damaged",
            true,
            Some(Duration::from_millis(33)),
        )
        .unwrap();
        assert_eq!(result.hardware, HostHardware::default());
        assert_eq!(result.initial_rtt, Some(Duration::from_millis(33)));
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn single_login_echo_exits_and_local_models_are_cached() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", SCRIPT, "rift", "login"]);
        let result = identify(command, true).expect("system reply");
        assert!(result.initial_rtt.is_some());
        assert!(!result.hardware.memory.is_empty(), "{result:?}");
        assert_eq!(result.hardware.drives, local().drives);
        let cached = local();
        assert!(std::ptr::eq(cached, local()));
        assert_eq!(result.hardware.cpu, cached.cpu);
    }
}
