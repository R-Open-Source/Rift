//! Opt-in local IPC for rift ctl. No TCP listener, shell subprocess or
//! command log. The GUI is the sole authority for resolving live sessions.
use rift_core::{ControlAccess, StreamError, TerminalChange, TerminalSubscription};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use serde::{Deserialize, Serialize};
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::{
        fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

const MAX_INPUT: usize = 1024 * 1024;
const MAX_PACKET: usize = 4 * MAX_INPUT + 4096;
const TIMEOUT: Duration = Duration::from_secs(6);
pub const USAGE: &str = "rift ctl sessions               列出终端和会话编号
rift ctl new [目录]             新建内置本地终端
rift ctl read 编号 [行数]      读取最新文本，可含回滚历史
rift ctl follow 编号           接收后续原始 PTY 输出
rift ctl events 编号           接收初始画面和后续事件（逐行 JSON）
rift ctl send 编号 文本        输入文本并回车
rift ctl write 编号            从标准输入读取原始字节，不追加回车
rift ctl key 编号 按键…        发送按键，如 ctrl-c、up、enter";

#[derive(Serialize, Deserialize)]
pub enum Command {
    Sessions,
    New(Option<PathBuf>),
    Read(u32, Option<usize>),
    Follow(u32),
    Events(u32),
    Write(u32, Vec<u8>),
    Keys(u32, Vec<String>),
}
impl Command {
    pub fn allowed(&self, access: ControlAccess) -> bool {
        match access {
            ControlAccess::Disabled => false,
            ControlAccess::ReadOnly => matches!(
                self,
                Self::Sessions | Self::Read(..) | Self::Follow(_) | Self::Events(_)
            ),
            ControlAccess::ReadWrite => true,
        }
    }
    fn parse(args: &[String]) -> Result<Self, String> {
        let Some((verb, rest)) = args.split_first() else {
            return Err(USAGE.into());
        };
        if verb == "sessions" && rest.is_empty() {
            return Ok(Self::Sessions);
        }
        if verb == "new" && rest.len() <= 1 {
            let dir = rest
                .first()
                .map(|raw| fs::canonicalize(raw).map_err(|_| "工作目录不存在"))
                .transpose()?;
            return Ok(Self::New(dir));
        }
        let (id, rest) = rest.split_first().ok_or(USAGE)?;
        let id = id
            .parse::<u32>()
            .map_err(|_| "会话编号应为数字，可用 rift ctl sessions 查看")?;
        match (verb.as_str(), rest) {
            ("read", []) => Ok(Self::Read(id, None)),
            ("read", [n]) => Ok(Self::Read(
                id,
                Some(n.parse().map_err(|_| "请输入有效的行数")?),
            )),
            ("follow", []) => Ok(Self::Follow(id)),
            ("events", []) => Ok(Self::Events(id)),
            ("send", [text]) => {
                let mut bytes = text.as_bytes().to_vec();
                bytes.push(b'\r');
                Ok(Self::Write(id, bytes))
            }
            ("write", []) => {
                let mut bytes = Vec::new();
                io::stdin()
                    .lock()
                    .take(MAX_INPUT as u64 + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|e| e.to_string())?;
                if bytes.len() > MAX_INPUT {
                    return Err("单次输入不能超过 1 MiB".into());
                }
                Ok(Self::Write(id, bytes))
            }
            ("key", keys) if !keys.is_empty() => Ok(Self::Keys(id, keys.to_vec())),
            _ => Err(USAGE.into()),
        }
    }
    fn valid(&self) -> bool {
        match self {
            Self::Write(_, data) => data.len() <= MAX_INPUT,
            Self::Keys(_, keys) => {
                !keys.is_empty() && keys.len() <= 256 && keys.iter().all(|s| s.len() <= 64)
            }
            Self::New(Some(path)) => path.is_absolute() && path.is_dir(),
            _ => true,
        }
    }
}
pub enum Reply {
    Text(String),
    Feed(TerminalSubscription),
}
pub struct Query {
    command: Command,
    answer: mpsc::SyncSender<Result<Reply, String>>,
    expires: Instant,
    stopped: Arc<AtomicBool>,
}
impl Query {
    pub fn respond(self, f: impl FnOnce(Command) -> Result<Reply, String>) {
        if Instant::now() < self.expires && !self.stopped.load(Ordering::Acquire) {
            let _ = self.answer.try_send(f(self.command));
        }
    }
}
pub fn default_directory() -> Result<PathBuf, String> {
    rift_core::ProfileStore::default_config_path()
        .and_then(|path| path.parent().map(|p| p.join("run")))
        .ok_or_else(|| "找不到本机控制目录".into())
}

fn private_socket(dir: &Path, create: bool) -> Result<PathBuf, String> {
    if create {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(|e| format!("无法创建控制目录，{e}"))?;
    }
    let meta = fs::symlink_metadata(dir).map_err(|_| "本机控制未开启，请先在终端设置中启用")?;
    if !meta.is_dir()
        || meta.uid() != rustix::process::geteuid().as_raw()
        || meta.mode() & 0o077 != 0
    {
        return Err("控制目录必须由当前账户独占，权限应为 0700".into());
    }
    Ok(dir.join("ctl.sock"))
}

pub struct ControlServer {
    path: PathBuf,
    _lock: File,
    stopped: Arc<AtomicBool>,
    pub access: ControlAccess,
    requests: mpsc::Receiver<Query>,
}
impl Drop for ControlServer {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        // Stop existing streams even if a new server is opened immediately.
        let _ = fs::remove_file(&self.path);
    }
}
impl ControlServer {
    pub fn next_query(&self) -> Option<Query> {
        self.requests.try_recv().ok()
    }
    pub fn start(
        directory: &Path,
        access: ControlAccess,
        wake: rift_terminal::WakeCallback,
    ) -> Result<Self, String> {
        if access == ControlAccess::Disabled {
            return Err("本机控制未开启".into());
        }
        let path = private_socket(directory, true)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(directory.join("ctl.lock"))
            .map_err(|e| e.to_string())?;
        lock.try_lock()
            .map_err(|_| "已有 Rift 实例启用了本机控制")?;
        if let Ok(info) = fs::symlink_metadata(&path) {
            if !info.file_type().is_socket() || info.uid() != rustix::process::geteuid().as_raw() {
                return Err("控制接口路径已被占用".into());
            }
            fs::remove_file(&path).map_err(|e| e.to_string())?;
        }
        let socket = UnixListener::bind(&path).map_err(|e| format!("无法开启本机控制，{e}"))?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).map_err(|e| e.to_string())?;
        socket.set_nonblocking(true).map_err(|e| e.to_string())?;
        let (tx, rx) = mpsc::sync_channel(16);
        let stopped = Arc::new(AtomicBool::new(false));
        let server = Self {
            path,
            _lock: lock,
            requests: rx,
            stopped: stopped.clone(),
            access,
        };
        thread::Builder::new()
            .name("rift-control".into())
            .spawn(move || {
                let count = Arc::new(AtomicUsize::new(0));
                while !stopped.load(Ordering::Acquire) {
                    let mut conn = match socket.accept() {
                        Ok((conn, _)) => conn,
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            // Wait for the next connection without a busy accept
                            // loop. The timeout also lets a closed server exit.
                            let mut fds = [PollFd::new(&socket, PollFlags::IN)];
                            let _ = poll(
                                &mut fds,
                                Some(&Timespec {
                                    tv_sec: 0,
                                    tv_nsec: 250_000_000,
                                }),
                            );
                            continue;
                        }
                        Err(_) => break,
                    };
                    // Accepted sockets can inherit O_NONBLOCK on BSD/macOS.
                    // A client may still be preparing its first request byte.
                    if conn.set_nonblocking(false).is_err() || count.load(Ordering::Relaxed) >= 16 {
                        continue;
                    }
                    count.fetch_add(1, Ordering::Relaxed);
                    let current = count.clone();
                    let stop = stopped.clone();
                    let queries = tx.clone();
                    let wake = wake.clone();
                    if thread::Builder::new()
                        .name("rift-control-client".into())
                        .spawn(move || {
                            let _ = conn.set_read_timeout(Some(TIMEOUT));
                            let _ = conn.set_write_timeout(Some(TIMEOUT));
                            match request(&mut conn, access, &queries, &stop, &wake) {
                                Ok((reply, structured)) if !stop.load(Ordering::Acquire) => {
                                    if conn.write_all(&[0]).is_ok() {
                                        let _ = render_reply(&mut conn, reply, structured, &stop);
                                    }
                                }
                                Err(message) => {
                                    let _ = conn.write_all(&[1]);
                                    let _ = conn.write_all(message.as_bytes());
                                }
                                _ => (),
                            }
                            current.fetch_sub(1, Ordering::Relaxed);
                        })
                        .is_err()
                    {
                        count.fetch_sub(1, Ordering::Relaxed);
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(server)
    }
}

fn request(
    conn: &mut UnixStream,
    access: ControlAccess,
    tx: &mpsc::SyncSender<Query>,
    stop: &Arc<AtomicBool>,
    wake: &rift_terminal::WakeCallback,
) -> Result<(Reply, bool), String> {
    let mut size = [0; 4];
    conn.read_exact(&mut size).map_err(|_| "无法读取请求长度")?;
    let length = u32::from_be_bytes(size) as usize;
    if length > MAX_PACKET {
        return Err("本机控制请求过大".into());
    }
    let mut bytes = Zeroizing::new(vec![0; length]);
    conn.read_exact(&mut bytes).map_err(|_| "请求不完整")?;
    let command: Command = serde_json::from_slice(&bytes).map_err(|_| "请求格式无效")?;
    if !command.allowed(access) {
        return Err("当前为只读模式，无法输入或创建会话".into());
    }
    if !command.valid() {
        return Err("输入过长、按键无效或目录不存在".into());
    }
    let structured = matches!(command, Command::Events(_));
    let (answer, rx) = mpsc::sync_channel(1);
    tx.try_send(Query {
        command,
        answer,
        expires: Instant::now() + TIMEOUT,
        stopped: stop.clone(),
    })
    .map_err(|_| "本机控制繁忙或已关闭")?;
    wake();
    let reply = rx
        .recv_timeout(TIMEOUT)
        .map_err(|_| "本机控制请求超时或已关闭")??;
    Ok((reply, structured))
}
fn render_reply(
    conn: &mut UnixStream,
    reply: Reply,
    structured: bool,
    stop: &AtomicBool,
) -> io::Result<()> {
    let feed = match reply {
        Reply::Text(text) => return conn.write_all(text.as_bytes()),
        Reply::Feed(feed) => feed,
    };
    if structured {
        let mut line = serde_json::to_vec(&feed.initial)?;
        line.push(b'\n');
        conn.write_all(&line)?;
    }
    while !stop.load(Ordering::Acquire) {
        let mut pollfds = [PollFd::new(conn, PollFlags::IN)];
        if poll(
            &mut pollfds,
            Some(&Timespec {
                tv_sec: 0,
                tv_nsec: 0,
            }),
        )
        .unwrap_or(0)
            > 0
        {
            break;
        }
        let event = match feed.recv_timeout(Duration::from_millis(200)) {
            Ok(event) => event,
            Err(StreamError::Timeout) => continue,
            Err(StreamError::Closed) => break,
            Err(StreamError::Lagged) => {
                if structured {
                    conn.write_all(b"{\"error\":\"lagged\"}\n")?;
                } else {
                    conn.write_all(&u32::MAX.to_be_bytes())?;
                }
                return Ok(());
            }
        };
        if stop.load(Ordering::Acquire) {
            break;
        }
        if structured {
            let mut line = serde_json::to_vec(&*event)?;
            line.push(b'\n');
            conn.write_all(&line)?;
        } else if let TerminalChange::Output(data) = &event.change {
            // Length framing lets the CLI report a gap without inserting an
            // error string into binary stdout or mistaking a dropped pipe for EOF.
            conn.write_all(&(data.len() as u32).to_be_bytes())?;
            conn.write_all(data)?;
        }
        if matches!(event.change, TerminalChange::Closed) {
            break;
        }
    }
    if !structured {
        conn.write_all(&0u32.to_be_bytes())?;
    }
    Ok(())
}

pub fn run_cli() -> i32 {
    let args = env::args().skip(2).collect::<Vec<_>>();
    if args.is_empty() || matches!(args[0].as_str(), "--help" | "-h" | "help") {
        println!("{USAGE}");
        return 0;
    }
    let result = (|| -> Result<(), String> {
        let command = Command::parse(&args)?;
        let directory = env::var_os("RIFT_CONTROL_DIR")
            .or_else(|| env::var_os("RTERMX_CONTROL_DIR"))
            .map(PathBuf::from)
            .map_or_else(default_directory, Ok)?;
        let socket = private_socket(&directory, false)?;
        let mut conn = UnixStream::connect(socket)
            .map_err(|_| "无法连接 Rift，请在运行中的应用里开启本机控制")?;
        let bytes = Zeroizing::new(serde_json::to_vec(&command).map_err(|e| e.to_string())?);
        if bytes.len() > MAX_PACKET {
            return Err("请求过大".into());
        }
        conn.set_write_timeout(Some(TIMEOUT))
            .map_err(|e| format!("设置写超时失败，{e}"))?;
        conn.set_read_timeout(Some(TIMEOUT + Duration::from_secs(1)))
            .map_err(|e| format!("设置读超时失败，{e}"))?;
        conn.write_all(&(bytes.len() as u32).to_be_bytes())
            .and_then(|()| conn.write_all(&bytes))
            .map_err(|_| "发送请求失败")?;
        let mut status = [0];
        conn.read_exact(&mut status).map_err(|_| "本机控制未响应")?;
        if status[0] != 0 {
            let mut error = String::new();
            let _ = conn.take(4096).read_to_string(&mut error);
            return Err(error);
        }
        if matches!(command, Command::Events(_) | Command::Follow(_)) {
            conn.set_read_timeout(None)
                .map_err(|e| format!("设置订阅超时失败，{e}"))?;
        }
        let mut stdout = io::stdout().lock();
        let mut data = [0; 16384];
        loop {
            let n = if matches!(command, Command::Follow(_)) {
                let mut length = [0; 4];
                conn.read_exact(&mut length)
                    .map_err(|_| "输出流意外中断，请重新订阅")?;
                let length = u32::from_be_bytes(length);
                if length == u32::MAX {
                    return Err(StreamError::Lagged.to_string());
                }
                if length as usize > data.len() {
                    return Err("无效的终端输出帧".into());
                }
                conn.read_exact(&mut data[..length as usize])
                    .map_err(|_| "输出帧不完整")?;
                length as usize
            } else {
                conn.read(&mut data)
                    .map_err(|e| format!("读取控制结果失败，{e}"))?
            };
            if n == 0 {
                break;
            }
            if let Err(e) = stdout.write_all(&data[..n]).and_then(|()| stdout.flush()) {
                if e.kind() == io::ErrorKind::BrokenPipe {
                    break;
                }
                return Err(e.to_string());
            }
        }
        Ok(())
    })();
    if let Err(error) = result {
        eprintln!("{error}");
        1
    } else {
        0
    }
}
