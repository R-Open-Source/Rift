use super::*;
use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext, size};
use rift_server::{Database, RiftServer};
use std::time::Instant;

fn tick(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(Duration::from_millis(40));
    cx.run_until_parked();
}
fn click(cx: &mut VisualTestContext, selector: &'static str) {
    tick(cx);
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("missing {selector}"));
    assert!(
        bounds.size.width > px(1.) && bounds.size.height > px(1.),
        "collapsed {selector}"
    );
    cx.simulate_click(bounds.center(), Modifiers::none());
    tick(cx);
}

fn wait(
    view: &Entity<RiftApp>,
    cx: &mut VisualTestContext,
    what: &str,
    ok: impl Fn(&RiftApp) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !view.read_with(cx, |a, _| ok(a)) {
        tick(cx);
        assert!(
            Instant::now() < deadline,
            "timeout waiting for {what}: {:?}",
            view.read_with(cx, |a, _| (
                a.devices.note.clone(),
                a.devices.link.as_ref().map(|l| l.directory().error),
                a.status_message.clone()
            ))
        );
        std::thread::sleep(Duration::from_millis(12));
    }
    tick(cx);
}

fn paired(view: &Entity<RiftApp>, cx: &mut VisualTestContext, name: &str) {
    click(cx, "library-devices");
    assert!(cx.debug_bounds("connection-search").is_none());
    assert!(cx.debug_bounds("credential-search").is_none());
    click(cx, "device-name");
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    });
    cx.simulate_input(name);
    click(cx, "paste-code");
    click(cx, "device-pair");
    wait(view, cx, "online", |a| {
        a.devices
            .link
            .as_ref()
            .is_some_and(|l| l.directory().connected)
    });
    assert!(
        view.read_with(cx, |a, _| a.settings.settings().device_paired
            && a.devices.code.is_empty())
    );
}

#[gpui::test]
fn device_pairing_fits_the_center_and_rejects_invalid_codes(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|window, cx| {
        let app = RiftApp::new(ProfileStore::new_in_memory(), cx);
        window.focus(&app.focus_handle(cx), cx);
        app
    });
    for width in [1260., 760., 500.] {
        cx.simulate_resize(size(px(width), px(630.)));
        tick(cx);
        click(cx, "library-devices");
        let page = cx.debug_bounds("devices-page").unwrap();
        for field in ["pair-code", "device-name", "device-pair", "paste-code"] {
            let r = cx.debug_bounds(field).unwrap();
            assert!(
                r.left() >= page.left() && r.right() <= page.right() && r.bottom() <= page.bottom(),
                "{width} {field} {r:?} within {page:?}"
            );
        }
        assert!(cx.debug_bounds("catalog-group-0").is_none());
        cx.simulate_input("invalid");
        cx.simulate_keystrokes("enter");
        assert!(view.read_with(cx, |a, _| a.devices.failed
            && !a.devices.busy
            && a.tabs.is_empty()));
        cx.simulate_keystrokes("escape");
        assert!(view.read_with(cx, |a, _| a.devices.code.is_empty() && !a.showing_devices()));
        assert!(cx.debug_bounds("connection-search").is_some());
    }
}

#[gpui::test]
fn restore_distinguishes_missing_and_unreadable_device_identities(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|window, cx| {
        let app = RiftApp::new(ProfileStore::new_in_memory(), cx);
        window.focus(&app.focus_handle(cx), cx);
        app
    });
    view.update(cx, |app, cx| {
        let key = LoginKey::paired_device();
        app.vault.set_password(&key, "invalid-device-data").unwrap();
        app.settings.settings_mut().device_paired = true;
        app.settings.settings_mut().sync_connections = true;
        app.restore_device(cx);
    });
    wait(&view, cx, "recoverable vault error", |app| {
        !app.devices.busy && app.devices.failed
    });
    assert!(view.read_with(cx, |app, _| app.settings.settings().device_paired));
    click(cx, "library-devices");
    assert!(cx.debug_bounds("device-resume").is_some());
    view.update(cx, |app, _| {
        app.vault.forget(&LoginKey::paired_device()).unwrap()
    });
    click(cx, "device-resume");
    wait(&view, cx, "re-pair after lost identity", |app| {
        !app.devices.busy && !app.settings.settings().device_paired
    });
    assert!(!view.read_with(cx, |app, _| app.settings.settings().sync_connections));
    assert!(cx.debug_bounds("device-resume").is_none());
    assert!(cx.debug_bounds("pair-code").is_some());
}

