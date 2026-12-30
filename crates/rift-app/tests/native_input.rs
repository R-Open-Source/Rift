#[cfg(unix)]
#[expect(
    dead_code,
    reason = "this SSH test uses the fixture key, not its password"
)]
#[path = "../../../tools/storage_fixtures.rs"]
mod fixtures;

use gpui::{EntityInputHandler, Focusable, TestAppContext};
use rift_app::{FocusedTarget, RiftApp};
use rift_core::{ProfileStore, ProtocolKind};

#[gpui::test]
fn native_ime_composition_and_utf16_selection_replace_only_marked_text(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    view.update_in(cx, |app, window, cx| {
        app.open_new_profile_modal(Some(ProtocolKind::Ssh));
        app.set_focused_target(FocusedTarget::ProfileName);
        window.focus(&app.focus_handle(cx), cx);
        app.replace_text_in_range(None, "A🙂Z", window, cx);
        app.set_selected_text_range(1..3, window, cx);
        app.replace_and_mark_text_in_range(None, "zhong", Some(5..5), window, cx);
        assert_eq!(app.draft_mut().name, "AzhongZ");
        assert_eq!(app.marked_text_range(window, cx), Some(1..6));
        app.replace_and_mark_text_in_range(None, "中文", Some(2..2), window, cx);
        assert_eq!(app.draft_mut().name, "A中文Z");
        assert_eq!(app.marked_text_range(window, cx), Some(1..3));
        app.replace_text_in_range(None, "中文", window, cx);
        assert_eq!(app.draft_mut().name, "A中文Z");
        assert_eq!(app.marked_text_range(window, cx), None);
        assert_eq!(
            app.selected_text_range(false, window, cx).unwrap().range,
            3..3
        );
    });
}

