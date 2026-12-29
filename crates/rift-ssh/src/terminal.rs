//! No child process, pseudo-console or shell command line on the client. The
//! remote PTY and a local shell use the same VT emulator and output stream.
use crate::{Connection, Error, Result as SshResult, accepted, runtime};
use rift_core::{
    ProtocolError, ShellSession, TerminalOutput, TerminalSize, TerminalSnapshot,
    TerminalSubscription,
};
use rift_terminal::{TerminalEmulator, Vt100Emulator, WakeCallback};
use russh::ChannelMsg;
use std::sync::{Arc, Mutex};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch};

struct Screen {
    vt: Vt100Emulator,
    output: TerminalOutput,
    ready: bool,
    exit: Option<String>,
}
impl Screen {
    fn finish(&mut self, reason: String) {
        if self.exit.is_none() {
            self.exit = Some(reason);
            self.output.close();
        }
    }
    fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
        self.vt.feed(bytes);
        self.output.output(bytes);
        self.vt.take_responses()
    }
}

struct Input(Vec<u8>, OwnedSemaphorePermit);
pub struct Terminal {
    screen: Arc<Mutex<Screen>>,
    wake: WakeCallback,
    input: mpsc::Sender<Input>,
    space: Arc<Semaphore>,
    viewport: watch::Sender<TerminalSize>,
    stop: watch::Sender<()>,
}

impl Terminal {
    pub fn start(
        size: TerminalSize,
        wake: WakeCallback,
        connect: impl Future<Output = SshResult<Arc<Connection>>> + Send + 'static,
    ) -> SshResult<Self> {
        let size = TerminalSize::clamped(size.cols, size.rows);
        let screen = Arc::new(Mutex::new(Screen {
            vt: Vt100Emulator::new(size),
            output: TerminalOutput::default(),
            ready: false,
            exit: None,
        }));
        let (input, incoming) = mpsc::channel(128);
        let (viewport, dimensions) = watch::channel(size);
        let (stop, mut cancel) = watch::channel(());
        let terminal = Self {
            screen: screen.clone(),
            wake: wake.clone(),
            input,
            space: Arc::new(Semaphore::new(1024 * 1024)),
            viewport,
            stop,
        };
        runtime()?.spawn(async move {
            let session = tokio::select! {
                biased;
                _=cancel.changed()=>Err(Error::Cancelled),
                result=connect=>result,
            };
            let result = match session {
                Ok(transport) => {
                    Self::drive(&transport, dimensions, incoming, &screen, &wake, cancel).await
                }
                Err(e) => Err(e),
            };
            {
                let mut s = screen.lock().unwrap();
                if s.exit.is_none() {
                    let status = match result {
                        Ok(status) => status,
                        // Client diagnostics belong to the status UI, never to
                        // the PTY stream, the clipboard or a shared terminal.
                        Err(e) => e
                            .to_string()
                            .chars()
                            .filter(|c| !c.is_control())
                            .take(360)
                            .collect(),
                    };
                    s.finish(status);
                }
            }
            wake();
        });
        Ok(terminal)
    }

