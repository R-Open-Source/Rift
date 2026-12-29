use gpui::{Modifiers, TestAppContext, VisualTestContext, px, size};
use rift_app::{FocusedTarget, ProtocolFilter, RiftApp, TabKind};
use rift_core::{
    ConnectionConfig, ConnectionProfile, LocalTerminalConfig, ProfileStore, ProtocolKind, SshConfig,
};
use rift_protocols::LocalFs;

fn click(cx: &mut VisualTestContext, id: &'static str) {
    let bounds = cx
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("missing control {id}"));
    assert!(
        bounds.size.width > px(0.) && bounds.size.height > px(0.),
        "collapsed {id}"
    );
    cx.simulate_click(bounds.center(), Modifiers::none());
    cx.run_until_parked();
}

fn terminal_context(cx: &mut VisualTestContext) {
    assert!(cx.debug_bounds("workspace-tools").is_none());
    assert!(cx.debug_bounds("toggle-command").is_none());
    let b = cx.debug_bounds("terminal-viewport").unwrap();
    let at = gpui::point(b.right() - px(3.), b.bottom() - px(5.));
    cx.simulate_mouse_down(
        at,
        gpui::MouseButton::Right,
        Modifiers {
            shift: true,
            ..Modifiers::none()
        },
    );
    cx.simulate_mouse_up(
        at,
        gpui::MouseButton::Right,
        Modifiers {
            shift: true,
            ..Modifiers::none()
        },
    );
    cx.run_until_parked();
}

fn shortcut(cx: &mut VisualTestContext, key: &str) {
    let modifier = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl-shift"
    };
    cx.simulate_keystrokes(&format!("{modifier}-{key}"));
    cx.run_until_parked();
}

fn shell() -> LocalTerminalConfig {
    LocalTerminalConfig {
        shell: Some(if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }.into()),
        ..Default::default()
    }
}

#[gpui::test]
fn connection_menu_preserves_the_profile_until_delete_is_confirmed(cx: &mut TestAppContext) {
    let mut store = ProfileStore::with_starter_profiles();
    store
        .add(ConnectionProfile::new(
            "demo",
            "测试主机",
            ConnectionConfig::Ssh(SshConfig {
                host: "host.example.com".into(),
                username: "example".into(),
                ..Default::default()
            }),
        ))
        .unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(store, cx));
    cx.simulate_resize(size(px(900.), px(620.)));
    cx.run_until_parked();
    click(cx, "filter-menu");
    click(cx, "filter-ssh");
    assert_eq!(
        view.read_with(cx, |app, _| app.filter()),
        ProtocolFilter::Only(ProtocolKind::Ssh)
    );
    assert!(cx.debug_bounds("open-local-default").is_none());
    click(cx, "profile-more-demo");
    click(cx, "details-demo");
    let dialog = cx.debug_bounds("profile-details").unwrap();
    assert!(dialog.contains(&cx.debug_bounds("details-value-0-0").unwrap().center()));
    assert!(cx.debug_bounds("details-value-0-2").is_some());
    assert!(cx.debug_bounds("details-value-1-0").is_none());
    click(cx, "details-close");
    assert!(cx.debug_bounds("profile-details").is_none());
    click(cx, "profile-more-demo");
    click(cx, "edit-demo");
    assert!(view.read_with(cx, |app, _| app.is_editing_profile()));
    click(cx, "modal-cancel");
    click(cx, "profile-more-demo");
    click(cx, "del-demo");
    click(cx, "cancel-profile-delete");
    assert!(view.read_with(cx, |app, _| app.store().get("demo").is_some()));
    click(cx, "profile-more-demo");
    click(cx, "del-demo");
    click(cx, "confirm-profile-delete");
    assert!(view.read_with(cx, |app, _| app.store().get("demo").is_none()));
}

#[gpui::test]
fn workspace_shortcuts_and_popovers_keep_input_in_the_intended_session(cx: &mut TestAppContext) {
    let mut store = ProfileStore::new_in_memory();
    store
        .add(ConnectionProfile::new(
            "one",
            "交互终端",
            ConnectionConfig::LocalTerminal(shell()),
        ))
        .unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(store, cx));
    cx.simulate_resize(size(px(1110.), px(670.)));
    cx.run_until_parked();
    click(cx, "open-one");
    let initial = cx.debug_bounds("terminal-viewport").unwrap();
    assert!(cx.debug_bounds("term-command-input").is_none());
    shortcut(cx, "b");
    let with_sidebar = cx.debug_bounds("terminal-viewport").unwrap();
    assert!(initial.size.width > with_sidebar.size.width + px(160.));
    assert_eq!(initial.left(), px(0.));
    shortcut(cx, "l");
    assert!(cx.debug_bounds("term-command-input").is_some());
    cx.simulate_keystrokes("p w d");
    shortcut(cx, "k");
    assert!(cx.debug_bounds("session-search").is_some());
    cx.simulate_keystrokes("e s c escape escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("session-search").is_none());
    view.read_with(cx, |app, _| {
        assert_eq!(app.focused_target(), FocusedTarget::TerminalCommand);
        let TabKind::LocalTerminal { command_input, .. } = &app.active_tab().unwrap().kind else {
            panic!()
        };
        assert_eq!(command_input, "pwd");
    });
    click(cx, "close-command");
    terminal_context(cx);
    click(cx, "term-clear");
    assert_eq!(
        view.read_with(cx, |app, _| app.focused_target()),
        FocusedTarget::TerminalViewport
    );
    assert_eq!(
        cx.debug_bounds("terminal-viewport").unwrap().size,
        with_sidebar.size
    );
    shortcut(cx, "n");
    assert!(view.read_with(cx, |app, _| app.is_new_profile_modal_open()));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |app, _| app.focused_target()),
        FocusedTarget::TerminalViewport
    );
    shortcut(cx, "w");
    assert!(view.read_with(cx, |app, _| app.tabs().is_empty()));
    assert!(cx.debug_bounds("connection-search").is_some());
}

fn right_click_tab(cx: &mut VisualTestContext, id: &'static str) {
    let at = cx.debug_bounds(id).expect(id).center();
    cx.simulate_mouse_down(at, gpui::MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(at, gpui::MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    for id in ["tab-menu-duplicate", "tab-menu-rename", "tab-menu-close"] {
        assert!(cx.debug_bounds(id).is_some(), "missing {id}");
    }
}

#[gpui::test]
fn tab_menu_targets_the_clicked_session_in_both_layouts(cx: &mut TestAppContext) {
    use gpui::Focusable;
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(library_store(), cx));
    cx.simulate_resize(size(px(1280.), px(720.)));
    cx.update(|w, cx| w.focus(&view.read(cx).focus_handle(cx), cx));
    cx.run_until_parked();
    click(cx, "open-project");
    view.update(cx, |app, cx| {
        app.open_embedded_local_terminal("另一个终端".into(), shell());
        cx.notify();
    });
    cx.run_until_parked();
    let active = |cx: &mut VisualTestContext| view.read_with(cx, |a, _| a.active_tab().unwrap().id);
    right_click_tab(cx, "tab-select-1");
    assert_eq!(active(cx), 2);
    assert!(
        cx.debug_bounds("workspace-popup").unwrap().top()
            >= cx.debug_bounds("tab-select-1").unwrap().bottom()
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("workspace-popup").is_none());
    assert_eq!(active(cx), 2);
    right_click_tab(cx, "tab-select-1");
    click(cx, "tab-menu-rename");
    assert_eq!(active(cx), 1);
    assert!(cx.debug_bounds("tab-name-input").is_some());
    cx.simulate_input("仅标签改名");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    view.read_with(cx, |app, _| {
        assert_eq!(app.active_tab().unwrap().display_title(), "仅标签改名");
        assert_ne!(app.store().get("project").unwrap().name, "仅标签改名");
    });
    click(cx, "tab-select-2");
    right_click_tab(cx, "tab-select-1");
    click(cx, "tab-menu-duplicate");
    assert_eq!(active(cx), 3);
    view.read_with(cx, |app, _| {
        assert_eq!(
            app.tabs().iter().map(|t| t.id).collect::<Vec<_>>(),
            [1, 3, 2]
        );
        let original = &app.tabs()[0];
        let copy = &app.tabs()[1];
        assert_eq!(copy.display_title(), original.display_title());
        assert_eq!(copy.source_profile, original.source_profile);
        let pid = |tab: &rift_app::WorkspaceTab| {
            let TabKind::LocalTerminal { session, .. } = &tab.kind else {
                unreachable!()
            };
            session.process_id().unwrap()
        };
        assert_ne!(pid(original), pid(copy));
        assert_eq!(app.focused_target(), FocusedTarget::TerminalViewport);
    });
    shortcut(cx, "b");
    assert!(cx.debug_bounds("session-list").is_some());
    right_click_tab(cx, "tab-select-2");
    click(cx, "tab-menu-close");
    assert_eq!(active(cx), 3);
    assert!(cx.debug_bounds("tab-select-2").is_none());
    right_click_tab(cx, "tab-select-3");
    click(cx, "tab-menu-close");
    assert_eq!(active(cx), 1);
    assert_eq!(view.read_with(cx, |a, _| a.tabs().len()), 1);
}

#[gpui::test]
fn tab_titles_use_spare_space_and_the_close_button_precedes_the_icon(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1280.), px(720.)));
    view.update(cx, |app, cx| {
        app.open_embedded_local_terminal(
            "deploy-admin@build-production.example.internal:2222".into(),
            shell(),
        );
        cx.notify();
    });
    cx.run_until_parked();
    let width = |cx: &mut VisualTestContext| {
        let tab = cx.debug_bounds("tab-select-1").unwrap();
        let label = cx
            .debug_bounds("tab-label-deploy-admin@build-production.example.internal:2222")
            .unwrap();
        let close = cx.debug_bounds("tab-close-1").unwrap();
        let icon = cx.debug_bounds("tab-icon-1").unwrap();
        assert!(
            close.left() >= tab.left()
                && close.right() <= icon.left()
                && icon.right() <= label.left()
        );
        assert!(tab.right() <= cx.debug_bounds("btn-new-session").unwrap().left());
        tab.size.width
    };
    let wide = width(cx);
    assert!(wide > px(203.), "title still capped at {wide:?}");
    cx.simulate_resize(size(px(500.), px(440.)));
    cx.run_until_parked();
    assert!(width(cx) < wide);
    cx.simulate_resize(size(px(1280.), px(720.)));
    cx.run_until_parked();
    assert_eq!(width(cx), wide);
}

#[gpui::test]
fn active_tab_stays_reachable_after_overflow_resize_and_close(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(720.), px(470.)));
    view.update(cx, |app, cx| {
        for _ in 0..10 {
            app.open_embedded_local_terminal("本机".into(), shell());
        }
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("connection-search").is_none());
    assert!(cx.debug_bounds("sidebar").is_none());
    assert!(cx.debug_bounds("session-list").is_none());
    let strip = cx.debug_bounds("workspace-tabs").unwrap();
    let last = cx.debug_bounds("tab-close-10").unwrap();
    assert!(
        last.left() >= strip.left() && last.right() <= strip.right(),
        "active tab close button clipped: {last:?} in {strip:?}"
    );
    click(cx, "tab-close-10");
    assert_eq!(view.read_with(cx, |app, _| app.tabs().len()), 9);
    cx.simulate_resize(size(px(980.), px(590.)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("workspace-tabs").is_some());
    assert!(cx.debug_bounds("session-list").is_none());
    assert!(cx.debug_bounds("toggle-sidebar").is_none());
    cx.update(|w, cx| {
        use gpui::Focusable;
        w.focus(&view.read(cx).focus_handle(cx), cx)
    });
    shortcut(cx, "b");
    assert!(cx.debug_bounds("workspace-tabs").is_none());
    let list = cx.debug_bounds("session-list").unwrap();
    let last = cx.debug_bounds("tab-close-9").unwrap();
    assert!(
        last.top() >= list.top() && last.bottom() <= list.bottom(),
        "{last:?} outside {list:?}"
    );
    click(cx, "show-connections");
    assert!(cx.debug_bounds("connection-search").is_some());
    assert!(cx.debug_bounds("session-list").is_some());
    assert!(cx.debug_bounds("files-divider").is_none());
    click(cx, "show-sessions");
    view.update(cx, |app, cx| {
        app.select_tab(0);
        cx.notify();
    });
    cx.run_until_parked();
    let strip = cx.debug_bounds("session-list").unwrap();
    let first = cx.debug_bounds("tab-select-1").unwrap();
    assert!(first.top() >= strip.top() && first.bottom() <= strip.bottom());
    assert!(first.left() >= strip.left() && first.right() <= strip.right());
    click(cx, "tab-close-2");
    assert_eq!(view.read_with(cx, |app, _| app.active_tab().unwrap().id), 1);
}

#[gpui::test]
fn small_window_does_not_hide_ssh_fields_behind_save_controls(cx: &mut TestAppContext) {
    let (view, cx) =
        cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::with_starter_profiles(), cx));
    cx.simulate_resize(size(px(650.), px(440.)));
    cx.run_until_parked();
    click(cx, "btn-new-profile");
    let modal = cx.debug_bounds("new-profile-modal-card").unwrap();
    let save = cx.debug_bounds("modal-save").unwrap();
    assert!(modal.top() >= px(0.) && modal.bottom() <= px(440.));
    for id in [
        "modal-profile-name",
        "modal-profile-group",
        "modal-host",
        "modal-port",
        "modal-username",
        "modal-key-path",
        "modal-jump-host",
    ] {
        let field = cx.debug_bounds(id).unwrap();
        assert!(
            field.left() >= modal.left()
                && field.right() <= modal.right()
                && field.top() > modal.top()
                && field.bottom() < save.top(),
            "field {id} is obscured at {field:?}, footer starts at {:?}",
            save.top()
        );
    }
    click(cx, "modal-jump-host");
    assert_eq!(
        view.read_with(cx, |app, _| app.focused_target()),
        FocusedTarget::ProfileJumpHost
    );
    for expected in [FocusedTarget::ProfileName, FocusedTarget::ProfileGroup] {
        cx.simulate_keystrokes("tab");
        cx.run_until_parked();
        assert_eq!(view.read_with(cx, |app, _| app.focused_target()), expected);
    }
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |app, _| app.focused_target()),
        FocusedTarget::ProfileTags
    );
    assert!(cx.debug_bounds("modal-profile-tags").unwrap().bottom() < save.top());
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |app, _| app.focused_target()),
        FocusedTarget::ProfileHost
    );
    assert!(cx.debug_bounds("modal-host").unwrap().top() > modal.top());
    click(cx, "modal-save");
    assert!(view.read_with(cx, |app, _| app.is_new_profile_modal_open()));
    assert!(cx.debug_bounds("modal-save").unwrap().bottom() < px(440.));
    click(cx, "modal-cancel");
}

