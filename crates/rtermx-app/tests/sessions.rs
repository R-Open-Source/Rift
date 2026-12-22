use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui::TestAppContext;
use rtermx_app::{FocusedTarget, RtermxApp, TabKind};
use rtermx_core::{ConnectionConfig, ConnectionProfile, ProfileStore, ProtocolKind, SshConfig};
use rtermx_protocols::LocalFs;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);
impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "rtermx-session-test-{}-{}",
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[gpui::test]
fn closing_background_tabs_preserves_the_selected_session(cx: &mut TestAppContext) {
    let temp = TempDir::new();
    let (view, cx) = cx.add_window_view(|_, cx| RtermxApp::new(ProfileStore::new_in_memory(), cx));
    view.update(cx, |app, cx| {
        app.open_local_files_tab(LocalFs::new(&temp.0));
        app.open_port_forwards(cx);
        app.open_terminals_manager_tab();
        app.select_tab(0);
        let selected = app.active_tab().unwrap().id;
        app.close_tab(2);
        assert_eq!(app.active_tab().unwrap().id, selected);

        app.open_terminals_manager_tab();
        let selected = app.active_tab().unwrap().id;
        app.close_tab(0);
        assert_eq!(app.active_tab().unwrap().id, selected);
        app.close_tab(1);
        assert!(matches!(
            app.active_tab().unwrap().kind,
            TabKind::PortForwards
        ));
        app.close_tab(0);
        assert!(app.active_tab().is_none());
    });
}

#[gpui::test]
fn changing_tabs_does_not_keep_focus_in_a_hidden_form(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_, cx| RtermxApp::new(ProfileStore::new_in_memory(), cx));
    view.update(cx, |app, cx| {
        app.open_terminals_manager_tab();
        app.set_focused_target(FocusedTarget::CustomTermProgram);
        app.open_port_forwards(cx);
        assert_eq!(app.focused_target(), FocusedTarget::None);
        app.set_focused_target(FocusedTarget::ForwardName);
        app.select_tab(0);
        assert_eq!(app.focused_target(), FocusedTarget::None);
    });
}

#[gpui::test]
fn directory_results_follow_tab_ids_and_ignore_superseded_requests(cx: &mut TestAppContext) {
    let temp = TempDir::new();
    let first = temp.0.join("first");
    let latest = temp.0.join("latest");
    fs::create_dir(&first).unwrap();
    fs::create_dir(&latest).unwrap();
    fs::write(latest.join("latest.txt"), "latest result").unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| RtermxApp::new(ProfileStore::new_in_memory(), cx));
    let file_tab_id = view.update(cx, |app, cx| {
        app.open_local_files_tab(LocalFs::new(&temp.0));
        let id = app.active_tab().unwrap().id;
        app.navigate_active_dir_async(first.display().to_string(), cx);
        assert!(
            app.active_tab().unwrap().loading.is_some(),
            "request must return before blocking IO runs"
        );
        app.navigate_active_dir_async(latest.display().to_string(), cx);
        app.open_terminals_manager_tab();
        id
    });
    cx.run_until_parked();
    view.read_with(cx, |app, _| {
        assert!(matches!(
            app.active_tab().unwrap().kind,
            TabKind::TerminalsManager
        ));
        let tab = app.tabs().iter().find(|tab| tab.id == file_tab_id).unwrap();
        assert!(tab.loading.is_none());
        let current = tab.files().unwrap().current();
        let (current_path, entries) = (&current.current_path, &current.entries);
        assert_eq!(current_path, &latest.display().to_string());
        assert_eq!(entries[0].name, "latest.txt");
    });
    // A closed tab's result must not mutate a new tab reusing its vector position.
    view.update(cx, |app, cx| {
        app.select_tab(0);
        app.navigate_active_dir_async(first.display().to_string(), cx);
        app.close_tab(0);
        app.open_local_files_tab(LocalFs::new(&temp.0));
    });
    cx.run_until_parked();
    view.read_with(cx, |app, _| {
        let current_path = &app
            .active_tab()
            .unwrap()
            .files()
            .unwrap()
            .current()
            .current_path;
        assert_eq!(current_path, &temp.0.display().to_string());
    });
}

#[gpui::test]
fn built_in_s3_retry_preserves_the_file_session(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_, cx| RtermxApp::new(ProfileStore::new_in_memory(), cx));
    view.update(cx, |app, _| {
        app.set_quick_uri("s3://test-bucket");
        app.open_quick_uri();
        let id = app.active_tab().unwrap().id;
        assert!(!app.retry_active_remote_profile());
        assert_eq!(app.active_tab().unwrap().id, id);
        assert_eq!(app.tabs().len(), 1);
        assert!(app.status_message().contains("访问密钥"));
    });
}

