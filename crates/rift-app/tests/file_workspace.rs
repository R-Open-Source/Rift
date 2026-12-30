use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext, point, px, size};
use rift_app::{
    RiftApp,
    file_browser::{FilePane, SortBy},
};
use rift_core::{LocalTerminalConfig, ProfileStore};
use rift_protocols::{LocalFs, transfer::Route};

struct Sample(PathBuf);
impl Sample {
    fn new() -> Self {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "rift-dual-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(dir.join("a/sub")).unwrap();
        fs::create_dir_all(dir.join("b/folder")).unwrap();
        fs::write(dir.join("a/notes.txt"), "你好，文件").unwrap();
        fs::write(dir.join("a/z.bin"), [1, 2, 3, 4, 5]).unwrap();
        fs::write(dir.join("a/.hidden"), "hidden").unwrap();
        Self(dir)
    }
    fn open(&self, app: &mut RiftApp) {
        app.open_local_files_tab(LocalFs::new(self.0.join("a")));
        let mut right = FilePane::local(LocalFs::new(self.0.join("b")));
        right.load();
        app.active_tab_mut().unwrap().files_mut().unwrap().panes[1] = right;
    }
}
impl Drop for Sample {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let rect = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("missing {selector}"));
    assert!(
        rect.size.width > px(0.) && rect.size.height > px(0.),
        "collapsed {selector}"
    );
    cx.simulate_click(rect.center(), Modifiers::none());
    cx.run_until_parked();
}

fn add_position(cx: &mut VisualTestContext) {
    click(cx, "files-add-position");
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(400));
    cx.run_until_parked();
    cx.update(|w, cx| {
        let _ = w.draw(cx);
    });
    assert!(
        cx.debug_bounds("files-divider").is_some(),
        "reveal={:?} plus={:?} second={:?}",
        cx.debug_bounds("files-reveal"),
        cx.debug_bounds("files-add-position"),
        cx.debug_bounds("files-pane-1")
    );
}

fn shift() -> Modifiers {
    Modifiers {
        shift: true,
        ..Modifiers::none()
    }
}

fn select_terminal_file(cx: &mut VisualTestContext, selector: &'static str) {
    modified_click(cx, selector, additive());
    cx.simulate_modifiers_change(Modifiers::none());
    cx.run_until_parked();
}

fn drag(cx: &mut VisualTestContext, selector: &'static str, dest: &'static str) {
    drag_with_modifiers(cx, selector, dest, Modifiers::none());
}

fn shift_drag(cx: &mut VisualTestContext, selector: &'static str, dest: &'static str) {
    drag_with_modifiers(cx, selector, dest, shift());
}

fn drag_with_modifiers(
    cx: &mut VisualTestContext,
    selector: &'static str,
    dest: &'static str,
    modifiers: Modifiers,
) {
    let from = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("missing {selector}"))
        .center();
    let to = cx
        .debug_bounds(dest)
        .unwrap_or_else(|| panic!("missing {dest}"))
        .center();
    cx.simulate_mouse_down(from, MouseButton::Left, modifiers);
    cx.simulate_mouse_move(
        from + point(px(14.), px(2.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.run_until_parked();
    cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}

#[gpui::test]
fn dragging_copies_into_pane_or_directory_and_preserves_existing_target(cx: &mut TestAppContext) {
    let fixture = Sample::new();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1240.), px(675.)));
    view.update(cx, |app, cx| {
        fixture.open(app);
        cx.notify();
    });
    cx.run_until_parked();
    drag(cx, "file-0-notes.txt", "files-drop-1");
    view.read_with(cx, |app, _| {
        let job = app
            .active_tab()
            .unwrap()
            .files()
            .unwrap()
            .transfer
            .as_ref()
            .expect("drop did not reach pane");
        assert_eq!(
            job.result.as_ref().unwrap().as_ref().unwrap().last_route,
            Some(Route::Local)
        );
    });
    assert_eq!(
        fs::read_to_string(fixture.0.join("b/notes.txt")).unwrap(),
        "你好，文件"
    );
    assert!(fixture.0.join("a/notes.txt").is_file());
    fs::write(fixture.0.join("b/notes.txt"), "do not replace").unwrap();
    drag(cx, "file-0-notes.txt", "files-drop-1");
    assert_eq!(
        fs::read_to_string(fixture.0.join("b/notes.txt")).unwrap(),
        "do not replace"
    );
    view.read_with(cx, |app, _| {
        assert!(
            app.active_tab()
                .unwrap()
                .files()
                .unwrap()
                .transfer
                .as_ref()
                .unwrap()
                .result
                .as_ref()
                .unwrap()
                .is_err()
        )
    });
    drag(cx, "file-0-z.bin", "file-1-folder");
    assert_eq!(
        fs::read(fixture.0.join("b/folder/z.bin")).unwrap(),
        [1, 2, 3, 4, 5]
    );
    assert!(!fixture.0.join("b/z.bin").exists());
}

#[gpui::test]
fn sorting_filter_history_and_context_actions_are_pane_local(cx: &mut TestAppContext) {
    let fixture = Sample::new();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1200.), px(650.)));
    view.update(cx, |app, cx| {
        fixture.open(app);
        cx.notify();
    });
    cx.run_until_parked();
    // Both full-width toolbars use the same square icon hitboxes as compact panes.
    for (search, menu) in [
        ("files-filter-0", "files-actions-0"),
        ("files-filter-1", "files-actions-1"),
    ] {
        let search = cx.debug_bounds(search).unwrap();
        let menu = cx.debug_bounds(menu).unwrap();
        assert_eq!(search.size, size(px(28.), px(28.)));
        assert_eq!(menu.size, search.size);
        assert!(search.right() < menu.left());
    }
    click(cx, "files-sort-0-Size");
    click(cx, "files-filter-0");
    cx.simulate_input("NOTES");
    cx.run_until_parked();
    assert!(cx.debug_bounds("file-0-z.bin").is_none());
    assert!(cx.debug_bounds("file-0-notes.txt").is_some());
    assert!(cx.debug_bounds("file-1-folder").is_some());
    click(cx, "file-1-folder");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    view.read_with(cx, |app, _| {
        let files = app.active_tab().unwrap().files().unwrap();
        assert_eq!(files.panes[0].sort, SortBy::Size);
        assert_eq!(files.panes[0].filter, "NOTES");
        assert_eq!(files.panes[1].sort, SortBy::Name);
        assert!(files.panes[1].current_path.ends_with("b/folder"));
    });
    click(cx, "files-back-1");
    click(cx, "files-forward-1");
    click(cx, "files-actions-1");
    click(cx, "file-new-dir");
    cx.simulate_input("新目录");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let path = fixture.0.join("b/folder/新目录");
    assert!(path.is_dir());
    click(cx, "file-1-新目录");
    click(cx, "files-actions-1");
    click(cx, "file-rename");
    cx.simulate_input("改名");
    click(cx, "file-action-confirm");
    assert!(!path.exists());
    let path = fixture.0.join("b/folder/改名");
    assert!(path.is_dir());
    // Deliberately make this directory ineligible. The local action should
    // run directly and report failure in the pane, never fall back to unlink.
    let child = path.join("keep.txt");
    fs::write(&child, b"keep").unwrap();
    click(cx, "file-1-改名");
    click(cx, "files-actions-1");
    click(cx, "file-delete");
    assert!(cx.debug_bounds("file-action-confirm").is_none());
    assert!(cx.debug_bounds("pane-error-1").is_some());
    assert_eq!(fs::read(&child).unwrap(), b"keep");
}

#[gpui::test]
fn one_location_fills_the_workspace_and_the_second_grows_from_the_plus(cx: &mut TestAppContext) {
    use gpui::Focusable;
    let sample = Sample::new();
    let mut store = ProfileStore::new_in_memory();
    for (bucket, name) in [("first-bucket", "第一项目"), ("second-bucket", "第二项目")] {
        let mut profile =
            rift_core::parse_quick_uri(&format!("s3://{bucket}?endpoint=http://127.0.0.1:9000"))
                .unwrap();
        profile.id = bucket.into();
        profile.name = name.into();
        store.add(profile).unwrap();
    }
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(store, cx));
    cx.simulate_resize(size(px(1150.), px(690.)));
    cx.update(|w, cx| w.focus(&view.read(cx).focus_handle(cx), cx));
    cx.run_until_parked();
    click(cx, "show-transfers");
    let id = view.read_with(cx, |app, _| app.active_tab().unwrap().id);
    assert!(cx.debug_bounds("files-local-0").is_some());
    assert!(cx.debug_bounds("files-drop-0").is_none());
    click(cx, "show-connections");
    click(cx, "open-first-bucket");
    click(cx, "file-action-cancel");
    let single = cx.debug_bounds("files-pane-1").unwrap();
    assert_eq!(single.size.width, px(1150.));
    assert!(cx.debug_bounds("files-pane-0").is_none());
    let plus = cx.debug_bounds("files-add-position").unwrap();
    let forward = cx.debug_bounds("btn-port-forwards").unwrap();
    assert_eq!(plus.right(), px(1150. - 14.));
    assert!(plus.bottom() > px(650.));
    assert_eq!(plus.center().x, forward.center().x);
    assert!(plus.top() > forward.bottom());
    click(cx, "files-add-position");
    let draw = |cx: &mut VisualTestContext, dt| {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(dt));
        cx.run_until_parked();
        cx.update(|w, cx| {
            let _ = w.draw(cx);
        });
    };
    draw(cx, 0);
    let origin = cx.debug_bounds("files-reveal").unwrap();
    assert_eq!(origin, plus);
    assert_eq!(cx.debug_bounds("btn-port-forwards").unwrap(), forward);
    let mut last = origin;
    for _ in 0..3 {
        draw(cx, 80);
        let pane = cx.debug_bounds("files-reveal").unwrap();
        assert!(pane.size.width > last.size.width && pane.size.height > last.size.height);
        assert!(
            pane.top() < last.top() && pane.left() < last.left() && pane.right() < last.right()
        );
        last = pane;
    }
    draw(cx, 120);
    assert!(cx.debug_bounds("files-reveal").is_none());
    assert!(cx.debug_bounds("files-add-position").is_none());
    assert!(cx.debug_bounds("files-local-0").is_some());
    assert!(cx.debug_bounds("files-divider").is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(cx.debug_bounds("files-pane-1").unwrap(), single);
    assert!(cx.debug_bounds("files-pane-0").is_none());
    add_position(cx);
    click(cx, "files-local-0");
    view.update(cx, |app, cx| {
        app.navigate_active_dir_async(sample.0.join("a").display().to_string(), cx);
    });
    cx.run_until_parked();
    click(cx, "file-0-notes.txt");
    let left = cx.debug_bounds("files-pane-0").unwrap();
    click(cx, "btn-new-session");
    cx.simulate_input("第二项目");
    cx.run_until_parked();
    click(cx, "session-profile-second-bucket");
    click(cx, "file-action-cancel");
    assert_eq!(cx.debug_bounds("files-pane-0").unwrap(), left);
    assert!(cx.debug_bounds("workspace-tabs").is_none());
    assert!(cx.debug_bounds("tab-select-1").is_none());
    view.read_with(cx, |app, _| {
        assert_eq!(app.tabs().len(), 1);
        let t = app.active_tab().unwrap();
        assert_eq!(t.id, id);
        assert_eq!(t.source_profile.as_ref().unwrap().id, "second-bucket");
        assert_eq!(t.files().unwrap().panes[0].selected_count(), 1);
    });
    click(cx, "remote-choose-location");
    assert_eq!(cx.debug_bounds("files-pane-0").unwrap(), single);
    assert!(cx.debug_bounds("files-selection-0").is_some());
    assert!(cx.debug_bounds("files-divider").is_none());
    add_position(cx);
    click(cx, "files-close-1");
    assert!(cx.debug_bounds("files-selection-0").is_some());
    click(cx, "show-connections");
    click(cx, "open-first-bucket");
    click(cx, "file-action-cancel");
    click(cx, "files-close-0");
    assert_eq!(cx.debug_bounds("files-pane-1").unwrap(), single);
    assert!(cx.debug_bounds("files-pane-0").is_none());
    assert!(cx.debug_bounds("files-add-position").is_some());
    click(cx, "remote-choose-location");
    assert!(cx.debug_bounds("files-local-0").is_some());
    assert!(cx.debug_bounds("files-pane-1").is_none());
    assert_eq!(
        view.read_with(cx, |app, _| app.active_tab().unwrap().id),
        id
    );
}

#[gpui::test]
fn a_second_location_on_the_right_also_grows_from_the_right_hand_button(cx: &mut TestAppContext) {
    use gpui::Focusable;
    let sample = Sample::new();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1100.), px(700.)));
    cx.update(|w, cx| w.focus(&view.read(cx).focus_handle(cx), cx));
    view.update(cx, |app, cx| {
        app.open_local_files_tab(LocalFs::new(sample.0.join("a")));
        cx.notify();
    });
    cx.run_until_parked();
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-b"
    } else {
        "ctrl-shift-b"
    });
    let draw = |cx: &mut VisualTestContext, ms| {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(ms));
        cx.run_until_parked();
        cx.update(|w, cx| {
            let _ = w.draw(cx);
        });
    };
    draw(cx, 400);
    assert!(cx.debug_bounds("sidebar").is_some());
    assert!(cx.debug_bounds("files-pane-1").is_none());
    let plus = cx.debug_bounds("files-add-position").unwrap();
    assert_eq!(plus.right(), px(1100. - 14.));
    assert_eq!(
        plus.top(),
        cx.debug_bounds("glass-tools").unwrap().bottom() + px(9.)
    );
    click(cx, "files-add-position");
    draw(cx, 0);
    assert_eq!(cx.debug_bounds("files-reveal").unwrap(), plus);
    draw(cx, 90);
    let growing = cx.debug_bounds("files-reveal").unwrap();
    assert!(growing.left() < plus.left() && growing.top() < plus.top());
    assert!(growing.right() > plus.right() && growing.right() <= px(1100.));
    draw(cx, 300);
    assert!(cx.debug_bounds("files-add-position").is_none());
    assert!(cx.debug_bounds("files-reveal").is_none());
    assert_eq!(cx.debug_bounds("files-pane-1").unwrap().right(), px(1100.));
    assert_eq!(
        cx.debug_bounds("glass-tools").unwrap().bottom(),
        plus.bottom()
    );
}

#[gpui::test]
fn terminal_side_panel_can_collapse_and_expand_into_pair(cx: &mut TestAppContext) {
    let fixture = Sample::new();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1140.), px(670.)));
    view.update(cx, |app, cx| {
        app.open_embedded_local_terminal(
            "本地".into(),
            LocalTerminalConfig {
                shell: Some("/bin/sh".into()),
                working_dir: Some(fixture.0.join("a")),
                ..Default::default()
            },
        );
        cx.notify();
    });
    cx.run_until_parked();
    let check_tools = |cx: &mut VisualTestContext| {
        let terminal = cx.debug_bounds("terminal-viewport").unwrap();
        let tools = cx.debug_bounds("glass-tools").unwrap();
        assert_eq!(tools.right(), terminal.right() - px(14.));
        assert!(tools.bottom() < terminal.bottom());
    };
    let width = cx.debug_bounds("terminal-viewport").unwrap().size.width;
    check_tools(cx);
    click(cx, "toggle-files-panel");
    check_tools(cx);
    assert!(cx.debug_bounds("terminal-viewport").unwrap().size.width < width - px(200.));
    assert!(cx.debug_bounds("file-1-notes.txt").is_some());
    let bar = cx.debug_bounds("workspace-titlebar").unwrap();
    for control in [
        "files-location-1",
        "files-filter-1",
        "expand-files-panel",
        "toggle-files-panel",
    ] {
        assert!(
            bar.contains(&cx.debug_bounds(control).unwrap().center()),
            "{control}"
        );
    }
    for old in [
        "workspace-tools",
        "files-summary-1",
        "files-actions-1",
        "close-files-panel",
    ] {
        assert!(cx.debug_bounds(old).is_none(), "{old}");
    }
    let path = cx.debug_bounds("files-navigation-1").unwrap();
    assert_eq!(path.top(), bar.bottom());
    assert!(cx.debug_bounds("files-drop-1").unwrap().top() <= bar.bottom() + px(61.));
    click(cx, "files-filter-1");
    assert!(cx.debug_bounds("files-search-1").is_some());
    assert!(cx.debug_bounds("files-navigation-1").is_none());
    cx.simulate_input("notes");
    cx.run_until_parked();
    assert!(cx.debug_bounds("file-1-z.bin").is_none());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(cx.debug_bounds("files-navigation-1").unwrap(), path);
    assert!(cx.debug_bounds("file-1-z.bin").is_some());
    move_column(cx, "files-divider", -52.);
    check_tools(cx);
    click(cx, "toggle-files-panel");
    check_tools(cx);
    assert_eq!(
        cx.debug_bounds("terminal-viewport").unwrap().size.width,
        width
    );
    click(cx, "toggle-files-panel");
    let start = cx.debug_bounds("file-1-notes.txt").unwrap().center();
    let end = cx.debug_bounds("file-1-z.bin").unwrap().center();
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    let selected = |cx: &mut VisualTestContext, side: usize| {
        view.read_with(cx, |app, _| {
            app.active_tab().unwrap().files().unwrap().panes[side]
                .selected_entries()
                .len()
        })
    };
    assert_eq!(selected(cx, 1), 2);
    click(cx, "expand-files-panel");
    assert_eq!(selected(cx, 0), 2);
    assert!(cx.debug_bounds("files-pane-0").is_some());
    assert!(cx.debug_bounds("files-pane-1").is_none());
    assert!(cx.debug_bounds("file-0-notes.txt").is_some());
    assert!(cx.debug_bounds("files-add-position").is_some());
    assert!(cx.debug_bounds("files-divider").is_none());
    assert_eq!(view.read_with(cx, |app, _| app.tabs().len()), 2);
}

#[path = "../../../tools/storage_fixtures.rs"]
mod fixtures;