#[gpui::test]
fn native_field_editing_supports_navigation_selection_delete_and_clipboard(
    cx: &mut TestAppContext,
) {
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    view.update_in(cx, |app, window, cx| {
        app.open_new_profile_modal(Some(ProtocolKind::Ssh));
        app.set_focused_target(FocusedTarget::ProfileName);
        window.focus(&app.focus_handle(cx), cx);
        app.replace_text_in_range(None, "A🙂中Z", window, cx);
        cx.notify();
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("left shift-left backspace");
    view.update(cx, |app, _| assert_eq!(app.draft_mut().name, "A🙂Z"));
    cx.simulate_keystrokes("home right delete");
    view.update(cx, |app, _| assert_eq!(app.draft_mut().name, "AZ"));
    let modifier = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    cx.simulate_keystrokes(&format!("{modifier}-a {modifier}-c end {modifier}-v"));
    view.update(cx, |app, _| assert_eq!(app.draft_mut().name, "AZAZ"));
    cx.simulate_keystrokes(&format!("{modifier}-a {modifier}-x"));
    view.update(cx, |app, _| assert_eq!(app.draft_mut().name, ""));
    cx.simulate_keystrokes(&format!("{modifier}-v"));
    view.update(cx, |app, _| assert_eq!(app.draft_mut().name, "AZAZ"));
}

#[cfg(unix)]
#[gpui::test]
fn rejected_terminal_writes_preserve_commands_and_ime_composition(cx: &mut TestAppContext) {
    use rift_app::TabKind;
    use rift_core::{LocalTerminalConfig, ShellSession};

    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    view.update_in(cx, |app, window, cx| {
        app.open_embedded_local_terminal(
            "closed-input-test".into(),
            LocalTerminalConfig {
                shell: Some("/bin/sh".into()),
                ..LocalTerminalConfig::default()
            },
        );
        if let TabKind::LocalTerminal { session, .. } = &app.active_tab().unwrap().kind {
            session.close().unwrap();
        } else {
            panic!("expected terminal");
        }
        app.send_active_terminal_command(Some("echo keep_this_command".into()));
        if let TabKind::LocalTerminal { command_input, .. } = &app.active_tab().unwrap().kind {
            assert_eq!(command_input, "echo keep_this_command");
        }
        assert!(app.status_message().contains("失败"));

        app.set_focused_target(FocusedTarget::TerminalViewport);
        app.replace_and_mark_text_in_range(None, "中文", Some(2..2), window, cx);
        app.replace_text_in_range(None, "中文", window, cx);
        assert!(app.status_message().contains("终端未接收输入"));
        assert_eq!(app.marked_text_range(window, cx), Some(0..2));
        let mut actual = None;
        assert_eq!(
            app.text_for_range(0..2, &mut actual, window, cx).as_deref(),
            Some("中文")
        );
    });
}

// AppKit gives GPUI both the key name and a character for Return and Tab.
// dispatch_keystroke() simulates a text insertion when propagation continues,
// which can hide a missing control key or turn Return into LF in a test.
#[cfg(unix)]
fn dispatch_native_key(cx: &mut gpui::VisualTestContext, key: &'static str, text: &str) -> bool {
    let mut keystroke = gpui::Keystroke::parse(key).unwrap();
    keystroke.key_char = Some(text.to_owned());
    cx.update(|window, app| {
        !window
            .dispatch_event(
                gpui::PlatformInput::KeyDown(gpui::KeyDownEvent {
                    keystroke,
                    is_held: false,
                    prefer_character_input: false,
                }),
                app,
            )
            .propagate
    })
}

#[cfg(unix)]
fn wait_for_terminal(
    view: &gpui::Entity<RiftApp>,
    cx: &mut gpui::VisualTestContext,
    expected: &str,
) {
    use rift_core::ShellSession;
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        cx.executor().advance_clock(Duration::from_millis(17));
        cx.run_until_parked();
        let lines = view.read_with(cx, |app, _| {
            let rift_app::TabKind::LocalTerminal { session, .. } = &app.active_tab().unwrap().kind
            else {
                panic!("missing terminal")
            };
            session.snapshot().lines
        });
        if lines.iter().any(|line| line.trim() == expected) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "missing {expected:?} in {lines:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(unix)]
#[gpui::test]
fn native_return_and_tab_are_single_control_bytes_in_a_raw_pty(cx: &mut TestAppContext) {
    use std::time::{Duration, Instant};
    let root = tempfile::tempdir().unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    view.update_in(cx, |app, window, cx| {
        app.open_embedded_local_terminal(
            "raw".into(),
            rift_core::LocalTerminalConfig {
                shell: Some("/bin/sh".into()),
                args: vec![
                    "-c".into(),
                    "stty raw -echo && printf 'READY' && exec cat > received".into(),
                ],
                working_dir: Some(root.path().to_owned()),
                ..Default::default()
            },
        );
        window.focus(&app.focus_handle(cx), cx);
        cx.notify();
    });
    wait_for_terminal(&view, cx, "READY");
    // A Return meant for an active IME must not submit the pending shell line.
    view.update_in(cx, |app, window, cx| {
        app.replace_and_mark_text_in_range(None, "zhong", Some(5..5), window, cx);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("terminal-ime-hint").is_some());
    assert!(!dispatch_native_key(cx, "enter", "\n"));
    assert!(!dispatch_native_key(cx, "backspace", "\x7f"));
    assert!(!dispatch_native_key(cx, "delete", "\u{f728}"));
    view.update_in(cx, |app, window, cx| {
        app.replace_text_in_range(None, "中", window, cx);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("terminal-ime-hint").is_none());
    let handled = [
        dispatch_native_key(cx, "enter", "\n"),
        dispatch_native_key(cx, "tab", "\t"),
        dispatch_native_key(cx, "shift-tab", "\t"),
        dispatch_native_key(cx, "enter", "\r"),
    ];
    view.update(cx, |app, _| {
        app.send_active_terminal_command(Some("run".into()))
    });
    // No terminal line discipline, simulated IME, or echoed command can
    // disguise a swallowed key, an LF, or a duplicate here.
    view.read_with(cx, |app, _| {
        app.active_tab()
            .unwrap()
            .write_terminal_bytes(b"!")
            .unwrap()
    });
    let deadline = Instant::now() + Duration::from_secs(3);
    let actual = loop {
        let bytes = std::fs::read(root.path().join("received")).unwrap_or_default();
        if bytes.ends_with(b"!") {
            break bytes;
        }
        assert!(Instant::now() < deadline, "PTY input did not drain");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(
        actual,
        "中\r\t\x1b[Z\rrun\r!".as_bytes(),
        "handled by terminal: {handled:?}"
    );
    assert!(handled.into_iter().all(|h| h));
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn native_return_executes_ls_in_zsh_with_and_without_the_file_panel(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("archive.tar.gz"), b"data").unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(gpui::size(gpui::px(1260.), gpui::px(780.)));
    view.update_in(cx, |app, window, cx| {
        app.open_embedded_local_terminal(
            "zsh".into(),
            rift_core::LocalTerminalConfig {
                shell: Some("/bin/zsh".into()),
                args: vec!["-f".into(), "-i".into()],
                working_dir: Some(root.path().to_owned()),
                env: [
                    ("PS1".into(), "READY> ".into()),
                    ("ZDOTDIR".into(), root.path().display().to_string()),
                ]
                .into(),
                ..Default::default()
            },
        );
        window.focus(&app.focus_handle(cx), cx);
        cx.notify();
    });
    wait_for_terminal(&view, cx, "READY>");
    cx.simulate_input("ls");
    dispatch_native_key(cx, "enter", "\n");
    wait_for_terminal(&view, cx, "archive.tar.gz");
    view.update(cx, |app, cx| app.toggle_files_panel(cx));
    cx.run_until_parked();
    cx.simulate_input("ls -l");
    assert!(dispatch_native_key(cx, "enter", "\n"));
    for _ in 0..200 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(17));
        cx.run_until_parked();
        if cx.debug_bounds("terminal-file-4").is_some() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("ls -l did not render an interactive file row");
}

#[cfg(unix)]
#[gpui::test]
fn shell_starts_at_the_painted_grid_size_before_the_first_resize(cx: &mut TestAppContext) {
    use gpui::{px, size};
    use rift_core::ShellSession;
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.update(|window, cx| window.focus(&view.read(cx).focus_handle(cx), cx));
    for (width, height, sidebar) in [
        (870., 540., false),
        (1260., 780., false),
        (699., 510., true),
    ] {
        if sidebar {
            cx.simulate_keystrokes(if cfg!(target_os = "macos") {
                "cmd-b"
            } else {
                "ctrl-shift-b"
            });
        }
        cx.simulate_resize(size(px(width), px(height)));
        assert_eq!(
            view.read_with(cx, |app, _| !app.sidebar_collapsed()),
            sidebar
        );
        cx.run_until_parked();
        let grid = |app: &RiftApp| {
            let rift_app::TabKind::LocalTerminal { session, .. } = &app.active_tab().unwrap().kind
            else {
                panic!("missing shell")
            };
            let snapshot = session.snapshot();
            (snapshot.cols, snapshot.rows)
        };
        let at_spawn = view.update(cx, |app, cx| {
            app.open_embedded_local_terminal(
                "first frame".into(),
                rift_core::LocalTerminalConfig {
                    shell: Some("/bin/sh".into()),
                    args: vec!["-c".into(), "stty size; echo READY".into()],
                    ..Default::default()
                },
            );
            cx.notify();
            grid(app)
        });
        wait_for_terminal(&view, cx, "READY");
        let painted = view.read_with(cx, |app, _| grid(app));
        assert_eq!(at_spawn, painted);
        wait_for_terminal(&view, cx, &format!("{} {}", painted.1, painted.0));
    }
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn plain_click_edits_a_wrapped_zsh_command_even_on_a_file_link(cx: &mut TestAppContext) {
    check_shell_click(cx, "/bin/zsh", &["-dfi"]);
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn plain_click_edits_a_wrapped_bash_command_even_on_a_file_link(cx: &mut TestAppContext) {
    check_shell_click(cx, "/bin/bash", &["--noprofile", "--norc", "-i"]);
}

#[cfg(target_os = "macos")]
fn editing_shell<'a>(
    cx: &'a mut TestAppContext,
    shell: &str,
    args: &[&str],
) -> (
    tempfile::TempDir,
    gpui::Entity<RiftApp>,
    &'a mut gpui::VisualTestContext,
) {
    shell_with_prompt(cx, shell, args, "❯ ")
}

#[cfg(target_os = "macos")]
fn shell_with_prompt<'a>(
    cx: &'a mut TestAppContext,
    shell: &str,
    args: &[&str],
    prompt: &str,
) -> (
    tempfile::TempDir,
    gpui::Entity<RiftApp>,
    &'a mut gpui::VisualTestContext,
) {
    use gpui::{px, size};
    let root = tempfile::tempdir().unwrap();
    let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
    cx.simulate_resize(size(px(870.), px(540.)));
    view.update_in(cx, |app, window, cx| {
        app.open_embedded_local_terminal(
            shell.into(),
            rift_core::LocalTerminalConfig {
                shell: Some(shell.into()),
                args: args.iter().map(|arg| arg.to_string()).collect(),
                working_dir: Some(root.path().to_owned()),
                env: [
                    ("PS1".into(), prompt.into()),
                    ("BASH_SILENCE_DEPRECATION_WARNING".into(), "1".into()),
                    ("HOME".into(), root.path().display().to_string()),
                    ("LC_ALL".into(), "en_US.UTF-8".into()),
                    ("ZDOTDIR".into(), root.path().display().to_string()),
                ]
                .into(),
                ..Default::default()
            },
        );
        window.focus(&app.focus_handle(cx), cx);
        cx.notify();
    });
    wait_for_terminal(&view, cx, prompt.trim_end());
    (root, view, cx)
}

#[cfg(target_os = "macos")]
fn wait_for_command(
    view: &gpui::Entity<RiftApp>,
    cx: &mut gpui::VisualTestContext,
    expected: &str,
    row: u16,
    col: u16,
) -> rift_core::TerminalSnapshot {
    use rift_core::ShellSession;
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        cx.executor().advance_clock(Duration::from_millis(32));
        cx.run_until_parked();
        let s = view.read_with(cx, |app, _| {
            let rift_app::TabKind::LocalTerminal { session, .. } = &app.active_tab().unwrap().kind
            else {
                unreachable!()
            };
            session.snapshot()
        });
        // ZLE can erase old cells by printing spaces instead of CSI K.
        // Check the visible content and the exact insertion point.
        if (s.cursor_row, s.cursor_col) == (row, col)
            && (s.lines.concat() == expected
                || s.lines
                    .iter()
                    .map(|line| line.trim_end_matches(' '))
                    .collect::<String>()
                    == expected)
        {
            view.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
            return s;
        }
        assert!(
            Instant::now() < deadline,
            "expected {expected:?} at {row},{col}, got {:?} at {},{} wraps {:?}",
            s.lines,
            s.cursor_row,
            s.cursor_col,
            s.wrapped_rows
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(target_os = "macos")]
fn check_shell_click(cx: &mut TestAppContext, shell: &str, args: &[&str]) {
    use gpui::{Modifiers, MouseButton, point, px};

    let (_root, view, cx) = editing_shell(cx, shell, args);
    let wait = |cx: &mut gpui::VisualTestContext, expected: &str, row, col| {
        wait_for_command(&view, cx, expected, row, col)
    };
    let cols = wait(cx, "❯ ", 0, 2).cols;
    let prefix = "tar -czvf demo-";
    let mut line = format!(
        "{prefix}数据.tar.gz {}.txt",
        "x".repeat(usize::from(cols) - 18)
    );
    cx.simulate_input(&line);
    let end = (unicode_width::UnicodeWidthStr::width(line.as_str()) as u16 + 2) - cols;
    wait(cx, &format!("❯ {line}"), 1, end);
    let viewport = cx.debug_bounds("terminal-viewport").unwrap();
    let cw = f32::from(viewport.size.width - px(32.)) / f32::from(cols);
    let link = cx
        .debug_bounds("terminal-file-0")
        .expect("command filename overlay");
    let at = |row: usize, col: usize| {
        point(
            viewport.left() + px(16. + cw * col as f32),
            link.center().y + link.size.height * row as f32,
        )
    };
    let col = prefix.len() + 2;
    assert!(link.contains(&at(0, col)));
    cx.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("keep".into())));
    cx.simulate_click(at(0, col), Modifiers::none());
    wait(cx, &format!("❯ {line}"), 0, col as u16);
    assert_eq!(
        cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap()),
        "keep"
    );
    cx.simulate_input("new-");
    line.insert_str(prefix.len(), "new-");
    wait(cx, &format!("❯ {line}"), 0, col as u16 + 4);
    // Moving forward also has to cross two wide characters and the soft wrap.
    cx.simulate_click(at(1, 2), Modifiers::none());
    wait(cx, &format!("❯ {line}"), 1, 2);
    cx.simulate_input("Z");
    let insertion = line.len() - usize::from(end + 4 - 2);
    line.insert(insertion, 'Z');
    wait(cx, &format!("❯ {line}"), 1, 3);
    cx.simulate_mouse_down(at(0, 2), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(at(0, 5), Some(MouseButton::Left), Modifiers::none());
    cx.simulate_mouse_up(at(0, 5), MouseButton::Left, Modifiers::none());
    assert_eq!(
        cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap()),
        "keep"
    );
    cx.simulate_keystrokes("cmd-c");
    assert_eq!(
        cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap()),
        "tar"
    );
    cx.simulate_input("zip");
    line.replace_range(..3, "zip");
    wait(cx, &format!("❯ {line}"), 0, 5);

    // Drag backwards over the automatic wrap, including both wide glyphs.
    cx.simulate_mouse_down(at(1, 2), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(at(0, col), Some(MouseButton::Left), Modifiers::none());
    cx.simulate_mouse_up(at(0, col), MouseButton::Left, Modifiers::none());
    assert!(dispatch_native_key(cx, "delete", "\u{f728}"));
    wait(
        cx,
        &format!("❯ {}{}", &line[..prefix.len()], &line[insertion..]),
        0,
        col as u16,
    );
}

#[cfg(unix)]
fn drag_text(
    cx: &mut gpui::VisualTestContext,
    screen: &rift_core::TerminalSnapshot,
    from: (usize, usize),
    to: (usize, usize),
) -> String {
    use gpui::{Modifiers, MouseButton, point, px};
    let viewport = cx.debug_bounds("terminal-viewport").unwrap();
    let cw = (viewport.size.width - px(32.)) / f32::from(screen.cols);
    let lh = px((f32::from(viewport.size.height - px(24.)) / f32::from(screen.rows)).floor());
    let at = |row: f32, col: f32| {
        point(
            viewport.left() + px(16.) + cw * col,
            viewport.top() + px(12.) + lh * (row + 0.5),
        )
    };
    let start = at(from.0 as f32, from.1 as f32);
    let end = at(to.0 as f32, to.1 as f32);
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::none());
    cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
    cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap())
}

#[cfg(unix)]
#[gpui::test]
fn terminal_mouse_copy_and_right_paste_use_the_native_pty(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, point, px, size};
    use rift_core::ShellSession;
    use std::time::{Duration, Instant};
    let root = tempfile::tempdir().unwrap();
    let (view, cx) = cx.add_window_view(|window, cx| {
        let app = RiftApp::new(ProfileStore::new_in_memory(), cx);
        window.focus(&app.focus_handle(cx), cx);
        app
    });
    cx.simulate_resize(size(px(900.), px(600.)));
    view.update(cx, |app, cx| {
        app.open_embedded_local_terminal(
            "clipboard".into(),
            rift_core::LocalTerminalConfig {
                shell: Some("/bin/sh".into()),
                args: vec!["-c".into(), "stty raw -echo && printf '\\033[?2004hREADY 运维 user@node:2222' && exec cat > received".into()],
                working_dir: Some(root.path().to_owned()),
                ..Default::default()
            },
        );
        cx.notify();
    });
    wait_for_terminal(&view, cx, "READY 运维 user@node:2222");
    // The canvas slides inside the viewport on entry. Resolve the final
    // layout before targeting exact columns from the viewport's origin.
    cx.executor().advance_clock(Duration::from_millis(350));
    view.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    let screen = view.read_with(cx, |app, _| {
        let rift_app::TabKind::LocalTerminal { session, .. } = &app.active_tab().unwrap().kind
        else {
            panic!()
        };
        session.snapshot()
    });
    assert!(screen.bracketed_paste);
    assert_eq!(drag_text(cx, &screen, (0, 6), (0, 10)), "运维");
    let bounds = cx.debug_bounds("terminal-viewport").unwrap();
    let cell = (bounds.size.width - px(32.)) / f32::from(screen.cols);
    let at = point(
        bounds.left() + px(16.) + cell * 14.3,
        bounds.top() + px(20.),
    );
    let click = |cx: &mut gpui::VisualTestContext, button, click_count, modifiers| {
        cx.simulate_event(MouseDownEvent {
            position: at,
            button,
            click_count,
            modifiers,
            first_mouse: false,
        });
        cx.simulate_event(MouseUpEvent {
            position: at,
            button,
            click_count,
            modifiers,
        });
        cx.run_until_parked();
    };
    click(cx, MouseButton::Right, 1, Modifiers::none());
    assert!(cx.debug_bounds("workspace-popup").is_none());
    let expected = "\x1b[200~运维\x1b[201~";
    let read = || std::fs::read_to_string(root.path().join("received")).unwrap_or_default();
    let deadline = Instant::now() + Duration::from_secs(4);
    while read() != expected {
        assert!(
            Instant::now() < deadline,
            "unexpected terminal input {:?}",
            read()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    click(cx, MouseButton::Left, 2, Modifiers::none());
    assert_eq!(
        cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap()),
        "user@node:2222"
    );
    click(cx, MouseButton::Left, 3, Modifiers::none());
    assert_eq!(
        cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap()),
        "READY 运维 user@node:2222"
    );
    click(
        cx,
        MouseButton::Right,
        1,
        Modifiers {
            shift: true,
            ..Modifiers::none()
        },
    );
    assert!(cx.debug_bounds("term-copy-output").is_some());
    assert_eq!(read(), expected);
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn selected_cd_argument_is_replaced_at_the_selection_not_the_shell_cursor(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton};
    // Use a two-line theme's input glyph, with the caret after the entire argument.
    let (_root, view, cx) = shell_with_prompt(cx, "/bin/zsh", &["-dfi"], "\u{f432} ");
    wait_for_command(&view, cx, "\u{f432} ", 0, 2);
    let before = "cd 12312312312asd321123123dasdas";
    cx.simulate_input(before);
    let screen = wait_for_command(
        &view,
        cx,
        &format!("\u{f432} {before}"),
        0,
        before.len() as u16 + 2,
    );
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(350));
    view.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    cx.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("paste".into())));
    let left = 2 + "cd 123123".len();
    let right = left + "12312asd3".len();
    assert_eq!(drag_text(cx, &screen, (0, left), (0, right)), "paste");
    cx.simulate_keystrokes("n e w");
    let edited = wait_for_command(
        &view,
        cx,
        "\u{f432} cd 123123new21123123dasdas",
        0,
        (left + 3) as u16,
    );
    assert_eq!(drag_text(cx, &edited, (0, left + 3), (0, left)), "paste");
    view.update_in(cx, |app, w, cx| {
        app.replace_and_mark_text_in_range(None, "zhong", Some(5..5), w, cx);
    });
    wait_for_command(
        &view,
        cx,
        "\u{f432} cd 123123new21123123dasdas",
        0,
        (left + 3) as u16,
    );
    view.update_in(cx, |app, w, cx| {
        app.replace_text_in_range(None, "中文", w, cx);
        app.unmark_text(w, cx);
    });
    let edited = wait_for_command(
        &view,
        cx,
        "\u{f432} cd 123123中文21123123dasdas",
        0,
        (left + 4) as u16,
    );
    assert_eq!(drag_text(cx, &edited, (0, left), (0, left + 4)), "paste");
    let pos = cx.debug_bounds("terminal-viewport").unwrap().center();
    cx.simulate_mouse_down(pos, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(pos, MouseButton::Right, Modifiers::none());
    let edited = wait_for_command(
        &view,
        cx,
        "\u{f432} cd 123123paste21123123dasdas",
        0,
        (left + 5) as u16,
    );
    // Let the PTY advance without painting another frame. A replacement
    // meant for the old text must not become an insertion at the new caret.
    assert_eq!(drag_text(cx, &edited, (0, left), (0, left + 5)), "paste");
    view.update_in(cx, |app, w, cx| {
        use rift_core::ShellSession;
        use std::time::{Duration, Instant};
        let tab = app.active_tab().unwrap();
        let rift_app::TabKind::LocalTerminal { session, .. } = &tab.kind else {
            unreachable!()
        };
        tab.write_terminal_bytes(b"!").unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while !session.snapshot().lines[0].contains("paste!") {
            assert!(Instant::now() < deadline, "PTY did not update");
            std::thread::sleep(Duration::from_millis(10));
        }
        app.replace_text_in_range(None, "stale", w, cx);
        assert!(app.status_message().contains("重新选择"));
    });
    wait_for_command(
        &view,
        cx,
        "\u{f432} cd 123123paste!21123123dasdas",
        0,
        (left + 6) as u16,
    );
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn command_selection_preserves_paste_and_commits_ime_once(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton};
    let (_root, view, cx) = editing_shell(cx, "/bin/zsh", &["-dfi"]);
    wait_for_command(&view, cx, "❯ ", 0, 2);
    cx.simulate_input("echo abc end");
    let screen = wait_for_command(&view, cx, "❯ echo abc end", 0, 14);
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(350));
    view.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    cx.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("xx".into())));
    assert_eq!(drag_text(cx, &screen, (0, 10), (0, 7)), "xx");
    let pos = cx.debug_bounds("terminal-viewport").unwrap().center();
    cx.simulate_mouse_down(pos, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(pos, MouseButton::Right, Modifiers::none());
    wait_for_command(&view, cx, "❯ echo xx end", 0, 9);
    assert_eq!(drag_text(cx, &screen, (0, 7), (0, 9)), "xx");
    view.update_in(cx, |app, window, cx| {
        app.replace_and_mark_text_in_range(None, "zhong", Some(5..5), window, cx);
        app.replace_and_mark_text_in_range(None, "中文", Some(2..2), window, cx);
    });
    wait_for_command(&view, cx, "❯ echo xx end", 0, 9);
    view.update_in(cx, |app, window, cx| {
        app.replace_text_in_range(None, "中文", window, cx);
        app.unmark_text(window, cx);
    });
    wait_for_command(&view, cx, "❯ echo 中文 end", 0, 11);
    assert_eq!(drag_text(cx, &screen, (0, 11), (0, 7)), "xx");
    cx.simulate_keystrokes("cmd-v");
    wait_for_command(&view, cx, "❯ echo xx end", 0, 9);
}