#[cfg(unix)]
#[gpui::test]
fn embedded_ssh_keeps_original_profile_and_uses_argv_without_a_shell(cx: &mut TestAppContext) {
    use rtermx_core::SshAuth;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let config = SshConfig {
        host: "127.0.0.1".into(),
        port: listener.local_addr().unwrap().port(),
        username: "test-user".into(),
        auth: SshAuth::PrivateKey {
            key_path: PathBuf::from("/tmp/key with spaces"),
            has_passphrase: false,
        },
        ..SshConfig::default()
    };
    let profile = ConnectionProfile::new(
        "test-ssh",
        "SSH test",
        ConnectionConfig::Ssh(config.clone()),
    );
    let (view, cx) = cx.add_window_view(|_, cx| RtermxApp::new(ProfileStore::new_in_memory(), cx));
    view.update(cx, |app, _| {
        app.open_profile(profile.clone());
        let tab = app.active_tab().expect("system ssh should launch in a PTY");
        assert_eq!(tab.protocol(), ProtocolKind::Ssh);
        assert_eq!(tab.source_profile.as_ref(), Some(&profile));
        let TabKind::LocalTerminal {
            config: launched, ..
        } = &tab.kind
        else {
            panic!("SSH must be an interactive terminal")
        };
        assert_eq!(launched.shell.as_deref(), Some("ssh"));
        assert_eq!(launched.args, rtermx_core::build_ssh_argv(&config)[1..]);
        assert!(
            launched
                .args
                .iter()
                .any(|arg| arg == "/tmp/key with spaces")
        );
        app.close_tab(0);
    });
}

#[gpui::test]
fn utf8_preview_limit_does_not_turn_a_text_file_into_binary(cx: &mut TestAppContext) {
    let temp = TempDir::new();
    fs::write(temp.0.join("text.txt"), format!("{}中文", "a".repeat(8191))).unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| RtermxApp::new(ProfileStore::new_in_memory(), cx));
    view.update(cx, |app, _| {
        app.open_local_files_tab(LocalFs::new(&temp.0));
        let tab = app.active_tab_mut().unwrap();
        let entries = &tab.files().unwrap().current().entries;
        let entry = entries[0].clone();
        tab.preview_file(&entry).unwrap();
        let preview = tab
            .files()
            .unwrap()
            .current()
            .selected_preview
            .as_ref()
            .unwrap();
        assert!(preview.body.starts_with(&"a".repeat(8191)));
        assert!(preview.body.contains("仅预览"));
    });
}

#[gpui::test]
fn probing_during_connection_does_not_discard_the_connection_result(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_, cx| RtermxApp::new(ProfileStore::new_in_memory(), cx));
    view.update(cx, |app, cx| {
        app.set_quick_uri("s3://test-bucket");
        app.open_quick_uri_async(cx);
        assert!(app.active_tab().unwrap().loading.is_some());
        app.run_active_probe_async(cx);
        assert!(app.status_message().contains("请稍候"));
    });
    cx.run_until_parked();
    view.read_with(cx, |app, _| {
        let tab = app.active_tab().unwrap();
        assert!(tab.loading.is_none());
        let TabKind::RemoteProfile { probe_report, .. } = &tab.kind else {
            panic!()
        };
        assert_eq!(app.focused_target(), FocusedTarget::AuthId);
        assert!(probe_report.is_none());
    });
}

#[cfg(unix)]
#[test]
fn failed_command_send_keeps_the_command_for_retry() {
    use rtermx_app::WorkspaceTab;
    use rtermx_core::{LocalTerminalConfig, ShellSession};

    let mut tab = WorkspaceTab::open_local_terminal(
        1,
        "closed terminal".into(),
        LocalTerminalConfig {
            shell: Some("/bin/sh".into()),
            ..LocalTerminalConfig::default()
        },
        None,
    )
    .unwrap();
    let original = "printf '保留待发送命令'";
    if let TabKind::LocalTerminal {
        session,
        command_input,
        ..
    } = &mut tab.kind
    {
        session.close().unwrap();
        *command_input = original.into();
    }
    assert!(tab.send_terminal_command().is_err());
    let TabKind::LocalTerminal { command_input, .. } = &tab.kind else {
        panic!("expected terminal");
    };
    assert_eq!(command_input, original);
}