#[gpui::test]
#[ignore = "requires tools/storage_fixtures.py dependencies"]
fn server_to_server_with_builtin_auth_and_drag(cx: &mut TestAppContext) {
    use rift_core::{
        ConnectionConfig, ConnectionProfile, ProtocolKind, S3Config, SftpConfig, SmbConfig,
    };
    let svc = fixtures::start(false);
    for name in ["move-direct.txt", "move-share.txt", "move-bucket.txt"] {
        fs::write(svc.base.join("a/src").join(name), name).unwrap();
    }
    let mut store = ProfileStore::new_in_memory();
    for (n, port) in svc.ports.iter().enumerate() {
        let profile = ConnectionProfile::new(
            format!("sftp{n}"),
            format!("服务 {n}"),
            ConnectionConfig::Sftp(SftpConfig {
                host: "127.0.0.1".into(),
                port: *port,
                username: "fixture".into(),
                auth: rift_core::SshAuth::PasswordRef {
                    keyring_account: "test".into(),
                },
                remote_path: if n == 0 { "/src".into() } else { "/dst".into() },
            }),
        );
        store.add(profile).unwrap();
    }
    store
        .add(ConnectionProfile::new(
            "share",
            "测试共享",
            ConnectionConfig::Smb(SmbConfig {
                host: "127.0.0.1".into(),
                port: svc.smb,
                username: Some("fixture".into()),
                share: "demo".into(),
                ..Default::default()
            }),
        ))
        .unwrap();
    store
        .add(ConnectionProfile::new(
            "bucket",
            "测试存储桶",
            ConnectionConfig::S3(S3Config {
                endpoint: Some(svc.endpoint.clone()),
                bucket: "demo-one".into(),
                // The default IP configuration must work without an override.
                force_path_style: false,
                use_tls: false,
                ..Default::default()
            }),
        ))
        .unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(store, cx));
    cx.simulate_resize(size(px(1260.), px(780.)));
    view.update(cx, |app, cx| {
        app.open_local_files_tab(LocalFs::new(svc.base.join("share")));
        cx.notify();
    });
    cx.run_until_parked();
    add_position(cx);
    click(cx, "files-location-0");
    for profile in ["files-saved-0-sftp0", "files-saved-1-sftp1"] {
        click(cx, profile);
        assert!(cx.debug_bounds("file-auth-secret").is_none());
        click(cx, "file-action-confirm");
        click(cx, "file-auth-secret");
        cx.simulate_input(&svc.password);
        click(cx, "file-action-confirm");
        assert!(cx.debug_bounds("file-overlay-card").is_none());
    }
    // Search both sides by port, which isn't in the transfer tab's title.
    // Resume the requested pane without opening extra sessions or authenticating again.
    for side in [0, 1] {
        click(cx, "btn-new-session");
        cx.simulate_input(&format!("127.0.0.1:{}", svc.ports[side]));
        cx.run_until_parked();
        assert!(cx.debug_bounds("session-tab-1").is_some());
        assert!(cx.debug_bounds("session-profile-sftp0").is_none());
        assert!(cx.debug_bounds("session-profile-sftp1").is_none());
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        view.read_with(cx, |app, _| {
            assert_eq!(app.tabs().len(), 1);
            assert_eq!(app.active_tab().unwrap().files().unwrap().active, side);
            assert_eq!(
                app.settings().settings().recent_profiles[0],
                format!("sftp{side}")
            );
        });
    }
    drag(cx, "file-0-hello 中文.txt", "files-drop-1");
    view.read_with(cx, |app, _| {
        let files = app.active_tab().unwrap().files().unwrap();
        let result = files
            .transfer
            .as_ref()
            .unwrap()
            .result
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap();
        assert_eq!(result.last_route, Some(Route::Direct));
        assert_eq!(files.panes[1].entries.len(), 1);
    });
    assert_eq!(
        fs::read(svc.base.join("b/dst/hello 中文.txt")).unwrap(),
        b"direct file\n"
    );
    let move_item =
        |cx: &mut VisualTestContext, selector: &'static str, name: &str, route: Route| {
            click(cx, selector);
            click(cx, "files-actions-0");
            click(cx, "file-cut");
            click(cx, "files-actions-1");
            click(cx, "file-paste");
            view.read_with(cx, |app, _| {
                let b = app.active_tab().unwrap().files().unwrap();
                let done = b
                    .transfer
                    .as_ref()
                    .unwrap()
                    .result
                    .as_ref()
                    .unwrap()
                    .as_ref()
                    .unwrap();
                assert_eq!(done.last_route, Some(route));
                let item = b.panes[1].entries.iter().find(|e| e.name == name).unwrap();
                assert_eq!(
                    b.panes[1].fs.read_bytes(&item.path, name.len()).unwrap(),
                    name.as_bytes()
                );
                assert!(!b.panes[0].entries.iter().any(|e| e.name == name));
            });
            assert!(!svc.base.join("a/src").join(name).exists());
        };
    move_item(
        cx,
        "file-0-move-direct.txt",
        "move-direct.txt",
        Route::Direct,
    );
    for (profile, kind) in [
        ("files-saved-1-share", ProtocolKind::Smb),
        ("files-saved-1-bucket", ProtocolKind::S3),
    ] {
        click(cx, "files-location-1");
        click(cx, profile);
        view.read_with(cx, |app, _| {
            eprintln!(
                "authenticating {kind} · {} {:?}",
                app.status_message(),
                app.focused_target()
            )
        });
        if kind == ProtocolKind::S3 {
            assert!(cx.debug_bounds("s3-auto-path").is_some());
            click(cx, "file-auth-id");
            cx.simulate_input("fixture");
        }
        click(cx, "file-auth-secret");
        cx.simulate_input(&svc.password);
        click(cx, "file-action-confirm");
        assert!(cx.debug_bounds("file-overlay-card").is_none());
        drag(cx, "file-0-hello 中文.txt", "files-drop-1");
        view.read_with(cx, |app, _| {
            let browser = app.active_tab().unwrap().files().unwrap();
            let result = browser
                .transfer
                .as_ref()
                .unwrap()
                .result
                .as_ref()
                .unwrap()
                .as_ref()
                .unwrap();
            assert_eq!(result.last_route, Some(Route::Relay));
            assert_eq!(browser.panes[1].fs.protocol(), kind);
            assert!(
                browser.panes[1]
                    .entries
                    .iter()
                    .any(|e| e.name == "hello 中文.txt")
            );
        });
        let (left, right, name) = if kind == ProtocolKind::S3 {
            (
                "file-0-move-bucket.txt",
                "file-1-move-bucket.txt",
                "move-bucket.txt",
            )
        } else {
            (
                "file-0-move-share.txt",
                "file-1-move-share.txt",
                "move-share.txt",
            )
        };
        move_item(cx, left, name, Route::Relay);
        click(cx, right);
        click(cx, "files-actions-1");
        click(cx, "file-cut");
        click(cx, "files-actions-0");
        click(cx, "file-paste");
        view.read_with(cx, |app, _| {
            let b = app.active_tab().unwrap().files().unwrap();
            let done = b
                .transfer
                .as_ref()
                .unwrap()
                .result
                .as_ref()
                .unwrap()
                .as_ref()
                .unwrap();
            assert_eq!(done.last_route, Some(Route::Relay));
            assert!(!b.panes[1].entries.iter().any(|e| e.name == name));
        });
        assert_eq!(
            fs::read(svc.base.join("a/src").join(name)).unwrap(),
            name.as_bytes()
        );
    }
    // The file client may reuse only the credentials for this exact endpoint.
    click(cx, "files-location-1");
    click(cx, "files-saved-1-share");
    assert!(cx.debug_bounds("file-overlay-card").is_none());
    click(cx, "files-location-1");
    click(cx, "files-saved-1-bucket");
    assert!(cx.debug_bounds("file-overlay-card").is_none());
    click(cx, "show-connections");
    click(cx, "profile-more-bucket");
    click(cx, "edit-bucket");
    click(cx, "credential-reveal-bucket");
    assert!(cx.debug_bounds("credential-revealed").is_some());
    click(cx, "credential-forget-bucket");
    click(cx, "credential-confirm-bucket");
    assert!(cx.debug_bounds("credential-forget-bucket").is_none());
    click(cx, "modal-cancel");
    click(cx, "profile-more-share");
    click(cx, "edit-share");
    assert!(cx.debug_bounds("credential-forget-share").is_some());
    click(cx, "modal-cancel");
    click(cx, "show-transfers");
    click(cx, "files-location-1");
    click(cx, "files-saved-1-bucket");
    assert!(cx.debug_bounds("file-auth-id").is_some());
    assert!(cx.debug_bounds("remember-credentials").is_some());
    click(cx, "file-action-cancel");
    view.update(cx, |app, cx| app.close_tab_async(0, cx));
    cx.run_until_parked();
}

#[gpui::test]
fn long_directory_scroll_and_resizing_keep_both_sides_independent(cx: &mut TestAppContext) {
    let fixture = Sample::new();
    for n in 0..120 {
        fs::write(fixture.0.join(format!("a/file-{n:03}")), b"").unwrap();
    }
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1110.), px(530.)));
    view.update(cx, |app, cx| {
        fixture.open(app);
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("file-0-z.bin").is_none());
    let bounds = cx.debug_bounds("files-scroll-0").unwrap();
    cx.simulate_click(
        point(bounds.center().x, bounds.bottom() - px(2.)),
        Modifiers::none(),
    );
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("file-0-z.bin").is_some(),
        "scroll track did not reach last row"
    );
    // Floating actions must never make the last filename inaccessible.
    click(cx, "file-0-z.bin");
    cx.simulate_click(
        point(bounds.center().x, bounds.bottom() - px(1.)),
        Modifiers::none(),
    );
    cx.run_until_parked();
    let last = cx.debug_bounds("file-0-z.bin").unwrap();
    let selection = cx.debug_bounds("files-selection-0").unwrap();
    assert!(
        last.bottom() <= selection.top() + px(1.),
        "{last:?} behind {selection:?}"
    );
    assert!(cx.debug_bounds("file-1-folder").is_some());
    let divider = cx.debug_bounds("files-divider").unwrap().center();
    let dest = divider + point(px(-140.), px(0.));
    cx.simulate_mouse_down(divider, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(dest, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(dest, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    let moved = cx.debug_bounds("files-divider").unwrap().center();
    assert!((moved.x - dest.x).abs() < px(2.));
    cx.simulate_resize(size(px(520.), px(360.)));
    cx.run_until_parked();
    click(cx, "file-1-folder");
    let tools = cx.debug_bounds("glass-tools").unwrap();
    assert!(cx.debug_bounds("files-selection-1").unwrap().right() < tools.left());
    assert!(cx.debug_bounds("files-sort-1-Size").unwrap().right() < tools.left());
    for label in [
        "files-location-0",
        "files-actions-0",
        "files-location-1",
        "files-actions-1",
    ] {
        let bounds = cx.debug_bounds(label).unwrap();
        assert!(
            bounds.left() >= px(0.) && bounds.right() <= px(520.) && bounds.size.width >= px(16.),
            "{label} clipped {bounds:?}"
        );
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[gpui::test]
fn file_panel_follows_its_own_local_shell_and_drops_paths_without_enter(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1140.), px(650.)));
    view.update(cx, |app, cx| {
        app.open_embedded_local_terminal(
            "文件联动".into(),
            LocalTerminalConfig {
                shell: Some("/bin/sh".into()),
                working_dir: Some(sample.0.join("a")),
                ..Default::default()
            },
        );
        app.toggle_files_panel(cx);
        cx.notify();
    });
    cx.run_until_parked();
    view.update(cx, |app, _| {
        app.active_tab()
            .unwrap()
            .write_terminal_bytes(b"cd sub && echo ok > ready\n")
            .unwrap()
    });
    for _ in 0..80 {
        if sample.0.join("a/sub/ready").exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(12));
    }
    assert!(sample.0.join("a/sub/ready").exists());
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(1000));
    cx.run_until_parked();
    view.read_with(cx, |app, _| {
        assert!(
            app.active_tab()
                .unwrap()
                .files()
                .unwrap()
                .current()
                .current_path
                .ends_with("/sub")
        )
    });
    view.update(cx, |app, _| {
        app.active_tab()
            .unwrap()
            .write_terminal_bytes(b"cat > captured < ")
            .unwrap()
    });
    drag(cx, "file-1-ready", "terminal-file-drop");
    assert!(!sample.0.join("a/sub/captured").exists());
    view.update(cx, |app, _| {
        app.active_tab()
            .unwrap()
            .write_terminal_bytes(b"\n")
            .unwrap()
    });
    for _ in 0..100 {
        if fs::read(sample.0.join("a/sub/captured")).is_ok_and(|data| data == b"ok\n") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(12));
    }
    assert_eq!(fs::read(sample.0.join("a/sub/captured")).unwrap(), b"ok\n");
}

#[cfg(unix)]
fn wait_for_control(
    view: &gpui::Entity<RiftApp>,
    cx: &mut VisualTestContext,
    selector: &'static str,
) {
    for _ in 0..300 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(32));
        cx.run_until_parked();
        if cx.debug_bounds(selector).is_some() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    view.read_with(cx, |app, _| {
        eprintln!(
            "state: {:?}, {} {:?}",
            app.active_tab().map(|t| t.id),
            app.status_message(),
            app.focused_target()
        );
        for t in app.tabs() {
            eprintln!(
                "tab {} ready {}, loading {:?}, pane {:?}",
                t.id,
                t.ssh_session().is_some(),
                t.loading,
                t.files().map(|f| (
                    &f.panes[1].last_error,
                    &f.panes[1].loading,
                    f.panes[1].entries.len(),
                    &f.panes[1].current_path
                ))
            );
        }
    });
    panic!("timed out waiting for {selector}");
}

#[cfg(unix)]
#[gpui::test]
fn file_only_ssh_failure_keeps_the_chooser_and_never_opens_a_terminal(cx: &mut TestAppContext) {
    // Exercise the quick address path without credentials or a real SSH server.
    let tmp = tempfile::tempdir().unwrap();
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1190.), px(690.)));
    view.update(cx, |app, _| {
        app.set_ssh_options(rift_desktop::SshOptions {
            isolated_hosts: Some(tmp.path().join("known_hosts")),
        })
    });
    cx.run_until_parked();
    click(cx, "show-transfers");
    for cancel in [true, false] {
        click(cx, "files-connect-0");
        cx.simulate_input(&format!("fixture@127.0.0.1:{port}"));
        click(cx, "file-action-confirm");
        assert_eq!(view.read_with(cx, |app, _| app.tabs().len()), 1);
        if cancel {
            click(cx, "cancel-file-login-0");
            assert!(cx.debug_bounds("files-connect-0").is_some());
            assert!(cx.debug_bounds("pane-error-0").is_none());
        }
    }
    drop(listener);
    wait_for_control(&view, cx, "pane-error-0");
    assert!(cx.debug_bounds("files-connect-0").is_some());
    assert!(cx.debug_bounds("terminal-viewport").is_none());
    view.read_with(cx, |app, _| {
        assert_eq!(app.tabs().len(), 1);
        let tab = app.active_tab().unwrap();
        assert!(tab.ssh_link().is_none());
        assert!(tab.files().unwrap().current().loading.is_none());
    });
}

#[cfg(unix)]
#[gpui::test]
#[ignore = "requires loopback SSH server"]
fn choose_a_key_or_password_for_the_current_ssh_challenge(cx: &mut TestAppContext) {
    use gpui::Focusable;
    use rift_core::{ConnectionConfig, ConnectionProfile, SettingsStore, SshConfig};
    let svc = fixtures::start(false);
    let mut settings = SettingsStore::new_in_memory();
    let key = rift_desktop::generate_key(&svc.base, "identity-protected", "local pass").unwrap();
    settings
        .settings_mut()
        .ssh_keys
        .extend([svc.base.join("identity"), key.clone()]);
    let mut store = ProfileStore::new_in_memory();
    let config = |index: usize| SshConfig {
        host: "127.0.0.1".into(),
        port: svc.ports[index],
        username: "fixture".into(),
        ..Default::default()
    };
    store
        .add(ConnectionProfile::new(
            "protected",
            "test",
            ConnectionConfig::Ssh(config(2)),
        ))
        .unwrap();
    store
        .add(ConnectionProfile::new(
            "only",
            "key-only",
            ConnectionConfig::Ssh(config(1)),
        ))
        .unwrap();
    fs::write(svc.base.join("b.key-only"), "").unwrap();
    let library = svc.base.join("profiles.toml");
    store.save_to_path(&library).unwrap();
    let store = ProfileStore::load_from_path(&library).unwrap();
    let (view, cx) = cx.add_window_view(|w, cx| {
        let mut app = RiftApp::with_dependencies(
            store,
            settings,
            std::sync::Arc::new(rift_desktop::SystemTerminalLauncher),
            cx,
        );
        app.set_ssh_options(rift_desktop::SshOptions {
            isolated_hosts: Some(svc.base.join("pretrusted")),
        });
        w.focus(&app.focus_handle(cx), cx);
        app
    });
    cx.simulate_resize(size(px(1060.), px(660.)));
    cx.run_until_parked();
    // File-only SSH: switching away from password must clear what was typed.
    click(cx, "show-transfers");
    click(cx, "files-connect-0");
    cx.simulate_input(&format!("ssh://fixture@127.0.0.1:{}", svc.ports[0]));
    click(cx, "file-action-confirm");
    wait_for_control(&view, cx, "ssh-use-key");
    assert!(cx.debug_bounds("file-auth-secret").is_some());
    cx.simulate_input("must not be reused");
    click(cx, "ssh-use-key");
    wait_for_control(&view, cx, "ssh-login-key-0");
    assert!(cx.debug_bounds("file-auth-secret").is_none());
    assert!(cx.debug_bounds("remember-credentials").is_none());
    click(cx, "ssh-use-password");
    click(cx, "file-action-confirm");
    assert!(cx.debug_bounds("ssh-use-key").is_some());
    click(cx, "ssh-use-key");
    click(cx, "ssh-login-key-0");
    assert!(cx.debug_bounds("file-auth-secret").is_none());
    click(cx, "file-action-confirm");
    wait_for_control(&view, cx, "file-0-src");
    assert!(!svc.base.join("a.shells").exists());
    // An encrypted key requires its own passphrase. Wrong input never
    // becomes a password and cannot silently select another key.
    view.update(cx, |app, cx| app.open_saved_profile_async("protected", cx));
    wait_for_control(&view, cx, "ssh-use-key");
    click(cx, "ssh-use-key");
    click(cx, "ssh-login-key-1");
    wait_for_control(&view, cx, "file-auth-secret");
    click(cx, "ssh-remember-key");
    cx.simulate_input(&svc.password);
    click(cx, "file-action-confirm");
    wait_for_control(&view, cx, "ssh-login-key-1");
    assert_eq!(
        ProfileStore::load_from_path(&library)
            .unwrap()
            .get("protected")
            .unwrap()
            .config,
        ConnectionConfig::Ssh(config(2))
    );
    assert!(!svc.base.join("c.logins").exists());
    click(cx, "ssh-login-key-1");
    wait_for_control(&view, cx, "file-auth-secret");
    click(cx, "ssh-remember-key");
    cx.simulate_input("local pass");
    cx.simulate_keystrokes("enter");
    let ready = |cx: &mut VisualTestContext, name: &str, count: usize| {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(50));
            cx.run_until_parked();
            if view.read_with(cx, |app, _| {
                app.active_tab().unwrap().ssh_session().is_some()
            }) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "SSH login stalled: {name}"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(
            fs::read_to_string(svc.base.join(format!("{name}.logins"))).unwrap(),
            "login\n".repeat(count)
        );
    };
    ready(cx, "c", 1);
    let refreshed = ProfileStore::load_from_path(&library).unwrap();
    let ConnectionConfig::Ssh(saved) = &refreshed.get("protected").unwrap().config else {
        unreachable!()
    };
    assert!(matches!(&saved.auth,rift_core::SshAuth::PrivateKey{key_path,..} if key_path==&key));
    let content = fs::read_to_string(&library).unwrap();
    assert!(!content.contains("local pass") && !content.contains(&svc.password));
    // Reauthenticate using the selected file and the in-memory test vault.
    click(cx, "tab-close-2");
    view.update(cx, |app, cx| app.open_saved_profile_async("protected", cx));
    ready(cx, "c", 2);
    assert!(cx.debug_bounds("file-auth-secret").is_none());
    view.update(cx, |app, cx| app.open_saved_profile_async("only", cx));
    wait_for_control(&view, cx, "ssh-login-key-0");
    assert!(cx.debug_bounds("ssh-use-password").is_none());
    assert!(cx.debug_bounds("file-auth-secret").is_none());
    click(cx, "ssh-login-key-0");
    click(cx, "file-action-confirm");
    ready(cx, "b", 1);
    view.read_with(cx, |app, _| {
        assert_eq!(
            app.store().get("only").unwrap().config,
            ConnectionConfig::Ssh(config(1))
        );
    });
    // The same server can offer keyboard-interactive alongside a key
    // without allowing password auth. A challenge must never reuse the
    // selected key's passphrase or offer to persist server-provided prompts.
    let reopen = |cx: &mut VisualTestContext| {
        view.update(cx, |app, cx| {
            app.close_tab_async(app.tabs().len() - 1, cx);
            app.open_saved_profile_async("only", cx);
        });
        cx.run_until_parked();
    };
    fs::write(svc.base.join("b.interactive"), "").unwrap();
    reopen(cx);
    wait_for_control(&view, cx, "ssh-login-interactive");
    assert!(cx.debug_bounds("ssh-use-password").is_none());
    click(cx, "ssh-login-interactive");
    wait_for_control(&view, cx, "file-auth-secret");
    for hidden in ["ssh-login-key-0", "remember-credentials", "ssh-use-key"] {
        assert!(cx.debug_bounds(hidden).is_none(), "{hidden}");
    }
    cx.simulate_input("fixture-code");
    click(cx, "file-action-confirm");
    ready(cx, "b", 2);
    fs::remove_file(svc.base.join("b.interactive")).unwrap();
    fs::remove_file(svc.base.join("b.key-only")).unwrap();
    fs::write(svc.base.join("b.password-only"), "").unwrap();
    reopen(cx);
    wait_for_control(&view, cx, "file-auth-secret");
    assert!(cx.debug_bounds("ssh-use-key").is_none());
    assert!(cx.debug_bounds("remember-credentials").is_some());
    cx.simulate_input(&svc.password);
    click(cx, "file-action-confirm");
    ready(cx, "b", 3);
}