    async fn drive(
        transport: &Connection,
        mut dimensions: watch::Receiver<TerminalSize>,
        mut incoming: mpsc::Receiver<Input>,
        screen: &Mutex<Screen>,
        wake: &WakeCallback,
        mut cancel: watch::Receiver<()>,
    ) -> SshResult<String> {
        let channel = transport.session().await?;
        let size = *dimensions.borrow_and_update();
        channel
            .request_pty(
                true,
                "xterm-256color",
                size.cols.into(),
                size.rows.into(),
                0,
                0,
                &[],
            )
            .await?;
        let channel = accepted(channel).await?;
        channel.request_shell(true).await?;
        let channel = accepted(channel).await?;
        let (mut read, write) = channel.split();
        screen.lock().unwrap().ready = true;
        wake();
        // Keep reading output while a large paste waits for remote window credit.
        let (responses, mut replies) = mpsc::channel::<Vec<u8>>(32);
        let writer = async {
            loop {
                tokio::select! {
                    Some(Input(data,_permit))=incoming.recv()=>{write.data_bytes(data).await?;}
                    Some(response)=replies.recv()=>{write.data_bytes(response).await?;}
                    changed=dimensions.changed()=>{
                        if changed.is_err(){return Err(Error::Closed);}
                        let next=*dimensions.borrow_and_update();
                        write.window_change(next.cols.into(),next.rows.into(),0,0).await?;
                    }
                }
            }
        };
        let reader = async {
            let mut status = String::from("SSH 已断开");
            while let Some(msg) = read.wait().await {
                match msg {
                    ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. } => {
                        let reply = screen.lock().unwrap().feed(&data);
                        wake();
                        if !reply.is_empty() {
                            responses.send(reply).await.map_err(|_| Error::Closed)?;
                        }
                    }
                    ChannelMsg::ExitStatus { exit_status } => {
                        status = format!("进程已退出，状态码 {exit_status}")
                    }
                    ChannelMsg::ExitSignal { .. } => status = "远程进程已停止".into(),
                    ChannelMsg::Close => break,
                    _ => {}
                }
            }
            Ok(status)
        };
        let result = tokio::select! {
            _=cancel.changed()=>Ok("已关闭".into()),
            result=writer=>result,
            result=reader=>result
        };
        let _ = write.close().await;
        result
    }

    pub fn ready(&self) -> bool {
        let screen = self.screen.lock().unwrap();
        screen.ready && screen.exit.is_none()
    }
    pub fn clear_screen(&self) {
        {
            let mut screen = self.screen.lock().unwrap();
            screen.vt.clear();
            screen.output.clear();
        }
        (self.wake)();
    }
    pub fn mouse_protocol(&self) -> Option<rift_terminal::MouseProtocol> {
        let screen = self.screen.lock().ok()?;
        if !screen.ready || screen.exit.is_some() {
            return None;
        }
        screen.vt.mouse_protocol()
    }

    pub fn scroll(&self, delta: i32) {
        self.screen.lock().unwrap().vt.scroll(delta);
        (self.wake)();
    }
    pub fn selection_text(&self, start: (usize, usize), end: (usize, usize)) -> Option<String> {
        self.screen.lock().unwrap().vt.selection_text(start, end)
    }
}

impl ShellSession for Terminal {
    fn write_bytes(&self, bytes: &[u8]) -> Result<(), ProtocolError> {
        if bytes.is_empty() {
            return Ok(());
        }
        if !self.ready() {
            return Err(ProtocolError::Io("SSH 终端未就绪".into()));
        }
        let full = || ProtocolError::Io("SSH 输入过长或队列已满，请稍后重试".into());
        let permit = self
            .space
            .clone()
            .try_acquire_many_owned(u32::try_from(bytes.len()).map_err(|_| full())?)
            .map_err(|_| full())?;
        self.input
            .try_send(Input(bytes.to_vec(), permit))
            .map_err(|_| full())?;
        self.screen.lock().unwrap().vt.scroll_to_bottom();
        Ok(())
    }
    fn resize(&self, size: TerminalSize) -> Result<(), ProtocolError> {
        let size = TerminalSize::clamped(size.cols, size.rows);
        let mut screen = self.screen.lock().unwrap();
        if screen.vt.size() != size {
            screen.vt.resize(size);
            screen.output.resized(size);
            self.viewport.send_replace(size);
        }
        Ok(())
    }
    fn snapshot(&self) -> TerminalSnapshot {
        let screen = self.screen.lock().unwrap();
        screen
            .vt
            .snapshot(screen.exit.is_none(), screen.exit.clone())
    }
    fn read_text(&self, rows: Option<usize>) -> Result<String, ProtocolError> {
        Ok(self.screen.lock().unwrap().vt.tail(rows))
    }
    fn subscribe_output(&self) -> Result<TerminalSubscription, ProtocolError> {
        let mut screen = self.screen.lock().unwrap();
        let frame = screen.vt.live_frame();
        screen.output.subscribe(frame)
    }
    fn is_alive(&self) -> bool {
        self.screen.lock().unwrap().exit.is_none()
    }
    fn close(&self) -> Result<(), ProtocolError> {
        self.screen.lock().unwrap().finish("已关闭".into());
        self.stop.send_replace(());
        Ok(())
    }
}
impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.close();
    }
}
