use super::*;
use rift_core::{ProtocolError, TerminalSize, TerminalSnapshot};
use rift_terminal::{TerminalEmulator, Vt100Emulator, WakeCallback};
use std::sync::{Mutex, atomic::AtomicBool};
use tokio::sync::{Notify, OwnedSemaphorePermit};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Connecting,
    Direct,
    Relay,
    Reconnecting,
    Closed,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewStatus {
    pub route: Route,
    pub writable: bool,
    pub rtt_ms: Option<u64>,
    pub lan: bool,
}
impl ViewStatus {
    pub fn label(&self) -> String {
        let mode = if self.writable { "可输入" } else { "只读" };
        let route = match self.route {
            Route::Connecting => return "正在连接远程终端…".into(),
            Route::Reconnecting => return "连接中断，正在重新接入…".into(),
            Route::Closed => return "远程会话已断开".into(),
            Route::Direct if self.lan => "局域网直连",
            Route::Direct => "P2P 直连",
            Route::Relay => "中继",
        };
        match self.rtt_ms {
            Some(ms) => format!("{route} · {ms} ms · {mode}"),
            None => format!("{route} · {mode}"),
        }
    }
}
struct Input {
    bytes: Vec<u8>,
    _permit: OwnedSemaphorePermit,
}

struct View {
    screen: Vt100Emulator,
    status: ViewStatus,
    input: Option<mpsc::Sender<Input>>,
    error: Option<String>,
}

struct Shared {
    view: Mutex<View>,
    capacity: Arc<Semaphore>,
    stopped: AtomicBool,
    stop: Notify,
    wake: WakeCallback,
}
impl Shared {
    fn disconnected(&self, reason: Option<String>) {
        {
            let mut view = self.view.lock().unwrap();
            view.input = None;
            view.status = ViewStatus {
                route: if reason.is_some() {
                    Route::Closed
                } else {
                    Route::Reconnecting
                },
                writable: false,
                rtt_ms: None,
                lan: false,
            };
            view.error = reason;
        }
        (self.wake)()
    }

    fn path(&self, path: path::Choice, writable: bool) {
        let status = ViewStatus {
            route: if path.direct {
                Route::Direct
            } else {
                Route::Relay
            },
            writable,
            rtt_ms: Some(path.latency),
            lan: path.lan,
        };
        let mut view = self.view.lock().unwrap();
        if view.status != status {
            view.status = status;
            drop(view);
            (self.wake)();
        }
    }
}

/// The host owns the window size. A remote view is a native VT mirror
/// and has no child process, local working directory or storage access.
pub struct RemoteTerminal {
    inner: Arc<Shared>,
    pub peer: EndpointId,
    pub share_id: String,
}

impl Link {
    pub fn attach(self: &Arc<Self>, peer: EndpointId, id: &str) -> Result<RemoteTerminal> {
        ensure!(
            self.allowed(peer)
                && self
                    .directory()
                    .peers
                    .iter()
                    .any(|p| p.id == peer && p.online && p.sessions.iter().any(|s| s.id == id)),
            "设备离线或共享已停止"
        );
        let inner = Arc::new(Shared {
            view: Mutex::new(View {
                screen: Vt100Emulator::new(TerminalSize::DEFAULT),
                status: ViewStatus {
                    route: Route::Connecting,
                    writable: false,
                    rtt_ms: None,
                    lan: false,
                },
                input: None,
                error: None,
            }),
            capacity: Arc::new(Semaphore::new(MAX_INPUT)),
            stopped: AtomicBool::new(false),
            stop: Notify::new(),
            wake: self.wake.clone(),
        });
        let terminal = RemoteTerminal {
            peer,
            share_id: id.into(),
            inner: inner.clone(),
        };
        let link = Arc::downgrade(self);
        let id = id.to_owned();
        self.runtime.spawn(async move {
            tokio::select! {
                _=inner.stop.notified()=>{},
                reason=watch(&inner,link,peer,id)=>inner.disconnected(Some(reason))
            }
        });
        Ok(terminal)
    }
}
impl RemoteTerminal {
    pub fn status(&self) -> ViewStatus {
        self.inner.view.lock().unwrap().status
    }
    pub fn mouse_protocol(&self) -> Option<rift_terminal::MouseProtocol> {
        let view = self.inner.view.lock().ok()?;
        if !view.status.writable || !matches!(view.status.route, Route::Relay | Route::Direct) {
            return None;
        }
        view.screen.mouse_protocol()
    }