#[cfg(unix)]
#[gpui::test]
#[ignore = "requires loopback SSH server"]
fn file_only_ssh_quick_connect_can_cancel_retry_share_and_edit(cx: &mut TestAppContext) {
    use gpui::Focusable;
    let svc = fixtures::start(false);
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1190.), px(690.)));
    cx.update(|w, cx| w.focus(&view.read(cx).focus_handle(cx), cx));
    view.update(cx, |app, _| {
        app.set_ssh_options(rift_desktop::SshOptions {
            isolated_hosts: Some(svc.base.join("pretrusted")),
        })
    });
    cx.run_until_parked();
    click(cx, "show-transfers");
    for cancel in [true, false] {
        click(cx, "files-connect-0");
        cx.simulate_input(&format!("ssh://fixture@127.0.0.1:{}", svc.ports[0]));
        click(cx, "file-action-confirm");
        wait_for_control(&view, cx, "file-auth-secret");
        assert_eq!(view.read_with(cx, |app, _| app.tabs().len()), 1);
        if cancel {
            click(cx, "file-action-cancel");
            assert!(cx.debug_bounds("files-connect-0").is_some());
            assert!(cx.debug_bounds("file-overlay-card").is_none());
            assert!(cx.debug_bounds("pane-error-0").is_none());
        } else {
            cx.simulate_input(&svc.password);
            click(cx, "file-action-confirm");
        }
    }
    wait_for_control(&view, cx, "file-0-src");
    add_position(cx);
    click(cx, "files-session-1-1-0");
    wait_for_control(&view, cx, "file-1-src");
    click(cx, "files-close-0");
    view.update(cx, |app, cx| {
        app.navigate_active_dir_async("/src".into(), cx)
    });
    wait_for_control(&view, cx, "file-1-hello 中文.txt");
    click(cx, "file-1-hello 中文.txt");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let path = wait_for_system_path(cx, None);
    fs::write(&path, b"saved without a shell\n").unwrap();
    wait_for_control(&view, cx, "edits-synced");
    assert_eq!(
        fs::read(svc.base.join("a/src/hello 中文.txt")).unwrap(),
        b"saved without a shell\n"
    );
    assert_eq!(
        fs::read_to_string(svc.base.join("a.logins")).unwrap(),
        "login\n"
    );
    assert!(!svc.base.join("a.shells").exists());
    assert!(!svc.base.join("a.os-checks").exists());
    assert_eq!(view.read_with(cx, |app, _| app.tabs().len()), 1);
    // The last pane must release the file process, even with a watched
    // draft. Reconnect explicitly before allowing that draft to upload.
    click(cx, "files-close-1");
    wait_for_control(&view, cx, "edits-offline");
    for _ in 0..80 {
        if svc.base.join("a.disconnects").exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert_eq!(
        fs::read_to_string(svc.base.join("a.disconnects")).unwrap(),
        "disconnect\n"
    );
    fs::write(&path, b"edited offline\n").unwrap();
    click(cx, "files-connect-0");
    cx.simulate_input(&format!("fixture@127.0.0.1:{}", svc.ports[0]));
    click(cx, "file-action-confirm");
    wait_for_control(&view, cx, "file-0-src");
    assert_eq!(
        fs::read(svc.base.join("a/src/hello 中文.txt")).unwrap(),
        b"saved without a shell\n"
    );
    click(cx, "remote-edits");
    click(cx, "edit-retry-1");
    wait_for_control(&view, cx, "edits-synced");
    assert_eq!(
        fs::read(svc.base.join("a/src/hello 中文.txt")).unwrap(),
        b"edited offline\n"
    );
    assert!(!svc.base.join("a.shells").exists());
    assert!(!svc.base.join("a.os-checks").exists());
    click(cx, "edit-stop-1");
    fs::remove_file(&path).unwrap();
    fs::remove_dir(path.parent().unwrap()).unwrap();
    view.update(cx, |app, cx| app.close_tab_async(0, cx));
    cx.run_until_parked();
}

#[cfg(unix)]
#[gpui::test]
#[ignore = "requires loopback SSH server"]
fn file_only_ssh_drop_uses_saved_jump_chain_and_never_opens_a_shell(cx: &mut TestAppContext) {
    use rift_core::{ConnectionConfig, ConnectionProfile, SshAuth, SshConfig};
    let svc = fixtures::start(false);
    let sample = Sample::new();
    let mut store = ProfileStore::new_in_memory();
    for (index, id) in ["a", "b", "c"].into_iter().enumerate() {
        store
            .add(ConnectionProfile::new(
                id,
                id,
                ConnectionConfig::Ssh(SshConfig {
                    host: "127.0.0.1".into(),
                    username: "fixture".into(),
                    port: svc.ports[index],
                    auth: SshAuth::PrivateKey {
                        key_path: svc.base.join("identity"),
                        has_passphrase: false,
                    },
                    jump_profile_id: [None, Some("a".to_owned()), Some("b".to_owned())][index]
                        .clone(),
                    ..Default::default()
                }),
            ))
            .unwrap();
    }
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(store, cx));
    cx.simulate_resize(size(px(1190.), px(690.)));
    view.update(cx, |app, cx| {
        app.set_ssh_options(rift_desktop::SshOptions {
            isolated_hosts: Some(svc.base.join("pretrusted")),
        });
        app.open_embedded_local_terminal(
            "本地".into(),
            LocalTerminalConfig {
                shell: Some("/bin/sh".into()),
                working_dir: Some(sample.0.join("a")),
                args: vec![
                    "-c".into(),
                    r#"printf '\033[2J\033[H❯ ls\nnotes.txt\n'; exec cat"#.into(),
                ],
                ..Default::default()
            },
        );
        cx.notify();
    });
    wait_for_control(&view, cx, "terminal-file-1");
    drag_to_flyout(cx, "terminal-file-1", "send-saved-c");
    wait_for_control(&view, cx, "send-to");
    assert!(!svc.base.join("c/notes.txt").exists());
    click(cx, "file-action-confirm");
    assert_eq!(
        fs::read(svc.base.join("c/notes.txt")).unwrap(),
        fs::read(sample.0.join("a/notes.txt")).unwrap()
    );
    for (from, port) in [("a", svc.ports[1]), ("b", svc.ports[2])] {
        assert_eq!(
            fs::read_to_string(svc.base.join(format!("{from}.jumped"))).unwrap(),
            port.to_string()
        );
    }
    for name in ["a", "b", "c"] {
        assert!(!svc.base.join(format!("{name}.shells")).exists());
        assert_eq!(
            fs::read_to_string(svc.base.join(format!("{name}.logins"))).unwrap(),
            "login\n"
        );
    }
    // Direct transfer still uses the file-owned login, without
    // falling back to a local relay or opening a terminal for either side.
    view.update(cx, |app, cx| {
        app.navigate_active_dir_async("/dst".into(), cx)
    });
    cx.run_until_parked();
    add_position(cx);
    click(cx, "files-saved-1-a");
    wait_for_control(&view, cx, "file-1-src");
    view.update(cx, |app, cx| {
        app.navigate_active_dir_async("/src".into(), cx)
    });
    wait_for_control(&view, cx, "file-1-hello 中文.txt");
    drag(cx, "file-1-hello 中文.txt", "files-drop-0");
    assert_eq!(
        fs::read(svc.base.join("c/dst/hello 中文.txt")).unwrap(),
        b"direct file\n"
    );
    view.update(cx, |app, cx| {
        assert_eq!(app.tabs().len(), 2);
        assert!(app.tabs().iter().all(|tab| tab.ssh_link().is_none()));
        let files = app.active_tab().unwrap().files().unwrap();
        let job = files.transfer.as_ref().unwrap();
        assert_eq!(
            job.result.as_ref().unwrap().as_ref().unwrap().last_route,
            Some(Route::Direct)
        );
        while !app.tabs().is_empty() {
            app.close_tab_async(0, cx);
        }
    });
    cx.run_until_parked();
}

#[cfg(unix)]
#[gpui::test]
#[ignore = "requires loopback SSH server"]
fn closing_ssh_moves_the_panel_job_to_files_without_changing_its_location(cx: &mut TestAppContext) {
    use rift_core::{ConnectionConfig, ConnectionProfile, SshAuth, SshConfig};
    let svc = fixtures::start(false);
    let sample = Sample::new();
    let profile = ConnectionProfile::new(
        "target",
        "SSH",
        ConnectionConfig::Ssh(SshConfig {
            host: "127.0.0.1".into(),
            username: "fixture".into(),
            port: svc.ports[0],
            auth: SshAuth::PrivateKey {
                key_path: svc.base.join("identity"),
                has_passphrase: false,
            },
            ..Default::default()
        }),
    );
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1210.), px(700.)));
    view.update(cx, |app, cx| {
        app.set_ssh_options(rift_desktop::SshOptions {
            isolated_hosts: Some(svc.base.join("pretrusted")),
        });
        app.open_profile_async(profile, cx);
    });
    cx.run_until_parked();
    click(cx, "toggle-files-panel");
    wait_for_control(&view, cx, "file-1-src");
    view.update(cx, |app, cx| {
        app.open_local_files_tab(LocalFs::new(sample.0.join("b")));
        app.select_tab(0);
        let mut source = FilePane::local(LocalFs::new(sample.0.join("a")));
        source.load();
        source.select_only(sample.0.join("a/notes.txt").display().to_string());
        app.active_tab_mut().unwrap().files_mut().unwrap().panes[0] = source;
        app.copy_selected(0, cx);
        assert!(app.active_tab().unwrap().files().unwrap().transferring());
        app.close_tab_async(0, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        fs::read(svc.base.join("a/notes.txt")).unwrap(),
        fs::read(sample.0.join("a/notes.txt")).unwrap()
    );
    assert!(cx.debug_bounds("file-0-folder").is_some());
    assert!(cx.debug_bounds("files-transfer-status-1").is_some());
    click(cx, "transfer-dismiss-1");
    assert!(cx.debug_bounds("files-transfer-status-1").is_none());
    assert_eq!(view.read_with(cx, |app, _| app.tabs().len()), 1);
    view.update(cx, |app, cx| app.close_tab_async(0, cx));
    cx.run_until_parked();
}

#[cfg(unix)]
#[gpui::test]
#[ignore = "requires loopback SSH server"]
fn closing_ssh_mid_transfer_keeps_the_same_files_and_editor_online(cx: &mut TestAppContext) {
    use gpui::Focusable;
    use rift_core::{ConnectionConfig, ConnectionProfile, SshAuth, SshConfig};
    use std::{
        sync::{atomic::AtomicBool, mpsc},
        time::{Duration, Instant},
    };

    let svc = fixtures::start(false);
    let data = (0..(3 * 1024 * 1024 + 173))
        .map(|n| (n % 251) as u8)
        .collect::<Vec<_>>();
    fs::write(svc.base.join("a/src/blob.bin"), &data).unwrap();
    let mut store = ProfileStore::new_in_memory();
    store
        .add(ConnectionProfile::new(
            "shared",
            "共享连接",
            ConnectionConfig::Ssh(SshConfig {
                host: "127.0.0.1".into(),
                username: "fixture".into(),
                port: svc.ports[0],
                auth: SshAuth::PrivateKey {
                    key_path: svc.base.join("identity"),
                    has_passphrase: false,
                },
                ..Default::default()
            }),
        ))
        .unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(store, cx));
    cx.simulate_resize(size(px(1240.), px(720.)));
    cx.update(|w, cx| w.focus(&view.read(cx).focus_handle(cx), cx));
    view.update(cx, |app, cx| {
        app.set_ssh_options(rift_desktop::SshOptions {
            isolated_hosts: Some(svc.base.join("pretrusted")),
        });
        app.open_saved_profile_async("shared", cx);
    });
    cx.run_until_parked();
    click(cx, "toggle-files-panel");
    wait_for_control(&view, cx, "file-1-src");
    view.update(cx, |app, cx| {
        app.navigate_active_dir_async("/src".into(), cx)
    });
    wait_for_control(&view, cx, "file-1-blob.bin");
    click(cx, "expand-files-panel");
    click(cx, "file-1-hello 中文.txt");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let draft = wait_for_system_path(cx, None);
    click(cx, "file-1-blob.bin");
    let (remote, entry, socket) = view.read_with(cx, |app, _| {
        let pane = app.active_tab().unwrap().files().unwrap().current();
        (
            pane.fs.clone(),
            pane.selected_entry().unwrap().clone(),
            app.tabs()[0].ssh_session().unwrap().to_owned(),
        )
    });
    let output = svc.base.join("share");
    let local = LocalFs::new(&output);
    let (reached, halfway) = mpsc::channel();
    let (resume, paused) = mpsc::channel();
    let copy = std::thread::spawn(move || {
        let mut once = Some(reached);
        rift_protocols::transfer::copy(
            &*remote,
            &entry,
            &local,
            "",
            &AtomicBool::new(false),
            |progress| {
                if progress.bytes > 0
                    && progress.bytes < progress.total
                    && let Some(tx) = once.take()
                {
                    tx.send(progress.bytes).unwrap();
                    paused.recv_timeout(Duration::from_secs(12)).unwrap();
                }
            },
        )
    });
    let copied = halfway.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(copied > 0 && copied < data.len() as u64);
    click(cx, "tab-close-1");
    // Wait beyond the master's idle period, with SFTP as its only client.
    let closed = Instant::now();
    while closed.elapsed() < Duration::from_millis(1600) {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(50));
    }
    resume.send(()).unwrap();
    assert_eq!(copy.join().unwrap().unwrap().bytes, data.len() as u64);
    assert_eq!(fs::read(output.join("blob.bin")).unwrap(), data);
    assert!(socket.is_open());
    assert!(
        svc.base.join("a.shell_exits").is_file(),
        "remote shell is still open"
    );
    assert!(!svc.base.join("a.disconnects").exists());
    view.read_with(cx, |app, _| {
        assert_eq!(app.tabs().len(), 1);
        let pane = app.active_tab().unwrap().files().unwrap().current();
        assert_eq!(pane.current_path, "/src");
        assert_eq!(pane.selected_entry().unwrap().name, "blob.bin");
        assert!(!pane.choose_server && pane.last_error.is_none());
        pane.fs.mkdir("/dst/after-shell").unwrap();
    });
    assert!(svc.base.join("a/dst/after-shell").is_dir());
    fs::write(&draft, b"saved after shell closed\n").unwrap();
    wait_for_control(&view, cx, "edits-synced");
    assert_eq!(
        fs::read(svc.base.join("a/src/hello 中文.txt")).unwrap(),
        b"saved after shell closed\n"
    );
    assert_eq!(
        fs::read_to_string(svc.base.join("a.logins")).unwrap(),
        "login\n"
    );
    // A second location can pick up this live channel after its source tab
    // has gone. Closing the first pane must not retire the second one.
    add_position(cx);
    click(cx, "files-session-0-2-1");
    wait_for_control(&view, cx, "file-0-blob.bin");
    click(cx, "files-close-1");
    click(cx, "files-close-0");
    wait_for_control(&view, cx, "edits-offline");
    let end = Instant::now() + Duration::from_secs(6);
    while !svc.base.join("a.disconnects").exists() {
        assert!(
            Instant::now() < end,
            "last channel did not release its connection"
        );
        std::thread::sleep(Duration::from_millis(40));
    }
    assert!(!socket.is_open());
    assert_eq!(
        fs::read_to_string(svc.base.join("a.logins")).unwrap(),
        "login\n"
    );
    click(cx, "remote-edits");
    click(cx, "edit-stop-1");
    fs::remove_file(&draft).unwrap();
    fs::remove_dir(draft.parent().unwrap()).unwrap();
    view.update(cx, |app, cx| app.close_tab_async(0, cx));
    cx.run_until_parked();
}

