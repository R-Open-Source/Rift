use std::fs;
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui::{Focusable, Modifiers, TestAppContext, px, size};
use rift_app::{
    FocusedTarget, ProtocolFilter, RiftApp, TabKind, parent_path_for_protocol,
    resolve_terminal_font_family, split_line_at_display_col,
};
use rift_core::{
    ConnectionConfig, ConnectionProfile, LaunchSpec, LocalTerminalConfig, ProfileStore,
    ProtocolError, ProtocolKind, S3Config, SettingsStore, ShellSession, SshConfig, TerminalTarget,
};
use rift_desktop::TerminalLauncher;
use rift_protocols::LocalFs;

fn unique_temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "rift-gpui-test-{label}-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[derive(Default)]
struct RecordingLauncher {
    launched: Mutex<Vec<LaunchSpec>>,
}

impl RecordingLauncher {
    fn specs(&self) -> Vec<LaunchSpec> {
        self.launched.lock().unwrap().clone()
    }
}

impl TerminalLauncher for RecordingLauncher {
    fn launch(&self, spec: &LaunchSpec) -> Result<(), ProtocolError> {
        self.launched.lock().unwrap().push(spec.clone());
        Ok(())
    }
}

#[gpui::test]
fn gpui_window_renders_theme_filters_and_profile_crud(cx: &mut TestAppContext) {
    let mut store = ProfileStore::with_starter_profiles();
    store
        .add(ConnectionProfile::new(
            "ssh-bastion",
            "Prod Bastion",
            ConnectionConfig::Ssh(SshConfig {
                host: "10.0.0.10".into(),
                port: 22,
                username: "ops".into(),
                ..SshConfig::default()
            }),
        ))
        .unwrap();

    let (view, visual_cx) = cx.add_window_view(|_window, cx| RiftApp::new(store, cx));
    visual_cx.run_until_parked();

    view.update(visual_cx, |app, cx| {
        assert!(app.is_dark_mode());
        app.toggle_theme();
        assert!(!app.is_dark_mode());
        app.toggle_theme();
        assert!(app.is_dark_mode());

        app.set_filter(ProtocolFilter::Only(ProtocolKind::Ssh));
        assert_eq!(app.filter(), ProtocolFilter::Only(ProtocolKind::Ssh));

        // Open modal, reject empty host, then save valid SSH profile.
        app.open_new_profile_modal(Some(ProtocolKind::Ssh));
        assert!(app.is_new_profile_modal_open());
        assert!(!app.save_new_profile());
        assert_eq!(app.store().len(), 2);

        app.draft_mut().name = "Staging API".into();
        app.draft_mut().host = "192.168.10.25".into();
        assert!(app.draft_mut().username.is_empty());
        assert!(!app.save_new_profile());
        app.draft_mut().username = "deploy".into();
        assert!(app.save_new_profile());
        assert!(!app.is_new_profile_modal_open());
        assert_eq!(app.store().len(), 3);

        app.delete_profile("ssh-bastion");
        assert_eq!(app.store().len(), 2);
        cx.notify();
    });
    visual_cx.run_until_parked();
}

