//! Resource readings for the connection list. Keep samplers off the UI thread.
use std::path::Path;
use std::time::Duration;
use sysinfo::{DiskRefreshKind, Disks, System};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reading {
    pub cpu: Option<u8>,
    pub gpu: Option<u8>,
    pub memory: Option<u8>,
    pub disk: Option<u8>,
    pub latency: Option<Duration>,
}

/// Socket paths identify individual authenticated sessions, including their jumps.
/// No destination, password or connection arguments are needed to sample a host.
#[derive(Clone, Eq, Hash, PartialEq)]
pub enum Source {
    Local,
    #[cfg(unix)]
    Ssh(std::path::PathBuf),
}

pub type Sampler = Box<dyn FnMut() -> Option<Reading> + Send>;

impl Source {
    pub fn open(&self) -> Option<Sampler> {
        match self {
            Source::Local => {
                let mut system = System::new();
                system.refresh_cpu_usage();
                std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL);
                Some(Box::new(move || Some(local(&mut system))))
            }
            #[cfg(unix)]
            Source::Ssh(socket) => {
                let mut channel = ssh::Channel::open(crate::host_system::master_command(socket))?;
                Some(Box::new(move || channel.sample()))
            }
        }
    }
}

fn utilization(used: u64, total: u64) -> Option<u8> {
    (total != 0 && used <= total).then(|| (100. * used as f64 / total as f64).round() as u8)
}

fn local(system: &mut System) -> Reading {
    system.refresh_cpu_usage();
    system.refresh_memory();
    let cpu = system.global_cpu_usage();
    let disks = Disks::new_with_refreshed_list_specifics(DiskRefreshKind::nothing().with_storage());
    #[cfg(windows)]
    let root = std::path::PathBuf::from(
        std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into()) + "\\",
    );
    #[cfg(not(windows))]
    let root = Path::new("/");
    let disk = disks
        .list()
        .iter()
        .find(|d| d.mount_point() == root)
        .and_then(|d| {
            let total = d.total_space();
            utilization(total.checked_sub(d.available_space())?, total)
        });
    Reading {
        cpu: (cpu.is_finite() && !system.cpus().is_empty())
            .then(|| cpu.round().clamp(0., 100.) as u8),
        memory: utilization(system.used_memory(), system.total_memory()),
        disk,
        gpu: local_gpu(),
        latency: None,
    }
}

fn percent(value: &str) -> Option<u8> {
    value.trim().parse::<u8>().ok().filter(|&n| n <= 100)
}

#[cfg(target_os = "macos")]
fn local_gpu() -> Option<u8> {
    let info = std::process::Command::new("/usr/sbin/ioreg")
        .args(["-r", "-c", "IOAccelerator", "-d", "1"])
        .output()
        .ok()?;
    let data = String::from_utf8_lossy(&info.stdout);
    data.split("\"Device Utilization %\"=")
        .skip(1)
        .filter_map(|v| percent(v.split(|c: char| !c.is_ascii_digit()).next()?))
        .max()
}

#[cfg(not(target_os = "macos"))]
fn local_gpu() -> Option<u8> {
    #[cfg(not(target_os = "linux"))]
    let gpu: Option<u8> = None;
    #[cfg(target_os = "linux")]
    let gpu = std::fs::read_dir("/sys/class/drm").ok().and_then(|cards| {
        cards
            .flatten()
            .filter_map(|card| {
                let value =
                    std::fs::read_to_string(card.path().join("device/gpu_busy_percent")).ok()?;
                percent(&value)
            })
            .max()
    });
    gpu.max(nvidia_usage())
}