#[cfg(unix)]
#[gpui::test]
#[ignore = "requires loopback SSH server"]
fn file_picker_never_starts_a_shell_and_explicit_ssh_still_shares_one_login(
    cx: &mut TestAppContext,
) {
    use rift_core::{ConnectionConfig, ConnectionProfile, ProtocolKind, SshConfig};
    use std::io::{Read, Write};
    let svc = fixtures::start(false);
    let mut store = ProfileStore::new_in_memory();
    let profile = ConnectionProfile::new(
        "gateway",
        "测试主机",
        ConnectionConfig::Ssh(SshConfig {
            host: "127.0.0.1".into(),
            port: svc.ports[0],
            username: "fixture".into(),
            ..Default::default()
        }),
    );
    store.add(profile.clone()).unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(store, cx));
    cx.simulate_resize(size(px(1260.), px(780.)));
    view.update(cx, |app, cx| {
        app.set_ssh_options(rift_desktop::SshOptions {
            isolated_hosts: Some(svc.base.join("known_hosts")),
        });
        app.open_local_files_tab(LocalFs::new(svc.base.join("share")));
        cx.notify();
    });
    cx.run_until_parked();
    add_position(cx);
    assert!(cx.debug_bounds("files-new-1-ssh").is_some());
    assert!(cx.debug_bounds("files-new-1-sftp").is_none());
    click(cx, "files-saved-1-gateway");
    view.read_with(cx, |app, _| {
        assert_eq!(app.tabs().len(), 1, "file selection started a terminal");
        assert_eq!(app.active_tab().unwrap().id, 1);
    });
    wait_for_control(&view, cx, "file-action-confirm");
    assert!(cx.debug_bounds("file-auth-secret").is_none());
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("file-action-confirm").is_some(),
        "fingerprint approval must be explicit"
    );
    click(cx, "file-action-confirm");
    wait_for_control(&view, cx, "file-auth-secret");
    assert!(cx.debug_bounds("remember-credentials").is_some());
    click(cx, "file-auth-secret");
    cx.simulate_input(&svc.password);
    click(cx, "file-action-confirm");
    wait_for_control(&view, cx, "file-1-src");
    view.read_with(cx, |app, _| {
        assert_eq!(app.tabs().len(), 1);
        assert_eq!(app.active_tab().unwrap().id, 1);
        assert_eq!(
            app.tabs()[0].files().unwrap().panes[1].fs.protocol(),
            ProtocolKind::Sftp
        );
    });
    assert!(
        !svc.base.join("a.shells").exists(),
        "unexpected remote shell"
    );
    assert_eq!(
        fs::read_to_string(svc.base.join("a.logins")).unwrap(),
        "login\n"
    );
    click(cx, "files-close-1");
    // Only a deliberate terminal open starts a remote shell. It should
    // reuse the SSH credentials saved by the file-only login.
    view.update(cx, |app, cx| app.open_profile_async(profile.clone(), cx));
    click(cx, "toggle-files-panel");
    wait_for_control(&view, cx, "file-1-src");
    assert!(cx.debug_bounds("file-overlay-card").is_none());
    assert_eq!(
        fs::read_to_string(svc.base.join("a.shells")).unwrap(),
        "shell\n"
    );
    click(cx, "show-transfers");
    add_position(cx);
    click(cx, "files-ssh-1-2");
    wait_for_control(&view, cx, "file-1-src");
    assert_eq!(view.read_with(cx, |app, _| app.tabs().len()), 2);
    click(cx, "tab-select-2");
    click(cx, "btn-port-forwards");
    click(cx, "create-local");
    let port = std::net::TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let ports = fs::read_to_string(svc.base.join("test-ports")).unwrap();
    click(cx, "forward-name");
    cx.simulate_input("测试回显");
    click(cx, "forward-bind-port");
    cx.simulate_input(&port.to_string());
    click(cx, "forward-target-port");
    cx.simulate_input(ports.split_whitespace().next().unwrap());
    click(cx, "forward-save-start");
    assert!(view.read_with(cx, |app, _| app.forwarding_active(1)));
    assert!(cx.debug_bounds("forward-edit-1").is_none());
    let mut stream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(3)))
        .unwrap();
    stream.write_all(b"hello").unwrap();
    let mut reply = [0; 5];
    stream.read_exact(&mut reply).unwrap();
    assert_eq!(&reply, b"hello");
    drop(stream);
    click(cx, "tab-close-3");
    assert!(view.read_with(cx, |app, _| app.forwarding_active(1)));
    click(cx, "btn-port-forwards");
    click(cx, "forward-toggle-1");
    assert!(!view.read_with(cx, |app, _| app.forwarding_active(1)));
    assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err());
    assert_eq!(
        fs::read_to_string(svc.base.join("a.logins")).unwrap(),
        "login\nlogin\n"
    );
    // A running rule belongs to the terminal. The file workspace shares
    // the connection but is independent of the terminal and its forwards.
    click(cx, "forward-toggle-1");
    assert!(view.read_with(cx, |app, _| app.forwarding_active(1)));
    click(cx, "tab-close-2");
    assert!(!view.read_with(cx, |app, _| app.forwarding_active(1)));
    view.read_with(cx, |app, _| {
        let pane = &app.tabs()[0].files().unwrap().panes[1];
        assert!(!pane.choose_server && pane.last_error.is_none());
        assert_eq!(
            pane.fs.read_bytes("/src/hello 中文.txt", 64).unwrap(),
            b"direct file\n"
        );
    });
    assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err());
    assert_eq!(
        fs::read_to_string(svc.base.join("a.logins")).unwrap(),
        "login\nlogin\n"
    );
    // An explicit forward from an offline gateway still starts its own
    // terminal and does not silently take over the surviving file connection.
    click(cx, "forward-toggle-1");
    for _ in 0..200 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(32));
        cx.run_until_parked();
        if view.read_with(cx, |app, _| app.forwarding_active(1)) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(view.read_with(cx, |app, _| app.forwarding_active(1)));
    assert_eq!(
        fs::read_to_string(svc.base.join("a.logins")).unwrap(),
        "login\nlogin\nlogin\n"
    );
    click(cx, "show-connections");
    click(cx, "profile-more-gateway");
    click(cx, "edit-gateway");
    click(cx, "credential-forget-gateway");
    click(cx, "credential-confirm-gateway");
    assert!(cx.debug_bounds("credential-forget-gateway").is_none());
    click(cx, "modal-cancel");
    click(cx, "tab-close-5");
    assert!(!view.read_with(cx, |app, _| app.forwarding_active(1)));
    view.update(cx, |app, cx| app.open_profile_async(profile, cx));
    wait_for_control(&view, cx, "file-auth-secret");
    click(cx, "file-action-cancel");
    // Cancel must tear down further password retries as well.
    for _ in 0..80 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(40));
        cx.run_until_parked();
        if view.read_with(cx, |app, _| app.active_tab().unwrap().ssh_link().is_none()) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(view.read_with(cx, |app, _| app.active_tab().unwrap().ssh_link().is_none()));
    assert!(cx.debug_bounds("file-auth-secret").is_none());
    view.update(cx, |app, cx| {
        while !app.tabs().is_empty() {
            app.close_tab_async(0, cx);
        }
    });
    cx.run_until_parked();
}

#[gpui::test]
#[ignore = "requires disposable storage fixtures"]
fn s3_auth_retry_and_reopen_keep_one_split_view(cx: &mut TestAppContext) {
    use rift_app::{FocusedTarget, TabKind};
    use rift_core::{ProtocolKind, parse_quick_uri};
    let svc = fixtures::start(true);
    let mut profile = parse_quick_uri(&format!("s3://demo-one?endpoint={}", svc.endpoint)).unwrap();
    profile.name = "制品仓库".into();
    profile.id = "artifacts".into();
    let mut store = ProfileStore::new_in_memory();
    store.add(profile.clone()).unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(store, cx));
    cx.simulate_resize(size(px(1260.), px(780.)));
    cx.run_until_parked();
    cx.update(|window, cx| {
        use gpui::Focusable;
        window.focus(&view.read(cx).focus_handle(cx), cx);
    });
    let original = cx.debug_bounds("sidebar");
    assert!(original.is_none());
    view.update(cx, |app, cx| {
        app.open_saved_profile_async("artifacts", cx);
        app.open_profile_async(profile.clone(), cx);
        assert_eq!(app.tabs().len(), 1);
        assert_eq!(app.active_tab().unwrap().id, 1);
        assert!(app.active_tab().unwrap().files().is_some());
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("s3-auto-path").is_some());
    assert!(cx.debug_bounds("files-pane-0").is_none());
    assert!(cx.debug_bounds("files-divider").is_none());
    assert_eq!(
        cx.debug_bounds("files-pane-1").unwrap().size.width,
        px(1260.)
    );
    assert!(cx.debug_bounds("files-add-position").is_some());
    assert!(view.read_with(cx, |app, _| {
        let pane = &app.active_tab().unwrap().files().unwrap().panes[0];
        pane.choose_server
            && pane.current_path.is_empty()
            && pane.loading.is_none()
            && pane.entries.is_empty()
    }));
    assert!(cx.debug_bounds("files-pane-1").is_some());
    assert_eq!(cx.debug_bounds("sidebar"), original);
    assert!(cx.debug_bounds("workspace-tabs").is_none());
    assert!(cx.debug_bounds("show-transfers").is_some());
    assert!(cx.debug_bounds("tab-select-1").is_none());
    view.update(cx, |app, cx| app.open_saved_profile_async("artifacts", cx));
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |app, _| app.focused_target()),
        FocusedTarget::AuthId
    );
    click(cx, "file-action-cancel");
    assert!(cx.debug_bounds("remote-retry-connect").is_some());
    assert!(cx.debug_bounds("btn-local-files").is_none());
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-o"
    } else {
        "ctrl-shift-o"
    });
    cx.run_until_parked();
    click(cx, "remote-retry-connect");
    assert_eq!(view.read_with(cx, |app, _| app.tabs().len()), 1);
    assert_eq!(view.read_with(cx, |app, _| app.active_tab().unwrap().id), 1);
    click(cx, "file-action-cancel");
    view.update(cx, |app, cx| {
        let mut local = FilePane::local(LocalFs::new(svc.base.join("share")));
        local.load();
        let split = app.active_tab_mut().unwrap().files_mut().unwrap();
        split.panes[0] = local;
        split.split = 0.42;
        cx.notify();
    });
    cx.run_until_parked();
    let before = cx.debug_bounds("files-divider").unwrap();
    click(cx, "show-connections");
    click(cx, "open-artifacts");
    click(cx, "file-auth-id");
    cx.simulate_input("fixture");
    click(cx, "file-auth-secret");
    cx.simulate_input(&svc.password);
    click(cx, "file-action-confirm");
    assert!(cx.debug_bounds("file-overlay-card").is_none());
    assert!(cx.debug_bounds("remote-retry-connect").is_none());
    assert!(cx.debug_bounds("remote-address").is_none());
    assert_eq!(cx.debug_bounds("sidebar"), original);
    assert_eq!(cx.debug_bounds("files-divider").unwrap(), before);
    assert!(cx.debug_bounds("tab-select-2").is_none());
    let fs = view.read_with(cx, |app, _| {
        assert_eq!(app.tabs().len(), 1);
        let t = app.active_tab().unwrap();
        assert_eq!(t.id, 1);
        assert_eq!(t.title, profile.name);
        let TabKind::FileBrowser { browser } = &t.kind else {
            panic!("pending UI was not replaced")
        };
        assert_eq!(
            browser.panes[0].current_path,
            svc.base.join("share").display().to_string()
        );
        assert_eq!(browser.panes[1].fs.protocol(), ProtocolKind::S3);
        browser.panes[1].fs.clone()
    });
    assert!(cx.debug_bounds("btn-local-files").is_none());
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-o"
    } else {
        "ctrl-shift-o"
    });
    cx.run_until_parked();
    click(cx, "show-transfers");
    assert_eq!(view.read_with(cx, |app, _| app.tabs().len()), 1);
    assert_eq!(view.read_with(cx, |app, _| app.active_tab().unwrap().id), 1);
    move_column(cx, "files-resize-1-Modified", 52.);
    assert_eq!(cx.debug_bounds("files-divider").unwrap(), before);
    let original_width = cx.debug_bounds("files-sort-1-Name").unwrap().size.width;
    // S3 root is represented by an empty key internally. The inline field
    // must still display and accept a single slash at the root.
    click(cx, "files-crumb-1-0");
    assert!(cx.debug_bounds("file-overlay-card").is_none());
    assert!(cx.debug_bounds("files-address-1").is_some());
    cx.simulate_input("/builds/");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("file-1-latest.json").is_some());
    click(cx, "btn-new-session");
    cx.simulate_input("制品仓库");
    cx.run_until_parked();
    assert!(cx.debug_bounds("session-tab-1").is_some());
    assert!(cx.debug_bounds("session-profile-artifacts").is_none());
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    view.read_with(cx, |app, _| {
        assert_eq!(app.tabs().len(), 1);
        assert_eq!(app.settings().settings().recent_profiles, ["artifacts"]);
        let pane = &app.active_tab().unwrap().files().unwrap().panes[1];
        assert!(std::sync::Arc::ptr_eq(&fs, &pane.fs));
        assert_eq!(pane.current_path, "builds");
    });
    click(cx, "files-crumb-1-0");
    cx.simulate_input("/");
    click(cx, "files-path-go");
    click(cx, "file-1-checksums.txt");
    click(cx, "files-actions-1");
    click(cx, "file-delete");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("file-action-confirm").is_some());
    click(cx, "file-action-cancel");
    assert!(fs.stat("checksums.txt").is_ok());
    click(cx, "files-filter-1");
    cx.simulate_input("keep-filter");
    cx.run_until_parked();
    click(cx, "show-connections");
    click(cx, "open-artifacts");
    assert_eq!(
        cx.debug_bounds("files-sort-1-Name").unwrap().size.width,
        original_width
    );
    view.update(cx, |app, cx| {
        app.open_profile(profile.clone());
        app.open_profile_async(profile.clone(), cx);
        let t = app.active_tab().unwrap();
        assert_eq!(app.tabs().len(), 1);
        assert_eq!(t.id, 1);
        let pane = &t.files().unwrap().panes[1];
        assert_eq!(pane.filter, "keep-filter");
        assert!(
            std::sync::Arc::ptr_eq(&fs, &pane.fs),
            "reopening must not replace a live connection"
        );
        app.open_embedded_local_terminal(
            "测试终端".into(),
            LocalTerminalConfig {
                shell: Some(if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }.into()),
                ..Default::default()
            },
        );
        cx.notify();
    });
    cx.run_until_parked();
    click(cx, "show-transfers");
    assert_eq!(cx.debug_bounds("sidebar"), original);
    assert!(cx.debug_bounds("workspace-tabs").is_some());
    assert!(cx.debug_bounds("toggle-sidebar").is_none());
    assert!(cx.debug_bounds("workspace-tools").is_none());
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-b"
    } else {
        "ctrl-shift-b"
    });
    cx.run_until_parked();
    let rail = cx.debug_bounds("sidebar").unwrap();
    click(cx, "tab-label-测试终端");
    assert!(cx.debug_bounds("terminal-viewport").is_some());
    assert_eq!(cx.debug_bounds("sidebar").unwrap(), rail);
    click(cx, "show-connections");
    assert!(cx.debug_bounds("open-artifacts").is_some());
    assert_eq!(cx.debug_bounds("sidebar").unwrap(), rail);
    click(cx, "open-artifacts");
    assert_eq!(view.read_with(cx, |app, _| app.tabs().len()), 2);
    assert_eq!(view.read_with(cx, |app, _| app.active_tab().unwrap().id), 1);
    assert_eq!(cx.debug_bounds("sidebar").unwrap(), rail);
    assert!(cx.debug_bounds("workspace-overlay").is_none());
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-w"
    } else {
        "ctrl-shift-w"
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("terminal-viewport").is_some());
    drop(fs);
    view.update(cx, |app, cx| app.close_tab_async(0, cx));
    cx.run_until_parked();
}

#[cfg(unix)]
#[gpui::test]
fn first_terminal_drop_chooses_a_location_before_writing_and_can_be_cancelled(
    cx: &mut TestAppContext,
) {
    let sample = Sample::new();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1190.), px(690.)));
    view.update(cx, |app, cx| {
        app.open_embedded_local_terminal(
            "构建终端".into(),
            LocalTerminalConfig {
                shell: Some("/bin/sh".into()),
                working_dir: Some(sample.0.join("a")),
                args: vec![
                    "-c".into(),
                    r#"printf '\033[2J\033[H❯ ls\nnotes.txt\n'; exec cat"#.into(),
                ],
                ..Default::default()
            },
        );
        cx.notify();
    });
    wait_for_control(&view, cx, "terminal-file-1");
    let target = sample.0.join("b/notes.txt");
    for cancel in ["escape", "cancel-pending-drop", "show-connections", "send"] {
        shift_drag(cx, "terminal-file-1", "show-transfers");
        assert!(cx.debug_bounds("cancel-pending-drop").is_some());
        assert!(cx.debug_bounds("files-local-0").is_some());
        assert!(cx.debug_bounds("files-pane-1").is_none());
        assert!(cx.debug_bounds("send-to").is_none());
        assert_eq!(view.read_with(cx, |app, _| app.tabs().len()), 2);
        assert!(!target.exists());
        match cancel {
            "escape" => {
                cx.simulate_keystrokes("escape");
                cx.run_until_parked();
            }
            "show-connections" => {
                click(cx, cancel);
                click(cx, "show-transfers");
            }
            "send" => {
                view.update(cx, |app, cx| {
                    app.open_local_files_tab_async(LocalFs::new(sample.0.join("b")), cx)
                });
                wait_for_control(&view, cx, "send-to");
                assert!(!target.exists());
                click(cx, "file-action-confirm");
                assert_eq!(
                    fs::read(&target).unwrap(),
                    fs::read(sample.0.join("a/notes.txt")).unwrap()
                );
                break;
            }
            _ => click(cx, cancel),
        }
        assert!(cx.debug_bounds("cancel-pending-drop").is_none());
        click(cx, "tab-select-1");
    }
    view.update(cx, |app, cx| {
        while !app.tabs().is_empty() {
            app.close_tab_async(0, cx)
        }
    });
    cx.run_until_parked();
}

#[cfg(unix)]
#[gpui::test]
fn terminal_listing_click_drag_and_selection_do_not_write_to_the_shell(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let name = "构建 1.2.3.tar.gz";
    let data = b"terminal file";
    fs::write(sample.0.join("a").join(name), data).unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1250.), px(720.)));
    view.update(cx,|app,cx|{
        app.open_local_files_tab(LocalFs::new(sample.0.join("b")));
        app.open_embedded_local_terminal("终端".into(),LocalTerminalConfig{
            shell:Some("/bin/sh".into()),working_dir:Some(sample.0.join("a")),
            args:vec!["-c".into(),r#"printf '\033[2J\033[H-rw-r--r-- 1 me staff 13 Jan 12 16:38 \033[31m构建 1.2.3.tar.gz\033[0m\r\n'; cat > typed"#.into()],
            ..Default::default()
        });
        cx.notify();
    });
    wait_for_control(&view, cx, "terminal-file-0");
    let rect = cx.debug_bounds("terminal-file-0").unwrap();
    let viewport = cx.debug_bounds("terminal-viewport").unwrap();
    assert!(rect.left() > viewport.left() + px(160.) && rect.right() < viewport.right());
    click(cx, "terminal-file-0");
    assert!(cx.debug_bounds("send-pane-1-0").is_none());
    assert_eq!(
        cx.update(|_, app| app.read_from_clipboard().unwrap().text().unwrap()),
        name
    );
    assert_eq!(cx.debug_bounds("terminal-viewport").unwrap(), viewport);
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-c"
    } else {
        "ctrl-shift-c"
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| app.read_from_clipboard().unwrap().text().unwrap()),
        name
    );
    select_terminal_file(cx, "terminal-file-0");
    click(cx, "send-pane-1-0");
    assert!(cx.debug_bounds("send-from").is_some());
    assert!(cx.debug_bounds("send-to").is_some());
    assert!(!sample.0.join("b").join(name).exists());
    click(cx, "file-action-cancel");
    click(cx, "tab-select-2");
    let mods = Modifiers::none();
    let from = point(rect.left() + px(1.), rect.center().y);
    let to = point(rect.right() - px(1.), rect.center().y);
    cx.simulate_mouse_down(from, MouseButton::Left, mods);
    cx.simulate_mouse_move(to, MouseButton::Left, mods);
    cx.run_until_parked();
    assert!(!cx.update(|_, app| app.has_active_drag()));
    cx.simulate_mouse_up(to, MouseButton::Left, mods);
    cx.run_until_parked();
    assert!(cx.debug_bounds("terminal-targets").is_none());
    assert!(cx.debug_bounds("sidebar").is_none());
    shift_drag(cx, "terminal-file-0", "show-transfers");
    assert!(cx.debug_bounds("send-filename").is_some());
    assert!(cx.debug_bounds("workspace-tabs").is_some());
    click(cx, "file-action-confirm");
    assert_eq!(fs::read(sample.0.join("b").join(name)).unwrap(), data);
    assert_eq!(fs::read(sample.0.join("a").join(name)).unwrap(), data);
    assert_eq!(fs::read(sample.0.join("a/typed")).unwrap(), b"");
    view.read_with(cx, |app, _| {
        assert_eq!(app.tabs().len(), 2);
        assert_eq!(
            app.active_tab()
                .unwrap()
                .files()
                .unwrap()
                .transfer
                .as_ref()
                .unwrap()
                .result
                .as_ref()
                .unwrap()
                .as_ref()
                .unwrap()
                .last_route,
            Some(Route::Local)
        );
    });
    click(cx, "tab-select-2");
    click(cx, "toggle-files-panel");
    shift_drag(cx, "terminal-file-0", "file-1-sub");
    click(cx, "file-action-confirm");
    assert_eq!(fs::read(sample.0.join("a/sub").join(name)).unwrap(), data);
    let progress = cx.debug_bounds("files-transfer-status").unwrap();
    assert!(cx.debug_bounds("glass-tools").unwrap().bottom() < progress.top());
    click(cx, "toggle-files-panel");
    let progress = cx.debug_bounds("files-transfer-status").unwrap();
    assert!(progress.right() < cx.debug_bounds("glass-tools").unwrap().left());
    click(cx, "transfer-dismiss");
    assert!(cx.debug_bounds("files-transfer-status").is_none());
    view.update(cx, |app, cx| {
        while !app.tabs().is_empty() {
            app.close_tab_async(0, cx)
        }
    });
    cx.run_until_parked();
}

