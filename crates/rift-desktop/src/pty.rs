use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use rift_core::{
    ConnectionConfig, ConnectionProfile, LocalTerminalConfig, ProtocolError, ProtocolKind,
    ShellSession, TerminalSize, TerminalSnapshot, resolve_default_shell,
};
use rift_protocols::ShellProvider;
use rift_terminal::{TerminalEmulator, Vt100Emulator, WakeCallback};

struct PtyState {
    output: rift_core::TerminalOutput,
    emulator: Box<dyn TerminalEmulator>,
    exit_status: Option<String>,
}

const MAX_PENDING_INPUT_BYTES: usize = 1024 * 1024;
const MAX_PENDING_INPUT_MESSAGES: usize = 128;

/// The byte budget includes the message currently blocked in the kernel write.
/// Producers never wait for the child to read, and an overflow rejects the whole
/// new message rather than accepting a prefix of a paste.
#[derive(Clone)]
struct PtyInput {
    sender: SyncSender<Vec<u8>>,
    pending_bytes: Arc<AtomicUsize>,
    closed: Arc<AtomicBool>,
}

impl PtyInput {
    fn channel() -> (Self, Receiver<Vec<u8>>) {
        let (sender, receiver) = mpsc::sync_channel(MAX_PENDING_INPUT_MESSAGES);
        (
            Self {
                sender,
                pending_bytes: Arc::new(AtomicUsize::new(0)),
                closed: Arc::new(AtomicBool::new(false)),
            },
            receiver,
        )
    }

    fn enqueue(&self, bytes: &[u8]) -> Result<(), ProtocolError> {
        if bytes.is_empty() {
            return Ok(());
        }
        if self.closed.load(Ordering::Acquire) {
            return Err(ProtocolError::Io("终端输入已关闭".into()));
        }
        let mut pending = self.pending_bytes.load(Ordering::Acquire);
        loop {
            let Some(total) = pending
                .checked_add(bytes.len())
                .filter(|total| *total <= MAX_PENDING_INPUT_BYTES)
            else {
                return Err(ProtocolError::Io(
                    "终端输入队列已满，本次输入未发送；请稍后重试或缩小粘贴内容（最多 1 MiB）"
                        .into(),
                ));
            };
            match self.pending_bytes.compare_exchange_weak(
                pending,
                total,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(current) => pending = current,
            }
        }
        match self.sender.try_send(bytes.to_vec()) {
            Ok(()) => Ok(()),
            Err(error) => {
                self.pending_bytes.fetch_sub(bytes.len(), Ordering::AcqRel);
                Err(ProtocolError::Io(match error {
                    TrySendError::Full(_) => "终端输入队列已满，本次输入未发送；请稍后重试".into(),
                    TrySendError::Disconnected(_) => "终端输入已关闭".into(),
                }))
            }
        }
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
    }
}

fn input_failed(
    state: &Mutex<PtyState>,
    alive: &AtomicBool,
    error: &impl std::fmt::Display,
    wake: &Option<WakeCallback>,
) {
    alive.store(false, Ordering::Release);
    if let Ok(mut state) = state.lock() {
        state.exit_status = Some(format!("终端输入失败：{error}"));
    }
    if let Some(wake) = wake {
        wake();
    }
}