#[gpui::test]
fn session_search_replaces_quick_connect_and_opens_valid_addresses_in_place(
    cx: &mut TestAppContext,
) {
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(920.), px(580.)));
    view.update(cx, |app, cx| {
        app.open_terminals_manager_tab();
        cx.notify();
    });
    cx.run_until_parked();
    use gpui::Focusable;
    cx.update(|w, cx| w.focus(&view.read(cx).focus_handle(cx), cx));
    assert!(cx.debug_bounds("quick-connect").is_none());
    shortcut(cx, "k");
    cx.simulate_input("ssh://@");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("session-error").is_some());
    assert!(cx.debug_bounds("workspace-overlay").is_none());
    assert!(cx.debug_bounds("session-search").is_some());
    assert_eq!(view.read_with(cx, |app, _| app.tabs().len()), 2);
    shortcut(cx, "k");
    cx.simulate_input("local://");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("session-search").is_none());
    assert!(cx.debug_bounds("terminal-viewport").is_some());
    assert_eq!(
        view.read_with(cx, |app, _| app.focused_target()),
        FocusedTarget::TerminalViewport
    );
}

/// Check the composited fill at an empty point, not just the colour of the last quad:
/// an opaque ancestor behind a translucent child would still mask the native blur.
fn background_alpha(cx: &mut VisualTestContext, x: f32, y: f32) -> f32 {
    cx.update(|window, app| {
        let _ = window.draw(app);
        let at = gpui::point(px(x), px(y)).scale(window.scale_factor());
        window
            .painted_quads()
            .iter()
            .filter(|quad| quad.bounds.contains(&at) && quad.content_mask.bounds.contains(&at))
            .filter_map(|quad| quad.background.as_solid())
            .fold(0., |alpha, color| color.a + alpha * (1. - color.a))
    })
}

#[gpui::test]
fn cursor_choice_persists_and_leaves_active_session_in_place(cx: &mut TestAppContext) {
    use rift_core::{SettingsStore, TerminalCursorStyle};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.toml");
    let settings = SettingsStore::load_or_default(&path).unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| {
        RiftApp::with_dependencies(
            ProfileStore::new_in_memory(),
            settings,
            std::sync::Arc::new(rift_desktop::SystemTerminalLauncher),
            cx,
        )
    });
    cx.simulate_resize(size(px(880.), px(700.)));
    view.update(cx, |app, cx| {
        app.open_embedded_local_terminal("cursor".into(), shell());
        app.open_terminals_manager_tab();
        cx.notify();
    });
    cx.run_until_parked();
    let preview = cx.debug_bounds("font-preview").unwrap();
    for (button, expected) in [
        ("cursor-bar", TerminalCursorStyle::Bar),
        ("cursor-block", TerminalCursorStyle::Block),
    ] {
        click(cx, button);
        assert_eq!(cx.debug_bounds("font-preview"), Some(preview));
        assert_eq!(
            SettingsStore::load_from_path(&path)
                .unwrap()
                .settings()
                .terminal_cursor_style,
            expected
        );
        click(cx, "tab-select-1");
        assert!(cx.debug_bounds("terminal-viewport").is_some());
        view.read_with(cx, |app, _| {
            assert_eq!(app.tabs().len(), 2);
            assert_eq!(app.settings().settings().terminal_cursor_style, expected);
        });
        click(cx, "btn-terminals");
    }
}

#[gpui::test]
fn session_navigation_is_independent_of_material_and_update_settings(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1080.), px(700.)));
    view.update(cx, |app, cx| {
        app.open_embedded_local_terminal("material-test".into(), shell());
        app.open_terminals_manager_tab();
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("workspace-tools").is_none());
    assert!(cx.debug_bounds("toggle-sidebar").is_none());
    let top = cx.debug_bounds("navigation-top").unwrap();
    let side = cx.debug_bounds("navigation-side").unwrap();
    assert!(top.right() <= side.left());
    click(cx, "navigation-side");
    click(cx, "navigation-side");
    assert!(!view.read_with(cx, |app, _| app.sidebar_collapsed()));
    click(cx, "navigation-top");
    assert!(view.read_with(cx, |app, _| app.sidebar_collapsed()));
    click(cx, "navigation-side");
    assert!(view.read_with(cx, |app, _| app.settings().settings().terminal_animations));
    for id in ["material-solid", "material-chrome", "material-full"] {
        assert!(cx.debug_bounds(id).is_none());
    }
    assert!(cx.debug_bounds("update-stable").is_some());
    assert!(cx.debug_bounds("update-preview").is_some());
}

#[gpui::test]
fn previously_saved_window_materials_still_apply_without_a_settings_row(cx: &mut TestAppContext) {
    use rift_core::{SettingsStore, WindowMaterial};
    for (material, sidebar_translucent, terminal_translucent) in [
        (WindowMaterial::Solid, false, false),
        (WindowMaterial::FrostedChrome, true, false),
        (WindowMaterial::FrostedWindow, true, true),
    ] {
        let mut settings = SettingsStore::new_in_memory();
        settings.settings_mut().window_material = material;
        settings.settings_mut().sidebar_collapsed = false;
        let (view, cx) = cx.add_window_view(|_, cx| {
            RiftApp::with_dependencies(
                ProfileStore::new_in_memory(),
                settings,
                std::sync::Arc::new(rift_desktop::SystemTerminalLauncher),
                cx,
            )
        });
        cx.simulate_resize(size(px(1080.), px(700.)));
        view.update(cx, |app, cx| {
            app.open_embedded_local_terminal("material-test".into(), shell());
            cx.notify();
        });
        cx.run_until_parked();
        let sidebar = background_alpha(cx, 100., 350.);
        let terminal = background_alpha(cx, 710., 425.);
        assert!(
            sidebar > 0.5 && terminal > 0.5,
            "missing backdrop on {material:?}"
        );
        assert_eq!(
            sidebar < 0.99,
            sidebar_translucent,
            "{material:?}, sidebar alpha {sidebar}"
        );
        assert_eq!(
            terminal < 0.99,
            terminal_translucent,
            "{material:?}, terminal alpha {terminal}"
        );
    }
}

#[gpui::test]
fn sidebar_and_titlebar_never_duplicate_current_terminal(cx: &mut TestAppContext) {
    let mut store = ProfileStore::with_starter_profiles();
    store
        .upsert(ConnectionProfile::new(
            "local-default",
            "本地终端",
            ConnectionConfig::LocalTerminal(shell()),
        ))
        .unwrap();
    let (_view, cx) = cx.add_window_view(|_, cx| RiftApp::new(store, cx));
    cx.simulate_resize(size(px(1260.), px(780.)));
    cx.run_until_parked();
    click(cx, "btn-new-profile");
    assert!(cx.debug_bounds("modal-proto-ssh").is_some());
    assert!(cx.debug_bounds("modal-proto-sftp").is_none());
    click(cx, "modal-cancel");
    click(cx, "open-local-default");
    assert!(cx.debug_bounds("open-local-default").is_none());
    assert!(cx.debug_bounds("workspace-tabs").is_some());
    assert!(cx.debug_bounds("sidebar").is_none());
    assert!(cx.debug_bounds("tab-select-1").is_some());
    click(cx, "show-connections");
    assert!(cx.debug_bounds("open-local-default").is_some());
    assert!(cx.debug_bounds("tab-select-1").is_some());
    assert!(cx.debug_bounds("terminal-viewport").is_none());
    click(cx, "tab-select-1");
    shortcut(cx, "b");
    assert!(cx.debug_bounds("workspace-tabs").is_none());
    assert!(cx.debug_bounds("session-list").is_some());
    assert!(cx.debug_bounds("open-local-default").is_none());
}

#[gpui::test]
fn forward_form_persists_and_validates_without_connecting(cx: &mut TestAppContext) {
    let mut store = ProfileStore::new_in_memory();
    store
        .add(ConnectionProfile::new(
            "demo",
            "开发主机",
            ConnectionConfig::Ssh(SshConfig {
                host: "dev.example.com".into(),
                username: "ops".into(),
                ..Default::default()
            }),
        ))
        .unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(store, cx));
    cx.simulate_resize(size(px(1150.), px(720.)));
    cx.run_until_parked();
    click(cx, "btn-port-forwards");
    click(cx, "create-dynamic");
    assert!(cx.debug_bounds("forward-target-port").is_none());
    assert!(cx.debug_bounds("forward-save-start").is_none());
    click(cx, "forward-save");
    assert!(view.read_with(cx, |app, _| {
        app.settings().settings().port_forwards.is_empty()
    }));
    click(cx, "forward-name");
    cx.simulate_input("开发代理");
    click(cx, "forward-bind-port");
    cx.simulate_input("1080");
    click(cx, "forward-save");
    assert!(cx.debug_bounds("forward-rule-1").is_some());
    view.read_with(cx, |app, _| {
        let rule = &app.settings().settings().port_forwards[0];
        assert_eq!(rule.name, "开发代理");
        assert_eq!(rule.specification().unwrap(), "127.0.0.1:1080");
        assert_eq!(app.tabs().len(), 1);
        assert!(!app.forwarding_active(1));
    });
    click(cx, "forward-edit-1");
    click(cx, "forward-kind-remote");
    click(cx, "forward-target-port");
    cx.simulate_input("8080");
    click(cx, "forward-save");
    view.read_with(cx, |app, _| {
        let rule = &app.settings().settings().port_forwards[0];
        assert_eq!(rule.kind, rift_core::ForwardKind::Remote);
        assert_eq!(
            rule.specification().unwrap(),
            "127.0.0.1:1080:127.0.0.1:8080"
        );
    });
    cx.simulate_resize(size(px(500.), px(360.)));
    cx.run_until_parked();
    let b = cx.debug_bounds("forward-toggle-1").unwrap();
    assert!(b.right() <= px(500.) && b.bottom() <= px(360.), "{b:?}");
    click(cx, "forward-delete-1");
    click(cx, "forward-keep-1");
    assert!(cx.debug_bounds("forward-rule-1").is_some());
    click(cx, "forward-delete-1");
    click(cx, "forward-delete-confirm-1");
    assert!(view.read_with(cx, |app, _| {
        app.settings().settings().port_forwards.is_empty()
    }));
    click(cx, "forward-new");
    let save = cx.debug_bounds("forward-save").unwrap();
    assert!(save.bottom() <= px(360.) && save.right() <= px(500.));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("forward-form").is_none());
}