#[cfg(unix)]
#[gpui::test]
fn two_native_apps_pair_share_sync_and_detach_without_killing_the_pty(cx: &mut TestAppContext) {
    use rift_core::{ShellSession, SshConfig};
    let runtime = network().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Database::open(dir.path()).unwrap());
    let server = runtime
        .block_on(RiftServer::start(
            db.clone(),
            "127.0.0.1:0".parse().unwrap(),
            None,
        ))
        .unwrap();
    let invite = db
        .bootstrap(&format!("http://{}", server.address()), None)
        .unwrap()
        .encode()
        .unwrap();
    let mut store = ProfileStore::with_starter_profiles();
    store
        .add(ConnectionProfile::new(
            "demo-host",
            "开发机",
            ConnectionConfig::Ssh(SshConfig {
                host: "dev.example.test".into(),
                username: "demo".into(),
                ..Default::default()
            }),
        ))
        .unwrap();

    let mut other = cx.clone();
    let (a, host) = cx.add_window_view(|window, cx| {
        let app = RiftApp::new(store, cx);
        window.focus(&app.focus_handle(cx), cx);
        app
    });
    host.simulate_resize(size(px(1160.), px(740.)));
    host.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string(invite.to_string())));
    tick(host);
    paired(&a, host, "主机");
    click(host, "device-invite");
    wait(&a, host, "invite", |app| {
        !app.devices.busy && app.devices.note.contains("配对码已复制")
    });
    let (b, guest) = other.add_window_view(|window, cx| {
        let app = RiftApp::new(ProfileStore::with_starter_profiles(), cx);
        window.focus(&app.focus_handle(cx), cx);
        app
    });
    guest.simulate_resize(size(px(822.), px(610.)));
    tick(guest);
    paired(&b, guest, "笔记本");
    click(host, "device-sync");
    wait(&a, host, "upload", |app| app.store.sync_index().is_some());
    click(guest, "device-sync");
    wait(&b, guest, "download", |app| {
        app.store.get("demo-host").is_some()
    });

    a.update_in(host,|app,window,cx|{
        app.open_embedded_local_terminal("工作区".into(),LocalTerminalConfig{
            shell:Some("/bin/sh".into()),
            args:vec!["-c".into(),r#"stty -echo; printf 'SHELL_READY\n'; while IFS= read -r text; do printf 'reply %s\n' "$text"; done"#.into()],
            working_dir:Some(dir.path().to_path_buf()),..Default::default()
        });
        window.focus(&app.focus_handle(cx),cx);cx.notify();
    });
    let has_text = |app: &RiftApp, needle: &str| {
        app.tabs.iter().any(|t|matches!(&t.kind,TabKind::LocalTerminal{session,..} if session.snapshot().lines.iter().any(|l|l.contains(needle))))
    };
    wait(&a, host, "local shell", |app| has_text(app, "SHELL_READY"));
    let pid = a.read_with(host, |app, _| match &app.tabs[0].kind {
        TabKind::LocalTerminal { session, .. } => session.process_id().unwrap(),
        _ => unreachable!(),
    });
    click(host, "terminal-sharing");
    click(host, "share-write-1");
    assert!(a.read_with(host, |app, _| app.tabs[0].share().is_none()));
    click(host, "device-confirm");
    let sid = a.read_with(host, |app, _| {
        app.tabs[0].share().unwrap().info().id.clone()
    });
    wait(&a, host, "enrolled viewer", |app| {
        app.devices
            .link
            .as_ref()
            .unwrap()
            .directory()
            .peers
            .iter()
            .any(|p| p.online)
    });
    wait(&b, guest, "host share", |app| {
        app.devices
            .link
            .as_ref()
            .unwrap()
            .directory()
            .peers
            .iter()
            .any(|p| p.sessions.iter().any(|s| s.id == sid))
    });
    let selector = Box::leak(format!("attach-{sid}").into_boxed_str());
    click(guest, selector);
    wait(&b, guest, "initial screen", |app| {
        has_text(app, "SHELL_READY")
            && app
                .active_tab()
                .and_then(WorkspaceTab::remote)
                .is_some_and(|s| s.status().writable)
    });
    assert!(guest.debug_bounds("toggle-files-panel").is_none());
    assert!(guest.debug_bounds("terminal-sharing").is_none());
    guest.simulate_input("远程输入");
    guest.simulate_keystrokes("enter");
    wait(&a, host, "PTY input", |app| has_text(app, "reply 远程输入"));
    wait(&b, guest, "mirrored output", |app| {
        has_text(app, "reply 远程输入")
    });
    guest.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-w"
    } else {
        "ctrl-shift-w"
    });
    wait(&b, guest, "viewer closed", |app| app.tabs.is_empty());
    a.read_with(host, |app, _| {
        let TabKind::LocalTerminal { session, .. } = &app.tabs[0].kind else {
            panic!()
        };
        assert_eq!(session.process_id(), Some(pid));
        session.write_bytes(b"owner\n").unwrap();
    });
    wait(&a, host, "owner shell kept running", |app| {
        has_text(app, "reply owner")
    });
    click(host, "share-off-1");
    click(host, "device-pause");
    assert!(!a.read_with(host, |app, _| app.devices_connected()));
    click(host, "device-resume");
    wait(&a, host, "stored device", |app| {
        app.devices
            .link
            .as_ref()
            .is_some_and(|l| l.directory().connected)
    });
    assert!(a.read_with(host, |app, _| app.tabs[0].share().is_none()));
    a.update(host, |app, cx| app.disconnect_device(cx));
    b.update(guest, |app, cx| app.disconnect_device(cx));
    runtime.block_on(server.shutdown()).unwrap();
}