#[gpui::test]
fn legacy_external_defaults_and_uri_overrides_keep_sessions_embedded(cx: &mut TestAppContext) {
    let temp = unique_temp_dir("embedded-only");
    let launcher = Arc::new(RecordingLauncher::default());
    let launcher_trait: Arc<dyn TerminalLauncher> = launcher.clone();
    let (view, visual_cx) = cx.add_window_view(|_window, cx| {
        RiftApp::with_dependencies(
            ProfileStore::with_starter_profiles(),
            SettingsStore::new_in_memory(),
            launcher_trait,
            cx,
        )
    });

    // Reserve a loopback endpoint for the SSH process: no test contacts a remote machine.
    #[cfg(unix)]
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();

    view.update(visual_cx, |app, cx| {
        // Recreate a persisted external-terminal default from an older version.
        app.custom_term_draft_mut().id = "ghostty-custom".into();
        app.custom_term_draft_mut().name = "Ghostty Custom".into();
        app.custom_term_draft_mut().program = "ghostty".into();
        assert!(app.save_custom_terminal_draft());
        app.set_default_terminal(TerminalTarget::external("ghostty-custom"));

        for (id, override_target) in [
            ("legacy-default", None),
            (
                "legacy-override",
                Some(TerminalTarget::external("ghostty-custom")),
            ),
        ] {
            app.open_profile(ConnectionProfile::new(
                id,
                id,
                ConnectionConfig::LocalTerminal(LocalTerminalConfig {
                    shell: Some(if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }.into()),
                    working_dir: Some(temp.clone()),
                    terminal_target: override_target,
                    ..LocalTerminalConfig::default()
                }),
            ));
            assert!(matches!(
                app.active_tab().map(|tab| &tab.kind),
                Some(TabKind::LocalTerminal { .. })
            ));
            assert_eq!(
                app.active_tab().unwrap().protocol(),
                ProtocolKind::LocalTerminal
            );
        }
        assert_eq!(app.tabs().len(), 2);

        #[cfg(unix)]
        {
            // The legacy URI option is accepted, but its session stays inside rift.
            let port = listener.local_addr().unwrap().port();
            app.set_quick_uri(format!(
                "ssh://ops@127.0.0.1:{port}?terminal=ghostty-custom"
            ));
            app.open_quick_uri_async(cx);
            assert_eq!(app.tabs().len(), 3);
            let tab = app.active_tab().unwrap();
            assert_eq!(tab.protocol(), ProtocolKind::Ssh);
            let TabKind::LocalTerminal { config, session, ssh, .. } = &tab.kind else {
                panic!("SSH URI must open an embedded channel");
            };
            assert!(config.shell.is_none() && config.args.is_empty());
            assert!(session.process_id().is_none());
            assert!(ssh.is_some());
            assert!(matches!(&tab.source_profile.as_ref().unwrap().config, ConnectionConfig::Ssh(c) if c.username=="ops" && c.port==port));
        }
        assert!(
            launcher.specs().is_empty(),
            "opening a profile must never launch an external terminal"
        );
        while !app.tabs().is_empty() {
            app.close_tab(0);
        }
        cx.notify();
    });
    visual_cx.run_until_parked();
    assert!(launcher.specs().is_empty());
    let _ = fs::remove_dir_all(&temp);
}

#[gpui::test]
fn storage_opens_directly_to_authentication_without_extension_setup(cx: &mut TestAppContext) {
    for uri in ["s3://example", "smb://ops@localhost/public"] {
        let (view, ui) =
            cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
        view.update(ui, |app, cx| {
            app.set_quick_uri(uri);
            app.open_quick_uri_async(cx);
        });
        ui.run_until_parked();
        assert!(ui.debug_bounds("file-auth-secret").is_some());
        assert!(ui.debug_bounds("remote-install-plugin").is_none());
        assert!(ui.debug_bounds("remote-open-plugins").is_none());
        assert_eq!(view.read_with(ui, |app, _| app.tabs().len()), 1);
    }
}