#[gpui::test]
fn numeric_s3_profiles_show_the_effective_mode_and_retry_uses_edits(cx: &mut TestAppContext) {
    let mut store = ProfileStore::new_in_memory();
    let mut profile =
        rift_core::parse_quick_uri("s3://test-bucket?endpoint=http://127.0.0.1:9000").unwrap();
    profile.id = "stored-s3".into();
    store.add(profile).unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(store, cx));
    cx.simulate_resize(size(px(1060.), px(720.)));
    view.update(cx, |app, cx| app.open_saved_profile_async("missing-id", cx));
    cx.run_until_parked();
    assert!(view.read_with(cx, |app, _| app.tabs().is_empty()));
    view.update(cx, |app, cx| app.open_saved_profile_async("stored-s3", cx));
    cx.run_until_parked();
    click(cx, "file-action-cancel");
    click(cx, "remote-edit");
    assert!(cx.debug_bounds("modal-s3-auto-style").is_some());
    assert!(cx.debug_bounds("modal-s3-path-style").is_none());
    view.update(cx, |app, cx| {
        app.draft_mut().s3_endpoint = "https://store.example.net".into();
        cx.notify();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("modal-s3-auto-style").is_none());
    click(cx, "modal-s3-path-style");
    click(cx, "modal-save");
    view.read_with(cx, |app, _| {
        let TabKind::RemoteProfile { profile, .. } = &app.active_tab().unwrap().kind else {
            panic!()
        };
        let ConnectionConfig::S3(s3) = &profile.config else {
            panic!()
        };
        assert_eq!(s3.endpoint.as_deref(), Some("https://store.example.net"));
        assert!(s3.uses_path_style() && s3.use_tls);
        assert_eq!(app.store().get("stored-s3"), Some(profile));
    });
}

#[gpui::test]
fn file_and_terminal_tabs_share_canvas_and_manual_sidebar_mode(cx: &mut TestAppContext) {
    let empty = tempfile::tempdir().unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1180.), px(680.)));
    view.update(cx, |app, cx| {
        app.open_embedded_local_terminal("终端".into(), shell());
        app.open_local_files_tab(LocalFs::new(empty.path()));
        cx.notify();
    });
    cx.run_until_parked();
    let color = |cx: &mut VisualTestContext| {
        cx.update(|window, app| {
            let _ = window.draw(app);
            let at = gpui::point(px(370.), px(465.)).scale(window.scale_factor());
            window
                .painted_quads()
                .iter()
                .rev()
                .filter(|quad| quad.bounds.contains(&at) && quad.content_mask.bounds.contains(&at))
                .find_map(|quad| quad.background.as_solid())
                .expect("missing workspace canvas")
        })
    };
    for collapsed in [true, false] {
        if !collapsed {
            assert!(cx.debug_bounds("toggle-sidebar").is_none());
            cx.update(|w, cx| {
                use gpui::Focusable;
                w.focus(&view.read(cx).focus_handle(cx), cx)
            });
            shortcut(cx, "b");
        }
        for _ in 0..2 {
            let before = cx.debug_bounds("sidebar");
            assert_eq!(before.is_none(), collapsed);
            let files = color(cx);
            click(cx, "tab-select-1");
            assert_eq!(cx.debug_bounds("sidebar"), before);
            assert_eq!(color(cx), files);
            cx.simulate_resize(size(px(530.), px(375.)));
            cx.run_until_parked();
            click(cx, "show-transfers");
            assert_eq!(cx.debug_bounds("workspace-tabs").is_some(), collapsed);
            assert_eq!(
                view.read_with(cx, |app, _| app.settings().settings().sidebar_collapsed),
                collapsed
            );
            cx.simulate_resize(size(px(1180.), px(680.)));
            cx.run_until_parked();
            assert_eq!(cx.debug_bounds("sidebar"), before);
            click(cx, "btn-theme");
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(240));
            cx.run_until_parked();
            assert_ne!(color(cx), files);
        }
    }
}

fn library_store() -> ProfileStore {
    let mut store = ProfileStore::new_in_memory();
    for (id, name, group) in [
        ("project", "项目终端", "研发"),
        ("other", "构建任务", "研发"),
        ("local", "其他项目", "日常"),
    ] {
        let mut p = ConnectionProfile::new(id, name, ConnectionConfig::LocalTerminal(shell()));
        p.group = Some(group.into());
        p.tags.push(format!("label-{id}"));
        store.add(p).unwrap();
    }
    store
}

#[gpui::test]
fn full_library_keeps_sessions_keyboard_focus_and_sidebar_preference(cx: &mut TestAppContext) {
    use rift_core::ShellSession;
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(library_store(), cx));
    cx.simulate_resize(size(px(1240.), px(720.)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("sidebar").is_none());
    let lib = cx.debug_bounds("connection-library").unwrap();
    let rail = cx.debug_bounds("library-sidebar").unwrap();
    assert_eq!(rail.left(), px(0.));
    assert_eq!(lib.left(), rail.right());
    assert_eq!(lib.right(), px(1240.));
    assert!(cx.debug_bounds("open-project").unwrap().left() > lib.left());
    click(cx, "open-project");
    let id = view.read_with(cx, |app, _| app.active_tab().unwrap().id);
    let old_terminal = cx.debug_bounds("terminal-viewport").unwrap();
    shortcut(cx, "p");
    assert!(cx.debug_bounds("connection-library").is_some());
    assert!(cx.debug_bounds("session-context").is_none());
    assert!(cx.debug_bounds("terminal-viewport").is_none());
    assert!(cx.debug_bounds("tab-select-1").is_some());
    assert!(cx.debug_bounds("workspace-tools").is_none());
    assert!(cx.debug_bounds("sidebar").is_none());
    cx.simulate_input("label-project");
    cx.run_until_parked();
    assert!(cx.debug_bounds("open-project").is_some());
    assert!(cx.debug_bounds("open-other").is_none());
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(cx.debug_bounds("terminal-viewport").unwrap(), old_terminal);
    view.read_with(cx, |app, _| {
        assert_eq!(app.tabs().len(), 1);
        let tab = app.active_tab().unwrap();
        assert_eq!(tab.id, id);
        assert_eq!(app.focused_target(), FocusedTarget::TerminalViewport);
        let TabKind::LocalTerminal { session, .. } = &tab.kind else {
            unreachable!()
        };
        assert!(session.is_alive());
        assert!(
            !session
                .snapshot()
                .lines
                .iter()
                .any(|l| l.contains("label-project"))
        );
    });
    click(cx, "show-connections");
    click(cx, "clear-search");
    click(cx, "profile-more-project");
    click(cx, "another-project");
    assert_eq!(view.read_with(cx, |app, _| app.tabs().len()), 2);
    shortcut(cx, "p");
    shortcut(cx, "b");
    assert!(cx.debug_bounds("connection-library").is_some());
    assert!(cx.debug_bounds("session-list").is_some());
    assert!(cx.debug_bounds("workspace-tabs").is_none());
    assert!(cx.debug_bounds("connection-search").is_some());
    assert!(view.read_with(cx, |app, _| !app.sidebar_collapsed()));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(view.read_with(cx, |app, _| app.active_tab().unwrap().id), 2);
    click(cx, "show-connections");
    assert!(cx.debug_bounds("workspace-overlay").is_none());
    click(cx, "tab-select-1");
    assert_eq!(
        view.read_with(cx, |app, _| app.active_tab().unwrap().id),
        id
    );
    assert!(view.read_with(cx, |app, _| !app.sidebar_collapsed()));
    view.update(cx, |app, cx| {
        while !app.tabs().is_empty() {
            app.close_tab_async(0, cx)
        }
    });
    cx.run_until_parked();
}

#[gpui::test]
fn library_pinning_groups_modes_and_filtering_keep_one_entry_per_profile(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(library_store(), cx));
    cx.simulate_resize(size(px(1230.), px(790.)));
    cx.run_until_parked();
    click(cx, "profile-more-project");
    click(cx, "pin-project");
    assert!(cx.debug_bounds("library-pin-project").is_some());
    assert!(view.read_with(cx, |app, _| {
        app.settings()
            .settings()
            .pinned_profiles
            .contains("project")
    }));
    let project = cx.debug_bounds("open-project").unwrap();
    let local = cx.debug_bounds("open-local").unwrap();
    assert!(project.left() < local.left());
    click(cx, "group-card-name-研发");
    assert!(cx.debug_bounds("open-project").is_some());
    assert!(cx.debug_bounds("open-other").is_some());
    assert!(cx.debug_bounds("open-local").is_none());
    click(cx, "group-card-name-研发");
    assert!(cx.debug_bounds("open-local").is_some());
    click(cx, "connection-search");
    cx.simulate_input("研发");
    cx.run_until_parked();
    assert!(cx.debug_bounds("open-project").is_some());
    assert!(cx.debug_bounds("open-other").is_some());
    assert!(cx.debug_bounds("open-local").is_none());
    click(cx, "clear-search");
    click(cx, "profile-more-project");
    click(cx, "pin-project");
    assert!(cx.debug_bounds("library-pin-project").is_none());
    let tile = cx.debug_bounds("open-project").unwrap();
    click(cx, "library-list");
    let row = cx.debug_bounds("open-project").unwrap();
    assert!(row.size.width > tile.size.width * 2. && row.size.height < tile.size.height);
    assert!(view.read_with(cx, |app, _| app.settings().settings().connection_list_view));
    click(cx, "filter-menu");
    click(cx, "filter-s3");
    assert!(cx.debug_bounds("library-empty-action").is_some());
    click(cx, "library-empty-action");
    assert!(cx.debug_bounds("open-project").is_some());
    assert_eq!(
        view.read_with(cx, |app, _| app.filter()),
        ProtocolFilter::All
    );
    click(cx, "library-grid");
    assert_eq!(cx.debug_bounds("open-project").unwrap().size, tile.size);
    click(cx, "profile-more-project");
    click(cx, "pin-project");
    click(cx, "profile-more-project");
    click(cx, "del-project");
    click(cx, "confirm-profile-delete");
    assert!(view.read_with(cx, |app, _| {
        app.settings().settings().pinned_profiles.is_empty()
    }));
}

#[gpui::test]
fn library_navigation_handles_narrow_windows_search_and_background_close(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(library_store(), cx));
    cx.simulate_resize(size(px(650.), px(440.)));
    cx.run_until_parked();
    let right = cx.debug_bounds("connection-library").unwrap().right();
    for id in [
        "filter-menu",
        "library-list",
        "connection-search",
        "btn-new-profile",
        "open-local",
    ] {
        let rect = cx
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("missing {id}"));
        assert!(
            rect.right() <= right && rect.size.width > px(8.),
            "{id}: {rect:?}"
        );
    }
    click(cx, "connection-search");
    cx.simulate_input("label-");
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |app, _| app.active_tab().unwrap().title.clone()),
        "构建任务"
    );
    shortcut(cx, "p");
    click(cx, "tab-close-1");
    assert!(cx.debug_bounds("connection-library").is_some());
    assert_eq!(view.read_with(cx, |app, _| app.tabs().len()), 0);
    assert!(cx.debug_bounds("library-back").is_none());
    shortcut(cx, "k");
    assert!(cx.debug_bounds("session-search").is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(
        view.read_with(cx, |app, _| app.focused_target()),
        FocusedTarget::ConnectionSearch
    );
}

#[gpui::test]
fn titlebar_reclaims_the_rail_and_keeps_tools_available_in_a_small_window(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(500.), px(360.)));
    cx.run_until_parked();
    for id in [
        "sidebar",
        "btn-local-files",
        "btn-plugins",
        "toggle-sidebar",
        "workspace-tools",
    ] {
        assert!(
            cx.debug_bounds(id).is_none(),
            "unexpected permanent control {id}"
        );
    }
    let mut bottom = px(46.);
    for id in ["btn-port-forwards", "btn-theme", "btn-terminals"] {
        let button = cx.debug_bounds(id).unwrap();
        assert_eq!(button.right(), px(500. - 14.));
        assert!(button.top() > bottom);
        assert_eq!(button.size.height, button.size.width);
        bottom = button.bottom();
    }
    assert!(cx.debug_bounds("term-clear").is_none());
    click(cx, "btn-terminals");
    assert!(view.read_with(cx, |app, _| matches!(
        app.active_tab().map(|t| &t.kind),
        Some(TabKind::TerminalsManager)
    )));
    click(cx, "tab-close-1");
    click(cx, "show-connections");
    shortcut(cx, ",");
    assert!(view.read_with(cx, |app, _| matches!(
        app.active_tab().map(|t| &t.kind),
        Some(TabKind::TerminalsManager)
    )));
    click(cx, "tab-close-2");
    view.update(cx, |app, cx| {
        for _ in 0..3 {
            app.open_embedded_local_terminal(
                "测试一个会话标题很长且包含编号的终端-20261218".into(),
                shell(),
            );
        }
        cx.notify();
    });
    cx.run_until_parked();
    let bar = cx.debug_bounds("workspace-titlebar").unwrap();
    let viewport = cx.debug_bounds("terminal-viewport").unwrap();
    assert_eq!(viewport.left(), px(0.));
    assert_eq!(viewport.right(), px(500.));
    assert_eq!(viewport.top(), bar.bottom());
    let strip = cx.debug_bounds("workspace-tabs").unwrap();
    let close = cx.debug_bounds("tab-close-5").unwrap();
    assert!(
        strip.left() <= close.left() && close.right() <= strip.right(),
        "{close:?} in {strip:?}"
    );
    for id in [
        "show-connections",
        "btn-new-session",
        "show-transfers",
        "toggle-files-panel",
    ] {
        let button = cx.debug_bounds(id).unwrap();
        assert!(button.left() >= bar.left() && button.right() <= bar.right());
        assert!(button.bottom() <= bar.bottom() && button.top() >= bar.top());
    }
    terminal_context(cx);
    for id in ["term-clear", "term-restart", "term-copy-output"] {
        let bounds = cx.debug_bounds(id).unwrap();
        assert!(
            bounds.left() >= px(0.) && bounds.right() <= px(500.) && bounds.bottom() <= px(360.),
            "{id} at {bounds:?}"
        );
    }
    assert!(cx.debug_bounds("btn-plugins").is_none());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    let n = view.read_with(cx, |app, _| app.tabs().len());
    click(cx, "show-connections");
    click(cx, "library-credentials");
    assert!(cx.debug_bounds("keychain-page").is_some());
    assert!(view.read_with(cx, |app, _| app.active_tab().is_none()
        && app.tabs().len() == n));
    assert!(cx.debug_bounds("workspace-overlay").is_none());
    view.update(cx, |app, cx| {
        while !app.tabs().is_empty() {
            app.close_tab_async(0, cx)
        }
    });
    cx.run_until_parked();
}