#[cfg(unix)]
fn drag_to_flyout(cx: &mut VisualTestContext, selector: &'static str, place: &'static str) {
    let start = cx.debug_bounds(selector).unwrap().center();
    cx.simulate_mouse_down(start, MouseButton::Left, shift());
    cx.simulate_mouse_move(
        start + point(px(15.), px(2.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.run_until_parked();
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(200));
    cx.run_until_parked();
    let to = cx
        .debug_bounds(place)
        .unwrap_or_else(|| panic!("missing terminal drop target {place}"))
        .center();
    cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}

#[cfg(unix)]
#[gpui::test]
#[ignore = "requires loopback SSH, S3 and SMB"]
fn terminal_listing_ssh_to_ssh_s3_and_smb_with_one_login(cx: &mut TestAppContext) {
    use rift_core::{
        ConnectionConfig, ConnectionProfile, SmbConfig, SshAuth, SshConfig, parse_quick_uri,
    };
    let svc = fixtures::start(false);
    let mut store = ProfileStore::new_in_memory();
    for (i, name) in ["source", "dest"].into_iter().enumerate() {
        store
            .add(ConnectionProfile::new(
                name,
                name,
                ConnectionConfig::Ssh(SshConfig {
                    host: "127.0.0.1".into(),
                    port: svc.ports[i],
                    username: "fixture".into(),
                    auth: SshAuth::PrivateKey {
                        key_path: svc.base.join("identity"),
                        has_passphrase: false,
                    },
                    ..Default::default()
                }),
            ))
            .unwrap();
    }
    let mut bucket = parse_quick_uri(&format!("s3://demo-one?endpoint={}", svc.endpoint)).unwrap();
    bucket.id = "artifacts".into();
    store.add(bucket).unwrap();
    store
        .add(ConnectionProfile::new(
            "smb",
            "归档",
            ConnectionConfig::Smb(SmbConfig {
                host: "127.0.0.1".into(),
                username: Some("fixture".into()),
                port: svc.smb,
                share: "demo".into(),
                ..Default::default()
            }),
        ))
        .unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(store, cx));
    cx.simulate_resize(size(px(1250.), px(720.)));
    view.update(cx, |app, cx| {
        app.set_ssh_options(rift_desktop::SshOptions {
            isolated_hosts: Some(svc.base.join("pretrusted")),
        });
        app.open_saved_profile_async("dest", cx);
        app.open_saved_profile_async("source", cx);
    });
    for _ in 0..200 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(32));
        cx.run_until_parked();
        if view.read_with(cx, |app, _| {
            app.tabs().iter().all(|t| t.ssh_session().is_some())
        }) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    view.read_with(cx, |app, _| {
        app.active_tab()
            .unwrap()
            .write_terminal_bytes(b"ll-no-osc\r")
            .unwrap()
    });
    wait_for_control(&view, cx, "terminal-file-2");
    cx.update(|window, cx| {
        use gpui::Focusable;
        window.focus(&view.read(cx).focus_handle(cx), cx);
    });
    open_terminal_file(cx, "terminal-file-2");
    wait_for_control(&view, cx, "send-from");
    assert!(cx.debug_bounds("send-to").is_none());
    click(cx, "send-browse-from");
    click(cx, "send-folder-src");
    click(cx, "file-action-confirm");
    let first_copy = wait_for_system_path(cx, None);
    assert_eq!(first_copy.file_name().unwrap(), "hello 中文.txt");
    assert_eq!(fs::read(&first_copy).unwrap(), b"direct file\n");
    assert!(cx.debug_bounds("file-preview-title").is_none());
    shift_drag(cx, "terminal-file-2", "tab-select-1");
    wait_for_control(&view, cx, "send-from");
    click(cx, "file-action-confirm");
    assert!(
        cx.debug_bounds("send-from").is_some(),
        "unknown source needs a directory"
    );
    click(cx, "send-browse-from");
    click(cx, "send-folder-src");
    click(cx, "send-browse-to");
    click(cx, "send-folder-dst");
    click(cx, "file-action-confirm");
    let route = |app: &RiftApp| {
        app.active_tab()
            .unwrap()
            .files()
            .unwrap()
            .transfer
            .as_ref()
            .expect("missing transfer")
            .result
            .as_ref()
            .expect("pending transfer")
            .as_ref()
            .unwrap()
            .last_route
            .unwrap()
    };
    assert_eq!(view.read_with(cx, |app, _| route(app)), Route::Direct);
    assert_eq!(
        fs::read(svc.base.join("b/dst/hello 中文.txt")).unwrap(),
        b"direct file\n"
    );
    click(cx, "tab-select-2");
    view.read_with(cx, |app, _| {
        app.active_tab()
            .unwrap()
            .write_terminal_bytes(b"ls\r")
            .unwrap()
    });
    // The second column is quoted and contains both spaces and wide cells.
    wait_for_control(&view, cx, "terminal-file-1-11");
    select_terminal_file(cx, "terminal-file-1");
    open_terminal_file(cx, "terminal-file-1-11");
    assert!(cx.debug_bounds("send-from").is_none());
    assert!(cx.debug_bounds("terminal-targets").is_none());
    assert_eq!(
        cx.opened_path().as_ref(),
        Some(&first_copy),
        "reopening must reuse the watched local file"
    );
    // Repeat from a Chinese long listing before opening an SFTP pane.
    // Its directory has no extension, slash or exact size to use as a hint.
    view.read_with(cx, |app, _| {
        app.active_tab()
            .unwrap()
            .write_terminal_bytes(b"ll-zh\r")
            .unwrap()
    });
    wait_for_control(&view, cx, "terminal-file-3");
    click(cx, "terminal-file-2");
    assert_eq!(
        cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap()),
        "release"
    );
    open_terminal_file(cx, "terminal-file-2");
    wait_for_control(&view, cx, "send-from");
    click(cx, "file-action-confirm");
    let directory = wait_for_system_path(cx, Some(&first_copy));
    assert_eq!(directory.file_name().unwrap(), "release");
    assert_eq!(
        fs::read(directory.join("build.txt")).unwrap(),
        b"nested SSH file\n"
    );
    for (dest, is_s3) in [("send-saved-artifacts", true), ("send-saved-smb", false)] {
        // The selection must survive opening a new session and its auth dialog.
        select_terminal_file(cx, "terminal-file-2");
        modified_click(cx, "terminal-file-3", additive());
        cx.simulate_modifiers_change(Modifiers::none());
        cx.run_until_parked();
        drag_to_flyout(cx, "terminal-file-3", dest);
        if is_s3 {
            click(cx, "file-auth-id");
            cx.simulate_input("fixture");
        }
        click(cx, "file-auth-secret");
        cx.simulate_input(&svc.password);
        click(cx, "file-action-confirm");
        wait_for_control(&view, cx, "send-to");
        assert!(cx.debug_bounds("send-filename-1").is_some());
        click(cx, "file-action-confirm");
        view.read_with(cx, |app, _| {
            assert_eq!(route(app), Route::Relay);
            let b = app.active_tab().unwrap().files().unwrap();
            let pane = &b.panes[1];
            let target = pane
                .entries
                .iter()
                .find(|e| e.name == "hello 中文.txt")
                .expect("new file did not appear in destination");
            assert_eq!(
                pane.fs.read_bytes(&target.path, 64).unwrap(),
                b"direct file\n"
            );
            let nested = if is_s3 {
                "release/build.txt"
            } else {
                "/release/build.txt"
            };
            assert_eq!(
                pane.fs.read_bytes(nested, 64).unwrap(),
                b"nested SSH file\n"
            );
            let done = b
                .transfer
                .as_ref()
                .unwrap()
                .result
                .as_ref()
                .unwrap()
                .as_ref()
                .unwrap();
            assert_eq!((done.files, done.relayed), (2, 2));
            assert_eq!(app.tabs().len(), 3);
        });
        click(cx, "tab-select-2");
    }
    assert_eq!(
        fs::read_to_string(svc.base.join("a.logins")).unwrap(),
        "login\n"
    );
    assert!(
        view.read_with(cx, |app, _| app.active_tab().unwrap().files().is_none()),
        "the SSH source did not need a separate panel or login"
    );
    // Reopening the S3 target uses the same transfer page as SMB, and the
    // next drop must not overwrite the completed object.
    view.update(cx, |app, cx| app.open_saved_profile_async("artifacts", cx));
    cx.run_until_parked();
    click(cx, "tab-select-2");
    shift_drag(cx, "terminal-file-3", "show-transfers");
    click(cx, "file-action-confirm");
    view.read_with(cx, |app, _| {
        assert_eq!(app.tabs().len(), 3);
        assert!(
            app.active_tab()
                .unwrap()
                .files()
                .unwrap()
                .transfer
                .as_ref()
                .unwrap()
                .result
                .as_ref()
                .unwrap()
                .as_ref()
                .unwrap_err()
                .contains("已存在")
        );
    });
    click(cx, "tab-select-2");
    shift_drag(cx, "terminal-file-3", "show-transfers");
    click(cx, "send-browse-to");
    click(cx, "send-folder-release");
    click(cx, "file-action-confirm");
    view.read_with(cx, |app, _| {
        assert_eq!(route(app), Route::Relay);
        let files = app.active_tab().unwrap().files().unwrap();
        assert_eq!(
            files.panes[1]
                .fs
                .read_bytes("release/hello 中文.txt", 64)
                .unwrap(),
            b"direct file\n"
        );
        assert_eq!(
            fs::read_to_string(svc.base.join("a.logins")).unwrap(),
            "login\n"
        );
    });
    // The global editor control is accessible even on the destination S3 tab.
    click(cx, "remote-edits");
    click(cx, "edit-stop-1");
    fs::remove_file(&first_copy).unwrap();
    fs::remove_dir(first_copy.parent().unwrap()).unwrap();
    view.update(cx, |app, cx| {
        while !app.tabs().is_empty() {
            app.close_tab_async(0, cx)
        }
    });
    cx.run_until_parked();
}

#[cfg(unix)]
#[gpui::test]
fn terminal_listing_real_ls_subfolder_cancel_and_recursive_send(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let source = sample.0.join("a/source");
    fs::create_dir_all(source.join("package")).unwrap();
    fs::write(source.join("package/payload"), b"nested file").unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1210.), px(650.)));
    view.update(cx,|app,cx|{
        app.open_local_files_tab(LocalFs::new(sample.0.join("b")));
        app.open_embedded_local_terminal("本机".into(),LocalTerminalConfig{
            shell:Some("/bin/sh".into()), working_dir:Some(sample.0.join("a")),
            args:vec!["-c".into(),r#"printf '\033[2J\033[H$ ls -lh source\r\n'; LC_ALL=C /bin/ls -lh source; cat"#.into()],
            ..Default::default()
        });
        cx.notify();
    });
    wait_for_control(&view, cx, "terminal-file-2");
    let start = cx.debug_bounds("terminal-file-2").unwrap().center();
    cx.simulate_mouse_down(start, MouseButton::Left, shift());
    cx.simulate_mouse_move(
        start + point(px(12.), px(3.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.run_until_parked();
    assert!(cx.update(|_, app| app.has_active_drag()));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!cx.update(|_, app| app.has_active_drag()));
    cx.simulate_mouse_up(start, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert!(cx.debug_bounds("terminal-targets").is_none());
    assert!(!sample.0.join("b/package").exists());
    shift_drag(cx, "terminal-file-2", "show-transfers");
    click(cx, "file-action-confirm");
    assert_eq!(
        fs::read(sample.0.join("b/package/payload")).unwrap(),
        b"nested file"
    );
    view.read_with(cx, |app, _| {
        let pane = app.active_tab().unwrap().files().unwrap().current();
        assert_eq!(pane.selected_entry().unwrap().name, "package");
    });
    view.update(cx, |app, cx| {
        while !app.tabs().is_empty() {
            app.close_tab_async(0, cx)
        }
    });
    cx.run_until_parked();
}

#[cfg(unix)]
#[gpui::test]
fn terminal_listing_one_row_has_nine_independent_drag_sources(cx: &mut TestAppContext) {
    use rift_core::ShellSession;
    let fixture = tempfile::tempdir().unwrap();
    let source = fixture.path().join("Documents/Dev/Src/rift");
    let dest = fixture.path().join("dest");
    fs::create_dir_all(&source).unwrap();
    fs::create_dir(&dest).unwrap();
    let names = [
        "Cargo.lock",
        "Cargo.toml",
        "LICENSE",
        "README.md",
        "crates",
        "docs",
        "plugins",
        "target",
        "tools",
    ];
    for (i, name) in names.iter().enumerate() {
        if i < 4 {
            fs::write(source.join(name), name).unwrap();
        } else {
            fs::create_dir(source.join(name)).unwrap();
            fs::write(source.join(name).join("data"), name).unwrap();
        }
    }
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1260.), px(780.)));
    view.update(cx,|app,cx|{
        app.open_local_files_tab(LocalFs::new(&dest));
        app.open_embedded_local_terminal("普通列表".into(),LocalTerminalConfig{
            shell:Some("/bin/sh".into()),working_dir:Some(fixture.path().into()),
            args:vec!["-c".into(),r#"cd Documents/Dev/Src/rift && printf '\033[2J\033[H❯ cd Documents/Dev/Src/rift/\n❯ ls\n' && LC_ALL=C COLUMNS=126 CLICOLOR=1 CLICOLOR_FORCE=1 /bin/ls -C && printf '\n❯ '; exec cat"#.into()],
            ..Default::default()
        });
        cx.notify();
    });
    wait_for_control(&view, cx, "terminal-file-2");
    let line = view.read_with(cx, |app, _| {
        let rift_app::TabKind::LocalTerminal { session, .. } = &app.active_tab().unwrap().kind
        else {
            unreachable!()
        };
        session.snapshot().lines[2].clone()
    });
    assert_eq!(line.split_whitespace().collect::<Vec<_>>(), names);
    click(cx, "terminal-viewport");
    let first = cx.debug_bounds("terminal-file-2").unwrap();
    cx.simulate_modifiers_change(Modifiers {
        platform: cfg!(target_os = "macos"),
        control: !cfg!(target_os = "macos"),
        ..Modifiers::none()
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("terminal-paths-hint").is_some());
    assert_eq!(cx.debug_bounds("terminal-file-2").unwrap(), first);
    cx.simulate_modifiers_change(Modifiers::none());
    cx.run_until_parked();
    assert!(cx.debug_bounds("terminal-paths-hint").is_none());
    let second_col = line.find("Cargo.toml").unwrap();
    let second = cx
        .debug_bounds(if cfg!(target_os = "macos") {
            "terminal-file-2-11"
        } else {
            "terminal-file-2-12"
        })
        .unwrap();
    let step = f32::from(second.right() - first.right()) / second_col as f32;
    let row_x = first.left();
    for (i, name) in names.iter().enumerate() {
        let col = line.find(name).unwrap();
        let at = point(
            row_x + px((col as f32 + name.len() as f32 / 2.) * step),
            first.center().y,
        );
        cx.simulate_click(at, Modifiers::none());
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("send-pane-1-0").is_none(),
            "plain click on {name} started a transfer"
        );
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-c"
        } else {
            "ctrl-shift-c"
        });
        cx.run_until_parked();
        assert_eq!(
            cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap()),
            *name
        );
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        if matches!(i, 1 | 2 | 4 | 8) {
            let target = cx.debug_bounds("show-transfers").unwrap().center();
            cx.simulate_mouse_down(at, MouseButton::Left, shift());
            cx.simulate_mouse_move(
                at + point(px(12.), px(1.)),
                MouseButton::Left,
                Modifiers::none(),
            );
            cx.run_until_parked();
            cx.simulate_mouse_move(target, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_up(target, MouseButton::Left, Modifiers::none());
            cx.run_until_parked();
            click(cx, "file-action-confirm");
            let path = if i < 4 {
                dest.join(name)
            } else {
                dest.join(name).join("data")
            };
            assert_eq!(fs::read_to_string(path).unwrap(), *name);
            click(cx, "tab-select-2");
        }
    }
    view.update(cx, |app, cx| {
        while !app.tabs().is_empty() {
            app.close_tab_async(0, cx)
        }
    });
    cx.run_until_parked();
}

#[cfg(unix)]
#[gpui::test]
fn terminal_listing_drag_selected_path_from_custom_output(cx: &mut TestAppContext) {
    let sample = Sample::new();
    fs::write(sample.0.join("a/data file"), "manual").unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1200.), px(680.)));
    view.update(cx,|app,cx|{
        app.open_local_files_tab(LocalFs::new(sample.0.join("b")));
        app.open_embedded_local_terminal("手动选择".into(),LocalTerminalConfig{
            shell:Some("/bin/sh".into()),working_dir:Some(sample.0.join("a")),
            args:vec!["-c".into(),r#"printf '\033[2J\033[H❯ ls\nCargo.lock Cargo.toml\n\n#data file#\n'; exec cat"#.into()],
            ..Default::default()
        });
        cx.notify();
    });
    wait_for_control(&view, cx, "terminal-file-1-11");
    let a = cx.debug_bounds("terminal-file-1").unwrap();
    let b = cx.debug_bounds("terminal-file-1-11").unwrap();
    let step = f32::from(b.left() - a.left()) / 11.;
    let y = a.center().y + a.size.height * 2.;
    let from = point(a.left() + px(step), y);
    let to = point(a.left() + px(step * 10.), y);
    assert!(cx.debug_bounds("terminal-file-3").is_none());
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    shift_drag(cx, "terminal-file-3", "show-transfers");
    click(cx, "file-action-confirm");
    assert_eq!(
        fs::read_to_string(sample.0.join("b/data file")).unwrap(),
        "manual"
    );
    view.update(cx, |app, cx| {
        while !app.tabs().is_empty() {
            app.close_tab_async(0, cx)
        }
    });
    cx.run_until_parked();
}

fn additive() -> Modifiers {
    Modifiers {
        platform: cfg!(target_os = "macos"),
        control: !cfg!(target_os = "macos"),
        ..Modifiers::none()
    }
}

fn modified_click(cx: &mut VisualTestContext, selector: &'static str, mods: Modifiers) {
    let rect = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("missing {selector}"));
    cx.simulate_click(rect.center(), mods);
    cx.run_until_parked();
}