#[cfg(target_os = "macos")]
#[gpui::test]
fn backspace_joins_the_unselected_ends_of_a_multiline_zsh_paste(cx: &mut TestAppContext) {
    use std::time::Duration;

    let (_root, view, cx) = editing_shell(cx, "/bin/zsh", &["-dfi"]);
    let original = wait_for_command(&view, cx, "❯ ", 0, 2);
    cx.simulate_resize(gpui::size(gpui::px(780.), gpui::px(540.)));
    cx.run_until_parked();
    let first = wait_for_command(&view, cx, "❯ ", 0, 2);
    assert!(first.cols < original.cols);
    assert!(first.bracketed_paste);
    let prefix = r#"  -H "Sample: "#;
    let selected = "duplicate \\\n  -H \"多余\" \\\n  -H \"C";
    let paste = format!("echo sample \\\n{prefix}{selected}\" \\\n  '中文'\nend");
    cx.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string(paste.clone())));
    cx.simulate_keystrokes("cmd-v");
    let before = wait_for_command(&view, cx, &format!("❯ {}", paste.replace('\n', "")), 5, 3);
    assert_eq!(before.bracketed_paste_start, Some((0, 2)));
    cx.executor().advance_clock(Duration::from_millis(350));
    view.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    assert_eq!(drag_text(cx, &first, (1, prefix.len()), (3, 7)), paste);
    cx.simulate_keystrokes("ctrl-shift-c");
    assert!(dispatch_native_key(cx, "backspace", "\x7f"));
    let expected = format!("❯ echo sample \\{prefix}\" \\  '中文'end");
    let after = wait_for_command(&view, cx, &expected, 1, prefix.len() as u16);
    assert_eq!(after.lines[1].trim_end(), format!("{prefix}\" \\"));
    assert_eq!(after.lines[2], "  '中文'");
    assert_eq!(
        cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap()),
        selected
    );
    cx.simulate_input("OK");
    wait_for_command(
        &view,
        cx,
        &expected.replace(prefix, &format!("{prefix}OK")),
        1,
        prefix.len() as u16 + 2,
    );

    // The caret is now above the selection. Don't count the spaces ZLE
    // used to clear the previous, longer line as part of the buffer.
    assert_eq!(drag_text(cx, &first, (2, 7), (2, 3)), selected);
    assert!(dispatch_native_key(cx, "delete", "\u{f728}"));
    let edited = expected
        .replace(prefix, &format!("{prefix}OK"))
        .replace("中文", "");
    wait_for_command(&view, cx, &edited, 2, 3);
    cx.simulate_input("新");
    wait_for_command(&view, cx, &edited.replace("''", "'新'"), 2, 5);
    // A normal Backspace after the selection was consumed erases one glyph.
    assert!(dispatch_native_key(cx, "backspace", "\x7f"));
    wait_for_command(&view, cx, &edited, 2, 3);

    // Select a previous command with the same prompt while a new one
    // is being edited. Neither key should fall through to the live caret.
    cx.simulate_keystrokes("ctrl-c");
    wait_for_terminal(&view, cx, "❯");
    cx.simulate_input("keep");
    wait_for_terminal(&view, cx, "❯ keep");
    cx.run_until_parked();
    assert_eq!(drag_text(cx, &first, (0, 2), (0, 6)), "echo");
    assert!(dispatch_native_key(cx, "backspace", "\x7f"));
    assert!(dispatch_native_key(cx, "delete", "\u{f728}"));
    cx.simulate_input("!");
    wait_for_terminal(&view, cx, "❯ keep!");
}