fn double_click_tab(cx: &mut VisualTestContext, selector: &'static str) {
    use gpui::{MouseButton, MouseDownEvent, MouseUpEvent};
    let position = cx.debug_bounds(selector).unwrap().center();
    cx.simulate_click(position, Modifiers::none());
    cx.run_until_parked();
    cx.simulate_event(MouseDownEvent {
        position,
        click_count: 2,
        button: MouseButton::Left,
        modifiers: Modifiers::none(),
        first_mouse: false,
    });
    cx.simulate_event(MouseUpEvent {
        position,
        click_count: 2,
        button: MouseButton::Left,
        modifiers: Modifiers::none(),
    });
    cx.run_until_parked();
}

#[gpui::test]
fn new_session_search_quick_filter_rename_and_reuse(cx: &mut TestAppContext) {
    use gpui::Focusable;
    let mut store = ProfileStore::new_in_memory();
    for (id, title) in [("local-default", "本地终端"), ("release", "发布环境")] {
        let mut profile =
            ConnectionProfile::new(id, title, ConnectionConfig::LocalTerminal(shell()));
        profile.group = Some(
            if id == "release" {
                "版本管理"
            } else {
                "个人"
            }
            .into(),
        );
        store.add(profile).unwrap();
    }
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(store, cx));
    cx.simulate_resize(size(px(1100.), px(720.)));
    cx.update(|w, cx| w.focus(&view.read(cx).focus_handle(cx), cx));
    cx.run_until_parked();
    click(cx, "btn-new-session");
    shortcut(cx, "t");
    assert!(cx.debug_bounds("session-search").is_some());
    assert!(cx.debug_bounds("session-search-shortcut").is_some());
    assert!(cx.debug_bounds("terminal-viewport").is_none());
    view.read_with(cx, |app, _| {
        assert_eq!(app.tabs().len(), 1);
        assert!(matches!(
            app.active_tab().unwrap().kind,
            TabKind::NewSession { .. }
        ));
        assert_eq!(app.focused_target(), FocusedTarget::SessionSearch);
        assert!(app.settings().settings().recent_profiles.is_empty());
    });
    cx.simulate_input("版本管理");
    cx.run_until_parked();
    assert!(cx.debug_bounds("session-profile-release").is_some());
    assert!(cx.debug_bounds("session-profile-local-default").is_none());
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("session-picker").is_none());
    assert!(cx.debug_bounds("terminal-viewport").is_some());
    view.read_with(cx, |app, _| {
        assert_eq!(app.tabs().len(), 1);
        assert_eq!(app.active_tab().unwrap().display_title(), "发布环境");
        assert_eq!(app.settings().settings().recent_profiles, ["release"]);
    });
    double_click_tab(cx, "tab-select-2");
    assert!(cx.debug_bounds("tab-name-input").is_some());
    cx.simulate_input("发版 shell");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("tab-name-input").is_none());
    view.read_with(cx, |app, _| {
        assert_eq!(app.active_tab().unwrap().display_title(), "发版 shell");
        assert_eq!(app.store().get("release").unwrap().name, "发布环境");
        assert_eq!(app.focused_target(), FocusedTarget::TerminalViewport);
    });
    double_click_tab(cx, "tab-select-2");
    cx.simulate_input("取消这次改名");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    shortcut(cx, "t");
    assert!(
        cx.debug_bounds("session-profile-release").unwrap().top()
            < cx.debug_bounds("session-profile-local-default")
                .unwrap()
                .top()
    );
    cx.simulate_input("发版");
    cx.run_until_parked();
    assert!(cx.debug_bounds("session-tab-2").is_some());
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    view.read_with(cx, |app, _| {
        assert_eq!(app.active_tab().unwrap().id, 2);
        assert_eq!(app.tabs().len(), 1);
        assert_eq!(app.active_tab().unwrap().display_title(), "发版 shell");
    });
    shortcut(cx, "b");
    click(cx, "btn-new-session");
    cx.simulate_resize(size(px(500.), px(365.)));
    cx.run_until_parked();
    let check_search = |cx: &mut VisualTestContext| {
        let sidebar = cx.debug_bounds("sidebar").unwrap();
        let input = cx.debug_bounds("session-search").unwrap();
        assert!(cx.debug_bounds("session-search-shortcut").is_none());
        assert!(
            input.left() > sidebar.right()
                && input.right() <= px(500.)
                && input.size.width > px(100.),
            "search {input:?} next to sidebar {sidebar:?}"
        );
    };
    check_search(cx);
    cx.simulate_input("个人");
    cx.run_until_parked();
    check_search(cx);
    click(cx, "session-clear");
    click(cx, "session-profile-local-default");
    view.read_with(cx, |app, _| {
        assert_eq!(app.tabs().len(), 2);
        assert!(
            app.active_tab()
                .unwrap()
                .display_title()
                .starts_with("本机 · ")
        );
        assert_eq!(
            app.settings().settings().recent_profiles,
            ["local-default", "release"]
        );
    });
    view.update(cx, |app, cx| {
        while !app.tabs().is_empty() {
            app.close_tab_async(0, cx)
        }
    });
    cx.run_until_parked();
}

#[gpui::test]
fn new_session_can_exit_to_the_library_or_the_last_used_tab(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(880.), px(590.)));
    cx.run_until_parked();
    click(cx, "btn-new-session");
    assert!(cx.debug_bounds("session-local").is_some());
    cx.simulate_input("没有的连接");
    cx.run_until_parked();
    assert!(cx.debug_bounds("session-empty").is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("session-local").is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("connection-search").is_some());
    assert!(view.read_with(cx, |app, _| app.tabs().is_empty()));
    view.update(cx, |app, cx| {
        app.open_local_files_tab(LocalFs::new(env!("CARGO_MANIFEST_DIR")));
        cx.notify();
    });
    cx.run_until_parked();
    click(cx, "btn-new-session");
    shortcut(cx, "k");
    assert!(cx.debug_bounds("quick-uri-input").is_none());
    click(cx, "session-add");
    click(cx, "modal-cancel");
    assert_eq!(
        view.read_with(cx, |app, _| app.focused_target()),
        FocusedTarget::SessionSearch
    );
    shortcut(cx, "w");
    assert!(cx.debug_bounds("files-pane-0").is_some());
    assert_eq!(view.read_with(cx, |app, _| app.tabs().len()), 1);
}

#[gpui::test]
fn fuzzy_picker_and_library_prioritize_destinations_before_group_matches(cx: &mut TestAppContext) {
    use gpui::{Focusable, MouseButton};
    let mut store = ProfileStore::new_in_memory();
    for (id, name, uri) in [
        ("storage", "Artifacts", "s3://example-bucket"),
        ("other", "dev@198.51.100.10", "ssh://dev@198.51.100.10"),
        ("three", "nova3@192.0.2.103", "ssh://nova3@192.0.2.103"),
        ("exact", "nova@192.0.2.103", "ssh://nova@192.0.2.103"),
    ] {
        let mut p = rift_core::parse_quick_uri(uri).unwrap();
        p.name = name.into();
        p.id = id.into();
        p.group = Some("NovaLab".into());
        p.tags = vec!["开发环境".into()];
        store.add(p).unwrap();
    }
    let (view, cx) = cx.add_window_view(|window, cx| {
        let app = RiftApp::new(store, cx);
        window.focus(&app.focus_handle(cx), cx);
        app
    });
    cx.simulate_resize(size(px(1210.), px(760.)));
    cx.run_until_parked();
    click(cx, "library-list");
    click(cx, "connection-search");
    cx.simulate_input("nova");
    cx.run_until_parked();
    let top = |cx: &mut VisualTestContext, id: &'static str| cx.debug_bounds(id).unwrap().top();
    assert!(top(cx, "open-exact") < top(cx, "open-three"));
    assert!(top(cx, "open-three") < top(cx, "open-storage"));
    click(cx, "btn-new-session");
    cx.simulate_input("NOVA");
    cx.run_until_parked();
    assert!(top(cx, "session-profile-exact") < top(cx, "session-profile-three"));
    assert!(top(cx, "session-profile-three") < top(cx, "session-profile-storage"));
    shortcut(cx, "k");
    // Right-clicking a selected query must replace it, not move the caret.
    cx.update(|_, cx| {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("nva3 02103 开环".into()))
    });
    let input = cx.debug_bounds("session-search").unwrap().center();
    cx.simulate_mouse_down(input, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(input, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    click(cx, "input-paste");
    let at = cx.debug_bounds("session-profile-three").unwrap().center();
    assert!(cx.debug_bounds("session-profile-exact").is_none());
    assert!(cx.debug_bounds("session-profile-storage").is_none());
    cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    click(cx, "duplicate-three");
    view.update(cx, |app, _| {
        assert!(app.is_new_profile_modal_open() && !app.is_editing_profile());
        assert_eq!(app.draft_mut().host, "192.0.2.103");
        assert_eq!(app.tabs().len(), 1);
    });
    click(cx, "modal-cancel");
    assert!(cx.debug_bounds("session-profile-three").is_some());
    shortcut(cx, "k");
    // .10 is a prefix of .103 but it is a different complete IP address.
    cx.simulate_input("nova@192.0.2.10");
    cx.run_until_parked();
    assert!(cx.debug_bounds("session-quick").is_some());
    assert!(cx.debug_bounds("session-profile-exact").is_none());
}

#[gpui::test]
fn new_session_keyboard_reveals_long_lists_and_resets_after_search(cx: &mut TestAppContext) {
    let mut store = ProfileStore::with_starter_profiles();
    for i in 0..65 {
        store
            .add(ConnectionProfile::new(
                format!("host-{i}"),
                format!("开发服务器 {i:02}"),
                ConnectionConfig::Ssh(SshConfig {
                    host: format!("node-{i}.example.com"),
                    username: "test".into(),
                    ..Default::default()
                }),
            ))
            .unwrap();
    }
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(store, cx));
    cx.simulate_resize(size(px(540.), px(365.)));
    cx.run_until_parked();
    click(cx, "btn-new-session");
    cx.simulate_input("node-");
    cx.run_until_parked();
    for _ in 0..25 {
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
    }
    let row = cx.debug_bounds("session-profile-host-25").unwrap();
    let list = cx.debug_bounds("session-results").unwrap();
    assert!(
        row.top() >= list.top()
            && row.bottom() <= list.bottom() + px(1.)
            && row.bottom() < px(365.),
        "row={row:?},list={list:?}"
    );
    shortcut(cx, "k");
    cx.simulate_input("node-64.");
    cx.run_until_parked();
    let last = cx.debug_bounds("session-profile-host-64").unwrap();
    assert!(last.top() >= list.top() && last.bottom() < px(365.));
    assert!(cx.debug_bounds("session-profile-host-25").is_none());
    shortcut(cx, "k");
    cx.simulate_input("本机");
    cx.run_until_parked();
    assert!(cx.debug_bounds("session-profile-local-default").is_some());
    shortcut(cx, "k");
    cx.simulate_input("ssh://bad/address");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    view.read_with(cx, |app, _| {
        assert_eq!(app.tabs().len(), 1);
        assert!(matches!(
            app.active_tab().unwrap().kind,
            TabKind::NewSession { .. }
        ));
        assert!(app.settings().settings().recent_profiles.is_empty());
    });
}