fn write_input_loop(
    mut writer: Box<dyn Write + Send>,
    receiver: Receiver<Vec<u8>>,
    input: PtyInput,
    state: Arc<Mutex<PtyState>>,
    alive: Arc<AtomicBool>,
    wake: Option<WakeCallback>,
) {
    while !input.closed.load(Ordering::Acquire) {
        let bytes = match receiver.recv_timeout(Duration::from_millis(100)) {
            Ok(bytes) => bytes,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        if input.closed.load(Ordering::Acquire) {
            break;
        }
        let result = writer.write_all(&bytes).and_then(|()| writer.flush());
        input.pending_bytes.fetch_sub(bytes.len(), Ordering::AcqRel);
        if let Err(error) = result {
            if !input.closed.load(Ordering::Acquire) {
                input_failed(&state, &alive, &error, &wake);
            }
            input.close();
            break;
        }
    }
    input.close();
}

/// Interactive desktop local PTY session backed by `portable-pty` and a pluggable
/// [`TerminalEmulator`] (currently [`Vt100Emulator`]).
pub struct LocalPtySession {
    master: Mutex<Box<dyn MasterPty + Send>>,
    input: PtyInput,
    child: Mutex<Box<dyn Child + Send + Sync>>,
    state: Arc<Mutex<PtyState>>,
    alive: Arc<AtomicBool>,
    size: Mutex<TerminalSize>,
    shell_display: String,
}

impl LocalPtySession {
    /// Spawns a new local PTY session with the provided configuration, viewport size,
    /// and optional wake callback for UI redraw notifications.
    pub fn spawn(
        config: &LocalTerminalConfig,
        initial_size: TerminalSize,
        on_output: Option<WakeCallback>,
    ) -> Result<Self, ProtocolError> {
        let size = TerminalSize::clamped(initial_size.cols, initial_size.rows);
        let shell = resolve_default_shell(config);

        if let Some(dir) = &config.working_dir
            && !dir.is_dir()
        {
            return Err(ProtocolError::NotFound(format!(
                "working directory does not exist or is not a directory: {}",
                dir.display()
            )));
        }

        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: size.rows,
                cols: size.cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|err| ProtocolError::Io(format!("failed to open PTY: {err}")))?;

        let mut cmd = CommandBuilder::new(&shell);
        // Finder launches with a minimal PATH. Let macOS /etc/zprofile and
        // the user's .zprofile initialize it before the interactive .zshrc.
        // Explicit arguments (including -c, -f and -i) choose their own mode.
        if cfg!(target_os = "macos")
            && config.args.is_empty()
            && std::path::Path::new(&shell)
                .file_name()
                .is_some_and(|name| name == "zsh")
        {
            cmd.arg("-l");
        }
        cmd.args(&config.args);
        if let Some(dir) = &config.working_dir {
            cmd.cwd(dir);
        }
        cmd.env("TERM", "xterm-256color");
        for (key, value) in &config.env {
            cmd.env(key, value);
        }

        // Prepare both handles before starting the child so a failed allocation cannot
        // leave a shell running without an owning session.
        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|err| ProtocolError::Io(format!("failed to clone PTY reader: {err}")))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|err| ProtocolError::Io(format!("failed to take PTY writer: {err}")))?;

        let mut child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|err| ProtocolError::Io(format!("failed to spawn '{shell}': {err}")))?;
        drop(pair.slave);

        let state = Arc::new(Mutex::new(PtyState {
            output: Default::default(),
            emulator: Box::new(Vt100Emulator::new(size)),
            exit_status: None,
        }));
        let alive = Arc::new(AtomicBool::new(true));
        let (input, receiver) = PtyInput::channel();
        let writer_input = input.clone();
        let writer_state = Arc::clone(&state);
        let writer_alive = Arc::clone(&alive);
        let writer_wake = on_output.clone();
        thread::Builder::new()
            .name("rift-pty-writer".into())
            .spawn(move || {
                write_input_loop(
                    writer,
                    receiver,
                    writer_input,
                    writer_state,
                    writer_alive,
                    writer_wake,
                )
            })
            .map_err(|error| {
                let _ = terminate_child(child.as_mut());
                ProtocolError::Io(format!("failed to spawn PTY writer thread: {error}"))
            })?;

        let reader_state = Arc::clone(&state);
        let reader_alive = Arc::clone(&alive);
        let reader_input = input.clone();
        thread::Builder::new()
            .name("rift-pty-reader".to_string())
            .spawn(move || {
                let mut buf = [0u8; 4096];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            let responses = if let Ok(mut guard) = reader_state.lock() {
                                guard.emulator.feed(&buf[..n]);
                                guard.output.output(&buf[..n]);
                                guard.emulator.take_responses()
                            } else {
                                break;
                            };
                            // Replies use the same FIFO as keyboard input, with no I/O
                            // under the emulator state lock or on the UI thread.
                            if let Err(error) = reader_input.enqueue(&responses) {
                                input_failed(&reader_state, &reader_alive, &error, &on_output);
                                break;
                            }
                            if let Some(cb) = &on_output {
                                cb();
                            }
                        }
                        Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
                reader_alive.store(false, Ordering::SeqCst);
                reader_input.close();
                if let Ok(mut guard) = reader_state.lock() {
                    guard.output.close();
                    guard
                        .exit_status
                        .get_or_insert_with(|| "已关闭".to_string());
                }
                if let Some(cb) = &on_output {
                    cb();
                }
            })
            .map_err(|err| {
                input.close();
                let _ = terminate_child(child.as_mut());
                ProtocolError::Io(format!("failed to spawn PTY reader thread: {err}"))
            })?;

        Ok(Self {
            master: Mutex::new(pair.master),
            input,
            child: Mutex::new(child),
            state,
            alive,
            size: Mutex::new(size),
            shell_display: shell,
        })
    }

    pub fn process_id(&self) -> Option<u32> {
        if !self.alive.load(Ordering::Acquire) {
            return None;
        }
        self.child.try_lock().ok()?.process_id()
    }

    /// Returns the resolved shell command name/path.
    pub fn shell(&self) -> &str {
        &self.shell_display
    }

    /// Convenience helper to write UTF-8 text into the PTY.
    pub fn write_str(&self, text: &str) -> Result<(), ProtocolError> {
        self.write_bytes(text.as_bytes())
    }

    /// Clears the visible VT screen and scrollback buffer without restarting the shell.
    pub fn clear_screen(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.emulator.clear();
            guard.output.clear();
        }
    }

    /// Return the mouse reporting mode requested by the running application.
    pub fn mouse_protocol(&self) -> Option<rift_terminal::MouseProtocol> {
        if !self.alive.load(Ordering::Acquire) {
            return None;
        }
        self.state.lock().ok()?.emulator.mouse_protocol()
    }

    /// Positive deltas reveal older output in terminal history.
    pub fn scroll(&self, delta: i32) {
        if let Ok(mut guard) = self.state.lock() {
            guard.emulator.scroll(delta);
        }
    }

    /// Read across the retained history without changing the user's viewport.
    pub fn selection_text(&self, start: (usize, usize), end: (usize, usize)) -> Option<String> {
        self.state.lock().ok()?.emulator.selection_text(start, end)
    }

    fn poll_child_exit(&self) {
        if let Ok(mut child) = self.child.lock()
            && let Ok(Some(status)) = child.try_wait()
        {
            self.alive.store(false, Ordering::SeqCst);
            self.input.close();
            if let Ok(mut guard) = self.state.lock()
                && !guard
                    .exit_status
                    .as_deref()
                    .is_some_and(|status| status.starts_with("终端输入失败"))
            {
                guard.exit_status = Some(status.to_string());
            }
        }
    }
}