#[cfg(unix)]
fn open_terminal_file(cx: &mut VisualTestContext, selector: &'static str) {
    let alt = Modifiers {
        alt: true,
        ..Modifiers::none()
    };
    cx.simulate_modifiers_change(alt);
    cx.run_until_parked();
    modified_click(cx, selector, alt);
    cx.simulate_modifiers_change(Modifiers::none());
    cx.run_until_parked();
}

#[cfg(unix)]
fn wait_for_system_path(cx: &mut VisualTestContext, previous: Option<&PathBuf>) -> PathBuf {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(20));
        cx.run_until_parked();
        if let Some(path) = cx.opened_path().filter(|p| Some(p) != previous) {
            return path;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "system open did not receive a path"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

fn control_click(cx: &mut VisualTestContext, selector: &'static str) {
    let control = Modifiers {
        control: true,
        ..Modifiers::none()
    };
    cx.simulate_modifiers_change(control);
    cx.run_until_parked();
    // AppKit GPUI re-encodes a Ctrl click before it reaches any view.
    if cfg!(target_os = "macos") {
        let at = cx.debug_bounds(selector).unwrap().center();
        cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
    } else {
        modified_click(cx, selector, control);
    }
    cx.simulate_modifiers_change(Modifiers::none());
    cx.run_until_parked();
}

#[gpui::test]
fn file_selection_toggle_range_filter_and_batch_drag(cx: &mut TestAppContext) {
    let fixture = Sample::new();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1240.), px(675.)));
    view.update(cx, |app, cx| {
        fixture.open(app);
        cx.notify();
    });
    cx.run_until_parked();
    let names = |cx: &mut VisualTestContext, side: usize| {
        view.read_with(cx, |app, _| {
            app.active_tab().unwrap().files().unwrap().panes[side]
                .selected_entries()
                .iter()
                .map(|entry| entry.name.clone())
                .collect::<Vec<_>>()
        })
    };
    click(cx, "file-0-notes.txt");
    modified_click(cx, "file-0-z.bin", additive());
    assert_eq!(names(cx, 0), ["notes.txt", "z.bin"]);
    control_click(cx, "file-0-notes.txt");
    assert_eq!(names(cx, 0), ["z.bin"]);
    modified_click(
        cx,
        "file-0-.hidden",
        Modifiers {
            shift: true,
            ..Modifiers::none()
        },
    );
    assert_eq!(names(cx, 0), [".hidden", "notes.txt", "z.bin"]);
    cx.simulate_keystrokes("shift-down");
    cx.run_until_parked();
    assert_eq!(names(cx, 0), ["notes.txt", "z.bin"]);
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-c"
    } else {
        "ctrl-c"
    });
    cx.run_until_parked();
    let text = cx.update(|_, app| app.read_from_clipboard().unwrap().text().unwrap());
    assert_eq!(
        text,
        format!(
            "{}\n{}",
            fixture.0.join("a/notes.txt").display(),
            fixture.0.join("a/z.bin").display()
        )
    );
    click(cx, "files-actions-0");
    assert!(cx.debug_bounds("file-open").is_none());
    assert!(cx.debug_bounds("file-rename").is_none());
    assert!(cx.debug_bounds("file-copy-other").is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    drag(cx, "file-0-notes.txt", "file-1-folder");
    assert_eq!(
        fs::read(fixture.0.join("b/folder/z.bin")).unwrap(),
        [1, 2, 3, 4, 5]
    );
    assert_eq!(
        fs::read_to_string(fixture.0.join("b/folder/notes.txt")).unwrap(),
        "你好，文件"
    );
    assert!(!fixture.0.join("b/folder/.hidden").exists());
    assert!(names(cx, 1).is_empty());
    click(cx, "files-transfer-0");
    assert!(
        cx.debug_bounds("files-transfer-1").is_none(),
        "an automatic arrival should not ask to copy back"
    );
    assert_eq!(names(cx, 1), ["notes.txt", "z.bin"]);
    assert_eq!(names(cx, 0), ["notes.txt", "z.bin"]);
    click(cx, "file-0-z.bin");
    cx.simulate_keystrokes("ctrl-a");
    cx.run_until_parked();
    assert_eq!(names(cx, 0), ["sub", ".hidden", "notes.txt", "z.bin"]);
    click(cx, "files-filter-0");
    cx.simulate_input("notes");
    cx.run_until_parked();
    assert_eq!(names(cx, 0), ["notes.txt"]);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(names(cx, 0), ["notes.txt"]);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(names(cx, 0).is_empty());
    assert_eq!(names(cx, 1), ["notes.txt", "z.bin"]);
}

#[gpui::test]
fn file_clipboard_copy_paste_and_cut_keep_transfer_feedback(cx: &mut TestAppContext) {
    let fixture = Sample::new();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1240.), px(675.)));
    view.update(cx, |app, cx| {
        fixture.open(app);
        cx.notify();
    });
    cx.run_until_parked();

    click(cx, "file-0-notes.txt");
    click(cx, "files-actions-0");
    assert!(cx.debug_bounds("file-copy").is_some());
    assert!(cx.debug_bounds("file-cut").is_some());
    click(cx, "file-copy");
    click(cx, "files-actions-1");
    click(cx, "file-paste");
    cx.run_until_parked();
    assert_eq!(
        fs::read_to_string(fixture.0.join("b/notes.txt")).unwrap(),
        "你好，文件"
    );
    assert!(fixture.0.join("a/notes.txt").is_file());

    click(cx, "file-0-z.bin");
    click(cx, "files-actions-0");
    click(cx, "file-cut");
    click(cx, "files-actions-1");
    click(cx, "file-paste");
    cx.run_until_parked();
    assert!(fixture.0.join("b/z.bin").is_file());
    assert!(!fixture.0.join("a/z.bin").exists());
    assert!(cx.debug_bounds("file-0-z.bin").is_none());
    assert!(cx.debug_bounds("file-1-z.bin").is_some());
    click(cx, "transfer-dismiss");
    assert!(cx.debug_bounds("files-transfer-status").is_none());
    click(cx, "transfer-list-button");
    assert!(cx.debug_bounds("transfer-job-1").is_some());
    assert!(cx.debug_bounds("transfer-job-2").is_some());
    assert!(
        cx.debug_bounds("transfer-job-2").unwrap().top()
            < cx.debug_bounds("transfer-job-1").unwrap().top()
    );
    click(cx, "transfer-action-1");
    assert!(cx.debug_bounds("transfer-job-1").is_none());
    assert!(cx.debug_bounds("transfer-job-2").is_some());
    click(cx, "transfer-history-clear");
    assert!(cx.debug_bounds("transfer-list-empty").is_some());
    click(cx, "transfer-list-close");
    assert!(cx.debug_bounds("transfer-list").is_none());
    view.read_with(cx, |app, _| {
        assert!(
            app.active_tab()
                .and_then(|tab| tab.files())
                .is_some_and(|browser| browser.transfer.is_none())
        );
    });
}

fn file_shortcut(cx: &mut VisualTestContext, key: &str) {
    let modifier = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    cx.simulate_keystrokes(&format!("{modifier}-{key}"));
    cx.run_until_parked();
}

#[gpui::test]
fn file_clipboard_repeats_copy_retries_cut_and_never_moves_stale_clipboard(
    cx: &mut TestAppContext,
) {
    use gpui::Focusable;
    let fixture = Sample::new();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1100.), px(670.)));
    cx.update(|w, cx| w.focus(&view.read(cx).focus_handle(cx), cx));
    view.update(cx, |app, cx| {
        fixture.open(app);
        cx.notify();
    });
    cx.run_until_parked();
    click(cx, "file-0-notes.txt");
    modified_click(cx, "file-0-z.bin", additive());
    file_shortcut(cx, "c");
    cx.simulate_keystrokes("tab");
    file_shortcut(cx, "v");
    assert!(fixture.0.join("b/notes.txt").is_file() && fixture.0.join("b/z.bin").is_file());
    // A context click targets the folder, even with focus on the other side.
    click(cx, "file-0-notes.txt");
    let at = cx.debug_bounds("file-1-folder").unwrap().center();
    cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    click(cx, "file-paste");
    assert_eq!(
        fs::read(fixture.0.join("b/folder/z.bin")).unwrap(),
        [1, 2, 3, 4, 5]
    );
    assert!(fixture.0.join("b/folder/notes.txt").is_file());
    click(cx, "file-0-z.bin");
    file_shortcut(cx, "x");
    cx.simulate_keystrokes("tab");
    file_shortcut(cx, "v");
    assert!(
        fixture.0.join("a/z.bin").is_file(),
        "conflict must keep the source"
    );
    fs::remove_file(fixture.0.join("b/z.bin")).unwrap();
    file_shortcut(cx, "v");
    assert!(fixture.0.join("b/z.bin").is_file() && !fixture.0.join("a/z.bin").exists());
    click(cx, "file-0-.hidden");
    file_shortcut(cx, "x");
    cx.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("unrelated".into())));
    cx.simulate_keystrokes("tab");
    file_shortcut(cx, "v");
    assert!(fixture.0.join("a/.hidden").exists());
    assert!(!fixture.0.join("b/.hidden").exists());
    cx.update(|_, cx| {
        cx.write_to_clipboard(gpui::ClipboardItem::from(
            gpui::ClipboardEntry::ExternalPaths(gpui::ExternalPaths(
                [fixture.0.join("a/.hidden")].into_iter().collect(),
            )),
        ))
    });
    file_shortcut(cx, "v");
    assert_eq!(fs::read(fixture.0.join("b/.hidden")).unwrap(), b"hidden");
    assert!(fixture.0.join("a/.hidden").exists());
    click(cx, "transfer-list-button");
    for selector in [
        "transfer-job-1",
        "transfer-job-2",
        "transfer-job-3",
        "transfer-job-4",
        "transfer-job-5",
    ] {
        assert!(cx.debug_bounds(selector).is_some());
    }
    assert!(cx.debug_bounds("transfer-job-6").is_none());
}

#[cfg(unix)]
fn wait_for_sample_output(
    view: &gpui::Entity<RiftApp>,
    cx: &mut VisualTestContext,
    sample: &Sample,
    row: usize,
    text: &str,
) {
    use rift_core::ShellSession;
    // These fixtures switch to raw mode, print the listing, then exec cat.
    // A hitbox can already exist while the PTY is still writing earlier lines.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let visible = view.read_with(cx, |app, _| {
            let rift_app::TabKind::LocalTerminal { session, .. } = &app.active_tab().unwrap().kind
            else {
                unreachable!()
            };
            session
                .snapshot()
                .lines
                .get(row)
                .is_some_and(|line| line == text)
        });
        if visible && sample.0.join("a/typed").is_file() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "missing sample output {text:?} at row {row}"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    view.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
}

#[cfg(unix)]
#[gpui::test]
fn terminal_listing_multiselect_toggle_copy_and_drag_mixed_paths(cx: &mut TestAppContext) {
    let sample = Sample::new();
    fs::write(sample.0.join("a/sub/文本.txt"), "内容").unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1250.), px(720.)));
    view.update(cx,|app,cx|{
        app.open_local_files_tab(LocalFs::new(sample.0.join("b")));
        app.open_embedded_local_terminal("终端".into(),LocalTerminalConfig{
            shell:Some("/bin/sh".into()),working_dir:Some(sample.0.join("a")),
            args:vec!["-c".into(),r#"stty raw -echo; printf '\033[2J\033[H$ ls\r\nnotes.txt   sub   z.bin\r\n$ find .\r\n./sub/文本.txt\r\n$ '; exec cat > typed"#.into()],
            ..Default::default()
        });
        cx.notify();
    });
    wait_for_sample_output(&view, cx, &sample, 3, "./sub/文本.txt");
    wait_for_control(&view, cx, "terminal-file-3");
    select_terminal_file(cx, "terminal-file-1");
    cx.simulate_modifiers_change(additive());
    cx.run_until_parked();
    assert!(cx.debug_bounds("terminal-targets").is_none());
    modified_click(cx, "terminal-file-1-18", additive());
    modified_click(cx, "terminal-file-1-12", additive());
    modified_click(cx, "terminal-file-1-18", additive());
    cx.simulate_modifiers_change(Modifiers::none());
    cx.run_until_parked();
    assert!(cx.debug_bounds("terminal-targets").is_some());
    assert!(cx.debug_bounds("glass-tools").is_none());
    assert!(cx.debug_bounds("terminal-tools-edge").is_none());
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-c"
    } else {
        "ctrl-shift-c"
    });
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, app| app.read_from_clipboard().unwrap().text().unwrap()),
        "notes.txt\nsub"
    );
    shift_drag(cx, "terminal-file-1", "show-transfers");
    assert!(cx.debug_bounds("send-filename-1").is_some());
    assert!(cx.debug_bounds("send-filename-2").is_none());
    assert!(!sample.0.join("b/notes.txt").exists());
    click(cx, "file-action-confirm");
    assert_eq!(
        fs::read_to_string(sample.0.join("b/notes.txt")).unwrap(),
        "你好，文件"
    );
    assert_eq!(
        fs::read_to_string(sample.0.join("b/sub/文本.txt")).unwrap(),
        "内容"
    );
    assert!(!sample.0.join("b/z.bin").exists());
    click(cx, "tab-select-2");
    assert!(cx.debug_bounds("glass-tools").is_some());
    modified_click(cx, "terminal-file-3", additive());
    select_terminal_file(cx, "terminal-file-1-18");
    cx.simulate_modifiers_change(Modifiers::none());
    cx.run_until_parked();
    click(cx, "send-pane-1-0");
    assert!(cx.debug_bounds("send-filename-1").is_some());
    click(cx, "file-action-confirm");
    assert_eq!(
        fs::read_to_string(sample.0.join("b/文本.txt")).unwrap(),
        "内容"
    );
    assert_eq!(fs::read(sample.0.join("b/z.bin")).unwrap(), [1, 2, 3, 4, 5]);
    assert_eq!(fs::read(sample.0.join("a/typed")).unwrap(), b"");
    view.update(cx, |app, cx| {
        while !app.tabs().is_empty() {
            app.close_tab_async(0, cx)
        }
    });
    cx.run_until_parked();
}

#[cfg(unix)]
#[gpui::test]
fn terminal_listing_multiselect_across_history_and_drag_from_either_screen(
    cx: &mut TestAppContext,
) {
    let sample = Sample::new();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1250.), px(720.)));
    view.update(cx,|app,cx|{
        app.open_local_files_tab(LocalFs::new(sample.0.join("b")));
        app.open_embedded_local_terminal("历史".into(),LocalTerminalConfig {
            shell:Some("/bin/sh".into()),working_dir:Some(sample.0.join("a")),
            args:vec!["-c".into(),r#"read -r gate; stty raw -echo; printf '\033[3J\033[2J\033[H$ ls\r\nz.bin\r\n'; i=0; while [ "$i" -lt 100 ]; do printf 'line %d\r\n' "$i"; i=$((i+1)); done; printf '\033[H$ ls\033[K\r\nnotes.txt\033[K\r\n$ \033[K'; exec cat > typed"#.into()],
            ..Default::default()
        });
        cx.notify();
    });
    cx.run_until_parked();
    view.read_with(cx, |app, _| {
        app.active_tab()
            .unwrap()
            .write_terminal_bytes(b"\r")
            .unwrap()
    });
    wait_for_sample_output(&view, cx, &sample, 1, "notes.txt");
    wait_for_control(&view, cx, "terminal-file-1");
    let scroll = |cx: &mut VisualTestContext, lines: f32| {
        let position = cx.debug_bounds("terminal-viewport").unwrap().center();
        cx.simulate_event(gpui::ScrollEvent {
            position,
            delta: gpui::ScrollDelta::Lines(point(0., lines)),
            ..Default::default()
        });
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(130));
        view.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
    };
    let copy = |cx: &mut VisualTestContext| {
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-c"
        } else {
            "ctrl-shift-c"
        });
        cx.run_until_parked();
        cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap())
    };
    select_terminal_file(cx, "terminal-file-1");
    assert_eq!(copy(cx), "notes.txt");
    scroll(cx, 500.);
    assert_eq!(
        copy(cx),
        "notes.txt",
        "scrolling must not select the new row"
    );
    modified_click(cx, "terminal-file-1", additive());
    assert_eq!(copy(cx), "z.bin\nnotes.txt");
    scroll(cx, -1.);
    modified_click(cx, "terminal-file-0", additive());
    assert_eq!(
        copy(cx),
        "notes.txt",
        "same entry one row higher toggles off"
    );
    modified_click(cx, "terminal-file-0", additive());
    scroll(cx, -500.);
    shift_drag(cx, "terminal-file-1", "show-transfers");
    assert!(cx.debug_bounds("send-filename-1").is_some());
    click(cx, "file-action-confirm");
    assert_eq!(fs::read(sample.0.join("b/z.bin")).unwrap(), [1, 2, 3, 4, 5]);
    assert_eq!(
        fs::read_to_string(sample.0.join("b/notes.txt")).unwrap(),
        "你好，文件"
    );
    assert_eq!(fs::read(sample.0.join("a/typed")).unwrap(), b"");
    view.update(cx, |app, cx| {
        while !app.tabs().is_empty() {
            app.close_tab_async(0, cx)
        }
    });
    cx.run_until_parked();
}

#[cfg(unix)]
#[gpui::test]
fn file_panel_batch_insertion_quotes_independently_and_does_not_submit(cx: &mut TestAppContext) {
    let sample = Sample::new();
    fs::write(sample.0.join("a/a b'c"), "one").unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1250.), px(720.)));
    view.update(cx, |app, cx| {
        app.open_embedded_local_terminal(
            "插入路径".into(),
            LocalTerminalConfig {
                shell: Some("/bin/sh".into()),
                working_dir: Some(sample.0.join("a")),
                args: vec![
                    "-c".into(),
                    r#"stty raw -echo; printf 'ready\r\n'; exec cat > typed"#.into(),
                ],
                ..Default::default()
            },
        );
        app.toggle_files_panel(cx);
        cx.notify();
    });
    wait_for_sample_output(&view, cx, &sample, 0, "ready");
    wait_for_control(&view, cx, "file-1-a b'c");
    click(cx, "file-1-z.bin");
    modified_click(cx, "file-1-a b'c", additive());
    drag(cx, "file-1-z.bin", "terminal-file-drop");
    let base = sample.0.join("a").display().to_string();
    let expected = format!("'{base}/a b'\\''c' '{base}/z.bin'");
    for _ in 0..150 {
        if fs::read(sample.0.join("a/typed")).is_ok_and(|data| data.len() >= expected.len()) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(
        fs::read_to_string(sample.0.join("a/typed")).unwrap(),
        expected
    );
    view.update(cx, |app, cx| app.close_tab_async(0, cx));
    cx.run_until_parked();
}