#[gpui::test]
fn new_session_ime_return_does_not_open_a_result_or_commit_a_tab_name(cx: &mut TestAppContext) {
    use gpui::{EntityInputHandler, Focusable, KeyDownEvent, Keystroke, PlatformInput};
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(960.), px(590.)));
    view.update_in(cx, |app, window, cx| {
        window.focus(&app.focus_handle(cx), cx);
        app.open_embedded_local_terminal("IME".into(), shell());
        cx.notify();
    });
    cx.run_until_parked();
    let title =
        |cx: &mut VisualTestContext| view.read_with(cx, |app, _| app.tabs()[0].display_title());
    let original = title(cx);
    let compose = |cx: &mut VisualTestContext| {
        view.update_in(cx, |app, w, cx| {
            app.replace_and_mark_text_in_range(None, "发布", Some(2..2), w, cx)
        });
        cx.run_until_parked();
        cx.update(|w, cx| {
            w.dispatch_event(
                PlatformInput::KeyDown(KeyDownEvent {
                    keystroke: Keystroke::parse("enter").unwrap(),
                    is_held: false,
                    prefer_character_input: false,
                }),
                cx,
            );
        });
        cx.run_until_parked();
        view.update_in(cx, |app, w, cx| {
            assert!(app.marked_text_range(w, cx).is_some());
            app.replace_text_in_range(None, "发布", w, cx);
        });
        cx.run_until_parked();
    };
    double_click_tab(cx, "tab-select-1");
    compose(cx);
    assert!(cx.debug_bounds("tab-name-input").is_some());
    assert_eq!(title(cx), original);
    click(cx, "terminal-viewport");
    assert_eq!(title(cx), "发布");
    click(cx, "btn-new-session");
    compose(cx);
    assert!(cx.debug_bounds("session-tab-1").is_some());
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(view.read_with(cx, |app, _| app.tabs().len()), 1);
    assert_eq!(title(cx), "发布");
    double_click_tab(cx, "tab-select-1");
    cx.simulate_keystrokes("backspace enter");
    cx.run_until_parked();
    assert_eq!(title(cx), original);
}

#[gpui::test]
fn pinned_transfer_reuses_its_pair_and_keeps_glass_actions_out_of_the_footer(
    cx: &mut TestAppContext,
) {
    use gpui::Focusable;
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("note.txt"), b"selected").unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1260.), px(780.)));
    cx.update(|w, cx| w.focus(&view.read(cx).focus_handle(cx), cx));
    cx.run_until_parked();
    let nav = cx.debug_bounds("show-transfers").unwrap();
    let dock = cx.debug_bounds("glass-tools").unwrap();
    assert!(nav.left() > cx.debug_bounds("show-connections").unwrap().right());
    assert!(nav.right() < cx.debug_bounds("btn-new-session").unwrap().left());
    click(cx, "show-transfers");
    assert!(cx.debug_bounds("files-pane-0").is_some());
    assert!(cx.debug_bounds("files-local-0").is_some());
    assert!(cx.debug_bounds("files-pane-1").is_none());
    assert!(cx.debug_bounds("files-divider").is_none());
    assert!(cx.debug_bounds("tab-select-1").is_none());
    assert!(cx.debug_bounds("workspace-tabs").is_none());
    let id = view.update(cx, |app, cx| {
        app.open_local_files_tab_async(LocalFs::new(root.path()), cx);
        app.active_tab().unwrap().id
    });
    cx.run_until_parked();
    click(cx, "file-0-note.txt");
    let plus = cx.debug_bounds("files-add-position").unwrap();
    let tools = cx.debug_bounds("glass-tools").unwrap();
    assert_eq!(dock.bottom(), px(766.));
    assert_eq!(tools.bottom() + px(9.), plus.top());
    assert_eq!(plus.bottom(), dock.bottom());
    assert!(cx.debug_bounds("btn-keychain").is_none());
    let forward = cx.debug_bounds("btn-port-forwards").unwrap();
    assert_eq!(tools.top(), forward.top());
    assert_eq!(forward.size.width, forward.size.height);
    let settings = cx.debug_bounds("btn-terminals").unwrap();
    let theme = cx.debug_bounds("btn-theme").unwrap();
    assert_eq!(forward.right(), px(1260. - 14.));
    assert_eq!(plus.center().x, forward.center().x);
    assert!(settings.bottom() > px(700.));
    assert!(forward.bottom() < theme.top() && theme.bottom() < settings.top());
    assert_eq!(settings.center().x, forward.center().x);
    let table = cx.debug_bounds("files-drop-0").unwrap();
    let summary = cx.debug_bounds("files-summary-0").unwrap();
    assert!(summary.bottom() < table.top() && summary.size.width > px(15.));
    assert_eq!(table.bottom(), px(780.));
    assert!(table.bottom() > forward.bottom());
    let selection = cx.debug_bounds("files-selection-0").unwrap();
    assert!(selection.right() < forward.left() && selection.bottom() < table.bottom());
    click(cx, "show-connections");
    shortcut(cx, "o");
    click(cx, "show-transfers");
    assert_eq!(cx.debug_bounds("show-transfers").unwrap(), nav);
    assert_eq!(cx.debug_bounds("files-drop-0").unwrap(), table);
    view.read_with(cx, |app, _| {
        assert_eq!(app.tabs().len(), 1);
        assert_eq!(
            app.active_tab().unwrap().files().unwrap().panes[0].selected_count(),
            1
        );
    });
    click(cx, "show-connections");
    click(cx, "library-credentials");
    assert!(cx.debug_bounds("keychain-page").is_some());
    assert!(view.read_with(cx, |app, _| app.active_tab().is_none()
        && app.tabs().len() == 1));
    click(cx, "btn-port-forwards");
    assert_eq!(cx.debug_bounds("glass-tools").unwrap(), dock);
    assert!(cx.debug_bounds("workspace-tools").is_none());
    assert!(view.read_with(cx, |app, _| matches!(
        app.active_tab().unwrap().kind,
        TabKind::PortForwards
    )));
    click(cx, "show-transfers");
    assert_eq!(
        view.read_with(cx, |app, _| app.active_tab().unwrap().id),
        id
    );
    click(cx, "btn-new-session");
    assert!(cx.debug_bounds("session-search").is_some());
    shortcut(cx, "1");
    assert!(cx.debug_bounds("session-picker").is_some());
    click(cx, "show-transfers");
    assert!(cx.debug_bounds("toggle-sidebar").is_none());
    cx.update(|w, cx| {
        use gpui::Focusable;
        w.focus(&view.read(cx).focus_handle(cx), cx)
    });
    shortcut(cx, "b");
    assert!(cx.debug_bounds("tab-select-1").is_none());
    assert!(cx.debug_bounds("sidebar").unwrap().right() < forward.left());
    assert_eq!(cx.debug_bounds("btn-port-forwards").unwrap(), forward);
    assert_eq!(cx.debug_bounds("files-add-position").unwrap(), plus);
    assert_eq!(cx.debug_bounds("glass-tools").unwrap(), tools);
    assert!(cx.debug_bounds("show-transfers").unwrap().bottom() <= px(46.));
    click(cx, "show-connections");
    click(cx, "show-transfers");
    assert_eq!(
        view.read_with(cx, |app, _| app.active_tab().unwrap().id),
        id
    );
    assert!(cx.debug_bounds("file-0-note.txt").is_some());
    shortcut(cx, "w");
    assert!(cx.debug_bounds("show-transfers").is_some());
    click(cx, "show-transfers");
    assert_ne!(
        view.read_with(cx, |app, _| app.active_tab().unwrap().id),
        id
    );
    assert!(cx.debug_bounds("files-local-0").is_some());
    assert!(cx.debug_bounds("files-pane-1").is_none());
    assert!(cx.debug_bounds("files-divider").is_none());
}

#[gpui::test]
fn list_addresses_are_unique_and_disconnected_hosts_do_not_poll(cx: &mut TestAppContext) {
    let mut store = ProfileStore::with_starter_profiles();
    for (id, name) in [
        ("exact", "dev@node.example"),
        ("alias", "开发主机"),
        ("full", "ssh://dev@node.example:22"),
    ] {
        store
            .add(ConnectionProfile::new(
                id,
                name,
                ConnectionConfig::Ssh(SshConfig {
                    host: "node.example".into(),
                    username: "dev".into(),
                    ..Default::default()
                }),
            ))
            .unwrap();
    }
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(store, cx));
    cx.simulate_resize(size(px(1140.), px(640.)));
    cx.run_until_parked();
    click(cx, "library-list");
    assert!(cx.debug_bounds("library-address-exact").is_none());
    assert!(cx.debug_bounds("library-address-full").is_none());
    assert!(cx.debug_bounds("library-address-alias").is_some());
    assert!(cx.debug_bounds("host-latency-exact").is_none());
    assert!(cx.debug_bounds("host-cpu-alias").is_none());
    // Headless CI may lack physical drives or a usable GPU. Do not invent a value.
    let native = rift_desktop::host_hardware::local();
    assert_eq!(
        cx.debug_bounds("host-cpu-local-default").is_some(),
        !native.cpu.is_empty()
    );
    assert_eq!(
        cx.debug_bounds("host-memory-local-default").is_some(),
        !native.memory.is_empty()
    );
    assert_eq!(
        cx.debug_bounds("host-disk-local-default").is_some(),
        !native.drives.is_empty()
    );
    assert!(cx.debug_bounds("host-latency-local-default").is_none());
    for width in [530., 700., 840., 920., 1000., 1300.] {
        cx.simulate_resize(size(px(width), px(640.)));
        cx.run_until_parked();
        let row = cx.debug_bounds("open-local-default").unwrap();
        let menu = cx.debug_bounds("profile-more-local-default").unwrap();
        let name = cx.debug_bounds("library-name-local-default").unwrap();
        let caption = cx.debug_bounds("library-caption-local-default").unwrap();
        assert_eq!(row.size.height, px(42.));
        assert!((name.center().y - caption.center().y).abs() <= px(1.));
        assert!(name.right() <= caption.left());
        assert!(menu.right() <= row.right(), "{width} clipped the menu");
        for metric in [
            "host-cpu-local-default",
            "host-gpu-local-default",
            "host-memory-local-default",
            "host-disk-local-default",
        ] {
            if let Some(bounds) = cx.debug_bounds(metric) {
                assert!(
                    (name.center().y - bounds.center().y).abs() <= px(1.),
                    "different line: {metric}"
                );
                assert!(
                    bounds.right() <= menu.left() && bounds.left() > row.left() + px(120.),
                    "{metric} at {width}"
                );
            }
        }
    }
    click(cx, "library-grid");
    assert!(cx.debug_bounds("host-cpu-local-default").is_none());
    assert!(cx.debug_bounds("library-address-alias").is_none());
    view.read_with(cx, |app, _| assert!(app.tabs().is_empty()));
}

#[gpui::test]
fn compact_cards_show_names_and_shell_without_a_third_line(cx: &mut TestAppContext) {
    let mut store = ProfileStore::with_starter_profiles();
    let mut bucket =
        rift_core::parse_quick_uri("s3://artifacts?endpoint=https://storage.example.com").unwrap();
    bucket.id = "bucket".into();
    bucket.name = "研发制品".into();
    store.add(bucket).unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(store, cx));
    cx.simulate_resize(size(px(1100.), px(680.)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("toggle-sidebar").is_none());
    assert!(cx.debug_bounds("workspace-tools").is_none());
    let card = cx.debug_bounds("open-local-default").unwrap();
    assert_eq!(card.size.height, px(68.));
    let remote = cx.debug_bounds("open-bucket").unwrap();
    assert_eq!(card.size.height, remote.size.height);
    assert!((card.size.width - remote.size.width).abs() <= px(1.));
    assert!(cx.debug_bounds("library-address-bucket").is_none());
    assert!(cx.debug_bounds("library-address-local-default").is_none());
    view.read_with(cx, |app, _| {
        assert_eq!(
            app.store().get("local-default").unwrap().display_name(),
            "本机终端"
        );
        assert_eq!(
            app.store().get("bucket").unwrap().display_name(),
            "研发制品"
        );
    });
    click(cx, "library-list");
    assert!(cx.debug_bounds("library-address-bucket").is_none());
    assert!(cx.debug_bounds("library-caption-bucket").is_some());
    assert_eq!(cx.debug_bounds("open-bucket").unwrap().size.height, px(42.));
    click(cx, "library-grid");
    click(cx, "connection-search");
    cx.simulate_input("storage.example.com");
    cx.run_until_parked();
    assert!(cx.debug_bounds("open-bucket").is_some());
    assert!(cx.debug_bounds("open-local-default").is_none());
    assert!(cx.debug_bounds("library-address-bucket").is_none());
}