impl ShellSession for LocalPtySession {
    fn write_bytes(&self, data: &[u8]) -> Result<(), ProtocolError> {
        if data.is_empty() {
            return Ok(());
        }
        let mut state = self
            .state
            .lock()
            .map_err(|_| ProtocolError::Other("PTY state lock poisoned".into()))?;
        self.input.enqueue(data)?;
        state.emulator.scroll_to_bottom();
        Ok(())
    }

    fn resize(&self, size: TerminalSize) -> Result<(), ProtocolError> {
        let size = TerminalSize::clamped(size.cols, size.rows);
        let mut current = self
            .size
            .lock()
            .map_err(|_| ProtocolError::Other("PTY size lock poisoned".into()))?;
        if *current == size {
            return Ok(());
        }

        let master = self
            .master
            .lock()
            .map_err(|_| ProtocolError::Other("PTY master lock poisoned".into()))?;
        let mut guard = self
            .state
            .lock()
            .map_err(|_| ProtocolError::Other("PTY state lock poisoned".into()))?;
        master
            .resize(PtySize {
                rows: size.rows,
                cols: size.cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|err| ProtocolError::Io(format!("failed to resize PTY: {err}")))?;
        guard.emulator.resize(size);
        guard.output.resized(size);
        // Commit only after both the PTY and emulator have the new dimensions.
        // A failed resize must remain retryable with the same requested size.
        *current = size;
        Ok(())
    }

    fn read_text(&self, rows: Option<usize>) -> Result<String, ProtocolError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| ProtocolError::Io("终端状态不可用".into()))?;
        Ok(guard.emulator.tail(rows))
    }
    fn subscribe_output(&self) -> Result<rift_core::TerminalSubscription, ProtocolError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| ProtocolError::Io("终端状态不可用".into()))?;
        let frame = guard.emulator.live_frame();
        guard.output.subscribe(frame)
    }
    fn snapshot(&self) -> TerminalSnapshot {
        self.poll_child_exit();
        let alive = self.alive.load(Ordering::SeqCst);
        match self.state.lock() {
            Ok(guard) => guard.emulator.snapshot(alive, guard.exit_status.clone()),
            Err(_) => {
                let mut fallback = Vt100Emulator::new(TerminalSize { cols: 80, rows: 24 });
                fallback.feed(b"<terminal state unavailable>");
                fallback.snapshot(false, Some("状态不可用".to_string()))
            }
        }
    }

    fn is_alive(&self) -> bool {
        self.poll_child_exit();
        self.alive.load(Ordering::SeqCst)
    }

    fn close(&self) -> Result<(), ProtocolError> {
        self.input.close();
        let status = {
            let mut child = self
                .child
                .lock()
                .map_err(|_| ProtocolError::Other("PTY child lock poisoned".into()))?;
            terminate_child(child.as_mut())
                .map_err(|err| ProtocolError::Io(format!("failed to close PTY child: {err}")))?
        };
        self.alive.store(false, Ordering::SeqCst);
        let mut guard = self
            .state
            .lock()
            .map_err(|_| ProtocolError::Other("PTY state lock poisoned".into()))?;
        guard.exit_status = Some(status.to_string());
        Ok(())
    }
}