#[cfg(not(target_os = "macos"))]
fn nvidia_usage() -> Option<u8> {
    use std::process::{Command, Stdio};
    #[cfg(windows)]
    let bin = Path::new(&std::env::var_os("SystemRoot")?).join("System32/nvidia-smi.exe");
    #[cfg(not(windows))]
    let bin = Path::new("/usr/bin/nvidia-smi");
    if !bin.is_file() {
        return None;
    }
    let mut command = Command::new(bin);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let mut child = command
        .args([
            "--query-gpu=utilization.gpu",
            "--format=csv,noheader,nounits",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                let output = child.wait_with_output().ok()?;
                return String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .filter_map(percent)
                    .max();
            }
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[cfg(unix)]
mod ssh {
    use super::{Reading, percent};
    use std::{
        io::{Read, Write},
        os::{fd::OwnedFd, unix::net::UnixStream},
        process::{Child, Command, Stdio},
        time::{Duration, Instant},
    };

    const SCRIPT: &str = include_str!("host_stats.sh");

    // A single mux client stays open while the list is shown. Its stdin accepts
    // only literal requests. None of this traffic enters the terminal PTY.
    pub(super) struct Channel {
        process: Child,
        output: UnixStream,
    }

    impl Drop for Channel {
        fn drop(&mut self) {
            drop(self.process.stdin.take());
            let _ = self.process.kill();
            let _ = self.process.wait();
        }
    }

    impl Channel {
        pub(super) fn open(mut command: Command) -> Option<Self> {
            let (output, writer) = UnixStream::pair().ok()?;
            // OpenSSH passes one command string to the login shell. Quote the
            // fixed POSIX script for shells such as fish as well as bash/zsh.
            let shell = format!("/bin/sh -c '{}'", SCRIPT.replace('\'', "'\\''"));
            let process = command
                .arg(shell)
                .stdin(Stdio::piped())
                .stdout(Stdio::from(OwnedFd::from(writer)))
                .stderr(Stdio::null())
                .spawn()
                .ok()?;
            drop(command);
            let mut channel = Self { process, output };
            channel.receive(b"rift-ready\n")?;
            Some(channel)
        }

        fn receive(&mut self, marker: &[u8]) -> Option<Vec<u8>> {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut bytes = Vec::new();
            let mut chunk = [0; 512];
            while bytes.len() < 8192 {
                self.output
                    .set_read_timeout(Some(deadline.checked_duration_since(Instant::now())?))
                    .ok()?;
                let n = self.output.read(&mut chunk).ok()?;
                if n == 0 {
                    return None;
                }
                bytes.extend_from_slice(&chunk[..n]);
                if bytes.ends_with(marker) {
                    bytes.truncate(bytes.len() - marker.len());
                    return Some(bytes);
                }
            }
            None
        }

        pub(super) fn sample(&mut self) -> Option<Reading> {
            // Time only an echo over the actual encrypted route. Login, process
            // startup and CPU/GPU sampling are outside this interval.
            let start = Instant::now();
            self.process.stdin.as_mut()?.write_all(b"ping\n").ok()?;
            self.receive(b"rift-pong\n")?;
            let latency = start.elapsed();
            self.process.stdin.as_mut()?.write_all(b"sample\n").ok()?;
            let body = self.receive(b"rift-end\n")?;
            Some(parse(std::str::from_utf8(&body).ok()?, latency))
        }
    }

    fn parse(body: &str, latency: Duration) -> Reading {
        let mut reading = Reading {
            latency: Some(latency),
            ..Reading::default()
        };
        for (key, value) in body.lines().filter_map(|line| line.split_once(' ')) {
            let Some(percent) = percent(value) else {
                continue;
            };
            match key {
                "cpu" => reading.cpu = Some(percent),
                "gpu" => reading.gpu = reading.gpu.max(Some(percent)),
                "mem" => reading.memory = Some(percent),
                "disk" => reading.disk = Some(percent),
                _ => {}
            }
        }
        reading
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn metrics_are_bounded_and_missing_values_stay_unknown() {
            let delay = Duration::from_millis(12);
            let sample = parse("cpu 0\ngpu 12\ngpu 81\ngpu N/A\nmem 101\ndisk 100\n", delay);
            assert_eq!(
                sample,
                Reading {
                    cpu: Some(0),
                    gpu: Some(81),
                    memory: None,
                    disk: Some(100),
                    latency: Some(delay)
                }
            );
            assert_eq!(parse("untrusted output\ncpu -2\ngpu 999", delay).cpu, None);
        }

        #[test]
        fn closed_socket_never_creates_a_new_connection() {
            let tmp = tempfile::tempdir().unwrap();
            assert!(
                super::super::Source::Ssh(tmp.path().join("gone"))
                    .open()
                    .is_none()
            );
        }

        #[test]
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        fn probe_runs_without_a_pty_and_accepts_multiple_requests() {
            let mut command = Command::new("/bin/sh");
            command.arg("-c");
            let mut sampler = Channel::open(command).expect("open local probe");
            for _ in 0..2 {
                let value = sampler.sample().expect("read sample");
                assert!(
                    value.cpu.is_some() && value.memory.is_some() && value.disk.is_some(),
                    "{value:?}"
                );
            }
        }
    }
}