    pub fn scroll(&self, lines: i32) {
        self.inner.view.lock().unwrap().screen.scroll(lines);
    }
    pub fn selection_text(&self, start: (usize, usize), end: (usize, usize)) -> Option<String> {
        self.inner
            .view
            .lock()
            .unwrap()
            .screen
            .selection_text(start, end)
    }
}

impl ShellSession for RemoteTerminal {
    fn snapshot(&self) -> TerminalSnapshot {
        let view = self.inner.view.lock().unwrap();
        view.screen
            .snapshot(view.status.route != Route::Closed, view.error.clone())
    }
    fn is_alive(&self) -> bool {
        self.status().route != Route::Closed
    }
    fn close(&self) -> Result<(), ProtocolError> {
        if !self.inner.stopped.swap(true, Ordering::AcqRel) {
            self.inner.stop.notify_one();
            self.inner.disconnected(Some("已断开远程终端".into()));
        }
        Ok(())
    }
    fn resize(&self, _: TerminalSize) -> Result<(), ProtocolError> {
        Ok(())
    }
    fn read_text(&self, rows: Option<usize>) -> Result<String, ProtocolError> {
        Ok(self.inner.view.lock().unwrap().screen.tail(rows))
    }
    fn subscribe_output(&self) -> Result<TerminalSubscription, ProtocolError> {
        Err(ProtocolError::Other("远程终端不能再次共享".into()))
    }
    fn write_bytes(&self, bytes: &[u8]) -> Result<(), ProtocolError> {
        if bytes.is_empty() {
            return Ok(());
        }
        let mut view = self.inner.view.lock().unwrap();
        if !matches!(view.status.route, Route::Direct | Route::Relay)
            || self.inner.stopped.load(Ordering::Acquire)
        {
            return Err(ProtocolError::Other("远程终端尚未连接".into()));
        }
        let Some(tx) = view.input.as_ref().filter(|_| view.status.writable) else {
            return Err(ProtocolError::Other("此远程终端仅可查看".into()));
        };
        let full = || ProtocolError::Other("远程输入队列已满或已断开".into());
        if bytes.len() > MAX_INPUT {
            return Err(full());
        }
        let permit = self
            .inner
            .capacity
            .clone()
            .try_acquire_many_owned(bytes.len() as u32)
            .map_err(|_| full())?;
        tx.try_send(Input {
            bytes: bytes.to_vec(),
            _permit: permit,
        })
        .map_err(|_| full())?;
        view.screen.scroll_to_bottom();
        Ok(())
    }
}
impl Drop for RemoteTerminal {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

// Only a fresh subscription can resume a dropped stream. Never replay keys
// queued for a previous connection. Each attempt gets its own channel.
async fn watch(inner: &Shared, weak: Weak<Link>, peer: EndpointId, id: String) -> String {
    let mut failures = 0;
    loop {
        let Some(link) = weak.upgrade() else {
            return "已断开设备".into();
        };
        if link.stopped.load(Ordering::Acquire) {
            return "已断开设备".into();
        }
        let dir = link.directory();
        let host = dir
            .peers
            .into_iter()
            .find(|p| p.id == peer && p.online && p.sessions.iter().any(|s| s.id == id));
        if dir.connected && host.is_none() {
            return "共享已停止或设备已离线".into();
        }
        if let Some(host) = host
            && link.allowed(peer)
        {
            let Ok(relay) = link.device.server.peer(peer) else {
                return "中继地址无效".into();
            };
            let mut direct = iroh::EndpointAddr::new(peer);
            if !link.relay_only {
                for ip in host.direct.into_iter().take(16) {
                    if !ip.ip().is_unspecified() && !ip.ip().is_multicast() && ip.port() != 0 {
                        direct = direct.with_ip_addr(ip);
                    }
                }
            }
            let endpoint = link.endpoint.clone();
            drop(link);
            // Reachable LAN, global IPv6 or discovered public UDP mapping:
            // don't even offer the relay on the first dial.
            let connection = if direct.is_empty() {
                None
            } else {
                timeout(
                    Duration::from_millis(900),
                    endpoint.connect(direct, TERMINAL),
                )
                .await
                .ok()
                .and_then(Result::ok)
            };
            let connection = match connection {
                Some(conn) => Some(conn),
                None => timeout(TIMEOUT, endpoint.connect(relay, TERMINAL))
                    .await
                    .ok()
                    .and_then(Result::ok),
            };
            if let Some(conn) = connection {
                let session = mirror(inner, &conn, &id);
                let authorized = async {
                    loop {
                        tokio::time::sleep(Duration::from_millis(350)).await;
                        if !weak.upgrade().is_some_and(|link| link.allowed(peer)) {
                            return;
                        }
                    }
                };
                let result = tokio::select! {
                    result=session=>result,
                    _=authorized=>Err(anyhow::anyhow!("授权失效")),
                };
                conn.close(0u32.into(), b"detached");
                if let Ok(message) = result {
                    return message;
                }
                if matches!(
                    inner.view.lock().unwrap().status.route,
                    Route::Relay | Route::Direct
                ) {
                    failures = 0;
                }
            }
        }
        failures += 1;
        if failures >= 6 {
            return "无法重新连接，请在远程设备中重新打开".into();
        }
        inner.disconnected(None);
        tokio::time::sleep(Duration::from_millis(400 * (1 << failures.min(3)))).await;
    }
}

async fn mirror(inner: &Shared, conn: &Connection, id: &str) -> Result<String> {
    let (mut tx, mut rx) = timeout(TIMEOUT, conn.open_bi()).await??;
    let choice = path::pin(conn, &tx, tokio::time::Instant::now()).await?;
    send(&mut tx, id.as_bytes()).await?;
    let welcome: Welcome = serde_json::from_slice(&receive(&mut rx, MAX_FRAME).await?)?;
    let Welcome::Available { frame, writable } = welcome else {
        return Ok("共享已停止或未获授权".into());
    };
    let mut screen = Vt100Emulator::new(frame.size);
    if frame.alternate_screen {
        screen.feed(b"\x1b[?1049h");
    }
    screen.feed(frame.vt.as_bytes());
    let _ = screen.take_responses();
    let (keys, mut queue) = mpsc::channel::<Input>(128);
    {
        let mut view = inner.view.lock().unwrap();
        view.screen = screen;
        view.input = Some(keys);
    }
    inner.path(choice, writable);
    (inner.wake)();
    let mut sequence = frame.sequence;
    let output = async {
        loop {
            let data = receive(&mut rx, MAX_EVENT).await?;
            if data.is_empty() {
                continue;
            }
            ensure!(
                data.len() >= 9
                    && u64::from_be_bytes(data[..8].try_into()?) == sequence.wrapping_add(1),
                "远程终端需要重新同步"
            );
            sequence = sequence.wrapping_add(1);
            {
                let mut view = inner.view.lock().unwrap();
                match &data[8..] {
                    [1, bytes @ ..] => view.screen.feed(bytes),
                    [2, a, b, c, d] => view.screen.resize(TerminalSize::clamped(
                        u16::from_be_bytes([*a, *b]),
                        u16::from_be_bytes([*c, *d]),
                    )),
                    [3] => view.screen.clear(),
                    [4] => return Ok("原终端已关闭".into()),
                    _ => bail!("未知终端事件"),
                }
                // Only the owner emulator may answer terminal queries.
                let _ = view.screen.take_responses();
            }
            (inner.wake)();
        }
    };
    let monitor = path::monitor(conn, tx.clone(), choice, |p| inner.path(p, writable));
    let input = async {
        let mut tick = interval(Duration::from_secs(4));
        loop {
            tokio::select! {
                _=tick.tick()=>send(&mut tx,&[]).await?,
                next=queue.recv()=>{
                    let Some(input)=next else{return Ok("已断开".into())};
                    ensure!(writable,"只读会话");
                    send(&mut tx,&input.bytes).await?;
                }
            }
        }
    };
    tokio::select! {result=output=>result,result=input=>result,result=monitor=>{result?;bail!("路径中断")}}
}
