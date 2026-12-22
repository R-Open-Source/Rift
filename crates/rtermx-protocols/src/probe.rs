use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use rtermx_core::{ConnectionConfig, ConnectionProfile, ProtocolError, resolve_default_shell};

/// Result of validating and probing a [`ConnectionProfile`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeReport {
    pub reachable: bool,
    pub endpoint: String,
    pub latency_ms: Option<u64>,
    pub detail: String,
}

/// Performs configuration validation plus a real local check or TCP reachability probe.
pub fn probe_connection(
    profile: &ConnectionProfile,
    timeout: Duration,
) -> Result<ProbeReport, ProtocolError> {
    profile
        .validate()
        .map_err(|err| ProtocolError::InvalidConfig(err.to_string()))?;

    let endpoint = profile.endpoint_summary();
    match &profile.config {
        ConnectionConfig::LocalTerminal(cfg) => {
            if let Some(dir) = &cfg.working_dir
                && !dir.is_dir()
            {
                return Ok(ProbeReport {
                    reachable: false,
                    endpoint,
                    latency_ms: Some(0),
                    detail: format!("未找到工作目录：{}", dir.display()),
                });
            }
            let shell = resolve_default_shell(cfg);
            Ok(ProbeReport {
                reachable: true,
                endpoint,
                latency_ms: Some(0),
                detail: format!("本地终端已就绪（Shell：{shell}）"),
            })
        }
        _ => {
            let (host, port) = profile.config.tcp_target().ok_or_else(|| {
                ProtocolError::InvalidConfig(format!("无法确定“{endpoint}”的 TCP 目标地址"))
            })?;
            let start = Instant::now();
            let addrs: Vec<_> = (host.as_str(), port)
                .to_socket_addrs()
                .map_err(|err| ProtocolError::Io(format!("{host}:{port} 的 DNS 解析失败：{err}")))?
                .collect();

            if addrs.is_empty() {
                return Ok(ProbeReport {
                    reachable: false,
                    endpoint,
                    latency_ms: None,
                    detail: format!("未能解析 {host}:{port} 的地址"),
                });
            }

            let mut last_err = None;
            for addr in addrs {
                match TcpStream::connect_timeout(&addr, timeout) {
                    Ok(stream) => {
                        let _ = stream.shutdown(std::net::Shutdown::Both);
                        let elapsed = start.elapsed().as_millis() as u64;
                        return Ok(ProbeReport {
                            reachable: true,
                            endpoint,
                            latency_ms: Some(elapsed),
                            detail: format!("TCP 连接成功：{addr}（{elapsed} 毫秒）"),
                        });
                    }
                    Err(err) => {
                        last_err = Some(err);
                    }
                }
            }

            let elapsed = start.elapsed().as_millis() as u64;
            let reason = last_err
                .map(|e| e.to_string())
                .unwrap_or_else(|| "连接失败".to_string());
            Ok(ProbeReport {
                reachable: false,
                endpoint,
                latency_ms: Some(elapsed),
                detail: format!("{host}:{port} 的 TCP 检测失败：{reason}"),
            })
        }
    }
}