#[gpui::test]
fn library_has_one_toolbar_and_uses_the_remaining_height_for_connections(cx: &mut TestAppContext) {
    use gpui::Focusable;
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(library_store(), cx));
    cx.update(|w, cx| w.focus(&view.read(cx).focus_handle(cx), cx));
    for (width, height, sidebar) in [
        (1260., 780., false),
        (650., 440., false),
        (500., 360., false),
        (500., 360., true),
    ] {
        cx.simulate_resize(size(px(width), px(height)));
        cx.run_until_parked();
        if sidebar {
            shortcut(cx, "b");
        }
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(240));
        cx.run_until_parked();
        cx.update(|window, cx| {
            let _ = window.draw(cx);
        });
        let nav = cx.debug_bounds("workspace-titlebar").unwrap();
        let toolbar = cx.debug_bounds("library-toolbar").unwrap();
        let search = cx.debug_bounds("library-search-box").unwrap();
        let create = cx.debug_bounds("btn-new-profile").unwrap();
        assert!(toolbar.top() >= nav.bottom());
        assert!(toolbar.right() <= nav.right() && toolbar.left() >= nav.left());
        assert!(cx.debug_bounds("titlebar-drag-area").unwrap().bottom() <= toolbar.top());
        assert_eq!(
            cx.debug_bounds("library-sidebar").is_some(),
            width >= 850. && !sidebar
        );
        assert_eq!(create.size.height, search.size.height);
        assert!(search.size.width > px(100.));
        let mut right = search.right();
        for id in [
            "filter-menu",
            "library-grid",
            "library-list",
            "btn-new-profile",
        ] {
            let item = cx.debug_bounds(id).unwrap();
            assert!(
                (item.center().y - search.center().y).abs() <= px(1.),
                "{id} at {item:?}"
            );
            assert!(
                right <= item.left() && item.right() <= toolbar.right() + px(1.),
                "clipped {id}"
            );
            right = item.right();
        }
        let list = cx.debug_bounds("library-results").unwrap();
        assert_eq!(list.bottom(), px(height));
        let cards = cx.debug_bounds("library-group-cards").unwrap();
        let title = cx.debug_bounds("library-results-title").unwrap();
        assert!(cards.top() >= toolbar.bottom() && cards.bottom() <= title.top());
        assert!(list.top() >= title.bottom() && list.top() <= title.bottom() + px(12.));
        let tools = cx.debug_bounds("glass-tools").unwrap();
        assert_eq!(tools.right(), px(width - 14.));
        assert!(list.right() < tools.left());
        assert!(
            list.size.height >= px(70.),
            "connections hidden at {width} × {height}"
        );
        assert!(cx.debug_bounds("library-notice").is_none());
        click(cx, "btn-new-profile");
        assert!(cx.debug_bounds("new-profile-modal-card").is_some());
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("new-profile-modal-card").is_none());
    }
    click(cx, "filter-menu");
    click(cx, "filter-s3");
    click(cx, "connection-search");
    cx.simulate_input("test");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("clear-search").unwrap().right()
            <= cx.debug_bounds("filter-menu").unwrap().left()
    );
    assert!(cx.debug_bounds("btn-new-profile").unwrap().right() <= px(500.));
}

#[gpui::test]
fn hosts_are_flat_and_filterable_and_do_not_duplicate_pins(cx: &mut TestAppContext) {
    let mut store = ProfileStore::with_starter_profiles();
    for (id, uri) in [
        ("bastion", "ssh://ops@bastion.example"),
        (
            "archive",
            "s3://archive?endpoint=https://storage.example.com",
        ),
        (
            "other-archive",
            "s3://archive-2?endpoint=https://storage.example.com",
        ),
        ("share", "smb://nas.example.com/team"),
    ] {
        let mut p = rift_core::parse_quick_uri(uri).unwrap();
        p.id = id.into();
        store.add(p).unwrap();
    }
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(store, cx));
    cx.simulate_resize(size(px(1260.), px(780.)));
    cx.run_until_parked();
    for header in [
        "library-protocol-local",
        "library-protocol-ssh",
        "library-protocol-smb",
        "library-protocol-s3",
        "library-group-cards",
    ] {
        assert!(cx.debug_bounds(header).is_none(), "{header}");
    }
    for item in [
        "open-local-default",
        "open-bastion",
        "open-archive",
        "open-share",
    ] {
        assert!(cx.debug_bounds(item).is_some(), "{item}");
    }
    click(cx, "connection-search");
    cx.simulate_input("storage.example.com");
    cx.run_until_parked();
    assert!(cx.debug_bounds("open-archive").is_some());
    assert!(cx.debug_bounds("open-bastion").is_none());
    click(cx, "clear-search");
    assert!(cx.debug_bounds("open-bastion").is_some());
    click(cx, "profile-more-bastion");
    click(cx, "pin-bastion");
    click(cx, "library-list");
    assert!(cx.debug_bounds("library-pin-bastion").is_some());
    assert!(
        cx.debug_bounds("open-bastion").unwrap().top()
            < cx.debug_bounds("open-archive").unwrap().top()
    );
    assert!(cx.debug_bounds("library-protocol-ssh").is_none());
    assert!(
        cx.debug_bounds("open-archive").unwrap().top()
            < cx.debug_bounds("open-other-archive").unwrap().top()
    );
    assert!(view.read_with(cx, |app, _| {
        app.store().profiles().iter().all(|p| p.group.is_none())
    }));
}

#[gpui::test]
fn glass_stack_uses_only_the_controls_visible_below_it(cx: &mut TestAppContext) {
    let (view, cx) =
        cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::with_starter_profiles(), cx));
    cx.simulate_resize(size(px(1100.), px(760.)));
    cx.run_until_parked();
    let bottom = |cx: &mut VisualTestContext| {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(400));
        cx.run_until_parked();
        cx.update(|w, cx| {
            let _ = w.draw(cx);
        });
        px(760.) - cx.debug_bounds("btn-terminals").unwrap().bottom()
    };
    assert_eq!(bottom(cx), px(14.));
    for button in ["btn-new-session", "btn-port-forwards", "show-transfers"] {
        click(cx, button);
        assert_eq!(bottom(cx), px(14.), "{button}");
    }
    click(cx, "btn-terminals");
    assert_eq!(bottom(cx), px(42.));
    click(cx, "show-connections");
    click(cx, "open-local-default");
    assert_eq!(bottom(cx), px(43.));
    let terminal = cx.debug_bounds("terminal-viewport").unwrap();
    shortcut(cx, "l");
    assert!(cx.debug_bounds("term-command-input").is_some());
    assert_eq!(cx.debug_bounds("terminal-viewport").unwrap(), terminal);
    assert_eq!(bottom(cx), px(43.));
    click(cx, "close-command");
    assert_eq!(bottom(cx), px(43.));
    shortcut(cx, "b");
    assert_eq!(bottom(cx), px(43.));
    assert_eq!(cx.debug_bounds("glass-tools").unwrap().right(), px(1086.));
    assert!(!view.read_with(cx, |app, _| app.sidebar_collapsed()));
}

#[cfg(unix)]
#[gpui::test]
fn terminal_edge_reveals_the_tools_without_reflowing_or_hiding_output(cx: &mut TestAppContext) {
    use rift_core::ShellSession;
    use std::time::Duration;
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(900.), px(600.)));
    view.update(cx, |app, cx| {
        app.open_embedded_local_terminal(
            "末列".into(),
            LocalTerminalConfig {
                args: vec![
                    "-c".into(),
                    "read a; printf '\\033[999;999H#'; read b; printf '\\033[2J\\033[H'; read c"
                        .into(),
                ],
                ..shell()
            },
        );
        cx.notify();
    });
    cx.run_until_parked();
    let initial = cx.debug_bounds("glass-tools").unwrap();
    let viewport = cx.debug_bounds("terminal-viewport").unwrap();
    // A plain press must not remove and recreate the floating tools, even for one frame.
    for _ in 0..2 {
        cx.simulate_mouse_down(
            viewport.center(),
            gpui::MouseButton::Left,
            Modifiers::none(),
        );
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds("glass-tools"), Some(initial));
        cx.simulate_mouse_up(
            viewport.center(),
            gpui::MouseButton::Left,
            Modifiers::none(),
        );
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds("glass-tools"), Some(initial));
    }
    let grid = |cx: &mut VisualTestContext| {
        view.read_with(cx, |app, _| {
            let TabKind::LocalTerminal { session, .. } = &app.active_tab().unwrap().kind else {
                unreachable!()
            };
            let screen = session.snapshot();
            (screen.cols, screen.rows)
        })
    };
    let dimensions = grid(cx);
    let send_and_wait = |cx: &mut VisualTestContext, id: &'static str| {
        view.read_with(cx, |app, _| {
            app.active_tab()
                .unwrap()
                .write_terminal_bytes(b"\r")
                .unwrap()
        });
        // Advancing GPUI's fake clock does not schedule the real shell or PTY reader.
        let timeout = std::time::Instant::now() + Duration::from_secs(6);
        while std::time::Instant::now() < timeout {
            cx.executor().advance_clock(Duration::from_millis(30));
            view.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
            if cx.debug_bounds(id).is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("missing {id} after PTY output");
    };
    send_and_wait(cx, "terminal-tools-edge");
    assert!(cx.debug_bounds("glass-tools").is_none());
    let edge = cx.debug_bounds("terminal-tools-edge").unwrap();
    assert!(edge.left() >= viewport.right() - px(16.) && edge.right() <= viewport.right());
    let hover = |cx: &mut VisualTestContext, pos| {
        cx.simulate_mouse_move(pos, None, Modifiers::none());
        cx.run_until_parked();
    };
    hover(cx, edge.center());
    assert_eq!(cx.debug_bounds("glass-tools").unwrap(), initial);
    let theme = cx.debug_bounds("btn-theme").unwrap();
    hover(cx, theme.center());
    let was_dark = view.read_with(cx, |app, _| app.is_dark_mode());
    click(cx, "btn-theme");
    assert_ne!(was_dark, view.read_with(cx, |app, _| app.is_dark_mode()));
    hover(cx, viewport.center());
    assert!(cx.debug_bounds("glass-tools").is_none());
    assert_eq!(cx.debug_bounds("terminal-tools-edge").unwrap(), edge);
    assert_eq!(grid(cx), dimensions);
    send_and_wait(cx, "glass-tools");
    assert_eq!(cx.debug_bounds("glass-tools").unwrap(), initial);
    assert!(cx.debug_bounds("terminal-tools-edge").is_none());
    assert_eq!(grid(cx), dimensions);
    view.update(cx, |app, cx| app.close_tab_async(0, cx));
}

fn shared_groups() -> ProfileStore {
    let mut store = ProfileStore::with_starter_profiles();
    for (id, uri, group, tags) in [
        (
            "node",
            "ssh://developer@node.example:2201",
            "研发",
            ["后端", "开发"],
        ),
        (
            "gw",
            "ssh://relay@gateway.example",
            "运维",
            ["跳板", "内网"],
        ),
        (
            "bucket",
            "s3://dev-bucket?endpoint=https://store.example",
            "研发",
            ["制品", "开发"],
        ),
        ("share", "smb://nas.example/work", "研发", ["文档", "共享"]),
    ] {
        let mut p = rift_core::parse_quick_uri(uri).unwrap();
        p.id = id.into();
        p.group = Some(group.into());
        p.tags = tags.map(String::from).to_vec();
        store.add(p).unwrap();
    }
    store
}

#[gpui::test]
fn paging_through_group_cards_does_not_reorder_or_filter_hosts(cx: &mut TestAppContext) {
    let mut store = shared_groups();
    for i in 1..=10 {
        store.create_group(&format!("Team {i:02}")).unwrap();
    }
    let (_view, cx) = cx.add_window_view(|_, cx| RiftApp::new(store, cx));
    cx.simulate_resize(size(px(900.), px(700.)));
    cx.run_until_parked();
    let bar = cx.debug_bounds("library-group-cards").unwrap();
    let first = "group-card-name-Team 01";
    assert!(bar.contains(&cx.debug_bounds(first).unwrap().center()));
    let row = cx.debug_bounds("open-gw").unwrap();
    for _ in 0..7 {
        click(cx, "groups-next");
    }
    assert!(bar.contains(&cx.debug_bounds("group-card-none").unwrap().center()));
    assert_eq!(row, cx.debug_bounds("open-gw").unwrap());
    for _ in 0..7 {
        click(cx, "groups-prev");
    }
    assert!(bar.contains(&cx.debug_bounds(first).unwrap().center()));
    click(cx, first);
    assert!(cx.debug_bounds("open-gw").is_none());
    click(cx, first);
    assert_eq!(row, cx.debug_bounds("open-gw").unwrap());
}

