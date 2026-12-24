//! Test the real CLI and IPC boundary on disposable PTYs. Never target
//! another running application or the user's actual control directory.
#![cfg(unix)]
#[cfg(unix)]
mod common;
use gpui::{TestAppContext, VisualTestContext, px, size};
use rtermx_app::{RtermxApp, TabKind};
use rtermx_core::{ControlAccess, LocalTerminalConfig, ProfileStore, ShellSession};
use std::{
    io::Write,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

fn launch(dir: &Path, args: &[&str], stdin: &[u8]) -> Child {
    let mut cli = Command::new(common::binary())
        .arg("ctl")
        .args(args)
        .env("RTERMX_CONTROL_DIR", dir)
        .env("SHELL", "/bin/sh")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    cli.stdin.take().unwrap().write_all(stdin).unwrap();
    cli
}
fn pump(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(Duration::from_millis(25));
    cx.run_until_parked();
    thread::sleep(Duration::from_millis(10));
}
fn collect(cx: &mut VisualTestContext, mut child: Child) -> Output {
    let end = Instant::now() + Duration::from_secs(7);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= end {
            let _ = child.kill();
            panic!("control command timed out");
        }
        pump(cx);
    }
    child.wait_with_output().unwrap()
}
#[gpui::test]
fn cli_respects_access_reads_and_targets_the_requested_background_pty(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir_in("/tmp").unwrap();
    let dir = temp.path().join("run");
    let socket = dir.join("ctl.sock");
    let (view, cx) = cx.add_window_view(|_, cx| RtermxApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1180.), px(800.)));
    let id = view.update(cx, |app, cx| {
        app.set_control_directory(dir.clone());
        app.open_embedded_local_terminal(
            "脚本会话".into(),
            LocalTerminalConfig {
                shell: Some("/bin/sh".into()),
                env: [("PS1".into(), "$ ".into())].into(),
                working_dir: Some(temp.path().into()),
                ..Default::default()
            },
        );
        app.send_active_terminal_command(Some("printf 'initial-中文\\n'".into()));
        app.open_terminals_manager_tab();
        cx.notify();
        let TabKind::LocalTerminal { session, .. } = &app.tabs()[0].kind else {
            panic!()
        };
        session.process_id().unwrap().to_string()
    });
    cx.run_until_parked();
    assert!(!socket.exists());
    assert!(
        !collect(cx, launch(&dir, &["sessions"], &[]))
            .status
            .success()
    );
    view.update(cx, |app, cx| {
        app.set_terminal_control(ControlAccess::ReadOnly, cx)
    });
    assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o777, 0o700);
    assert_eq!(
        socket.metadata().unwrap().permissions().mode() & 0o777,
        0o600
    );
    let run = |cx: &mut VisualTestContext, args: &[&str], ok: bool| {
        let answer = collect(cx, launch(&dir, args, &[]));
        assert_eq!(
            answer.status.success(),
            ok,
            "failed {:?}: {}",
            args,
            String::from_utf8_lossy(&answer.stderr)
        );
        String::from_utf8(answer.stdout).unwrap()
    };
    let list = run(cx, &["sessions"], true);
    assert!(list.contains(&id) && list.contains("脚本会话"));
    assert!(run(cx, &["read", &id, "4"], true).contains("initial-中文"));
    for command in [
        vec!["new"],
        vec!["send", &id, "touch denied"],
        vec!["write", &id],
        vec!["key", &id, "enter"],
    ] {
        run(cx, &command, false);
    }
    assert!(!temp.path().join("denied").exists());
    let feed = launch(&dir, &["events", &id], &[]);
    for _ in 0..16 {
        pump(cx);
    }
    view.update(cx, |app, cx| {
        app.set_terminal_control(ControlAccess::ReadWrite, cx)
    });
    let response = collect(cx, feed);
    assert!(response.status.success());
    let initial: serde_json::Value =
        serde_json::from_slice(response.stdout.split(|b| *b == b'\n').next().unwrap()).unwrap();
    assert!(initial["vt"].as_str().unwrap().contains("initial-中文"));
    let follow = launch(&dir, &["follow", &id], &[]);
    let events = launch(&dir, &["events", &id], &[]);
    for _ in 0..20 {
        pump(cx);
    }
    let result = collect(cx, launch(&dir, &["write", &id], b"printf 'exact' > typed"));
    assert!(result.status.success());
    assert!(!temp.path().join("typed").exists());
    run(cx, &["key", &id, "enter", "not-a-real-key"], false);
    assert!(!temp.path().join("typed").exists());
    run(cx, &["key", &id, "enter"], true);
    run(
        cx,
        &["send", &id, "printf '\\033[32mgreen\\033[0m\\n'"],
        true,
    );
    assert_eq!(std::fs::read(temp.path().join("typed")).unwrap(), b"exact");
    assert!(run(cx, &["read", &id, "3"], true).contains("green"));
    assert!(view.read_with(cx, |app, _| matches!(
        app.active_tab().unwrap().kind,
        TabKind::TerminalsManager
    )));
    view.update(cx, |app, cx| {
        app.set_terminal_control(ControlAccess::Disabled, cx)
    });
    assert!(!socket.exists());
    let raw = collect(cx, follow).stdout;
    assert!(raw.windows(10).any(|w| w == b"\x1b[32mgreen"));
    let stream = String::from_utf8(collect(cx, events).stdout).unwrap();
    let packets: Vec<serde_json::Value> = stream
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(packets.len() >= 2);
    assert!(
        packets
            .windows(2)
            .all(|p| p[1]["sequence"].as_u64() == p[0]["sequence"].as_u64().map(|s| s + 1))
    );
    assert!(packets[1]["change"]["type"] == "output");
    assert!(
        view.read_with(cx, |app, _| app.settings().settings().terminal_control
            == ControlAccess::Disabled)
    );
    view.update(cx, |app, cx| {
        app.set_terminal_control(ControlAccess::ReadWrite, cx)
    });
    let new = run(cx, &["new", temp.path().to_str().unwrap()], true);
    assert_ne!(new.trim(), id);
    view.read_with(cx, |app, _| {
        let TabKind::LocalTerminal { session, .. } = &app.active_tab().unwrap().kind else {
            panic!()
        };
        assert_eq!(session.process_id().unwrap().to_string(), new.trim());
        assert!(session.is_alive());
    });
    view.update(cx, |app, cx| {
        app.set_terminal_control(ControlAccess::Disabled, cx)
    });
}