#[cfg(unix)]
#[gpui::test]
fn terminal_gestures_copy_text_shift_lifts_names_and_alt_opens_one(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let names = [
        "智能体同步说明-2026-11-30.md",
        "需求清单.pdf",
        "中文 目录",
        "项目报告.docx",
    ];
    for (i, name) in names.iter().enumerate() {
        let path = sample.0.join("a").join(name);
        if i == 2 {
            fs::create_dir(&path).unwrap();
            fs::write(path.join("内容.txt"), b"ok").unwrap();
        } else {
            fs::write(path, format!("ID{i}")).unwrap();
        }
    }
    let prefix = "-rw-r--r--@  1 demo  staff  3 Dec 16 14:10 ";
    let rows = names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            if i == 2 {
                format!("drwxr-xr-x  2 demo  staff 64 Dec 16 14:10 {name}")
            } else {
                format!("{prefix}{name}")
            }
        })
        .collect::<Vec<_>>();
    let listing = rows.join("\r\n");
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1250.), px(720.)));
    view.update(cx,|app,cx|{
        app.open_local_files_tab(LocalFs::new(sample.0.join("b")));
        app.open_embedded_local_terminal("终端".into(),LocalTerminalConfig{
            shell:Some("/bin/sh".into()),working_dir:Some(sample.0.join("a")),
            args:vec!["-c".into(),format!("stty raw -echo; printf '\\033[2J\\033[H$ ll\\r\\n{listing}\\r\\n$ '; exec cat > typed")],
            ..Default::default()
        });
        cx.notify();
    });
    wait_for_sample_output(&view, cx, &sample, 4, &rows[3]);
    let first = cx.debug_bounds("terminal-file-1").unwrap();
    let last = cx.debug_bounds("terminal-file-4").unwrap();
    let select = |cx: &mut VisualTestContext| {
        let from = point(first.left() + px(3.), first.center().y);
        let to = point(last.right() - px(3.), last.center().y);
        cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
        assert!(!cx.update(|_, app| app.has_active_drag()));
        cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        let copied = cx.update(|_, app| app.read_from_clipboard().unwrap().text().unwrap());
        assert_eq!(copied, format!("{}\n{}", names[0], rows[1..].join("\n")));
        assert!(cx.debug_bounds("terminal-targets").is_none());
    };
    select(cx);
    open_terminal_file(cx, "terminal-file-2");
    let opened = wait_for_system_path(cx, None);
    assert_eq!(
        opened,
        sample.0.join("a/需求清单.pdf").canonicalize().unwrap()
    );
    assert!(cx.debug_bounds("file-preview-title").is_none());
    assert!(cx.debug_bounds("terminal-targets").is_none());
    assert!(cx.debug_bounds("send-from").is_none());
    assert_eq!(view.read_with(cx, |app, _| app.tabs().len()), 2);
    // Drag from highlighted metadata, not the filename; no mode switch or extra click.
    select(cx);
    shift_drag(cx, "terminal-selected-2-0", "show-transfers");
    assert!(cx.debug_bounds("send-filename-3").is_some());
    assert!(cx.debug_bounds("send-filename-4").is_none());
    click(cx, "file-action-cancel");
    click(cx, "tab-select-2");
    select(cx);
    shift_drag(cx, "terminal-file-3", "show-transfers");
    assert!(cx.debug_bounds("send-filename-3").is_some());
    click(cx, "file-action-confirm");
    for (i, name) in names.iter().enumerate() {
        let path = sample.0.join("b").join(name);
        if i == 2 {
            assert_eq!(fs::read(path.join("内容.txt")).unwrap(), b"ok");
        } else {
            assert_eq!(fs::read_to_string(path).unwrap(), format!("ID{i}"));
        }
    }
    click(cx, "tab-select-2");
    select_terminal_file(cx, "terminal-file-1");
    select_terminal_file(cx, "terminal-file-4");
    open_terminal_file(cx, "terminal-file-3");
    let folder = wait_for_system_path(cx, Some(&opened));
    assert_eq!(folder, sample.0.join("a/中文 目录").canonicalize().unwrap());
    assert!(cx.debug_bounds("terminal-targets").is_none());
    assert!(cx.debug_bounds("terminal-viewport").is_some());
    assert!(view.read_with(cx, |app, _| app.active_tab().unwrap().files().is_none()));
    assert_eq!(fs::read(sample.0.join("a/typed")).unwrap(), b"");
    view.update(cx, |app, cx| {
        while !app.tabs().is_empty() {
            app.close_tab_async(0, cx)
        }
    });
    cx.run_until_parked();
}

#[cfg(unix)]
#[gpui::test]
fn terminal_file_panel_reflows_similar_long_names_for_copy_open_and_send(cx: &mut TestAppContext) {
    use gpui::Focusable;
    use rift_core::ShellSession;

    let sample = Sample::new();
    let names = [
        "示例项目文件归档测试-测试环境_id1001_样例数据_多版本汇总_20240101090001",
        "示例项目文件归档测试-测试环境_id1001_样例数据_多版本汇总_20240101090002",
    ];
    for (name, child) in names.iter().zip(["第一份.txt", "第二份.txt"]) {
        let dir = sample.0.join("a").join(name);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join(child), name).unwrap();
    }
    fs::write(sample.0.join("a/sub/已打开.txt"), b"ok").unwrap();
    let prefix = "drwx------@ 6 demo-user1  staff   192B Nov 27 14:58 ";
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1022.), px(780.)));
    view.update(cx, |app, cx| {
        app.open_local_files_tab(LocalFs::new(sample.0.join("b")));
        app.open_embedded_local_terminal("终端".into(), LocalTerminalConfig {
            shell: Some("/bin/sh".into()),
            working_dir: Some(sample.0.join("a")),
            args: vec!["-c".into(), format!(
                "read -r gate; stty raw -echo; printf '\\033[3J\\033[2J\\033[H❯ ll\\r\\n{prefix}sub\\r\\n{prefix}\\033[36m{}\\033[m\\r\\n{prefix}\\033[36m{}\\033[m\\r\\n❯ '; exec cat > typed",
                names[0], names[1]
            )],
            ..Default::default()
        });
        cx.notify();
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.focus(&view.read(cx).focus_handle(cx), cx));
    let snapshot = |cx: &mut VisualTestContext| {
        view.read_with(cx, |app, _| {
            let rift_app::TabKind::LocalTerminal { session, .. } = &app.active_tab().unwrap().kind
            else {
                unreachable!()
            };
            session.snapshot()
        })
    };
    view.read_with(cx, |app, _| {
        app.active_tab()
            .unwrap()
            .write_terminal_bytes(b"\r")
            .unwrap()
    });
    wait_for_sample_output(&view, cx, &sample, 0, "❯ ll");
    let wide = snapshot(cx);
    assert_eq!(
        wide.lines[2],
        format!("{prefix}{}", names[0]),
        "wide {} columns",
        wide.cols
    );

    open_terminal_file(cx, "terminal-file-1");
    let sub = wait_for_system_path(cx, None);
    assert_eq!(sub, sample.0.join("a/sub").canonicalize().unwrap());
    assert_eq!(
        snapshot(cx).cols,
        wide.cols,
        "system open must not change the layout"
    );
    click(cx, "toggle-files-panel");
    wait_for_control(&view, cx, "file-1-sub");
    let narrow = snapshot(cx);
    assert!(narrow.cols < wide.cols);
    assert_eq!(
        narrow.wrapped_rows[2..6],
        [true, false, true, false],
        "narrow {} columns, {:?}",
        narrow.cols,
        &narrow.lines[..7]
    );
    for (row, name) in [(2, names[0]), (4, names[1])] {
        assert_eq!(
            narrow.lines[row..row + 2].concat(),
            format!("{prefix}{name}")
        );
    }

    // The visible prefixes are identical. Both halves of each name must
    // address the correct entry even after opening the first directory.
    assert_eq!(narrow.lines[2], narrow.lines[4]);
    click(cx, "terminal-file-3");
    assert_eq!(
        cx.update(|_, app| app.read_from_clipboard().unwrap().text().unwrap()),
        names[0]
    );
    open_terminal_file(cx, "terminal-file-3");
    let first = wait_for_system_path(cx, Some(&sub));
    assert_eq!(
        first,
        sample.0.join("a").join(names[0]).canonicalize().unwrap()
    );
    open_terminal_file(cx, "terminal-file-4");
    let second = wait_for_system_path(cx, Some(&first));
    assert_eq!(
        second,
        sample.0.join("a").join(names[1]).canonicalize().unwrap()
    );
    assert_eq!(snapshot(cx).cols, narrow.cols);
    assert!(
        cx.debug_bounds("file-1-sub").is_some(),
        "manual panel must not navigate"
    );
    assert_eq!(fs::read(sample.0.join("a/typed")).unwrap(), b"");

    select_terminal_file(cx, "terminal-file-2");
    select_terminal_file(cx, "terminal-file-5");
    // A manual resize also needs to preserve the selected group when the
    // second entry moves onto a different physical row.
    click(cx, "toggle-files-panel");
    assert_eq!(snapshot(cx).cols, wide.cols);
    shift_drag(cx, "terminal-file-3", "show-transfers");
    assert!(cx.debug_bounds("send-filename-1").is_some());
    assert!(cx.debug_bounds("send-filename-2").is_none());
    click(cx, "file-action-confirm");
    for (name, child) in names.iter().zip(["第一份.txt", "第二份.txt"]) {
        assert_eq!(
            fs::read_to_string(sample.0.join("b").join(name).join(child)).unwrap(),
            *name
        );
    }
    click(cx, "tab-select-2");
    // A stale path must not open its almost-identical neighbor.
    let moved = sample.0.join("a").join(names[0]);
    fs::rename(&moved, sample.0.join("a/已移动")).unwrap();
    open_terminal_file(cx, "terminal-file-2");
    wait_for_control(&view, cx, "terminal-alert");
    assert_eq!(cx.opened_path(), Some(second));
    view.read_with(cx, |app, _| {
        let message = app.status_message();
        assert!(message.contains(names[0]), "{message}");
        assert!(!message.contains(names[1]), "{message}");
        assert!(message.contains("/a/"), "{message}");
    });
    assert_eq!(fs::read(sample.0.join("a/typed")).unwrap(), b"");
    view.update(cx, |app, cx| {
        while !app.tabs().is_empty() {
            app.close_tab_async(0, cx)
        }
    });
    cx.run_until_parked();
}

#[cfg(unix)]
#[gpui::test]
fn windows_and_mac_file_gestures_are_decided_when_pressed(cx: &mut TestAppContext) {
    use gpui::{OperatingSystem, PlatformInfo, PlatformTarget};

    let sample = Sample::new();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1250.), px(720.)));
    view.update(cx, |app, cx| {
        app.open_local_files_tab(LocalFs::new(sample.0.join("b")));
        app.open_embedded_local_terminal("文件操作".into(), LocalTerminalConfig {
            shell: Some("/bin/sh".into()),
            working_dir: Some(sample.0.join("a")),
            args: vec!["-c".into(), r#"stty raw -echo; printf '\033[2J\033[H$ ls\r\nnotes.txt   sub   z.bin\r\n$ '; exec cat > typed"#.into()],
            ..Default::default()
        });
        cx.notify();
    });
    wait_for_sample_output(&view, cx, &sample, 1, "notes.txt   sub   z.bin");
    for os in [OperatingSystem::Windows, OperatingSystem::Mac] {
        cx.set_platform_info(PlatformInfo {
            os,
            target: PlatformTarget::Native,
        });
        let mac = os == OperatingSystem::Mac;
        let multi = Modifiers {
            control: !mac,
            platform: mac,
            ..Modifiers::none()
        };
        let before = cx.opened_path();
        if mac {
            control_click(cx, "terminal-file-1");
            assert_eq!(cx.opened_path(), before);
        }
        // A Shift click by itself must not toggle a file.
        modified_click(cx, "terminal-file-1", shift());
        assert!(cx.debug_bounds("terminal-targets").is_none());

        // A wiggle or a modifier release cannot turn Ctrl/Cmd into a send.
        let from = cx.debug_bounds("terminal-file-1").unwrap().center();
        let to = from + point(px(16.), px(1.));
        cx.simulate_mouse_down(from, MouseButton::Left, multi);
        cx.simulate_mouse_move(to, MouseButton::Left, shift());
        cx.run_until_parked();
        assert!(!cx.update(|_, app| app.has_active_drag()));
        cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        modified_click(cx, "terminal-file-1-12", multi);
        modified_click(cx, "terminal-file-1-18", multi);
        modified_click(cx, "terminal-file-1-12", multi);
        assert_eq!(cx.opened_path(), before);
        // Users can add Shift before letting go of the multi-select key.
        drag_with_modifiers(
            cx,
            "terminal-file-1-18",
            "show-transfers",
            Modifiers {
                shift: true,
                ..multi
            },
        );
        assert!(cx.debug_bounds("send-filename-1").is_some(), "{os:?}");
        assert!(cx.debug_bounds("send-filename-2").is_none());
        click(cx, "file-action-cancel");
        click(cx, "tab-select-2");

        modified_click(cx, "terminal-file-1", multi);
        modified_click(cx, "terminal-file-1-18", multi);
        let (target, name) = if mac {
            ("terminal-file-1-12", "sub")
        } else {
            ("terminal-file-1", "notes.txt")
        };
        modified_click(cx, target, Modifiers { alt: true, ..multi });
        assert_eq!(
            wait_for_system_path(cx, before.as_ref()),
            sample.0.join("a").join(name).canonicalize().unwrap()
        );
        assert!(cx.debug_bounds("file-preview-title").is_none());
        assert!(cx.debug_bounds("send-from").is_none());
        assert!(cx.debug_bounds("terminal-targets").is_none());
    }
    assert_eq!(fs::read(sample.0.join("a/typed")).unwrap(), b"");
    view.update(cx, |app, cx| {
        while !app.tabs().is_empty() {
            app.close_tab_async(0, cx)
        }
    });
    cx.run_until_parked();
}