#[gpui::test]
fn independent_library_groups_and_protocol_filters_work_together(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(shared_groups(), cx));
    cx.simulate_resize(size(px(1260.), px(780.)));
    cx.run_until_parked();
    let bar = cx.debug_bounds("library-group-cards").unwrap();
    for id in [
        "group-card-name-研发",
        "group-card-name-运维",
        "group-card-none",
    ] {
        assert!(bar.contains(&cx.debug_bounds(id).unwrap().center()), "{id}");
    }
    for id in [
        "open-node",
        "open-gw",
        "open-bucket",
        "open-share",
        "open-local-default",
    ] {
        assert!(cx.debug_bounds(id).unwrap().top() > bar.bottom());
    }
    assert!(cx.debug_bounds("library-protocol-ssh").is_none());
    assert!(cx.debug_bounds("library-folders").is_none());
    click(cx, "group-card-name-运维");
    assert!(cx.debug_bounds("open-gw").is_some());
    assert!(cx.debug_bounds("open-node").is_none());
    click(cx, "clear-group");
    assert!(cx.debug_bounds("open-node").is_some());
    click(cx, "group-menu");
    click(cx, "group-option-研发");
    for id in ["open-node", "open-bucket", "open-share"] {
        assert!(cx.debug_bounds(id).is_some(), "{id}");
    }
    assert!(cx.debug_bounds("open-gw").is_none());
    click(cx, "filter-menu");
    click(cx, "filter-ssh");
    assert!(cx.debug_bounds("open-node").is_some());
    assert!(cx.debug_bounds("open-bucket").is_none());
    assert!(cx.debug_bounds("open-gw").is_none());
    click(cx, "btn-new-profile");
    view.update(cx, |app, _| assert_eq!(app.draft_mut().group, "研发"));
    click(cx, "modal-cancel");
    click(cx, "filter-menu");
    click(cx, "filter-all");
    click(cx, "group-menu");
    click(cx, "group-edit-研发");
    cx.simulate_input("研发平台");
    cx.run_until_parked();
    click(cx, "group-commit");
    view.read_with(cx, |app, _| {
        assert!(app.store().groups().contains("研发平台"));
        assert!(!app.store().groups().contains("研发"));
        assert_eq!(
            app.store()
                .profiles()
                .iter()
                .filter(|p| p.group.as_deref() == Some("研发平台"))
                .count(),
            3
        );
    });
    click(cx, "group-menu");
    click(cx, "group-remove-研发平台");
    click(cx, "group-commit");
    view.read_with(cx, |app, _| {
        assert_eq!(app.store().len(), 5);
        assert!(app.store().get("node").unwrap().group.is_none());
        assert!(app.store().get("share").unwrap().group.is_none());
        assert_eq!(
            app.store().get("gw").unwrap().group.as_deref(),
            Some("运维")
        );
    });
    click(cx, "group-menu");
    click(cx, "group-add");
    cx.simulate_input("新项目");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(view.read_with(cx, |app, _| app.store().groups().contains("新项目")));
    click(cx, "library-empty-action");
    view.update(cx, |app, _| assert_eq!(app.draft_mut().group, "新项目"));
    click(cx, "modal-cancel");
    click(cx, "group-menu");
    cx.simulate_input("运");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("open-gw").is_some());
    assert!(cx.debug_bounds("open-node").is_none());
}

#[gpui::test]
fn connection_metadata_and_dropdowns_are_shared_without_losing_drafts(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(shared_groups(), cx));
    cx.simulate_resize(size(px(1260.), px(780.)));
    cx.run_until_parked();
    click(cx, "btn-new-profile");
    let info = cx.debug_bounds("profile-metadata").unwrap();
    assert!(info.bottom() < cx.debug_bounds("profile-protocols").unwrap().top());
    click(cx, "modal-profile-group");
    assert!(cx.debug_bounds("host-picker-panel").is_some());
    assert!(cx.debug_bounds("modal-host").is_some());
    click(cx, "host-group-研发");
    assert!(cx.debug_bounds("host-picker-panel").is_none());
    click(cx, "host-tags");
    click(cx, "host-tag-文档");
    click(cx, "host-tag-制品");
    click(cx, "host-tag-文档");
    click(cx, "host-tag-开发");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("host-picker-panel").is_none());
    for protocol in [
        "modal-proto-s3",
        "modal-proto-smb",
        "modal-proto-local",
        "modal-proto-ssh",
    ] {
        click(cx, protocol);
        assert_eq!(cx.debug_bounds("profile-metadata").unwrap(), info);
        view.update(cx, |app, _| {
            assert_eq!(app.draft_mut().group, "研发");
            assert_eq!(app.draft_mut().tags, "制品, 开发");
        });
    }
    click(cx, "modal-port-options");
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    view.update(cx, |app, _| assert_eq!(app.draft_mut().port, "2201"));
    click(cx, "modal-host-options");
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    view.update(cx, |app, _| {
        assert_eq!(app.draft_mut().host, "node.example")
    });
    click(cx, "modal-username-options");
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    });
    cx.simulate_input("devel");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    view.update(cx, |app, _| {
        assert_eq!(app.draft_mut().username, "developer")
    });
    assert!(cx.debug_bounds("modal-ssh-password-options").is_none());
    click(cx, "host-gateways");
    let popup = cx.debug_bounds("host-picker-panel").unwrap();
    let field = cx.debug_bounds("modal-jump-host").unwrap();
    assert!(
        popup.bottom() <= field.top() || popup.top() >= field.bottom(),
        "{popup:?} overlaps {field:?}"
    );
    click(cx, "host-via-gw");
    click(cx, "modal-save");
    view.read_with(cx, |app, _| {
        assert!(!app.is_new_profile_modal_open());
        let p = app.store().profiles().last().unwrap();
        assert_eq!(p.group.as_deref(), Some("研发"));
        assert_eq!(p.tags, ["制品", "开发"]);
        assert_eq!(app.store().ssh_gateways(p).unwrap()[0].id, "gw");
    });
}

#[gpui::test]
fn compact_dropdowns_remain_clickable_and_cannot_leak_into_the_terminal(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(shared_groups(), cx));
    cx.simulate_resize(size(px(600.), px(440.)));
    cx.run_until_parked();
    click(cx, "btn-new-profile");
    for id in [
        "host-groups",
        "host-tags",
        "modal-host-options",
        "modal-port-options",
        "host-identities",
        "host-keys",
        "host-gateways",
    ] {
        click(cx, id);
        let popup = cx
            .debug_bounds("host-picker-panel")
            .unwrap_or_else(|| panic!("missing popup for {id}"));
        assert!(
            popup.left() >= px(0.)
                && popup.top() >= px(0.)
                && popup.right() <= px(600.)
                && popup.bottom() <= px(440.),
            "{id}: {popup:?}"
        );
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(view.read_with(cx, |app, _| app.is_new_profile_modal_open()));
    }
    click(cx, "modal-proto-s3");
    click(cx, "modal-s3-region-options");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    click(cx, "modal-s3-bucket-options");
    click(cx, "host-option-0");
    view.update(cx, |app, _| {
        assert_eq!(app.draft_mut().s3_bucket, "dev-bucket")
    });
}

#[gpui::test]
fn new_groups_and_tags_can_be_drafted_in_place_without_touching_a_cancelled_profile(
    cx: &mut TestAppContext,
) {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("connections.toml");
    let store = ProfileStore::load_or_default(&path).unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(store, cx));
    cx.simulate_resize(size(px(950.), px(680.)));
    cx.run_until_parked();
    click(cx, "btn-new-profile");
    click(cx, "host-groups");
    click(cx, "host-new-meta");
    cx.simulate_input("临时分组");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    view.update(cx, |app, _| assert_eq!(app.draft_mut().group, "临时分组"));
    click(cx, "modal-cancel");
    assert!(view.read_with(cx, |app, _| app.store().groups().is_empty()));
    click(cx, "btn-new-profile");
    click(cx, "modal-proto-local");
    click(cx, "host-groups");
    click(cx, "host-new-meta");
    cx.simulate_input("工作区");
    click(cx, "host-accept-value");
    click(cx, "host-tags");
    click(cx, "host-new-meta");
    cx.simulate_input("后端，开发, 后端");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    click(cx, "modal-save");
    let data = ProfileStore::load_from_path(&path).unwrap();
    assert!(data.groups().contains("工作区"));
    assert_eq!(data.groups().len(), 1);
    let added = data.profiles().last().unwrap();
    assert_eq!(added.group.as_deref(), Some("工作区"));
    assert_eq!(added.tags, ["后端", "开发"]);
    view.update(cx, |app, cx| {
        app.open_edit_profile(&added.id);
        cx.notify();
    });
    cx.run_until_parked();
    click(cx, "host-groups");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    view.update(cx, |app, _| assert_eq!(app.draft_mut().group, "工作区"));
    click(cx, "host-groups");
    click(cx, "host-clear-group");
    click(cx, "modal-save");
    let data = ProfileStore::load_from_path(&path).unwrap();
    assert!(data.groups().contains("工作区"));
    assert!(data.get(&added.id).unwrap().group.is_none());
}

#[gpui::test]
fn failed_group_rename_and_menu_cancel_preserve_the_catalog(cx: &mut TestAppContext) {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("bad.toml");
    let mut store = ProfileStore::load_or_default(&path).unwrap();
    store.create_group("研发").unwrap();
    std::fs::create_dir(&path).unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(store, cx));
    cx.simulate_resize(size(px(1260.), px(780.)));
    cx.run_until_parked();
    click(cx, "group-menu");
    click(cx, "group-edit-研发");
    cx.simulate_input("新分组");
    click(cx, "group-commit");
    assert!(cx.debug_bounds("group-commit").is_some());
    assert!(view.read_with(cx, |app, _| app.store().groups().contains("研发")));
    assert!(!view.read_with(cx, |app, _| app.store().groups().contains("新分组")));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("group-option-研发").is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("workspace-overlay").is_none());
}

#[gpui::test]
fn credentials_share_the_center_and_never_activate_a_hidden_connection(cx: &mut TestAppContext) {
    use gpui::Focusable;
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(shared_groups(), cx));
    cx.simulate_resize(size(px(1260.), px(780.)));
    cx.update(|w, cx| w.focus(&view.read(cx).focus_handle(cx), cx));
    cx.run_until_parked();
    click(cx, "connection-search");
    cx.simulate_input("node.example");
    cx.run_until_parked();
    assert!(cx.debug_bounds("open-node").is_some() && cx.debug_bounds("open-bucket").is_none());
    let header = cx.debug_bounds("workspace-titlebar").unwrap();
    let section = cx.debug_bounds("library-credentials").unwrap();
    assert!(header.bottom() <= section.top());
    assert!(
        cx.debug_bounds("library-sidebar")
            .unwrap()
            .contains(&section.center())
    );
    click(cx, "library-credentials");
    assert!(cx.debug_bounds("connection-search").is_none());
    assert!(cx.debug_bounds("keychain-page").is_some());
    assert!(cx.debug_bounds("btn-keychain").is_none());
    assert!(cx.debug_bounds("keychain-credentials").is_none());
    assert!(cx.debug_bounds("credential-new").is_some());
    assert!(cx.debug_bounds("credential-details-node").is_none());
    assert!(cx.debug_bounds("credential-details-bucket").is_none());
    assert!(cx.debug_bounds("workspace-tabs").is_none());
    click(cx, "credential-search");
    cx.simulate_input("dev-bucket");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("credential-details-bucket").is_none());
    assert!(cx.debug_bounds("credential-details-node").is_none());
    assert!(view.read_with(cx, |app, _| app.tabs().is_empty()));
    click(cx, "library-connections");
    assert!(cx.debug_bounds("open-node").is_some() && cx.debug_bounds("open-bucket").is_none());
    click(cx, "library-credentials");
    assert!(cx.debug_bounds("credential-details-node").is_none());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("credential-details-node").is_none());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("connection-library").is_some());
    assert!(cx.debug_bounds("open-bucket").is_none());
    assert!(view.read_with(cx, |app, _| app.tabs().is_empty()));
}

#[gpui::test]
fn gear_opens_a_single_interruptible_window_animation_and_respects_reduced_motion(
    cx: &mut TestAppContext,
) {
    let (_, cx) = cx.add_window_view(|_, cx| RiftApp::new(library_store(), cx));
    cx.simulate_resize(size(px(1120.), px(700.)));
    cx.run_until_parked();
    let frame = |cx: &mut VisualTestContext, ms| {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(ms));
        cx.run_until_parked();
        cx.update(|w, cx| {
            let _ = w.draw(cx);
        });
        cx.debug_bounds("workspace-unfold")
    };
    let gear = cx.debug_bounds("btn-terminals").unwrap();
    click(cx, "btn-terminals");
    let initial = frame(cx, 0).unwrap();
    assert_eq!(initial, gear);
    let growing = frame(cx, 115).unwrap();
    assert!(growing.left() < initial.left() && growing.top() < initial.top());
    let nearly = frame(cx, 140).unwrap();
    assert!(nearly.left() < growing.left() && nearly.top() < px(46.));
    assert!(frame(cx, 100).is_none());
    click(cx, "btn-port-forwards");
    assert!(frame(cx, 40).is_some());
    click(cx, "show-connections");
    assert!(frame(cx, 0).is_none());
    assert!(cx.debug_bounds("connection-library").is_some());
    click(cx, "btn-terminals");
    assert!(frame(cx, 12).is_some());
    cx.simulate_resize(size(px(800.), px(600.)));
    assert!(frame(cx, 0).is_none());
    cx.update(|_, cx| cx.set_reduce_motion(true));
    click(cx, "btn-port-forwards");
    assert!(frame(cx, 0).is_none());
    click(cx, "btn-terminals");
    assert!(frame(cx, 0).is_none());
}