#[cfg(unix)]
#[gpui::test]
#[ignore = "requires loopback SSH server"]
fn ssh_system_icon_is_learned_once_per_login_and_cached_for_the_library(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, px, size};
    use rift_app::TabKind;
    use rift_core::{
        ConnectionConfig, ConnectionProfile, SettingsStore, ShellSession, SshAuth, SshConfig,
    };
    use std::time::{Duration, Instant};
    let svc = fixtures::start(false);
    let prefs = svc.base.join("settings.toml");
    let release = svc.base.join("a.os-release");
    // Reproduce the generic Linux hint stored by versions before 0.2.2.
    std::fs::write(&release, "ID=linux\n").unwrap();
    let mut store = ProfileStore::new_in_memory();
    store
        .add(ConnectionProfile::new(
            "machine",
            "ops@server.example",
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
    let (view, cx) = cx.add_window_view(|window, cx| {
        let mut app = RiftApp::with_dependencies(
            store,
            SettingsStore::load_or_default(&prefs).unwrap(),
            std::sync::Arc::new(rift_desktop::SystemTerminalLauncher),
            cx,
        );
        app.set_ssh_options(rift_desktop::SshOptions {
            isolated_hosts: Some(svc.base.join("pretrusted")),
        });
        window.focus(&app.focus_handle(cx), cx);
        app
    });
    cx.simulate_resize(size(px(1180.), px(660.)));
    cx.run_until_parked();
    let click = |cx: &mut gpui::VisualTestContext, id: &'static str| {
        let at = cx.debug_bounds(id).expect(id).center();
        cx.simulate_click(at, Modifiers::none());
        cx.run_until_parked();
    };
    let count = |name: &str| {
        std::fs::read_to_string(svc.base.join(name))
            .unwrap_or_default()
            .lines()
            .count()
    };
    assert_eq!(count("a.logins"), 0);
    assert!(cx.debug_bounds("host-system-linux").is_none());
    click(cx, "open-machine");
    for n in 1..=2 {
        let deadline = Instant::now() + Duration::from_secs(10);
        let badge = if n == 1 {
            "host-system-linux"
        } else {
            "host-system-arch"
        };
        while count("a.os-checks") < n || cx.debug_bounds(badge).is_none() {
            cx.executor().advance_clock(Duration::from_millis(120));
            cx.run_until_parked();
            assert!(
                Instant::now() < deadline,
                "waiting for login {n} and {badge}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        wait_for_terminal(&view, cx, "SSH 测试会话已就绪");
        assert_eq!(count("a.os-checks"), n);
        assert_eq!(count("a.logins"), n);
        assert_eq!(count("a.shells"), n);
        view.read_with(cx, |app, _| {
            let TabKind::LocalTerminal { session, .. } = &app.active_tab().unwrap().kind else {
                unreachable!()
            };
            let screen = session.snapshot().lines.join("\n");
            assert!(!screen.contains("uname") && !screen.contains("ID="));
            assert_eq!(app.tabs().len(), n);
        });
        if n == 1 {
            std::fs::write(&release, "ID=cachyos\nID_LIKE=arch\n").unwrap();
            let at = cx.debug_bounds("tab-select-1").unwrap().center();
            cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
            cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
            cx.run_until_parked();
            click(cx, "tab-menu-duplicate");
        }
    }
    view.read_with(cx, |app, _| {
        let a = app.tabs()[0].ssh_session().unwrap();
        let b = app.tabs()[1].ssh_session().unwrap();
        assert_ne!(a, b);
    });
    assert_eq!(
        count("a.hardware-checks"),
        2,
        "once per login, together with os-release"
    );
    click(cx, "show-connections");
    click(cx, "library-list");
    for id in [
        "host-cpu-machine-EPYC 7763 64C 128T",
        "host-gpu-machine-GeForce RTX 4090 ×2",
        "host-memory-machine-1.1 TB DDR4",
        "host-disk-machine-2 TB",
        "host-latency-machine",
    ] {
        assert!(cx.debug_bounds(id).is_some(), "missing {id}");
    }
    click(cx, "profile-more-machine");
    click(cx, "details-machine");
    let modal = cx.debug_bounds("profile-details").unwrap();
    assert!(modal.top() >= gpui::px(0.) && modal.bottom() <= gpui::px(660.));
    assert!(cx.debug_bounds("details-value-0-0").is_some());
    assert!(cx.debug_bounds("details-value-1-0").is_some());
    for slot in [
        "details-value-2-0",
        "details-value-2-1",
        "details-value-2-2",
        "details-value-2-3",
    ] {
        assert!(
            cx.debug_bounds(slot).is_some(),
            "missing disk detail {slot}"
        );
    }
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("profile-details").is_none());
    assert_eq!(count("a.hardware-checks"), 2);
    click(cx, "filter-menu");
    click(cx, "filter-s3");
    assert!(cx.debug_bounds("host-cpu-machine").is_none());
    click(cx, "filter-menu");
    click(cx, "filter-all");
    assert!(
        cx.debug_bounds("host-cpu-machine-EPYC 7763 64C 128T")
            .is_some()
    );
    for _ in 0..3 {
        cx.executor().advance_clock(Duration::from_secs(30));
        cx.run_until_parked();
        click(cx, "library-grid");
        click(cx, "library-list");
    }
    assert_eq!(count("a.os-checks"), 2);
    assert_eq!(
        count("a.hardware-checks"),
        2,
        "view changes and time never reprobe a host"
    );
    assert_eq!(count("a.logins"), 2);
    assert_eq!(count("a.shells"), 2);
    // A manual refresh uses one additional channel on the last open
    // session, without a new login, PTY or latency measurement in settings.
    let last_rtt = SettingsStore::load_from_path(&prefs)
        .unwrap()
        .settings()
        .ssh_hardware
        .values()
        .next()
        .unwrap()
        .last_rtt_ms;
    click(cx, "profile-more-machine");
    click(cx, "details-machine");
    // Replace a legacy DIMM-based estimate with the kernel total over the
    // existing SSH transport, even though no other hardware changed.
    std::fs::write(svc.base.join("a.mem-total-kib"), "2104533975").unwrap();
    click(cx, "details-refresh");
    let deadline = Instant::now() + Duration::from_secs(10);
    while count("a.hardware-checks") < 3 || cx.debug_bounds("details-refresh").is_none() {
        cx.executor().advance_clock(Duration::from_millis(120));
        cx.run_until_parked();
        assert!(Instant::now() < deadline, "waiting for manual refresh");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(count("a.hardware-checks"), 3);
    assert_eq!(count("a.logins"), 2);
    assert_eq!(count("a.shells"), 2);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("host-memory-machine-1.96 TiB DDR4")
            .is_some()
    );
    assert!(cx.debug_bounds("host-memory-machine-1.1 TB DDR4").is_none());
    click(cx, "library-grid");
    click(cx, "tab-select-2");
    view.read_with(cx, |app, _| {
        let TabKind::LocalTerminal { session, .. } = &app.active_tab().unwrap().kind else {
            unreachable!()
        };
        assert!(session.is_alive());
        let screen = session.snapshot().lines.join("\n");
        assert!(
            !screen.contains("rift-host-info")
                && !screen.contains("rift-hardware")
                && !screen.contains("EPYC")
        );
    });
    click(cx, "tab-close-2");
    assert_eq!(view.read_with(cx, |app, _| app.active_tab().unwrap().id), 1);
    click(cx, "tab-close-1");
    assert!(cx.debug_bounds("host-system-arch").is_some());
    click(cx, "library-list");
    assert!(cx.debug_bounds("host-system-arch").is_some());
    assert_eq!(count("a.logins"), 2);
    let saved = SettingsStore::load_from_path(&prefs).unwrap();
    assert_eq!(
        saved
            .settings()
            .ssh_systems
            .values()
            .next()
            .map(String::as_str),
        Some("arch")
    );
    assert_eq!(saved.settings().ssh_hardware.len(), 1);
    let details = saved.settings().ssh_hardware.values().next().unwrap();
    assert_eq!(details.cpu, "AMD EPYC 7763 64-Core Processor");
    assert_eq!(details.gpu, "NVIDIA GeForce RTX 4090 ×2");
    assert_eq!(details.memory, "1.96 TiB · DDR4");
    assert!(
        cx.debug_bounds("host-cpu-machine-EPYC 7763 64C 128T")
            .is_some()
    );
    assert_eq!(details.drives.count(), 2);
    assert_eq!(details.drives.ssd, 2);
    assert!(details.drives.raid.contains("RAID 1"));
    assert!(last_rtt.is_some());
    assert_eq!(details.last_rtt_ms, last_rtt);
    assert!(cx.debug_bounds("host-latency-machine").is_some());
    click(cx, "profile-more-machine");
    click(cx, "details-machine");
    assert!(cx.debug_bounds("profile-details").is_some());
    assert!(cx.debug_bounds("details-refresh").is_none());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(count("a.hardware-checks"), 3);
    assert_eq!(count("a.logins"), 2);
    let raw = std::fs::read_to_string(&prefs).unwrap();
    assert!(!raw.contains("127.0.0.1") && !raw.contains("fixture"));
    assert!(raw.contains("last_rtt_ms"));
    assert!(raw.contains("ssd = 2"));
    view.update(cx, |app, _| app.delete_profile("machine"));
    let after_delete = SettingsStore::load_from_path(&prefs).unwrap();
    assert!(after_delete.settings().ssh_hardware.is_empty());
    assert!(after_delete.settings().ssh_systems.is_empty());
}

#[cfg(unix)]
#[gpui::test]
#[ignore = "requires loopback SSH server"]
fn ssh_receives_the_edited_command_only_on_enter(cx: &mut TestAppContext) {
    use gpui::{px, size};
    use rift_core::{ConnectionConfig, ConnectionProfile, ShellSession, SshAuth, SshConfig};
    use std::time::{Duration, Instant};

    let svc = fixtures::start(false);
    let profile = ConnectionProfile::new(
        "edit-target",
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
    cx.simulate_resize(size(px(870.), px(540.)));
    view.update_in(cx, |app, window, cx| {
        app.set_ssh_options(rift_desktop::SshOptions {
            isolated_hosts: Some(svc.base.join("pretrusted")),
        });
        app.open_profile_async(profile, cx);
        window.focus(&app.focus_handle(cx), cx);
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    while !view.read_with(cx, |a, _| {
        a.active_tab().is_some_and(|t| t.ssh_session().is_some())
    }) {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        assert!(Instant::now() < deadline, "SSH did not connect");
        std::thread::sleep(Duration::from_millis(20));
    }
    wait_for_terminal(&view, cx, "SSH 测试会话已就绪");
    for (request, prompt) in [
        (b"ls\r".as_slice(), "fixture@build:/src$ "),
        (b"ll-zh\r".as_slice(), "◈ "),
    ] {
        view.read_with(cx, |app, _| {
            app.active_tab()
                .unwrap()
                .write_terminal_bytes(request)
                .unwrap()
        });
        wait_for_terminal(&view, cx, prompt.trim_end());
        cx.simulate_input("rift-extra-pture");
        wait_for_terminal(&view, cx, &format!("{prompt}rift-extra-pture"));
        cx.executor().advance_clock(Duration::from_millis(400));
        view.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        let snapshot = |cx: &mut gpui::VisualTestContext| {
            view.read_with(cx, |app, _| {
                let rift_app::TabKind::LocalTerminal { session, .. } =
                    &app.active_tab().unwrap().kind
                else {
                    unreachable!()
                };
                session.snapshot()
            })
        };
        let screen = snapshot(cx);
        let row = usize::from(screen.cursor_row);
        let col = prompt.chars().count() + "rift-".len();
        cx.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("keep".into())));
        assert_eq!(drag_text(cx, &screen, (row, col), (row, col + 6)), "keep");
        cx.simulate_input("ca");
        wait_for_terminal(&view, cx, &format!("{prompt}rift-capture"));
        let pending = snapshot(cx);
        assert_eq!(usize::from(pending.cursor_row), row);
        assert_eq!(usize::from(pending.cursor_col), col + 2);
        assert!(!pending.lines.iter().any(|s| s.contains("SSH_IO_OK")));
        assert!(dispatch_native_key(cx, "enter", "\r"));
        wait_for_terminal(&view, cx, "SSH_IO_OK");
    }
}

#[cfg(unix)]
#[gpui::test]
fn mouse_selection_survives_wheel_jumps_and_autoscrolls_until_release(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, ScrollDelta, ScrollEvent, point, px, size};
    use rift_core::ShellSession;
    use std::time::Duration;
    let (view, cx) = cx.add_window_view(|window, cx| {
        let app = RiftApp::new(ProfileStore::new_in_memory(), cx);
        window.focus(&app.focus_handle(cx), cx);
        app
    });
    cx.simulate_resize(size(px(870.), px(540.)));
    view.update(cx, |app, cx| {
        app.open_embedded_local_terminal(
            "history".into(),
            rift_core::LocalTerminalConfig {
                shell: Some("/bin/sh".into()),
                args: vec!["-c".into(), r#"i=0; while [ "$i" -lt 140 ]; do printf 'row%03d\n' "$i"; i=$((i+1)); done; printf READY; exec cat"#.into()],
                ..Default::default()
            },
        );
        cx.notify()
    });
    wait_for_terminal(&view, cx, "READY");
    let screen = |cx: &mut gpui::VisualTestContext| {
        view.read_with(cx, |app, _| {
            let rift_app::TabKind::LocalTerminal { session, .. } = &app.active_tab().unwrap().kind
            else {
                panic!("missing shell")
            };
            session.snapshot()
        })
    };
    let clipboard = |cx: &mut gpui::VisualTestContext| {
        cx.update(|_, cx| {
            cx.read_from_clipboard()
                .and_then(|c| c.text())
                .unwrap_or_default()
        })
    };
    let wheel = |cx: &mut gpui::VisualTestContext, position, lines: f32| {
        cx.simulate_event(ScrollEvent {
            position,
            delta: ScrollDelta::Lines(point(0., lines)),
            ..Default::default()
        });
        cx.run_until_parked();
    };
    let tick = |cx: &mut gpui::VisualTestContext| {
        cx.executor().advance_clock(Duration::from_millis(50));
        cx.run_until_parked();
    };
    // The page entrance offsets the canvas horizontally for its first frames.
    // Sample coordinates after the final layout so column six is exact.
    cx.executor().advance_clock(Duration::from_millis(350));
    view.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    let viewport = cx.debug_bounds("terminal-viewport").unwrap();
    let first = screen(cx);
    let cw = (viewport.size.width - px(32.)) / f32::from(first.cols);
    let lh = px((f32::from(viewport.size.height - px(24.)) / f32::from(first.rows)).floor());
    let at = |r: f32, c: f32| {
        point(
            viewport.left() + px(16.) + cw * c,
            viewport.top() + px(12.) + lh * (r + 0.5),
        )
    };
    let start = at(8., 6.);
    let end = at(4., 0.);
    let expected = |from: usize, to: usize| {
        (from..=to)
            .map(|n| format!("row{n:03}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
    wheel(cx, end, 60.);
    wheel(cx, end, -7.);
    let moved = screen(cx);
    assert_eq!(moved.scrollback_offset, 53);
    cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    let text = expected(moved.first_row + 4, first.first_row + 8);
    assert_eq!(clipboard(cx), text);
    wheel(cx, end, 500.);
    assert_eq!(screen(cx).first_row, 0);
    cx.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("other".into())));
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-c"
    } else {
        "ctrl-shift-c"
    });
    assert_eq!(clipboard(cx), text);
    wheel(cx, end, -500.);
    tick(cx);
    tick(cx);
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    let edge = point(end.x, viewport.top() - px(5.));
    cx.simulate_mouse_move(edge, MouseButton::Left, Modifiers::none());
    for _ in 0..8 {
        tick(cx)
    }
    let up = screen(cx);
    assert!(up.scrollback_offset >= 8);
    cx.simulate_mouse_up(edge, MouseButton::Left, Modifiers::none());
    tick(cx);
    assert_eq!(screen(cx).first_row, up.first_row);
    assert_eq!(clipboard(cx), expected(up.first_row, first.first_row + 8));
    cx.simulate_mouse_down(at(2., 0.), MouseButton::Left, Modifiers::none());
    let lower = point(start.x, viewport.bottom() - px(1.));
    cx.simulate_mouse_move(lower, MouseButton::Left, Modifiers::none());
    for _ in 0..3 {
        tick(cx)
    }
    let back = screen(cx);
    assert!(back.scrollback_offset < up.scrollback_offset);
    cx.simulate_mouse_up(lower, MouseButton::Left, Modifiers::none());
    tick(cx);
    assert_eq!(
        clipboard(cx),
        expected(
            up.first_row + 2,
            back.first_row + usize::from(back.rows) - 1
        )
    );
    assert_eq!(screen(cx).first_row, back.first_row);
}