#[cfg(unix)]
#[gpui::test]
#[ignore = "requires a loopback native SSH fixture"]
fn local_editor_saves_return_to_the_origin_over_one_ssh_login(cx: &mut TestAppContext) {
    use gpui::Focusable;
    use rift_core::{ConnectionConfig, ConnectionProfile, SshAuth, SshConfig};
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;
    let svc = fixtures::start(false);
    let target = svc.base.join("a/src/hello 中文.txt");
    fs::set_permissions(&target, fs::Permissions::from_mode(0o750)).unwrap();
    let mut store = ProfileStore::new_in_memory();
    for (index, id) in ["origin", "other"].into_iter().enumerate() {
        store
            .add(ConnectionProfile::new(
                id,
                format!("编辑服务器 {index}"),
                ConnectionConfig::Ssh(SshConfig {
                    host: "127.0.0.1".into(),
                    port: svc.ports[index],
                    username: "fixture".into(),
                    auth: SshAuth::PrivateKey {
                        key_path: svc.base.join("identity"),
                        has_passphrase: false,
                    },
                    ..Default::default()
                }),
            ))
            .unwrap();
    }
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(store, cx));
    cx.simulate_resize(size(px(1240.), px(680.)));
    cx.update(|w, cx| w.focus(&view.read(cx).focus_handle(cx), cx));
    view.update(cx, |app, cx| {
        app.set_ssh_options(rift_desktop::SshOptions {
            isolated_hosts: Some(svc.base.join("pretrusted")),
        });
        app.open_saved_profile_async("origin", cx);
    });
    let tick = |cx: &mut VisualTestContext| {
        cx.executor().advance_clock(Duration::from_millis(400));
        cx.run_until_parked();
    };
    let online = |cx: &mut VisualTestContext| {
        let deadline = std::time::Instant::now() + Duration::from_secs(7);
        while !view.read_with(cx, |a, _| {
            a.active_tab().is_some_and(|t| t.ssh_session().is_some())
        }) {
            tick(cx);
            assert!(
                std::time::Instant::now() < deadline,
                "SSH session did not start"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    online(cx);
    view.read_with(cx, |app, _| {
        app.active_tab()
            .unwrap()
            .write_terminal_bytes(b"ll\r")
            .unwrap()
    });
    wait_for_control(&view, cx, "terminal-file-2");
    open_terminal_file(cx, "terminal-file-2");
    click(cx, "file-action-confirm");
    let path = wait_for_system_path(cx, None);
    assert_eq!(fs::read(&path).unwrap(), b"direct file\n");
    assert!(cx.debug_bounds("edits-watching").is_some());
    // A second open through the mounted SFTP pane must use the same draft.
    click(cx, "toggle-files-panel");
    wait_for_control(&view, cx, "file-1-src");
    view.update(cx, |app, cx| {
        app.navigate_active_dir_async("/src".into(), cx)
    });
    wait_for_control(&view, cx, "file-1-hello 中文.txt");
    click(cx, "file-1-hello 中文.txt");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(cx.opened_path(), Some(path.clone()));
    assert!(cx.debug_bounds("file-preview-content").is_none());
    cx.simulate_keystrokes("space");
    wait_for_control(&view, cx, "file-preview-content");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    let row = cx.debug_bounds("file-1-hello 中文.txt").unwrap().center();
    cx.simulate_mouse_down(row, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(row, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    click(cx, "file-edit-remote");
    assert_eq!(cx.opened_path(), Some(path.clone()));
    click(cx, "remote-edits");
    assert!(cx.debug_bounds("edit-watching-1").is_some());
    assert!(cx.debug_bounds("remote-edit-2").is_none());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    click(cx, "show-connections");

    // Rapid writes and an editor's write-then-rename sequence, with the
    // originating terminal in the background.
    fs::write(&path, b"not yet").unwrap();
    tick(cx);
    assert_eq!(fs::read(&target).unwrap(), b"direct file\n");
    let replacement = path.with_extension("tmp");
    fs::write(&replacement, b"final version\n").unwrap();
    fs::rename(&replacement, &path).unwrap();
    tick(cx);
    assert_eq!(fs::read(&target).unwrap(), b"direct file\n");
    tick(cx);
    wait_for_control(&view, cx, "edits-synced");
    assert_eq!(fs::read(&target).unwrap(), b"final version\n");
    assert_eq!(
        fs::metadata(&target).unwrap().permissions().mode() & 0o777,
        0o750
    );
    assert_eq!(
        fs::read_to_string(svc.base.join("a.logins")).unwrap(),
        "login\n"
    );
    assert!(!svc.base.join("a/src/hello 中文.tmp").exists());
    // The pane metadata has also been refreshed.
    click(cx, "tab-select-1");
    view.read_with(cx, |app, _| {
        let pane = &app.tabs()[0].files().unwrap().panes[1];
        assert_eq!(
            pane.entries
                .iter()
                .find(|e| e.name == "hello 中文.txt")
                .unwrap()
                .size,
            14
        );
    });
    fs::write(&target, b"remote version\n").unwrap();
    fs::write(&path, b"local version\n").unwrap();
    tick(cx);
    tick(cx);
    wait_for_control(&view, cx, "edits-conflict");
    assert_eq!(fs::read(&target).unwrap(), b"remote version\n");
    assert_eq!(fs::read(&path).unwrap(), b"local version\n");
    click(cx, "remote-edits");
    click(cx, "edit-overwrite-1");
    click(cx, "edit-cancel-1");
    assert_eq!(fs::read(&target).unwrap(), b"remote version\n");
    click(cx, "edit-overwrite-1");
    click(cx, "edit-confirm-1");
    tick(cx);
    wait_for_control(&view, cx, "edit-synced-1");
    assert_eq!(fs::read(&target).unwrap(), b"local version\n");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    click(cx, "tab-close-1");
    tick(cx);
    wait_for_control(&view, cx, "edits-offline");
    fs::write(&path, b"saved offline").unwrap();
    tick(cx);
    tick(cx);
    assert_eq!(fs::read(&target).unwrap(), b"local version\n");
    // Opening the same path on another host must neither rebind nor
    // overwrite the offline draft, even if the user requests a retry.
    view.update(cx, |app, cx| app.open_saved_profile_async("other", cx));
    online(cx);
    click(cx, "remote-edits");
    click(cx, "edit-retry-1");
    tick(cx);
    tick(cx);
    assert!(cx.debug_bounds("edit-offline-1").is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    click(cx, "toggle-files-panel");
    wait_for_control(&view, cx, "file-1-src");
    view.update(cx, |app, cx| {
        app.navigate_active_dir_async("/src".into(), cx)
    });
    wait_for_control(&view, cx, "file-1-hello 中文.txt");
    let position = cx.debug_bounds("file-1-hello 中文.txt").unwrap().center();
    cx.simulate_click(position, Modifiers::none());
    cx.simulate_event(gpui::MouseDownEvent {
        position,
        click_count: 2,
        button: MouseButton::Left,
        modifiers: Modifiers::none(),
        first_mouse: false,
    });
    cx.simulate_event(gpui::MouseUpEvent {
        position,
        click_count: 2,
        button: MouseButton::Left,
        modifiers: Modifiers::none(),
    });
    let other = wait_for_system_path(cx, Some(&path));
    assert_eq!(other.file_name(), path.file_name());
    assert_eq!(fs::read(&other).unwrap(), b"direct file\n");
    fs::write(&other, b"second server").unwrap();
    tick(cx);
    tick(cx);
    click(cx, "remote-edits");
    wait_for_control(&view, cx, "edit-synced-2");
    assert!(cx.debug_bounds("edit-offline-1").is_some());
    assert_eq!(fs::read(&target).unwrap(), b"local version\n");
    assert_eq!(fs::read(&path).unwrap(), b"saved offline");
    let other_target = svc.base.join("b/src/hello 中文.txt");
    assert_eq!(fs::read(&other_target).unwrap(), b"second server");
    click(cx, "edit-stop-2");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("remote-edit-list").is_none());
    fs::remove_file(&other).unwrap();
    fs::remove_dir(other.parent().unwrap()).unwrap();
    view.update(cx, |app, cx| app.close_tab_async(0, cx));
    tick(cx);

    view.update(cx, |app, cx| app.open_saved_profile_async("origin", cx));
    online(cx);
    click(cx, "remote-edits");
    click(cx, "edit-retry-1");
    tick(cx);
    tick(cx);
    wait_for_control(&view, cx, "edit-synced-1");
    assert_eq!(fs::read(&target).unwrap(), b"saved offline");
    assert_eq!(
        fs::read_to_string(svc.base.join("a.logins")).unwrap(),
        "login\nlogin\n"
    );
    assert_eq!(fs::read(&other_target).unwrap(), b"second server");
    click(cx, "edit-stop-1");
    assert!(cx.debug_bounds("remote-edits").is_none());
    fs::write(&path, b"after stop").unwrap();
    tick(cx);
    tick(cx);
    assert_eq!(fs::read(&target).unwrap(), b"saved offline");
    assert!(
        !fs::read_dir(target.parent().unwrap())
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with(".rift-edit-"))
    );
    fs::remove_file(&path).unwrap();
    fs::remove_dir(path.parent().unwrap()).unwrap();
    view.update(cx, |app, cx| app.close_tab_async(0, cx));
    cx.run_until_parked();
}

fn move_column(cx: &mut VisualTestContext, handle: &'static str, dx: f32) {
    let start = cx.debug_bounds(handle).unwrap().center();
    let goal = start + point(px(dx), px(45.));
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    cx.simulate_mouse_move(goal, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    let edge = cx.debug_bounds(handle).unwrap().center();
    assert!(
        (edge.x - goal.x).abs() < px(1.1),
        "{handle}: {start:?} -> {edge:?}, expected {goal:?}"
    );
    cx.simulate_mouse_up(goal, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(cx.debug_bounds(handle).unwrap().center(), edge);
}

#[gpui::test]
fn file_columns_drag_independently_without_sorting_or_moving_the_pane(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1200.), px(650.)));
    view.update(cx, |app, cx| {
        sample.open(app);
        cx.notify();
    });
    cx.run_until_parked();
    click(cx, "file-1-folder");
    let seam = "files-resize-1-Modified";
    let initial = cx.debug_bounds("files-sort-1-Name").unwrap();
    let left = cx.debug_bounds("files-sort-0-Name").unwrap();
    let divider = cx.debug_bounds("files-divider").unwrap();
    let first = cx.debug_bounds(seam).unwrap();
    assert!(first.size.width >= px(8.));
    assert!((first.center().x - initial.right()).abs() < px(1.1));

    move_column(cx, seam, 45.);
    let wider = cx.debug_bounds("files-sort-1-Name").unwrap();
    assert_eq!(wider.size.width, initial.size.width + px(45.));
    assert_eq!(
        cx.debug_bounds("file-name-cell-1-folder").unwrap().right(),
        wider.right()
    );
    move_column(cx, "files-resize-1-Size", 12.);
    move_column(cx, "files-resize-1-Kind", -28.);
    assert_eq!(cx.debug_bounds("files-sort-0-Name").unwrap(), left);
    assert_eq!(cx.debug_bounds("files-divider").unwrap(), divider);
    assert_eq!(cx.debug_bounds("files-sort-1-Name").unwrap(), wider);
    view.read_with(cx, |app, _| {
        let p = &app.active_tab().unwrap().files().unwrap().panes[1];
        assert_eq!(p.sort, SortBy::Name);
        assert!(!p.descending);
        assert_eq!(p.selected_count(), 1);
        assert_eq!(
            app.settings().settings().file_columns[0],
            Default::default()
        );
        assert_ne!(
            app.settings().settings().file_columns[1],
            Default::default()
        );
    });
    click(cx, "files-sort-1-Modified");
    view.read_with(cx, |app, _| {
        assert_eq!(
            app.active_tab().unwrap().files().unwrap().panes[1].sort,
            SortBy::Modified
        )
    });
    cx.simulate_resize(size(px(630.), px(450.)));
    cx.run_until_parked();
    assert!(cx.debug_bounds(seam).is_none());
    let size_seam = "files-resize-1-Size";
    assert!(cx.debug_bounds(size_seam).is_some());
    cx.simulate_resize(size(px(1200.), px(650.)));
    cx.run_until_parked();
    assert_eq!(cx.debug_bounds("files-sort-1-Name").unwrap(), wider);
    let position = cx.debug_bounds(seam).unwrap().center();
    cx.simulate_event(gpui::MouseDownEvent {
        position,
        click_count: 2,
        button: MouseButton::Left,
        modifiers: Modifiers::none(),
        first_mouse: false,
    });
    cx.simulate_event(gpui::MouseUpEvent {
        position,
        click_count: 2,
        button: MouseButton::Left,
        modifiers: Modifiers::none(),
    });
    cx.run_until_parked();
    assert_eq!(cx.debug_bounds("files-sort-1-Name").unwrap(), initial);
    view.read_with(cx, |app, _| {
        assert_eq!(
            app.settings().settings().file_columns[1],
            Default::default()
        )
    });
}

#[gpui::test]
fn compact_terminal_column_drag_and_escape_do_not_resize_the_terminal(cx: &mut TestAppContext) {
    let fixture = Sample::new();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1140.), px(670.)));
    cx.update(|win, cx| {
        use gpui::Focusable;
        win.focus(&view.read(cx).focus_handle(cx), cx)
    });
    view.update(cx, |app, cx| {
        app.open_embedded_local_terminal(
            "测试".into(),
            LocalTerminalConfig {
                shell: Some("/bin/sh".into()),
                working_dir: Some(fixture.0.join("a")),
                ..Default::default()
            },
        );
        app.toggle_files_panel(cx);
    });
    cx.run_until_parked();
    let handle = "files-resize-1-Size";
    let terminal = cx.debug_bounds("terminal-viewport").unwrap();
    assert!(cx.debug_bounds("files-resize-1-Modified").is_none());
    move_column(cx, handle, -46.);
    let start = cx.debug_bounds(handle).unwrap().center();
    let target = start + point(px(32.), px(1.));
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(target, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert_ne!(cx.debug_bounds(handle).unwrap().center(), start);
    cx.simulate_keystrokes("escape");
    cx.simulate_mouse_up(target, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(cx.debug_bounds(handle).unwrap().center(), start);
    assert_eq!(cx.debug_bounds("terminal-viewport").unwrap(), terminal);
    click(cx, "toggle-files-panel");
    click(cx, "toggle-files-panel");
    assert_eq!(cx.debug_bounds(handle).unwrap().center(), start);
    view.read_with(cx, |app, _| {
        assert_eq!(
            app.settings().settings().terminal_file_columns.size,
            Some(126)
        );
        assert_eq!(
            app.settings().settings().file_columns[1],
            Default::default()
        );
    });
}

#[cfg(target_os = "macos")]
#[gpui::test]
#[ignore = "opt in with RIFT_TEST_TRASH to move and restore a disposable local file"]
fn native_trash_moves_only_the_selected_fixture_without_a_dialog(cx: &mut TestAppContext) {
    use gpui::Focusable;
    use std::os::unix::fs::MetadataExt;

    if std::env::var_os("RIFT_TEST_TRASH").is_none() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let name = format!(
        "rift-trash-{} 测试.txt",
        root.path().file_name().unwrap().to_string_lossy()
    );
    let path = root.path().join(&name);
    let other = root.path().join("keep.txt");
    let destination = PathBuf::from(std::env::var_os("HOME").unwrap())
        .join(".Trash")
        .join(&name);
    assert_eq!(
        fs::symlink_metadata(&destination).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
    fs::write(&path, "only a generated test file").unwrap();
    fs::write(&other, "untouched").unwrap();
    let original = fs::metadata(&path).unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1210.), px(620.)));
    cx.update(|window, cx| window.focus(&view.read(cx).focus_handle(cx), cx));
    view.update(cx, |app, cx| {
        app.open_local_files_tab(LocalFs::new(root.path()));
        app.active_tab_mut()
            .unwrap()
            .files_mut()
            .unwrap()
            .current_mut()
            .select_only(path.to_string_lossy().into_owned());
        app.set_focused_target(rift_app::FocusedTarget::None);
        cx.notify();
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-backspace");
    cx.run_until_parked();
    let moved = fs::symlink_metadata(&destination).unwrap();
    assert_eq!((original.dev(), original.ino()), (moved.dev(), moved.ino()));
    assert!(!path.exists());
    fs::rename(&destination, &path).unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "only a generated test file"
    );
    assert_eq!(fs::read_to_string(&other).unwrap(), "untouched");
    assert!(cx.debug_bounds("file-action-confirm").is_none());
    assert!(cx.debug_bounds("pane-error-0").is_none());
    view.read_with(cx, |app, _| {
        let pane = app.active_tab().unwrap().files().unwrap().current();
        assert_eq!(pane.entries.len(), 1);
        assert_eq!(pane.entries[0].name, "keep.txt");
    });
}

#[gpui::test]
fn path_editor_is_inline_and_bound_to_only_one_pane(cx: &mut TestAppContext) {
    use gpui::Focusable;
    let fixture = Sample::new();
    let dir = fixture.0.join("b/中文 目录");
    fs::create_dir(&dir).unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1200.), px(720.)));
    cx.update(|win, cx| win.focus(&view.read(cx).focus_handle(cx), cx));
    view.update(cx, |app, cx| {
        fixture.open(app);
        cx.notify()
    });
    cx.run_until_parked();
    let address = cx.debug_bounds("files-path-1").unwrap();
    let rows = cx.debug_bounds("files-drop-1").unwrap();
    cx.simulate_click(
        point(address.right() - px(3.), address.center().y),
        Modifiers::none(),
    );
    cx.run_until_parked();
    let input = cx.debug_bounds("files-path-input").unwrap();
    assert!((input.center().y - address.center().y).abs() < px(2.));
    assert!(cx.debug_bounds("file-overlay-card").is_none());
    assert_eq!(cx.debug_bounds("files-drop-1").unwrap(), rows);
    cx.simulate_input("中文 目录");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("files-path-input").is_none());
    let paths = |cx: &mut VisualTestContext| {
        view.read_with(cx, |app, _| {
            let browser = app.active_tab().unwrap().files().unwrap();
            (
                browser.panes[0].current_path.clone(),
                browser.panes[1].current_path.clone(),
            )
        })
    };
    let expected = (
        fixture.0.join("a").display().to_string(),
        dir.display().to_string(),
    );
    assert_eq!(paths(cx), expected);
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-l"
    } else {
        "ctrl-l"
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("files-address-1").is_some());
    cx.simulate_input("unchanged");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(paths(cx), expected);
    click(cx, "files-actions-1");
    click(cx, "file-go-path");
    cx.simulate_input("discard");
    click(cx, "file-0-z.bin");
    assert_eq!(paths(cx), expected);
    assert!(cx.debug_bounds("files-path-input").is_none());
    cx.simulate_click(
        point(address.right() - px(3.), address.center().y),
        Modifiers::none(),
    );
    cx.run_until_parked();
    cx.simulate_input(&fixture.0.join("b").display().to_string());
    click(cx, "files-path-go");
    assert_eq!(paths(cx).1, fixture.0.join("b").display().to_string());
}

#[gpui::test]
fn marquee_sweeps_rows_and_whitespace_without_losing_transfer_drag(cx: &mut TestAppContext) {
    let sample = Sample::new();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1240.), px(660.)));
    cx.update(|w, cx| {
        use gpui::Focusable;
        w.focus(&view.read(cx).focus_handle(cx), cx)
    });
    view.update(cx, |app, cx| {
        sample.open(app);
        cx.notify();
    });
    cx.run_until_parked();
    let names = |cx: &mut VisualTestContext| {
        view.read_with(cx, |app, _| {
            app.active_tab().unwrap().files().unwrap().panes[0]
                .selected_entries()
                .iter()
                .map(|e| e.name.clone())
                .collect::<Vec<_>>()
        })
    };
    let a = cx.debug_bounds("file-0-.hidden").unwrap().center();
    let b = cx.debug_bounds("file-0-notes.txt").unwrap().center();
    let c = cx.debug_bounds("file-0-z.bin").unwrap().center();
    let blank = point(c.x + px(94.), c.y + px(126.));
    cx.simulate_mouse_down(a, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(c, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(names(cx), [".hidden", "notes.txt", "z.bin"]);
    assert!(cx.debug_bounds("files-marquee-0").is_some());
    assert!(cx.debug_bounds("glass-tools").is_none());
    assert!(cx.debug_bounds("files-selection-0").is_none());
    cx.simulate_mouse_move(b, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(b, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(names(cx), [".hidden", "notes.txt"]);
    assert!(cx.debug_bounds("files-marquee-0").is_none());
    assert!(cx.debug_bounds("glass-tools").is_some());
    assert!(cx.debug_bounds("files-selection-0").is_some());
    cx.simulate_mouse_down(blank, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(b, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(b, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(names(cx), ["notes.txt", "z.bin"]);
    cx.simulate_mouse_down(a, MouseButton::Left, additive());
    cx.simulate_mouse_move(b, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(names(cx), [".hidden", "z.bin"]);
    cx.simulate_keystrokes("escape");
    cx.simulate_mouse_up(b, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(names(cx), ["notes.txt", "z.bin"]);
    drag(cx, "file-0-notes.txt", "files-drop-1");
    assert!(sample.0.join("b/z.bin").exists() && sample.0.join("b/notes.txt").exists());
    assert!(!sample.0.join("b/.hidden").exists());
}

#[gpui::test]
fn marquee_at_the_edge_autoscrolls_and_excludes_parent_and_filtered_rows(cx: &mut TestAppContext) {
    let sample = Sample::new();
    for n in 0..100 {
        fs::write(sample.0.join(format!("a/item-{n:03}")), b"").unwrap();
    }
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1050.), px(486.)));
    view.update(cx, |app, cx| {
        sample.open(app);
        app.active_tab_mut().unwrap().files_mut().unwrap().panes[0].filter = "item-".into();
        cx.notify()
    });
    cx.run_until_parked();
    let from = cx.debug_bounds("files-parent-0").unwrap().center();
    let body = cx.debug_bounds("files-drop-0").unwrap();
    let end = point(from.x + px(68.), body.bottom() - px(1.));
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    let count = |cx: &mut VisualTestContext| {
        view.read_with(cx, |a, _| {
            let files = a.active_tab().unwrap().files().unwrap();
            assert!(
                files.panes[0]
                    .selected_entries()
                    .iter()
                    .all(|e| e.name.starts_with("item-"))
            );
            files.panes[0].selected_count()
        })
    };
    let initial = count(cx);
    assert!(initial >= 4);
    for _ in 0..20 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(33));
        cx.run_until_parked();
    }
    cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert!(count(cx) > initial + 6);
    let after = count(cx);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(count(cx), after);

    // The pointer can stay stationary during a trackpad gesture. Reversing
    // the wheel must shrink the same range, not begin another one.
    let start = point(from.x, body.bottom() - px(60.));
    let cursor = body.center();
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(cursor, MouseButton::Left, Modifiers::none());
    let base = count(cx);
    for (steps, expected) in [(6., 6), (-3., 3)] {
        cx.simulate_event(gpui::ScrollEvent {
            position: cursor,
            delta: gpui::ScrollDelta::Lines(point(0., steps)),
            ..Default::default()
        });
        cx.run_until_parked();
        assert_eq!(count(cx), base + expected);
    }
    cx.simulate_mouse_up(cursor, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    assert_eq!(count(cx), base + 3);
}

#[cfg(unix)]
#[gpui::test]
#[ignore = "requires loopback SSH server"]
fn closing_ssh_chosen_from_picker_returns_to_original_shell_over_pinned_transfer(
    cx: &mut TestAppContext,
) {
    use rift_core::{ConnectionConfig, ConnectionProfile, SshAuth, SshConfig};
    let svc = fixtures::start(false);
    let mut store = ProfileStore::new_in_memory();
    store
        .add(ConnectionProfile::new(
            "loopback",
            "测试会话",
            ConnectionConfig::Ssh(SshConfig {
                host: "127.0.0.1".into(),
                username: "fixture".into(),
                port: svc.ports[0],
                auth: SshAuth::PrivateKey {
                    key_path: svc.base.join("identity"),
                    has_passphrase: false,
                },
                ..Default::default()
            }),
        ))
        .unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(store, cx));
    cx.simulate_resize(size(px(1260.), px(780.)));
    view.update(cx, |app, cx| {
        app.set_ssh_options(rift_desktop::SshOptions {
            isolated_hosts: Some(svc.base.join("pretrusted")),
        });
        app.open_embedded_local_terminal(
            "Zsh".into(),
            LocalTerminalConfig {
                shell: Some(
                    if cfg!(target_os = "macos") {
                        "/bin/zsh"
                    } else {
                        "/bin/sh"
                    }
                    .into(),
                ),
                args: if cfg!(target_os = "macos") {
                    vec!["-f".into()]
                } else {
                    vec![]
                },
                ..Default::default()
            },
        );
        cx.notify();
    });
    cx.run_until_parked();
    click(cx, "show-transfers");
    click(cx, "tab-select-1");
    click(cx, "btn-new-session");
    click(cx, "session-profile-loopback");
    click(cx, "toggle-files-panel");
    wait_for_control(&view, cx, "file-1-src");
    click(cx, "tab-close-4");
    view.read_with(cx, |app, _| {
        assert_eq!(app.active_tab().unwrap().id, 1);
        assert_eq!(
            app.focused_target(),
            rift_app::FocusedTarget::TerminalViewport
        );
        assert_eq!(app.tabs().len(), 2);
    });
    assert!(cx.debug_bounds("terminal-viewport").is_some());
    view.update(cx, |app, cx| {
        while !app.tabs().is_empty() {
            app.close_tab_async(0, cx);
        }
    });
    cx.run_until_parked();
}
