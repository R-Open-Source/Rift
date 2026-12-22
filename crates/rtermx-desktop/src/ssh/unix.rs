use super::*;
use crate::LoginKey;
use rtermx_core::{ConnectionConfig, SessionAuth, SshAuth};
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    io::{self, Read, Write},
    net::Shutdown,
    os::unix::{
        fs::{FileTypeExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use zeroize::{Zeroize, Zeroizing};

pub(super) const BRIDGE: &str = "RTERMX_ASKPASS_SOCKET";
const MAX_MESSAGE: u64 = 16 * 1024;

#[derive(Default)]
struct State {
    stop: AtomicBool,
    authenticated_on_close: AtomicBool,
    ready: AtomicBool,
    prompt: Mutex<Option<SshPrompt>>,
    warning: Mutex<Option<String>>,
}
pub struct SshLink {
    dir: tempfile::TempDir,
    socket: PathBuf,
    state: Arc<State>,
    options: SshOptions,
    hops: Vec<ConnectionProfile>,
    route: Vec<String>,
    profile: ConnectionProfile,
    vault: CredentialVault,
}
impl SshLink {
    pub fn new(
        profile: ConnectionProfile,
        vault: CredentialVault,
        options: SshOptions,
        wake: WakeCallback,
    ) -> Result<Self, String> {
        Self::from_store(
            profile,
            &ProfileStore::new_in_memory(),
            vault,
            options,
            wake,
        )
    }
    pub fn from_store(
        profile: ConnectionProfile,
        store: &ProfileStore,
        vault: CredentialVault,
        options: SshOptions,
        wake: WakeCallback,
    ) -> Result<Self, String> {
        let hops = store.ssh_gateways(&profile).map_err(|e| e.to_string())?;
        Self::prepare(profile, hops, vault, options, wake)
    }
    fn prepare(
        profile: ConnectionProfile,
        hops: Vec<ConnectionProfile>,
        vault: CredentialVault,
        options: SshOptions,
        wake: WakeCallback,
    ) -> Result<Self, String> {
        // macOS limits sockaddr_un to 104 bytes. The default TMPDIR may already
        // exceed this when combined with an OpenSSH temporary socket suffix.
        let dir = tempfile::Builder::new()
            .prefix("rtx-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in("/tmp")
            .map_err(|e| format!("无法创建 SSH 会话目录：{e}"))?;
        let socket = dir.path().join("master");
        if let Some(hosts) = &options.isolated_hosts {
            std::os::unix::fs::symlink(hosts, dir.path().join("known_hosts"))
                .map_err(|e| e.to_string())?;
        }
        let state = Arc::new(State::default());
        let route = gateways::configure(
            dir.path(),
            &hops,
            &profile,
            options.isolated_hosts.is_some(),
            options.helper.is_some(),
        )?;
        let mut listeners = Vec::new();
        for (index, host) in hops.iter().chain([&profile]).enumerate() {
            let proxy = index < hops.len();
            let name = if proxy {
                format!("ask-{index}")
            } else {
                "ask".into()
            };
            let listener = UnixListener::bind(dir.path().join(name)).map_err(|e| e.to_string())?;
            listener.set_nonblocking(true).map_err(|e| e.to_string())?;
            listeners.push((listener, host.clone(), proxy));
        }
        let worker = Worker {
            state: state.clone(),
            vault: vault.clone(),
            wake,
            socket: socket.clone(),
        };
        thread::Builder::new()
            .name("rtermx-ssh-auth".into())
            .spawn(move || worker.run(listeners))
            .map_err(|e| e.to_string())?;
        Ok(Self {
            dir,
            socket,
            hops,
            route,
            state,
            profile,
            vault,
            options,
        })
    }
    pub fn restart(&self, wake: WakeCallback) -> Result<Self, String> {
        Self::prepare(
            self.profile.clone(),
            self.hops.clone(),
            self.vault.clone(),
            self.options.clone(),
            wake,
        )
    }
    pub fn command(&self, original: &LocalTerminalConfig) -> LocalTerminalConfig {
        self.configure_command(original, true)
    }

    fn configure_command(
        &self,
        original: &LocalTerminalConfig,
        terminal: bool,
    ) -> LocalTerminalConfig {
        let mut config = original.clone();
        gateways::apply(&mut config, &self.route);
        // Let OpenSSH run the terminal as a client of its master. The idle
        // timer only starts once *all* channels (including SFTP) have closed.
        // Standalone SFTP already owns its transport and needs no daemon.
        let mut options = vec![
            "-oControlMaster=yes".into(),
            if terminal {
                "-oControlPersist=1s"
            } else {
                "-oControlPersist=no"
            }
            .into(),
            format!("-oControlPath={}", self.socket.display()),
        ];
        if let Some(hosts) = &self.options.isolated_hosts {
            options.extend([
                "-F".into(),
                "/dev/null".into(),
                format!("-oUserKnownHostsFile={}", hosts.display()),
                "-oGlobalKnownHostsFile=/dev/null".into(),
                "-oStrictHostKeyChecking=ask".into(),
                "-oIdentityAgent=none".into(),
                "-oIdentityFile=none".into(),
            ]);
        }
        config.args.splice(0..0, options);
        if let Some(helper) = &self.options.helper {
            config
                .env
                .insert("SSH_ASKPASS".into(), helper.display().to_string());
            config
                .env
                .insert("SSH_ASKPASS_REQUIRE".into(), "force".into());
            config.env.insert(
                BRIDGE.into(),
                self.dir.path().join("ask").display().to_string(),
            );
        }
        config
    }
    /// Request the SFTP subsystem as the only session. The private master
    /// still supports server-side copies and the usual per-hop askpass flow.
    pub fn start_sftp(&self) -> Result<rtermx_protocols::PendingSftp, String> {
        self.profile.validate().map_err(|e| e.to_string())?;
        let ConnectionConfig::Ssh(config) = &self.profile.config else {
            return Err("请选择 SSH 主机".into());
        };
        let mut argv = rtermx_core::build_ssh_argv(config).into_iter();
        let command = self.configure_command(
            &LocalTerminalConfig {
                shell: argv.next(),
                args: argv.collect(),
                ..Default::default()
            },
            false,
        );
        let mut ssh = Command::new("ssh");
        ssh.args([
            "-T",
            "-s",
            "-oClearAllForwardings=yes",
            "-oForwardAgent=no",
            "-oForwardX11=no",
            "-oPermitLocalCommand=no",
            "-oRemoteCommand=none",
            "-oConnectTimeout=15",
        ])
        .args(command.args)
        .arg("sftp")
        .envs(command.env);
        rtermx_protocols::PendingSftp::start(ssh).map_err(|e| e.to_string())
    }
    pub fn socket(&self) -> Option<&Path> {
        // Hand the transport to SFTP and port forwarding only after the
        // worker has settled any pending credential update.
        (self.state.ready.load(Ordering::Acquire) && is_socket(&self.socket))
            .then_some(self.socket.as_path())
    }
    pub fn take_prompt(&self) -> Option<SshPrompt> {
        self.state.prompt.lock().ok()?.take()
    }
    pub fn take_warning(&self) -> Option<String> {
        self.state.warning.lock().ok()?.take()
    }
    pub fn ended(&self) {
        // A short login can close between two polls. Preserve proof of
        // authentication before the temporary socket directory is dropped.
        if !self.state.ready.load(Ordering::Acquire) && is_socket(&self.socket) {
            self.state
                .authenticated_on_close
                .store(true, Ordering::Release);
        }
        self.state.stop.store(true, Ordering::Release);
    }
}
impl Drop for SshLink {
    fn drop(&mut self) {
        self.ended();
    }
}
fn is_socket(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket())
}

struct Worker {
    state: Arc<State>,
    vault: CredentialVault,
    wake: WakeCallback,
    socket: PathBuf,
}
impl Worker {
    fn warn(&self, warning: String) {
        if let Ok(mut slot) = self.state.warning.lock() {
            *slot = Some(warning);
        }
        (self.wake)();
    }
    fn run(self, listeners: Vec<(UnixListener, ConnectionProfile, bool)>) {
        let mut tried = HashSet::new();
        let mut candidates: HashMap<LoginKey, Option<Zeroizing<String>>> = HashMap::new();
        loop {
            let stopped = self.state.stop.load(Ordering::Acquire);
            if self.state.authenticated_on_close.load(Ordering::Acquire) || is_socket(&self.socket)
            {
                // OpenSSH publishes the control socket only after authentication.
                for (key, secret) in candidates {
                    let Some(mut secret) = secret else {
                        if let Err(e) = self.vault.forget(&key) {
                            self.warn(e);
                        }
                        continue;
                    };
                    let mut auth = SessionAuth {
                        password: std::mem::take(&mut *secret),
                        ..Default::default()
                    };
                    if let Err(e) = self.vault.save(&key, &auth) {
                        self.warn(e);
                    }
                    auth.password.zeroize();
                }
                self.state.ready.store(true, Ordering::Release);
                (self.wake)();
                return;
            }
            if stopped {
                return;
            }
            let mut request = None;
            for (listener, profile, proxy) in &listeners {
                match listener.accept() {
                    Ok((stream, _)) => {
                        request = Some((stream, profile, *proxy));
                        break;
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => (),
                    Err(_) => return,
                }
            }
            let Some((mut conn, profile, proxy)) = request else {
                thread::sleep(Duration::from_millis(60));
                continue;
            };
            if conn.set_nonblocking(false).is_err() {
                continue;
            }
            let _ = conn.set_read_timeout(Some(Duration::from_secs(3)));
            let mut request = String::new();
            if Read::by_ref(&mut conn)
                .take(MAX_MESSAGE + 1)
                .read_to_string(&mut request)
                .is_err()
                || request.len() as u64 > MAX_MESSAGE
            {
                continue;
            }
            let Some((mode, text)) = request.split_once('\n') else {
                continue;
            };
            let text = text.trim();
            let confirm = mode == "confirm" || text.contains("(yes/no") || text.contains("[yes/no");
            let key = (!confirm).then(|| credential_key(profile, text)).flatten();
            if let Some(k) = &key {
                // A repeated challenge means the last answer failed. Never
                // retry it automatically or store it after another method wins.
                candidates.remove(k);
                if tried.insert(k.clone()) {
                    match self.vault.load(k) {
                        Ok(Some(mut auth)) => {
                            let password = Zeroizing::new(std::mem::take(&mut auth.password));
                            if !password.is_empty() && conn.write_all(password.as_bytes()).is_ok() {
                                continue;
                            }
                        }
                        Err(e) => self.warn(e),
                        _ => {}
                    }
                }
            }
            let (tx, rx) = mpsc::channel();
            let message = if key.is_some() && !text.starts_with("Enter passphrase") {
                "请输入 SSH 登录密码".into()
            } else if key.is_some() {
                "请输入 SSH 私钥口令".into()
            } else {
                text.to_owned()
            };
            let prompt = SshPrompt {
                message,
                confirm,
                can_save: key.is_some(),
                gateway: proxy.then(|| profile.clone()),
                answer: tx,
            };
            if let Ok(mut slot) = self.state.prompt.lock() {
                *slot = Some(prompt);
            }
            (self.wake)();
            while !self.state.stop.load(Ordering::Acquire) {
                match rx.recv_timeout(Duration::from_millis(100)) {
                    Ok((value, remember)) => {
                        let value = Zeroizing::new(value);
                        if !value.contains(['\n', '\r', '\0'])
                            && conn.write_all(value.as_bytes()).is_ok()
                            && let Some(k) = key
                        {
                            candidates.insert(k, remember.then_some(value));
                        }
                        break;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    // Cancel subsequent prompts from this connection attempt.
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
        }
    }
}

fn credential_key(profile: &ConnectionProfile, prompt: &str) -> Option<LoginKey> {
    let ConnectionConfig::Ssh(c) = &profile.config else {
        return None;
    };
    // Never supply a destination password to a jump host, an arbitrary
    // keyboard-interactive challenge, an OTP request or an unrelated key.
    if prompt == format!("{}@{}'s password:", c.username.trim(), c.host.trim())
        || prompt == format!("({}@{}) Password:", c.username.trim(), c.host.trim())
    {
        // A raw -J chain inherits the same ASKPASS socket. OpenSSH omits
        // the port in password prompts, so e.g. host:2222 and host:22
        // cannot be distinguished here. Saved hops use separate sockets.
        if c.jump_host.as_deref().is_some_and(|route| {
            route.split(',').any(|entry| {
                let address = entry.trim().rsplit('@').next().unwrap_or_default();
                let host = address
                    .strip_prefix('[')
                    .and_then(|v| v.split_once(']').map(|(h, _)| h))
                    .unwrap_or_else(|| address.split(':').next().unwrap_or_default());
                host.eq_ignore_ascii_case(c.host.trim().trim_matches(['[', ']']))
            })
        }) {
            return None;
        }
        return LoginKey::for_ssh_prompt(profile, "password");
    }
    if let SshAuth::PrivateKey { key_path, .. } = &c.auth {
        let path = key_path
            .strip_prefix("~/")
            .ok()
            .and_then(|p| env::var_os("HOME").map(|h| PathBuf::from(h).join(p)))
            .unwrap_or_else(|| key_path.clone());
        if prompt == format!("Enter passphrase for key '{}':", path.display()) {
            return LoginKey::for_ssh_prompt(profile, "key");
        }
    }
    None
}

/// Called by the same executable before initializing GPUI. Secrets travel only
/// through the private socket and the stdout pipe created by ssh(1).
pub fn handle_askpass() -> Option<i32> {
    let path = env::var_os(BRIDGE)?;
    // OpenSSH starts its proxy before the master detaches. Move the proxy
    // out of the PTY's session so closing the terminal cannot hang up a
    // jump that still carries SFTP. Askpass itself takes only one argument.
    let mut args = env::args_os().skip(1);
    if args.next().as_deref() == Some(std::ffi::OsStr::new("--rtermx-ssh-hop")) && args.len() > 1 {
        use std::os::unix::process::CommandExt;
        if rustix::process::setsid().is_err() {
            return Some(1);
        }
        let _ = Command::new("ssh").args(args).exec();
        return Some(127);
    }
    let run = || -> io::Result<bool> {
        let mut conn = UnixStream::connect(&path)?;
        conn.set_read_timeout(Some(Duration::from_secs(600)))?;
        let mode = env::var("SSH_ASKPASS_PROMPT").unwrap_or_default();
        let prompt = env::args_os().nth(1).unwrap_or_default();
        write!(conn, "{mode}\n{}", prompt.to_string_lossy())?;
        conn.shutdown(Shutdown::Write)?;
        let mut value = Zeroizing::new(Vec::new());
        conn.take(MAX_MESSAGE + 1).read_to_end(&mut value)?;
        if value.is_empty() || value.len() as u64 > MAX_MESSAGE {
            return Ok(false);
        }
        let mut out = io::stdout().lock();
        out.write_all(&value)?;
        out.write_all(b"\n")?;
        Ok(true)
    };
    Some(if run().unwrap_or(false) { 0 } else { 1 })
}

pub fn change_forward(socket: &Path, rule: &ForwardRule, start: bool) -> Result<(), String> {
    let spec = rule.specification().map_err(|e| e.to_string())?;
    if !is_socket(socket) {
        return Err("SSH 会话已断开，请重新连接".into());
    }
    // -O requires a master. Never fall back to another TCP connection, an
    // interactive prompt, user-defined ProxyCommand, or a second SSH process.
    let mut child = Command::new("ssh")
        .args(["-F", "/dev/null", "-S"])
        .arg(socket)
        .args([
            "-oBatchMode=yes",
            "-oExitOnForwardFailure=yes",
            "-oProxyCommand=false",
            "-O",
            if start { "forward" } else { "cancel" },
            rule.kind.flag(),
            &spec,
            "--",
            "rtermx-session",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("无法启动 SSH 客户端：{e}"))?;
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            if status.success() {
                return Ok(());
            }
            let mut diagnostic = String::new();
            if let Some(stderr) = child.stderr.take() {
                let _ = stderr.take(2048).read_to_string(&mut diagnostic);
            }
            return Err(if !start {
                "停止失败，请检查 SSH 会话是否仍然在线".into()
            } else if rule.kind == rtermx_core::ForwardKind::Remote {
                "服务器拒绝远程转发，请检查端口占用和 SSH 转发权限".into()
            } else if diagnostic.contains("Permission denied") {
                "没有权限监听此端口，请换用更高的端口".into()
            } else {
                "无法开启转发，请检查监听地址、端口占用和 SSH 连接".into()
            });
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err("SSH 转发请求超时，请检查连接状态".into());
        }
        thread::sleep(Duration::from_millis(25));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ambiguous_manual_hop_cannot_receive_a_stored_password() {
        let mut p = rtermx_core::parse_quick_uri("ssh://lin@example.org").unwrap();
        let ConnectionConfig::Ssh(c) = &mut p.config else {
            unreachable!()
        };
        c.jump_host = Some("one,lin@EXAMPLE.org:2200".into());
        p.validate().unwrap();
        assert!(credential_key(&p, "lin@example.org's password:").is_none());
    }

    #[test]
    fn only_recognized_ssh_prompts_are_eligible() {
        let p = rtermx_core::parse_quick_uri("ssh://lin@example.org").unwrap();
        assert!(credential_key(&p, "lin@example.org's password:").is_some());
        for challenge in [
            "lin@jump.example.org's password:",
            "bob@example.org's password:",
            "OTP:",
            "(lin@example.org) One-time Password:",
            "(lin@jump.example.org) Password:",
            "Password:",
            "Login\nlin@example.org's password:",
            "Enter passphrase for key '/tmp/identity':",
        ] {
            assert!(credential_key(&p, challenge).is_none());
        }
    }
}