#[gpui::test]
fn toolbar_feedback_tracks_hover_press_and_release_without_changing_targets(
    cx: &mut TestAppContext,
) {
    use gpui::MouseButton;
    let (_, cx) = cx.add_window_view(|_, cx| RiftApp::new(library_store(), cx));
    cx.simulate_resize(size(px(1100.), px(600.)));
    cx.run_until_parked();
    let target = cx.debug_bounds("btn-new-profile").unwrap();
    let sample = |cx: &mut VisualTestContext, ms| {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(ms));
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds("btn-new-profile").unwrap(), target);
        cx.update(|w, cx| {
            let _ = w.draw(cx);
            let center = target.center();
            let scale = w.scale_factor();
            w.painted_quads()
                .into_iter()
                .filter(|q| {
                    let x = (q.bounds.left().0 + q.bounds.size.width.0 * 0.5) / scale;
                    let y = (q.bounds.top().0 + q.bounds.size.height.0 * 0.5) / scale;
                    (x - f32::from(center.x)).abs() < 1.
                        && (y - f32::from(center.y)).abs() < 1.
                        && q.border_color.a < 0.25
                })
                .map(|q| q.border_color.a)
                .fold(0_f32, f32::max)
        })
    };
    cx.simulate_mouse_move(target.center(), None, Modifiers::none());
    let hover = sample(cx, 150);
    assert!(hover > 0.01, "missing hover response: {hover}");
    cx.simulate_mouse_down(target.center(), MouseButton::Left, Modifiers::none());
    let pressed = sample(cx, 85);
    assert!(pressed > hover);
    let out = gpui::point(px(340.), px(410.));
    cx.simulate_mouse_move(out, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(out, MouseButton::Left, Modifiers::none());
    assert_eq!(sample(cx, 340), 0.);
    assert!(cx.debug_bounds("new-profile-modal-card").is_none());
    cx.update(|_, cx| cx.set_reduce_motion(true));
    cx.simulate_mouse_move(target.center(), None, Modifiers::none());
    assert_eq!(sample(cx, 100), 0.);
}

#[gpui::test]
fn library_rail_filters_the_catalog_without_changing_session_layout(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(library_store(), cx));
    cx.simulate_resize(size(px(1120.), px(710.)));
    cx.run_until_parked();
    let rail = cx.debug_bounds("library-sidebar").unwrap();
    assert!(rail.contains(&cx.debug_bounds("library-credentials").unwrap().center()));
    click(cx, "group-card-name-日常");
    assert!(cx.debug_bounds("open-local").is_some());
    assert!(cx.debug_bounds("open-project").is_none());
    click(cx, "library-credentials");
    assert!(cx.debug_bounds("keychain-page").is_some());
    for id in [
        "group-menu",
        "library-group-cards",
        "group-card-name-日常",
        "group-card-name-研发",
    ] {
        assert!(
            cx.debug_bounds(id).is_none(),
            "{id} leaked into credentials"
        );
    }
    click(cx, "library-connections");
    assert!(cx.debug_bounds("open-local").is_some());
    assert!(cx.debug_bounds("open-project").is_none());
    click(cx, "group-card-name-研发");
    assert!(cx.debug_bounds("open-project").is_some());
    assert!(cx.debug_bounds("open-local").is_none());
    cx.simulate_resize(size(px(650.), px(420.)));
    cx.run_until_parked();
    assert!(cx.debug_bounds("library-sidebar").is_none());
    assert!(cx.debug_bounds("open-local").is_none());
    assert!(cx.debug_bounds("group-menu").is_some());
    click(cx, "library-credentials");
    assert!(cx.debug_bounds("group-menu").is_none());
    assert!(cx.debug_bounds("credential-search").is_some());
    click(cx, "library-connections");
    assert!(cx.debug_bounds("open-project").is_some());
    assert!(cx.debug_bounds("open-local").is_none());
    click(cx, "show-transfers");
    assert!(cx.debug_bounds("library-sidebar").is_none());
    assert!(view.read_with(cx, |app, _| app.sidebar_collapsed()));
}

#[gpui::test]
fn session_picker_remembers_nested_origins_even_after_background_close(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(library_store(), cx));
    cx.simulate_resize(size(px(1260.), px(780.)));
    cx.run_until_parked();
    click(cx, "open-project");
    click(cx, "show-transfers");
    click(cx, "tab-select-1");
    click(cx, "btn-new-session");
    click(cx, "session-profile-other");
    let active =
        |cx: &mut VisualTestContext| view.read_with(cx, |app, _| app.active_tab().unwrap().id);
    assert_eq!(active(cx), 4);
    click(cx, "btn-new-session");
    click(cx, "session-profile-local");
    assert_eq!(active(cx), 6);
    click(cx, "tab-close-6");
    assert_eq!(active(cx), 4);
    click(cx, "btn-new-session");
    click(cx, "session-profile-local");
    click(cx, "tab-close-4");
    assert_eq!(active(cx), 8);
    shortcut(cx, "w");
    assert_eq!(active(cx), 1);
    assert!(cx.debug_bounds("terminal-viewport").is_some());
    assert_eq!(view.read_with(cx, |app, _| app.tabs().len()), 2);
}

#[gpui::test]
fn shortcut_switches_and_recordings_govern_the_actions_they_label(cx: &mut TestAppContext) {
    use gpui::Focusable;
    use rift_core::SettingsStore;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.toml");
    let settings = SettingsStore::load_or_default(&path).unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| {
        RiftApp::with_dependencies(
            library_store(),
            settings,
            std::sync::Arc::new(rift_desktop::SystemTerminalLauncher),
            cx,
        )
    });
    cx.simulate_resize(size(px(1200.), px(1100.)));
    cx.update(|w, cx| w.focus(&view.read(cx).focus_handle(cx), cx));
    cx.run_until_parked();
    click(cx, "open-project");
    click(cx, "btn-terminals");
    click(cx, "shortcut-new-session-toggle");
    shortcut(cx, "t");
    assert!(cx.debug_bounds("session-search").is_none());
    shortcut(cx, "k");
    assert!(cx.debug_bounds("session-search").is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    click(cx, "shortcut-search-key");
    shortcut(cx, "p");
    assert!(view.read_with(cx, |app, _| app.status_message().contains("已用于")));
    shortcut(cx, "j");
    shortcut(cx, "k");
    assert!(cx.debug_bounds("session-search").is_none());
    shortcut(cx, "j");
    assert!(cx.debug_bounds("session-search").is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    click(cx, "shortcut-new-connection-toggle");
    shortcut(cx, "n");
    assert!(!view.read_with(cx, |app, _| app.is_new_profile_modal_open()));
    click(cx, "shortcut-sidebar-toggle");
    shortcut(cx, "b");
    assert!(view.read_with(cx, |app, _| app.sidebar_collapsed()));
    click(cx, "shortcut-close-toggle");
    shortcut(cx, "w");
    assert_eq!(view.read_with(cx, |app, _| app.tabs().len()), 2);
    click(cx, "shortcuts-toggle");
    assert!(
        !SettingsStore::load_from_path(&path)
            .unwrap()
            .settings()
            .shortcuts_enabled
    );
    click(cx, "shortcut-search-key");
    shortcut(cx, "j");
    shortcut(cx, "1");
    shortcut(cx, "o");
    assert!(cx.debug_bounds("shortcuts-toggle").is_some());
    assert!(cx.debug_bounds("session-search").is_none());
    click(cx, "shortcuts-toggle");
    shortcut(cx, "t");
    assert!(cx.debug_bounds("session-search").is_none());
    shortcut(cx, "j");
    assert!(cx.debug_bounds("session-search").is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    click(cx, "shortcut-tabs-key");
    cx.simulate_keystrokes("ctrl-alt-4");
    cx.run_until_parked();
    shortcut(cx, "1");
    assert!(cx.debug_bounds("shortcut-tabs-key").is_some());
    cx.simulate_keystrokes("ctrl-alt-1");
    cx.run_until_parked();
    assert!(cx.debug_bounds("terminal-viewport").is_some());
    let saved = SettingsStore::load_from_path(path).unwrap();
    assert!(saved.settings().shortcuts_enabled);
    for id in ["new-session", "new-connection", "sidebar", "close"] {
        assert!(!saved.settings().shortcuts[id].enabled);
    }
    assert!(saved.settings().shortcuts["search"].binding.ends_with("+j"));
    assert_eq!(saved.settings().shortcuts["tabs"].binding, "ctrl+alt+1");
}

#[gpui::test]
fn terminal_zoom_uses_the_primary_modifier_and_preserves_normal_scrolling(cx: &mut TestAppContext) {
    use gpui::{Focusable, KeyDownEvent, Keystroke, ScrollDelta, ScrollEvent, point};
    use rift_core::{AppSettings, SettingsStore, ShellSession};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.toml");
    let settings = SettingsStore::load_or_default(&path).unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| {
        RiftApp::with_dependencies(
            library_store(),
            settings,
            std::sync::Arc::new(rift_desktop::SystemTerminalLauncher),
            cx,
        )
    });
    cx.simulate_resize(size(px(1200.), px(1200.)));
    cx.update(|w, cx| w.focus(&view.read(cx).focus_handle(cx), cx));
    cx.run_until_parked();
    click(cx, "open-project");
    let primary = Modifiers {
        platform: cfg!(target_os = "macos"),
        control: !cfg!(target_os = "macos"),
        ..Modifiers::none()
    };
    let original = AppSettings::default().embedded_font_size;
    let font = |cx: &mut VisualTestContext| {
        view.read_with(cx, |app, _| app.settings().settings().embedded_font_size)
    };
    let cols = |cx: &mut VisualTestContext| {
        view.read_with(cx, |app, _| {
            let TabKind::LocalTerminal { session, .. } = &app.active_tab().unwrap().kind else {
                unreachable!()
            };
            session.snapshot().cols
        })
    };
    let key = |cx: &mut VisualTestContext, key: &str, modifiers| {
        cx.simulate_event(KeyDownEvent {
            keystroke: Keystroke {
                key: key.into(),
                key_char: Some(key.into()),
                modifiers,
            },
            is_held: false,
            prefer_character_input: false,
        });
        cx.run_until_parked();
    };
    let scroll = |cx: &mut VisualTestContext, delta, modifiers| {
        let position = cx.debug_bounds("terminal-viewport").unwrap().center();
        cx.simulate_event(ScrollEvent {
            position,
            delta,
            modifiers,
            ..Default::default()
        });
        cx.run_until_parked();
    };
    let tick = ScrollDelta::Lines(point(0., 3.));
    let original_cols = cols(cx);
    scroll(cx, tick, Modifiers::none());
    key(cx, "-", Modifiers::none());
    key(cx, "+", Modifiers::none());
    assert_eq!(font(cx), original);
    key(cx, "=", primary);
    assert_eq!(font(cx), original + 1.);
    assert!(cols(cx) < original_cols);
    key(
        cx,
        "+",
        Modifiers {
            shift: true,
            ..primary
        },
    );
    assert_eq!(font(cx), original + 2.);
    key(cx, "-", primary);
    assert_eq!(font(cx), original + 1.);
    scroll(cx, tick, primary);
    assert_eq!(font(cx), original + 2.);
    let pixels = ScrollDelta::Pixels(point(px(0.), px(-20.)));
    scroll(cx, pixels, primary);
    assert_eq!(font(cx), original + 2.);
    scroll(cx, pixels, primary);
    assert_eq!(font(cx), original + 1.);
    assert_eq!(
        SettingsStore::load_from_path(&path)
            .unwrap()
            .settings()
            .embedded_font_size,
        original + 1.
    );
    key(cx, "0", primary);
    assert_eq!(font(cx), original);
    assert_eq!(cols(cx), original_cols);
    click(cx, "btn-terminals");
    key(cx, "+", primary);
    assert_eq!(font(cx), original);
    click(cx, "shortcut-zoom-in-key");
    cx.simulate_keystrokes("ctrl-alt-z");
    cx.run_until_parked();
    shortcut(cx, "1");
    key(cx, "=", primary);
    assert_eq!(font(cx), original);
    cx.simulate_keystrokes("ctrl-alt-z");
    cx.run_until_parked();
    assert_eq!(font(cx), original + 1.);
    click(cx, "btn-terminals");
    click(cx, "shortcuts-toggle");
    click(cx, "tab-close-2");
    scroll(cx, tick, primary);
    key(cx, "-", primary);
    key(cx, "0", primary);
    cx.simulate_keystrokes("ctrl-alt-z");
    assert_eq!(font(cx), original + 1.);
}

#[gpui::test]
fn font_list_scroll_does_not_move_the_settings_page(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(1000.), px(635.)));
    view.update(cx, |app, cx| {
        app.open_terminals_manager_tab();
        cx.notify();
    });
    cx.run_until_parked();
    click(cx, "terminal-font-picker");
    let search = cx.debug_bounds("font-search").unwrap();
    for amount in [-4., -150., -4., 4., 150.] {
        cx.simulate_event(gpui::ScrollEvent {
            position: search.center() + gpui::point(px(0.), px(65.)),
            delta: gpui::ScrollDelta::Lines(gpui::point(0., amount)),
            ..Default::default()
        });
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds("font-search"), Some(search));
    }
}