fn terminate_child(child: &mut dyn Child) -> std::io::Result<portable_pty::ExitStatus> {
    // portable-pty's Unix kill implementation signals the saved PID directly.
    // Never signal a child that has already been reaped: its PID may be reused.
    if let Some(status) = child.try_wait()? {
        return Ok(status);
    }
    if let Err(err) = child.kill() {
        // The child may have exited between try_wait and kill. Otherwise, do not
        // enter an unbounded wait after a failed termination request.
        return match child.try_wait()? {
            Some(status) => Ok(status),
            None => Err(err),
        };
    }
    child.wait()
}

impl Drop for LocalPtySession {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

/// Desktop [`ShellProvider`] registering [`LocalPtySession`] for [`ProtocolKind::LocalTerminal`].
#[derive(Debug, Default)]
pub struct LocalPtyShellProvider;

impl ShellProvider for LocalPtyShellProvider {
    fn provider_name(&self) -> &'static str {
        "desktop-local-pty"
    }

    fn supports_protocol(&self, kind: ProtocolKind) -> bool {
        kind == ProtocolKind::LocalTerminal
    }

    fn open_shell(
        &self,
        profile: &ConnectionProfile,
        size: TerminalSize,
        wake: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<Box<dyn ShellSession>, ProtocolError> {
        match &profile.config {
            ConnectionConfig::LocalTerminal(cfg) => {
                let session = LocalPtySession::spawn(cfg, size, wake)?;
                Ok(Box::new(session))
            }
            other => Err(ProtocolError::InvalidConfig(format!(
                "LocalPtyShellProvider cannot handle {}",
                other.kind()
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use portable_pty::{ChildKiller, ExitStatus};

    #[derive(Clone, Debug)]
    struct TestChild {
        status: Option<ExitStatus>,
        kill_fails: bool,
        kill_calls: usize,
        wait_calls: usize,
    }

    impl ChildKiller for TestChild {
        fn kill(&mut self) -> std::io::Result<()> {
            self.kill_calls += 1;
            if self.kill_fails {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "test child cannot be terminated",
                ));
            }
            self.status = Some(ExitStatus::with_signal("KILL"));
            Ok(())
        }

        fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
            Box::new(self.clone())
        }
    }

    impl Child for TestChild {
        fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
            Ok(self.status.clone())
        }

        fn wait(&mut self) -> std::io::Result<ExitStatus> {
            self.wait_calls += 1;
            self.status
                .clone()
                .ok_or_else(|| std::io::Error::other("wait would block"))
        }

        fn process_id(&self) -> Option<u32> {
            None
        }

        #[cfg(windows)]
        fn as_raw_handle(&self) -> Option<std::os::windows::io::RawHandle> {
            None
        }
    }

    #[test]
    fn closing_reaped_child_never_signals_its_old_pid() {
        let mut child = TestChild {
            status: Some(ExitStatus::with_exit_code(7)),
            kill_fails: false,
            kill_calls: 0,
            wait_calls: 0,
        };
        assert_eq!(terminate_child(&mut child).unwrap().exit_code(), 7);
        assert_eq!(terminate_child(&mut child).unwrap().exit_code(), 7);
        assert_eq!(child.kill_calls, 0);
        assert_eq!(child.wait_calls, 0);
    }

    #[test]
    fn failed_termination_returns_without_waiting_for_running_child() {
        let mut child = TestChild {
            status: None,
            kill_fails: true,
            kill_calls: 0,
            wait_calls: 0,
        };
        assert_eq!(
            terminate_child(&mut child).unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
        assert_eq!(child.kill_calls, 1);
        assert_eq!(child.wait_calls, 0);
    }

    #[test]
    fn failed_resize_keeps_old_dimensions_and_can_be_retried() {
        let original = TerminalSize::DEFAULT;
        let pair = native_pty_system()
            .openpty(PtySize {
                cols: original.cols,
                rows: original.rows,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        // Keep the slave open throughout the test; no process needs to run.
        let _slave = pair.slave;
        let session = LocalPtySession {
            master: Mutex::new(pair.master),
            input: PtyInput::channel().0,
            child: Mutex::new(Box::new(TestChild {
                status: Some(ExitStatus::with_exit_code(0)),
                kill_fails: false,
                kill_calls: 0,
                wait_calls: 0,
            })),
            state: Arc::new(Mutex::new(PtyState {
                output: Default::default(),
                emulator: Box::new(Vt100Emulator::new(original)),
                exit_status: None,
            })),
            alive: Arc::new(AtomicBool::new(false)),
            size: Mutex::new(original),
            shell_display: "test".into(),
        };
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = session.state.lock().unwrap();
            panic!("poison emulator state to simulate a failed resize");
        }));

        let requested = TerminalSize {
            cols: 120,
            rows: 36,
        };
        assert!(session.resize(requested).is_err());
        assert_eq!(*session.size.lock().unwrap(), original);
        let kernel_size = session.master.lock().unwrap().get_size().unwrap();
        assert_eq!(
            (kernel_size.cols, kernel_size.rows),
            (original.cols, original.rows)
        );

        session.state.clear_poison();
        session.resize(requested).unwrap();
        let snapshot = session.snapshot();
        assert_eq!(
            (snapshot.cols, snapshot.rows),
            (requested.cols, requested.rows)
        );
        let kernel_size = session.master.lock().unwrap().get_size().unwrap();
        assert_eq!(
            (kernel_size.cols, kernel_size.rows),
            (requested.cols, requested.rows)
        );
    }

    #[cfg(unix)]
    #[test]
    fn pty_answers_cursor_queries_and_input_returns_to_live_output() {
        let config = LocalTerminalConfig {
            shell: Some("/bin/sh".into()),
            args: vec![
                "-c".into(),
                // The marker only appears after the child has consumed and verified
                // the emulator's response; it cannot pass from terminal input echo.
                r#"stty -echo -icanon min 1 time 0; printf '\033[6n'; reply=$(dd bs=1 count=6 2>/dev/null); expected=$(printf '\033[1;1R'); [ "$reply" = "$expected" ] || exit 9; i=0; while [ $i -lt 40 ]; do printf 'line-%s\r\n' "$i"; i=$((i+1)); done; printf 'QUERY_REPLY_OK'; dd bs=1 count=1 >/dev/null 2>&1"#.into(),
            ],
            ..LocalTerminalConfig::default()
        };
        let session =
            LocalPtySession::spawn(&config, TerminalSize { cols: 80, rows: 24 }, None).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            let snapshot = session.snapshot();
            if snapshot.lines.iter().any(|line| line == "QUERY_REPLY_OK") {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "PTY query did not receive its reply: {snapshot:?}"
            );
            thread::sleep(std::time::Duration::from_millis(10));
        }
        session.scroll(10);
        assert_eq!(session.snapshot().scrollback_offset, 10);
        session.write_bytes(b"x").unwrap();
        assert_eq!(session.snapshot().scrollback_offset, 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_zsh_loads_the_login_path_before_zshrc_unless_args_are_explicit() {
        // Model a Finder launch without relying on the developer's dotfiles or packages.
        let home = tempfile::tempdir().unwrap();
        let dir = home.path();
        std::fs::create_dir(dir.join("bin")).unwrap();
        std::os::unix::fs::symlink("/bin/echo", dir.join("bin/rift-prompt")).unwrap();
        std::fs::write(
            dir.join(".zprofile"),
            "export PATH=\"$ZDOTDIR/bin:$PATH\"\n",
        )
        .unwrap();
        std::fs::write(
            dir.join(".zshrc"),
            r#"if [[ -o login && -o interactive ]]; then
    rift-prompt LOGIN_PATH_READY
else
    print -r -- EXPLICIT_NONLOGIN
fi
PROMPT='test> '
"#,
        )
        .unwrap();
        let path = dir.display().to_string();
        for (args, expected) in [
            (vec![], "LOGIN_PATH_READY"),
            (vec!["-i".to_owned()], "EXPLICIT_NONLOGIN"),
        ] {
            let config = LocalTerminalConfig {
                shell: Some("/bin/zsh".into()),
                args,
                working_dir: Some(dir.to_owned()),
                env: [
                    ("HOME".into(), path.clone()),
                    ("ZDOTDIR".into(), path.clone()),
                    ("PATH".into(), "/usr/bin:/bin:/usr/sbin:/sbin".into()),
                ]
                .into(),
                ..Default::default()
            };
            let session = LocalPtySession::spawn(&config, TerminalSize::DEFAULT, None).unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            loop {
                let screen = session.snapshot();
                if screen.lines.iter().any(|line| line.trim() == expected) {
                    break;
                }
                assert!(
                    screen.alive && std::time::Instant::now() < deadline,
                    "expected {expected} in {:?}",
                    screen.lines
                );
                thread::sleep(Duration::from_millis(10));
            }
        }
    }

    #[test]
    fn input_overflow_rejects_whole_messages_without_reordering() {
        let (input, receiver) = PtyInput::channel();
        input.enqueue(&vec![b'a'; MAX_PENDING_INPUT_BYTES]).unwrap();
        assert!(input.enqueue(b"rejected").is_err());
        let accepted = receiver.recv().unwrap();
        assert_eq!(accepted.len(), MAX_PENDING_INPUT_BYTES);
        assert!(accepted.iter().all(|&byte| byte == b'a'));
        assert!(receiver.try_recv().is_err());
        input
            .pending_bytes
            .fetch_sub(accepted.len(), Ordering::AcqRel);
        for index in 0..MAX_PENDING_INPUT_MESSAGES {
            input.enqueue(&[index as u8]).unwrap();
        }
        assert!(input.enqueue(b"rejected").is_err());
        assert_eq!(
            input.pending_bytes.load(Ordering::Acquire),
            MAX_PENDING_INPUT_MESSAGES
        );
        for index in 0..MAX_PENDING_INPUT_MESSAGES {
            assert_eq!(receiver.recv().unwrap(), vec![index as u8]);
        }
        assert!(receiver.try_recv().is_err());
        input.close();
        assert!(input.enqueue(b"closed").is_err());
    }

    #[test]
    fn background_write_errors_close_input_update_status_and_wake_ui() {
        struct FailedWriter;
        impl Write for FailedWriter {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "test PTY gone",
                ))
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let (input, receiver) = PtyInput::channel();
        let state = Arc::new(Mutex::new(PtyState {
            output: Default::default(),
            emulator: Box::new(Vt100Emulator::new(TerminalSize::DEFAULT)),
            exit_status: None,
        }));
        let alive = Arc::new(AtomicBool::new(true));
        let notified = Arc::new(AtomicBool::new(false));
        let wake = Arc::clone(&notified);
        input.enqueue(b"accepted").unwrap();
        write_input_loop(
            Box::new(FailedWriter),
            receiver,
            input.clone(),
            Arc::clone(&state),
            Arc::clone(&alive),
            Some(Arc::new(move || {
                wake.store(true, Ordering::Release);
            })),
        );
        assert!(!alive.load(Ordering::Acquire));
        assert!(notified.load(Ordering::Acquire));
        assert!(
            state
                .lock()
                .unwrap()
                .exit_status
                .as_deref()
                .unwrap()
                .contains("test PTY gone")
        );
        assert!(input.enqueue(b"retry").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn raw_sleeping_child_does_not_block_enqueue_and_receives_fifo_bytes() {
        let config = LocalTerminalConfig {
            shell: Some("/bin/sh".into()),
            args: vec!["-c".into(), r#"stty raw -echo; printf 'QUEUE_READY\r\n'; sleep 2; first=$(dd bs=1 count=8192 2>/dev/null); second=$(dd bs=1 count=8192 2>/dev/null); expected_first=$(printf '%8192s' '' | tr ' ' A); expected_second=$(printf '%8192s' '' | tr ' ' B); if [ "$first" = "$expected_first" ] && [ "$second" = "$expected_second" ]; then printf 'QUEUE_ORDER_OK'; else printf 'QUEUE_ORDER_BAD'; fi"#.into()],
            ..LocalTerminalConfig::default()
        };
        let session = LocalPtySession::spawn(&config, TerminalSize::DEFAULT, None).unwrap();
        let wait_for = |marker: &str| {
            let deadline = std::time::Instant::now() + Duration::from_secs(8);
            loop {
                let snapshot = session.snapshot();
                if snapshot.lines.iter().any(|line| line == marker) {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "missing {marker}: {snapshot:?}"
                );
                thread::sleep(Duration::from_millis(10));
            }
        };
        wait_for("QUEUE_READY");
        let start = std::time::Instant::now();
        session.write_bytes(&[b'A'; 8192]).unwrap();
        session.write_bytes(&[b'B'; 8192]).unwrap();
        assert!(
            start.elapsed() < Duration::from_millis(750),
            "enqueue waited for sleeping child"
        );
        assert!(
            session
                .write_bytes(&vec![b'X'; MAX_PENDING_INPUT_BYTES + 1])
                .is_err()
        );
        wait_for("QUEUE_ORDER_OK");
        session.close().unwrap();
        assert!(session.write_bytes(b"after close").is_err());
    }
}

#[cfg(all(unix, test))]
mod capture_tests {
    use super::*;
    use rift_core::TerminalChange;
    #[test]
    fn capture_returns_exact_pty_bytes_resize_clear_and_final_output() {
        let shell=LocalTerminalConfig{shell:Some("/bin/sh".into()),args:vec!["-c".into(),"stty raw -echo; printf READY; dd bs=1 count=3 2>/dev/null; printf '\\033[31mEND\\033[0m'".into()],..Default::default()};
        let session = LocalPtySession::spawn(&shell, TerminalSize::DEFAULT, None).unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(4);
        while !session.read_text(None).unwrap().contains("READY") {
            assert!(std::time::Instant::now() < until);
            thread::sleep(Duration::from_millis(10));
        }
        let sub = session.subscribe_output().unwrap();
        assert!(sub.initial.vt.contains("READY"));
        session.clear_screen();
        session
            .resize(TerminalSize {
                cols: 120,
                rows: 40,
            })
            .unwrap();
        session.write_bytes(&[0xff, 0, b'\r']).unwrap();
        let mut data = Vec::new();
        let mut seq = sub.initial.sequence;
        let mut clear = false;
        let mut resize = false;
        loop {
            let event = sub.recv_timeout(Duration::from_secs(4)).unwrap();
            seq += 1;
            assert_eq!(seq, event.sequence);
            match &event.change {
                TerminalChange::Output(bytes) => data.extend_from_slice(bytes),
                TerminalChange::Resized(size) => {
                    assert_eq!(size.cols, 120);
                    resize = true;
                }
                TerminalChange::Clear => clear = true,
                TerminalChange::Closed => break,
            }
        }
        assert!(clear && resize);
        assert_eq!(data, b"\xff\0\r\x1b[31mEND\x1b[0m");
    }
}
