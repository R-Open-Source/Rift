use rift_core::{
    ProtocolError, ShellSession, TerminalOutput, TerminalSize, TerminalSnapshot,
    TerminalSubscription,
};
use rift_link::{DeviceKey, Link, Route};
use rift_server::{Database, RiftServer};
use rift_terminal::{TerminalEmulator, Vt100Emulator};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Default)]
struct Terminal(Mutex<Buffer>);
struct Buffer {
    screen: Vt100Emulator,
    output: TerminalOutput,
    input: Vec<u8>,
    closed: bool,
}
impl Default for Buffer {
    fn default() -> Self {
        let mut screen = Vt100Emulator::new(TerminalSize::DEFAULT);
        screen.feed("远端 $ ".as_bytes());
        Self {
            screen,
            output: TerminalOutput::default(),
            input: Vec::new(),
            closed: false,
        }
    }
}
impl Terminal {
    fn print(&self, bytes: &[u8]) {
        let mut b = self.0.lock().unwrap();
        b.screen.feed(bytes);
        b.output.output(bytes);
    }
}
impl ShellSession for Terminal {
    fn is_alive(&self) -> bool {
        !self.0.lock().unwrap().closed
    }
    fn write_bytes(&self, bytes: &[u8]) -> Result<(), ProtocolError> {
        self.0.lock().unwrap().input.extend_from_slice(bytes);
        Ok(())
    }
    fn snapshot(&self) -> TerminalSnapshot {
        self.0.lock().unwrap().screen.snapshot(true, None)
    }
    fn read_text(&self, rows: Option<usize>) -> Result<String, ProtocolError> {
        Ok(self.0.lock().unwrap().screen.tail(rows))
    }
    fn close(&self) -> Result<(), ProtocolError> {
        let mut b = self.0.lock().unwrap();
        b.closed = true;
        b.output.close();
        Ok(())
    }
    fn resize(&self, size: TerminalSize) -> Result<(), ProtocolError> {
        let mut b = self.0.lock().unwrap();
        b.screen.resize(size);
        b.output.resized(size);
        Ok(())
    }
    fn subscribe_output(&self) -> Result<TerminalSubscription, ProtocolError> {
        let mut b = self.0.lock().unwrap();
        let frame = b.screen.live_frame();
        b.output.subscribe(frame)
    }
}
async fn until(mut ok: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(15), async {
        while !ok() {
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("terminal transition timed out");
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn private_relay_works_without_udp() -> anyhow::Result<()> {
    check(true).await
}
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn paired_endpoints_use_direct_ip() -> anyhow::Result<()> {
    check(false).await
}

async fn check(relay_only: bool) -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = Arc::new(Database::open(tmp.path())?);
    let server = RiftServer::start(db.clone(), "127.0.0.1:0".parse()?, None).await?;
    let invite = db.bootstrap(&format!("http://{}", server.address()), None)?;
    let owner = DeviceKey::pair(&invite.encode()?, "电脑 A").await?;
    let a = Link::start(owner, relay_only, Arc::new(|| {})).await?;
    let token = a.invite().await?;
    let guest = DeviceKey::pair(&token, "电脑 B").await?;
    let b = Link::start(guest.clone(), relay_only, Arc::new(|| {})).await?;
    let host = Arc::new(Terminal::default());
    let share = a.share(host.clone(), "测试终端", false)?;
    let ready = |id: &str| {
        a.refresh();
        b.refresh();
        a.directory().peers.iter().any(|p| p.online)
            && b.directory()
                .peers
                .iter()
                .any(|p| p.sessions.iter().any(|s| s.id == id))
    };
    until(|| ready(&share.info().id)).await;
    let viewer = b.attach(a.device().id(), &share.info().id)?;
    let expected = if relay_only {
        Route::Relay
    } else {
        Route::Direct
    };
    until(|| viewer.status().route == expected).await;
    assert_eq!(viewer.snapshot().lines[0], "远端 $ ");
    let initial = server.relayed_bytes();
    // A visible label alone doesn't prove the data path. Compare the relay's
    // measured traffic against a burst of uncompressed terminal output.
    for _ in 0..32 {
        host.print(&[b'x'; 4096]);
    }
    host.print(b"\r\nburst-finished\r\n");
    until(|| viewer.read_text(None).unwrap().contains("burst-finished")).await;
    let delta = server.relayed_bytes() - initial;
    println!(
        "{}: 131072 terminal bytes, {delta} bytes via server including control",
        if relay_only { "relay" } else { "direct" }
    );
    if relay_only {
        assert!(delta >= 131072)
    } else {
        assert!(delta < 16384)
    }
    assert!(!viewer.status().writable);
    assert_eq!(share.viewers(), 1);
    assert!(viewer.write_bytes(b"secret").is_err());
    assert!(host.0.lock().unwrap().input.is_empty());
    let data = "你好".as_bytes();
    host.print(&data[..2]);
    host.print(&data[2..]);
    host.resize(TerminalSize { cols: 68, rows: 20 })?;
    until(|| viewer.snapshot().cols == 68).await;
    assert!(viewer.read_text(None)?.contains("你好"));
    drop(share);
    until(|| !viewer.is_alive()).await;
    assert!(host.is_alive());
    let share = a.share(host.clone(), "终端", true)?;
    until(|| ready(&share.info().id)).await;
    let viewer = b.attach(a.device().id(), &share.info().id)?;
    until(|| viewer.status().writable).await;
    viewer.write_bytes(b"\x00raw\x1b[D")?;
    until(|| !host.0.lock().unwrap().input.is_empty()).await;
    assert_eq!(host.0.lock().unwrap().input, b"\x00raw\x1b[D");
    drop(viewer);
    until(|| share.viewers() == 0).await;
    assert!(host.is_alive());
    let viewer = b.attach(a.device().id(), &share.info().id)?;
    until(|| viewer.status().writable).await;
    a.revoke(guest.id()).await?;
    until(|| !viewer.is_alive()).await;
    assert!(viewer.write_bytes(b"blocked").is_err());
    assert!(host.is_alive());
    a.close();
    b.close();
    server.shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
#[ignore = "requires an isolated RiftServer bootstrap file"]
async fn deployed_server_smoke() -> anyhow::Result<()> {
    use rift_core::ProfileStore;
    use rift_link::sync::SyncResult;
    let invite = std::fs::read_to_string(std::env::var("RIFT_TEST_TICKET_FILE")?)?;
    let owner = DeviceKey::pair(invite.trim(), "Smoke A").await?;
    let a = Link::start(owner, false, Arc::new(|| {})).await?;
    let viewer = DeviceKey::pair(&a.invite().await?, "Smoke B").await?;
    let b = Link::start(viewer.clone(), true, Arc::new(|| {})).await?;
    let mut one = ProfileStore::new_in_memory();
    one.create_group("测试组")?;
    assert!(matches!(
        a.sync(&one, None).await?,
        SyncResult::Applied {
            revision: 1,
            uploaded: true,
            ..
        }
    ));
    let SyncResult::Applied { library, .. } = b.sync(&ProfileStore::new_in_memory(), None).await?
    else {
        anyhow::bail!("sync review")
    };
    assert!(library.groups().contains("测试组"));
    let host = Arc::new(Terminal::default());
    let share = a.share(host.clone(), "测试会话", true)?;
    until(|| {
        b.refresh();
        b.directory()
            .peers
            .iter()
            .any(|p| p.sessions.iter().any(|s| s.id == share.info().id))
    })
    .await;
    let remote = b.attach(a.device().id(), &share.info().id)?;
    until(|| remote.status().route == Route::Relay).await;
    remote.write_bytes(b"demo-input")?;
    until(|| host.0.lock().unwrap().input == b"demo-input").await;
    host.print(b"smoke-output");
    until(|| remote.read_text(None).unwrap().contains("smoke-output")).await;
    a.revoke(viewer.id()).await?;
    until(|| !remote.is_alive()).await;
    assert!(host.is_alive());
    assert!(b.sync(&library, None).await.is_err());
    b.close();
    a.close();
    Ok(())
}