#[gpui::test]
fn embedded_terminal_local_files_and_tcp_probe_work_end_to_end(cx: &mut TestAppContext) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();

    let root = unique_temp_dir("files");
    let subdir = root.join("configs");
    fs::create_dir_all(&subdir).unwrap();
    fs::write(subdir.join("hello.txt"), "rift gpui preview body").unwrap();

    let mut store = ProfileStore::new_in_memory();
    store
        .add(ConnectionProfile::new(
            "local-sh",
            "Test Shell",
            ConnectionConfig::LocalTerminal(LocalTerminalConfig {
                shell: Some(if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }.into()),
                ..LocalTerminalConfig::default()
            }),
        ))
        .unwrap();
    store
        .add(ConnectionProfile::new(
            "ssh-probe",
            "Probe Target",
            ConnectionConfig::Ssh(SshConfig {
                host: "127.0.0.1".into(),
                port,
                username: "tester".into(),
                ..SshConfig::default()
            }),
        ))
        .unwrap();

    let (view, visual_cx) = cx.add_window_view(|_window, cx| RiftApp::new(store, cx));
    visual_cx.run_until_parked();

    // 1. Embedded Local Terminal executes a real command via PTY.
    view.update(visual_cx, |app, cx| {
        let local = app.store().get("local-sh").unwrap().clone();
        app.open_profile(local);
        app.send_active_terminal_command(Some("echo RIFT_GPUI_E2E_PASS".into()));
        cx.notify();
    });

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut found = false;
    while Instant::now() < deadline {
        found = view.read_with(visual_cx, |app, _| {
            if let Some(tab) = app.active_tab()
                && let TabKind::LocalTerminal { session, .. } = &tab.kind
            {
                return session
                    .snapshot()
                    .lines
                    .iter()
                    .any(|line| line.contains("RIFT_GPUI_E2E_PASS"));
            }
            false
        });
        if found {
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    assert!(found, "expected PTY output in GPUI LocalTerminal tab");

    // 2. Local File Browser navigates directory & previews file.
    view.update(visual_cx, |app, cx| {
        app.open_local_files_tab(LocalFs::new(&root));
        let tab = app.active_tab_mut().unwrap();
        tab.navigate_dir(subdir.display().to_string()).unwrap();
        let file_entry = match &tab.kind {
            TabKind::FileBrowser { browser } => browser
                .current()
                .entries
                .iter()
                .find(|e| e.name == "hello.txt")
                .cloned()
                .expect("hello.txt should be listed"),
            _ => panic!("expected FileBrowser tab"),
        };
        tab.preview_file(&file_entry).unwrap();
        match &tab.kind {
            TabKind::FileBrowser { browser } => assert_eq!(
                browser.current().selected_preview.as_ref().unwrap().body,
                "rift gpui preview body"
            ),
            _ => panic!("expected file preview"),
        }

        // 3. Remote TCP probe detects local listener.
        let ssh = app.store().get("ssh-probe").unwrap().clone();
        app.open_profile(ssh);
        app.run_active_probe();
        assert!(
            app.status_message().contains("TCP 连接成功"),
            "unexpected status: {}",
            app.status_message()
        );
        cx.notify();
    });
    visual_cx.run_until_parked();

    drop(listener);
    let _ = fs::remove_dir_all(&root);
}

#[gpui::test]
fn gpui_keystrokes_drive_inputs_modal_escape_and_direct_pty_typing(cx: &mut TestAppContext) {
    let mut store = ProfileStore::new_in_memory();
    store
        .add(ConnectionProfile::new(
            "local-keys",
            "Key Shell",
            ConnectionConfig::LocalTerminal(LocalTerminalConfig {
                shell: Some(if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }.into()),
                ..LocalTerminalConfig::default()
            }),
        ))
        .unwrap();

    let (view, visual_cx) = cx.add_window_view(|_window, cx| RiftApp::new(store, cx));
    visual_cx.run_until_parked();

    // 1. Focus root, open New Profile modal, press Escape -> closes modal.
    visual_cx.update(|window, cx| {
        let handle = view.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
        view.update(cx, |app, cx| {
            app.open_new_profile_modal(Some(ProtocolKind::Ssh));
            cx.notify();
        });
    });
    visual_cx.run_until_parked();
    assert!(view.read_with(visual_cx, |app, _| app.is_new_profile_modal_open()));

    visual_cx.simulate_keystrokes("escape");
    visual_cx.run_until_parked();
    assert!(!view.read_with(visual_cx, |app, _| app.is_new_profile_modal_open()));

    // 2. An invalid URI stays in the session search. Escape clears, then exits.
    visual_cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-k"
    } else {
        "ctrl-shift-k"
    });
    visual_cx.run_until_parked();
    assert!(visual_cx.debug_bounds("session-search").is_some());
    visual_cx.simulate_input("ssh://@");
    visual_cx.simulate_keystrokes("enter");
    visual_cx.run_until_parked();
    assert!(visual_cx.debug_bounds("session-error").is_some());
    visual_cx.simulate_keystrokes("escape escape");
    visual_cx.run_until_parked();
    assert!(visual_cx.debug_bounds("session-search").is_none());

    // 3. Open live embedded terminal and type a command directly via GPUI keystrokes into PTY!
    view.update(visual_cx, |app, cx| {
        let profile = app.store().get("local-keys").unwrap().clone();
        app.open_profile(profile);
        assert_eq!(app.focused_target(), FocusedTarget::TerminalViewport);
        cx.notify();
    });
    visual_cx.run_until_parked();

    visual_cx.simulate_keystrokes("e c h o space K E Y _ O K enter");
    visual_cx.run_until_parked();

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut found = false;
    while Instant::now() < deadline {
        found = view.read_with(visual_cx, |app, _| {
            if let Some(tab) = app.active_tab()
                && let TabKind::LocalTerminal { session, .. } = &tab.kind
            {
                return session
                    .snapshot()
                    .lines
                    .iter()
                    .any(|line| line.trim() == "KEY_OK");
            }
            false
        });
        if found {
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    assert!(found, "expected direct GPUI keystrokes to execute in PTY");
}

#[gpui::test]
fn gpui_layout_bounds_embedded_modal_and_click_focus_work(cx: &mut TestAppContext) {
    let mut store = ProfileStore::new_in_memory();
    store
        .add(ConnectionProfile::new(
            "local-click",
            "Click Shell",
            ConnectionConfig::LocalTerminal(LocalTerminalConfig {
                shell: Some(if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }.into()),
                ..LocalTerminalConfig::default()
            }),
        ))
        .unwrap();

    let (view, visual_cx) = cx.add_window_view(|_window, cx| RiftApp::new(store, cx));
    visual_cx.simulate_resize(size(px(1260.0), px(780.0)));
    visual_cx.run_until_parked();

    // 1. Verify connection-search does NOT stretch vertically (regression for `.flex_1()` in flex_col).
    let search_bounds = visual_cx
        .debug_bounds("connection-search")
        .expect("connection-search bounds");
    let list_bounds = visual_cx
        .debug_bounds("library-results")
        .expect("library-results bounds");
    let search_h = f32::from(search_bounds.size.height);
    let list_h = f32::from(list_bounds.size.height);
    assert!(
        (16.0..=60.0).contains(&search_h),
        "connection search should be single-line height, got {search_h}px"
    );
    assert!(
        list_h > 300.0,
        "library results should receive remaining height, got {list_h}px"
    );

    // 2. Legacy external terminal configuration must not reintroduce handoff controls.
    // Modal fields remain editable with tab navigation and correct single-line bounds.
    view.update(visual_cx, |app, cx| {
        app.custom_term_draft_mut().id = "ghostty-nightly".into();
        app.custom_term_draft_mut().name = "Ghostty Nightly".into();
        app.custom_term_draft_mut().program = "ghostty".into();
        assert!(app.save_custom_terminal_draft());
        app.open_new_profile_modal(Some(ProtocolKind::Ssh));
        cx.notify();
    });
    visual_cx.run_until_parked();
    assert!(
        visual_cx
            .debug_bounds("modal-term-ghostty-nightly")
            .is_none()
    );
    assert!(visual_cx.debug_bounds("modal-term-default").is_none());

    for selector in [
        "modal-profile-name",
        "modal-profile-group",
        "modal-username",
        "modal-key-path",
        "modal-jump-host",
    ] {
        let bounds = visual_cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("missing bounds for {selector}"));
        let h = f32::from(bounds.size.height);
        assert!(
            (16.0..=60.0).contains(&h),
            "modal input '{selector}' should have single-line height, got {h}px"
        );
    }

    // Focus modal via clicking modal-profile-name, then press Tab -> moves to ProfileGroup.
    let name_bounds = visual_cx.debug_bounds("modal-profile-name").unwrap();
    visual_cx.simulate_click(name_bounds.center(), Modifiers::none());
    visual_cx.run_until_parked();
    assert_eq!(
        view.read_with(visual_cx, |app, _| app.focused_target()),
        FocusedTarget::ProfileName
    );
    visual_cx.simulate_keystrokes("tab");
    visual_cx.run_until_parked();
    assert_eq!(
        view.read_with(visual_cx, |app, _| app.focused_target()),
        FocusedTarget::ProfileGroup
    );

    // Clicking the modal backdrop closes the modal cleanly without clicking buttons underneath.
    let backdrop_bounds = visual_cx
        .debug_bounds("new-profile-modal-backdrop")
        .unwrap();
    let corner_click = gpui::point(
        backdrop_bounds.origin.x + px(12.0),
        backdrop_bounds.origin.y + px(12.0),
    );
    visual_cx.simulate_click(corner_click, Modifiers::none());
    visual_cx.run_until_parked();
    assert!(!view.read_with(visual_cx, |app, _| app.is_new_profile_modal_open()));

    // 3. Click the connection in the library WITHOUT any manual window.focus() call in the test,
    //    then immediately type keystrokes and verify the PTY executes them AND resizes dynamically!
    let open_btn = visual_cx
        .debug_bounds("open-local-click")
        .expect("open-local-click button bounds");
    visual_cx.simulate_click(open_btn.center(), Modifiers::none());
    visual_cx.run_until_parked();

    visual_cx.simulate_keystrokes("e c h o space C L I C K _ F O C U S _ O K enter");
    visual_cx.run_until_parked();

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut found = false;
    while Instant::now() < deadline {
        found = view.read_with(visual_cx, |app, _| {
            if let Some(tab) = app.active_tab()
                && let TabKind::LocalTerminal { session, .. } = &tab.kind
            {
                return session
                    .snapshot()
                    .lines
                    .iter()
                    .any(|line| line.trim() == "CLICK_FOCUS_OK");
            }
            false
        });
        if found {
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    assert!(
        found,
        "opening a connection from the library must focus window so direct PTY typing works immediately"
    );

    // Resizing window dynamically resizes the embedded PTY grid.
    let initial_cols = view.read_with(visual_cx, |app, _| match &app.active_tab().unwrap().kind {
        TabKind::LocalTerminal { session, .. } => session.snapshot().cols,
        _ => panic!("expected LocalTerminal"),
    });
    visual_cx.simulate_resize(size(px(820.0), px(520.0)));
    visual_cx.run_until_parked();
    let smaller_cols = view.read_with(visual_cx, |app, _| match &app.active_tab().unwrap().kind {
        TabKind::LocalTerminal { session, .. } => session.snapshot().cols,
        _ => panic!("expected LocalTerminal"),
    });
    assert!(
        smaller_cols < initial_cols,
        "expected PTY cols to shrink on window resize ({initial_cols} -> {smaller_cols})"
    );
}

#[test]
fn protocol_parent_paths() {
    // 1. Verify protocol-aware parent paths for S3, SFTP, and SMB.
    assert_eq!(
        parent_path_for_protocol(ProtocolKind::S3, "logs/2026", ""),
        Some("logs".to_string())
    );
    assert_eq!(
        parent_path_for_protocol(ProtocolKind::S3, "logs", ""),
        Some(String::new())
    );
    assert_eq!(parent_path_for_protocol(ProtocolKind::S3, "", ""), None);
    assert_eq!(
        parent_path_for_protocol(ProtocolKind::Sftp, "/var/www", "/"),
        Some("/var".to_string())
    );
    assert_eq!(
        parent_path_for_protocol(ProtocolKind::Sftp, "/var", "/"),
        Some("/".to_string())
    );
    assert_eq!(parent_path_for_protocol(ProtocolKind::Sftp, "/", "/"), None);

    assert_eq!(
        parent_path_for_protocol(ProtocolKind::Smb, "/public/folder", "/"),
        Some("/public".into())
    );
}

#[test]
fn terminal_font_resolution_and_unicode_cursor_splitting() {
    // 1. Generic "monospace" and missing fonts resolve to a concrete installed monospace font.
    let linux_fonts = vec![
        "Ubuntu".to_string(),
        "DejaVu Sans".to_string(),
        "Liberation Mono".to_string(),
    ];
    assert_eq!(
        resolve_terminal_font_family("monospace", &linux_fonts),
        "Liberation Mono"
    );
    assert_eq!(
        resolve_terminal_font_family("MissingFont", &linux_fonts),
        "Liberation Mono"
    );
    assert_eq!(
        resolve_terminal_font_family("Liberation Mono", &linux_fonts),
        "Liberation Mono"
    );
    // Empty font list (e.g. NoopTextSystem) preserves configured font name.
    assert_eq!(resolve_terminal_font_family("Menlo", &[]), "Menlo");

    // 2. Display-column cursor splitting handles CJK double-width glyphs, combining marks,
    //    and cursor positions beyond the trimmed end of the line.
    assert_eq!(
        split_line_at_display_col("中文光标ABCD", 8),
        ("中文光标".to_string(), "A".to_string(), "BCD".to_string())
    );
    assert_eq!(
        split_line_at_display_col("中文光标ABCD", 3),
        ("中".to_string(), "文".to_string(), "光标ABCD".to_string())
    );
    assert_eq!(
        split_line_at_display_col("a\u{0301}b", 0),
        (String::new(), "a\u{0301}".to_string(), "b".to_string())
    );
    assert_eq!(
        split_line_at_display_col("a\u{0301}b", 1),
        ("a\u{0301}".to_string(), "b".to_string(), String::new())
    );
    assert_eq!(
        split_line_at_display_col("LEFT", 10),
        ("LEFT      ".to_string(), " ".to_string(), String::new())
    );
    assert_eq!(
        split_line_at_display_col("", 0),
        (String::new(), " ".to_string(), String::new())
    );
}

#[gpui::test]
fn narrow_window_layout_keeps_actions_and_status_within_bounds(cx: &mut TestAppContext) {
    let mut store = ProfileStore::with_starter_profiles();
    store
        .add(ConnectionProfile::new(
            "local-narrow",
            "Narrow Shell",
            ConnectionConfig::LocalTerminal(LocalTerminalConfig {
                shell: Some(if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }.into()),
                ..LocalTerminalConfig::default()
            }),
        ))
        .unwrap();
    store
        .add(ConnectionProfile::new(
            "s3-very-long",
            "Archive Bucket S3 Very Long Production Profile Name Example",
            ConnectionConfig::S3(S3Config {
                endpoint: Some("https://minio.internal.example.com:9000".into()),
                region: "us-east-1".into(),
                bucket: "company-production-backups-2026".into(),
                prefix: "logs/rift/".into(),
                force_path_style: true,
                ..S3Config::default()
            }),
        ))
        .unwrap();

    let (view, visual_cx) = cx.add_window_view(|_window, cx| RiftApp::new(store, cx));
    let win_w = 860.0f32;
    visual_cx.simulate_resize(size(px(win_w), px(620.0)));
    visual_cx.run_until_parked();

    let assert_within_window = |visual_cx: &mut gpui::VisualTestContext, selector: &'static str| {
        let bounds = visual_cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("missing bounds for selector '{selector}'"));
        let right = f32::from(bounds.origin.x + bounds.size.width);
        assert!(
            right <= win_w + 1.0,
            "selector '{selector}' overflowed window width ({right:.1}px > {win_w:.1}px)"
        );
    };

    // 1. The font-size control stays inside the narrow window.
    view.update(visual_cx, |app, cx| {
        app.open_terminals_manager_tab();
        cx.notify();
    });
    visual_cx.run_until_parked();
    assert_within_window(visual_cx, "terminal-font-reset");
    assert_within_window(visual_cx, "status-bar-summary");

    // 2. The persistent shortcuts stay inside the narrow viewport.
    for id in ["show-transfers", "btn-port-forwards", "btn-terminals"] {
        assert_within_window(visual_cx, id);
    }

    // 3. RemoteProfile header button & status bar summary stay inside 860px window even with long name/URI.
    view.update(visual_cx, |app, cx| {
        let p = app.store().get("s3-very-long").unwrap().clone();
        app.open_profile(p);
        cx.notify();
    });
    visual_cx.run_until_parked();
    assert_within_window(visual_cx, "remote-probe");
    assert_within_window(visual_cx, "status-bar-summary");

    // 4. Keep the terminal full height. Session actions are reachable by Shift+right-click.
    view.update(visual_cx, |app, cx| {
        let p = app.store().get("local-narrow").unwrap().clone();
        app.open_profile(p);
        cx.notify();
    });
    visual_cx.run_until_parked();
    assert!(visual_cx.debug_bounds("workspace-tools").is_none());
    assert_within_window(visual_cx, "status-bar-summary");
    let viewport = visual_cx.debug_bounds("terminal-viewport").unwrap();
    assert!(viewport.size.height >= px(530.0));
    assert!(visual_cx.debug_bounds("term-command-input").is_none());
    visual_cx.simulate_mouse_down(
        viewport.center(),
        gpui::MouseButton::Right,
        Modifiers {
            shift: true,
            ..Modifiers::none()
        },
    );
    visual_cx.simulate_mouse_up(
        viewport.center(),
        gpui::MouseButton::Right,
        Modifiers {
            shift: true,
            ..Modifiers::none()
        },
    );
    visual_cx.run_until_parked();
    assert_within_window(visual_cx, "term-restart");
    assert_within_window(visual_cx, "term-clear");
}
