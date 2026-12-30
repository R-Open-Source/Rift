//! Exercise the real GPUI drag targets and raw PTYs in a temporary directory.
#![cfg(unix)]
use MouseButton::{Left, Middle, Right};
use gpui::{
    Bounds, Entity, Focusable, Modifiers, MouseButton, Pixels, Point, ScrollDelta, ScrollEvent,
    TestAppContext, VisualTestContext, point, px, size,
};
use rift_app::{RiftApp, TabKind};
use rift_core::{LocalTerminalConfig, ProfileStore, ShellSession};
use std::{
    fs, thread,
    time::{Duration, Instant},
};

fn settle(view: &Entity<RiftApp>, cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(330));
    view.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
}

#[track_caller]
fn wait_for(
    view: &Entity<RiftApp>,
    cx: &mut VisualTestContext,
    condition: impl Fn(&RiftApp) -> bool,
) {
    let until = Instant::now() + Duration::from_secs(6);
    loop {
        settle(view, cx);
        if view.read_with(cx, |app, _| condition(app)) {
            // An output thread may have delivered the marker after the last draw.
            settle(view, cx);
            return;
        }
        assert!(
            Instant::now() < until,
            "terminal did not reach the requested state {:?}",
            view.read_with(cx, |app, _| {
                let s = active_screen(app);
                (
                    s.mouse_tracking,
                    s.cols,
                    s.rows,
                    s.lines[0].chars().take(45).collect::<String>(),
                )
            })
        );
        thread::sleep(Duration::from_millis(15));
    }
}

fn open<'a>(
    cx: &'a mut TestAppContext,
    commands: &[&str],
) -> (
    tempfile::TempDir,
    Entity<RiftApp>,
    &'a mut VisualTestContext,
) {
    let root = tempfile::tempdir().unwrap();
    let (view, cx) = cx.add_window_view(|w, cx| {
        let app = RiftApp::new(ProfileStore::new_in_memory(), cx);
        w.focus(&app.focus_handle(cx), cx);
        app
    });
    cx.simulate_resize(size(px(1150.), px(744.)));
    for (i, command) in commands.iter().enumerate() {
        view.update(cx, |app, cx| {
            app.open_embedded_local_terminal(
                format!("pane-{}", i + 1),
                LocalTerminalConfig {
                    shell: Some("/bin/sh".into()),
                    args: vec!["-c".into(), format!("stty raw -echo && {command}")],
                    working_dir: Some(root.path().into()),
                    env: [
                        ("HOME".into(), root.path().display().to_string()),
                        ("XDG_CONFIG_HOME".into(), root.path().display().to_string()),
                    ]
                    .into(),
                    ..Default::default()
                },
            );
            cx.notify();
        });
        wait_for(&view, cx, |app| {
            let TabKind::LocalTerminal { session, .. } = &app.active_tab().unwrap().kind else {
                return false;
            };
            session.snapshot().lines.concat().contains("READY")
        });
    }
    (root, view, cx)
}

fn rect(cx: &mut VisualTestContext, id: &'static str) -> Bounds<Pixels> {
    cx.debug_bounds(id)
        .unwrap_or_else(|| panic!("missing {id}"))
}
fn click(cx: &mut VisualTestContext, id: &'static str) {
    let p = rect(cx, id).center();
    cx.simulate_click(p, Modifiers::none());
    cx.run_until_parked();
}
fn drag(
    cx: &mut VisualTestContext,
    from: &'static str,
    to: Point<Pixels>,
    preview: Option<&'static str>,
) {
    let start = rect(cx, from).center();
    cx.simulate_mouse_down(start, Left, Modifiers::none());
    cx.simulate_mouse_move(
        point(start.x + px(4.), start.y + px(9.)),
        Left,
        Modifiers::none(),
    );
    cx.run_until_parked();
    cx.simulate_mouse_move(to, Left, Modifiers::none());
    cx.run_until_parked();
    if let Some(selector) = preview {
        let target = rect(cx, selector);
        assert!(target.contains(&to), "{target:?} {to:?}");
    }
    cx.simulate_mouse_up(to, Left, Modifiers::none());
    cx.run_until_parked();
}
fn pids(app: &RiftApp) -> Vec<u32> {
    app.tabs()
        .iter()
        .filter_map(|t| {
            if let TabKind::LocalTerminal { session, .. } = &t.kind {
                session.process_id()
            } else {
                None
            }
        })
        .collect()
}

const FIRST: &str = "printf 'READY one'; exec cat > one";
const SECOND: &str = "printf 'READY two'; exec cat > two";
const MOUSE: &str =
    r"printf '\033[?1049h\033[?1002h\033[?1015h\033[?1006hREADY mouse'; exec cat > mouse";

const THIRD: &str = "printf 'READY third'; exec cat > three";

fn start_tab_drag(cx: &mut VisualTestContext, from: &'static str, to: Point<Pixels>) {
    let start = rect(cx, from).center();
    cx.simulate_mouse_down(start, Left, Modifiers::none());
    cx.simulate_mouse_move(start + point(px(6.), px(2.)), Left, Modifiers::none());
    cx.run_until_parked();
    cx.simulate_mouse_move(to, Left, Modifiers::none());
    cx.run_until_parked();
}

fn toggle_navigation(view: &Entity<RiftApp>, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-b"
    } else {
        "ctrl-shift-b"
    });
    settle(view, cx);
}

#[gpui::test]
fn dragging_tabs_reorders_both_bars_and_shortcuts_without_switching_shells(
    cx: &mut TestAppContext,
) {
    let (root, view, cx) = open(cx, &[FIRST, SECOND, THIRD]);
    let original = view.read_with(cx, |app, _| pids(app));
    click(cx, "tab-select-2");
    let first = rect(cx, "tab-select-1");
    let to = point(first.left() + px(24.), first.center().y);
    start_tab_drag(cx, "tab-select-3", to);
    assert!(rect(cx, "tab-insert-1").center().x < first.left() + px(4.));
    assert!(cx.debug_bounds("pane-preview-2").is_none());
    cx.simulate_mouse_up(to, Left, Modifiers::none());
    settle(&view, cx);
    assert!(rect(cx, "tab-select-3").left() < rect(cx, "tab-select-1").left());
    assert_eq!(view.read_with(cx, |app, _| app.active_tab().unwrap().id), 2);
    assert!(cx.debug_bounds("tab-insert-1").is_none());
    cx.simulate_input("still-two");
    wait_for(&view, cx, |_| {
        fs::read(root.path().join("two")).is_ok_and(|b| b == b"still-two")
    });
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-1"
    } else {
        "ctrl-shift-1"
    });
    settle(&view, cx);
    assert_eq!(view.read_with(cx, |app, _| app.active_tab().unwrap().id), 3);
    toggle_navigation(&view, cx);
    assert!(rect(cx, "tab-select-3").top() < rect(cx, "tab-select-1").top());
    let second = rect(cx, "tab-select-2");
    let to = point(second.center().x, second.bottom() - px(5.));
    start_tab_drag(cx, "tab-select-3", to);
    assert!(rect(cx, "tab-insert-2").center().y > second.bottom() - px(4.));
    cx.simulate_mouse_up(to, Left, Modifiers::none());
    settle(&view, cx);
    assert!(rect(cx, "tab-select-3").top() > rect(cx, "tab-select-2").top());
    toggle_navigation(&view, cx);
    assert!(rect(cx, "tab-select-3").left() > rect(cx, "tab-select-2").left());
    assert_eq!(view.read_with(cx, |app, _| pids(app)), original);
    assert!(cx.debug_bounds("pane-divider-1").is_none());
}

#[gpui::test]
fn close_button_press_never_starts_a_tab_drag_or_selects_its_parent(cx: &mut TestAppContext) {
    let (_root, view, cx) = open(cx, &[FIRST, SECOND]);
    let active = view.read_with(cx, |app, _| app.active_tab().unwrap().id);
    assert_eq!(active, 2);
    let original = view.read_with(cx, |app, _| pids(app));
    for _ in 0..2 {
        let tab = rect(cx, "tab-select-1");
        let close = rect(cx, "tab-close-1");
        let other = rect(cx, "tab-select-2");
        for target in [other.center(), rect(cx, "terminal-viewport").center()] {
            start_tab_drag(cx, "tab-close-1", target);
            assert!(cx.debug_bounds("pane-preview-2").is_none());
            assert!(cx.debug_bounds("tab-insert-2").is_none());
            cx.simulate_mouse_up(target, Left, Modifiers::none());
            settle(&view, cx);
            assert_eq!(
                view.read_with(cx, |app, _| app.active_tab().unwrap().id),
                active
            );
            assert_eq!(view.read_with(cx, |app, _| pids(app)), original);
            assert_eq!(rect(cx, "tab-select-1"), tab);
            assert_eq!(rect(cx, "tab-close-1"), close);
            assert!(cx.debug_bounds("pane-divider-1").is_none());
        }
        toggle_navigation(&view, cx);
    }
    click(cx, "tab-close-1");
    settle(&view, cx);
    assert!(cx.debug_bounds("tab-close-1").is_none());
    assert_eq!(
        view.read_with(cx, |app, _| app.active_tab().unwrap().id),
        active
    );
    assert_eq!(view.read_with(cx, |app, _| app.tabs().len()), 1);
}

#[gpui::test]
fn split_tabs_stay_joined_move_as_one_and_reorder_their_panes(cx: &mut TestAppContext) {
    let (_root, view, cx) = open(cx, &[FIRST, SECOND, THIRD]);
    let original = view.read_with(cx, |app, _| pids(app));
    let full = rect(cx, "terminal-viewport");
    drag(
        cx,
        "tab-select-1",
        point(full.right() - px(60.), full.center().y),
        Some("pane-preview-3"),
    );
    settle(&view, cx);
    // The existing target keeps its location. The former middle tab cannot
    // separate the two members of a split.
    let left = rect(cx, "tab-select-3");
    let right = rect(cx, "tab-select-1");
    assert!(rect(cx, "tab-select-2").right() < left.left());
    assert_eq!(left.right(), right.left());
    let single = rect(cx, "tab-select-2");
    drag(
        cx,
        "tab-select-1",
        point(single.left() + px(15.), single.center().y),
        None,
    );
    settle(&view, cx);
    assert!(rect(cx, "tab-select-1").right() < rect(cx, "tab-select-2").left());
    assert_eq!(
        rect(cx, "tab-select-3").right(),
        rect(cx, "tab-select-1").left()
    );
    let other = rect(cx, "tab-select-3");
    drag(
        cx,
        "tab-select-1",
        point(other.left() + px(24.), other.center().y),
        None,
    );
    settle(&view, cx);
    assert_eq!(
        rect(cx, "tab-select-1").right(),
        rect(cx, "tab-select-3").left()
    );
    assert!(rect(cx, "terminal-pane-1").left() < rect(cx, "terminal-pane-3").left());
    assert_eq!(view.read_with(cx, |app, _| app.active_tab().unwrap().id), 1);
    click(cx, "tab-select-3");
    assert_eq!(view.read_with(cx, |app, _| app.active_tab().unwrap().id), 3);
    assert_eq!(view.read_with(cx, |app, _| pids(app)), original);
    toggle_navigation(&view, cx);
    assert_eq!(
        rect(cx, "tab-select-1").bottom(),
        rect(cx, "tab-select-3").top()
    );
    click(cx, "tab-close-1");
    settle(&view, cx);
    assert!(cx.debug_bounds("pane-divider-1").is_none());
    assert_eq!(view.read_with(cx, |app, _| pids(app)), original[1..]);
    assert_eq!(view.read_with(cx, |app, _| app.active_tab().unwrap().id), 3);
    assert!(rect(cx, "tab-select-3").bottom() < rect(cx, "tab-select-2").top());
}

#[gpui::test]
fn dragging_through_overflow_reveals_hidden_tabs_and_respects_the_pinned_controls(
    cx: &mut TestAppContext,
) {
    let (_root, view, cx) = open(cx, &[FIRST, SECOND, THIRD, FIRST, SECOND, THIRD]);
    cx.simulate_resize(size(px(515.), px(380.)));
    settle(&view, cx);
    let bounds = rect(cx, "workspace-tabs");
    let pinned = rect(cx, "show-transfers");
    assert!(rect(cx, "tab-select-1").left() < bounds.left());
    let to = point(bounds.left() + px(3.), bounds.center().y);
    start_tab_drag(cx, "tab-select-6", to);
    for _ in 0..65 {
        view.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        if rect(cx, "tab-select-1").left() >= bounds.left() {
            break;
        }
    }
    assert_eq!(rect(cx, "tab-insert-1").left(), bounds.left());
    cx.simulate_mouse_up(to, Left, Modifiers::none());
    settle(&view, cx);
    assert_eq!(rect(cx, "tab-select-6").left(), bounds.left());
    assert!(rect(cx, "tab-select-6").right() < rect(cx, "tab-select-1").left());
    assert_eq!(rect(cx, "show-transfers"), pinned);
    assert_eq!(view.read_with(cx, |app, _| app.active_tab().unwrap().id), 6);
    cx.simulate_resize(size(px(1350.), px(480.)));
    settle(&view, cx);
    let tail = rect(cx, "titlebar-drag-area");
    drag(cx, "tab-select-6", tail.center(), None);
    settle(&view, cx);
    assert!(rect(cx, "tab-select-5").right() < rect(cx, "tab-select-6").left());
    // A drop on a fixed navigation button must not switch pages or move it.
    let first = rect(cx, "tab-select-1");
    let pinned = rect(cx, "show-transfers");
    drag(cx, "tab-select-6", pinned.center(), None);
    settle(&view, cx);
    assert_eq!(rect(cx, "tab-select-1"), first);
    assert_eq!(rect(cx, "show-transfers"), pinned);
    assert_eq!(view.read_with(cx, |app, _| app.active_tab().unwrap().id), 6);
}

#[gpui::test]
fn cancelling_a_tab_reorder_preserves_order_and_does_not_type_escape(cx: &mut TestAppContext) {
    let (root, view, cx) = open(cx, &[FIRST, SECOND]);
    let first = rect(cx, "tab-select-1");
    let to = point(first.left() + px(22.), first.center().y);
    start_tab_drag(cx, "tab-select-2", to);
    assert!(cx.debug_bounds("tab-insert-1").is_some());
    cx.simulate_keystrokes("escape");
    cx.simulate_mouse_up(to, Left, Modifiers::none());
    settle(&view, cx);
    assert!(cx.debug_bounds("tab-insert-1").is_none());
    assert_eq!(rect(cx, "tab-select-1"), first);
    cx.simulate_input("ok");
    wait_for(&view, cx, |_| {
        fs::read(root.path().join("two")).is_ok_and(|b| b.ends_with(b"ok"))
    });
    assert_eq!(fs::read(root.path().join("two")).unwrap(), b"ok");
}

#[gpui::test]
fn drag_tab_resize_focus_close_and_detach_preserve_the_existing_shells(cx: &mut TestAppContext) {
    let (root, view, cx) = open(
        cx,
        &[FIRST, SECOND, "printf 'READY third'; exec cat > three"],
    );
    let original = view.read_with(cx, |app, _| pids(app));
    assert_eq!(original.len(), 3);
    let all = rect(cx, "terminal-viewport");
    let right = point(all.right() - px(90.), all.center().y);
    drag(cx, "tab-select-1", right, Some("pane-preview-3"));
    settle(&view, cx);
    assert_eq!(view.read_with(cx, |app, _| pids(app)), original);
    let left_rect = rect(cx, "terminal-pane-3");
    let right_rect = rect(cx, "terminal-pane-1");
    assert!(left_rect.right() <= right_rect.left() + px(1.));
    assert!(right_rect.size.width > all.size.width * 0.45);
    let divider = rect(cx, "pane-divider-1");
    drag(
        cx,
        "pane-divider-1",
        divider.center() + point(px(117.), px(0.)),
        None,
    );
    settle(&view, cx);
    let left = rect(cx, "terminal-pane-3");
    assert!(
        left.size.width > left_rect.size.width + px(70.),
        "{left:?} {left_rect:?}"
    );
    click(cx, "terminal-pane-3");
    cx.simulate_input("left");
    click(cx, "terminal-pane-1");
    cx.simulate_input("right");
    wait_for(&view, cx, |_| {
        fs::read(root.path().join("three")).as_deref().ok() == Some(&b"left"[..])
            && fs::read(root.path().join("one")).as_deref().ok() == Some(&b"right"[..])
    });
    assert!(fs::read(root.path().join("two")).unwrap().is_empty());
    drag(
        cx,
        "tab-select-2",
        point(left.center().x, left.bottom() - px(44.)),
        Some("pane-preview-3"),
    );
    settle(&view, cx);
    assert_eq!(
        rect(cx, "tab-select-3").right(),
        rect(cx, "tab-select-2").left()
    );
    assert_eq!(
        rect(cx, "tab-select-2").right(),
        rect(cx, "tab-select-1").left()
    );
    let top = rect(cx, "terminal-pane-3");
    let bottom = rect(cx, "terminal-pane-2");
    assert!(top.bottom() <= bottom.top() + px(1.));
    assert_eq!(view.read_with(cx, |app, _| pids(app)), original);
    click(cx, "tab-close-2");
    settle(&view, cx);
    assert_eq!(view.read_with(cx, |app, _| app.active_tab().unwrap().id), 3);
    assert!(cx.debug_bounds("pane-divider-2").is_none());
    click(cx, "detach-pane-1");
    settle(&view, cx);
    assert!(cx.debug_bounds("pane-divider-1").is_none());
    assert_eq!(rect(cx, "terminal-viewport").size, all.size);
    assert_eq!(
        view.read_with(cx, |app, _| pids(app)),
        vec![original[0], original[2]]
    );
}

#[gpui::test]
fn dragging_the_active_tab_uses_the_previous_terminal_even_from_the_sidebar(
    cx: &mut TestAppContext,
) {
    let (_root, view, cx) = open(cx, &[FIRST, SECOND]);
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-b"
    } else {
        "ctrl-shift-b"
    });
    settle(&view, cx);
    let area = rect(cx, "terminal-viewport");
    drag(
        cx,
        "tab-select-2",
        point(area.left() + px(81.), area.center().y),
        Some("pane-preview-2"),
    );
    settle(&view, cx);
    assert!(rect(cx, "terminal-pane-2").left() < rect(cx, "terminal-pane-1").left());
    let at = rect(cx, "tab-select-2").center();
    cx.simulate_mouse_down(at, Right, Modifiers::none());
    cx.simulate_mouse_up(at, Right, Modifiers::none());
    cx.run_until_parked();
    click(cx, "tab-menu-detach");
    assert!(cx.debug_bounds("pane-divider-1").is_none());
    assert_eq!(view.read_with(cx, |app, _| app.tabs().len()), 2);
}

#[gpui::test]
fn program_mouse_coordinates_are_local_to_each_pane_and_shift_overrides(cx: &mut TestAppContext) {
    let (root, view, cx) = open(cx, &[MOUSE, SECOND]);
    let area = rect(cx, "terminal-viewport");
    drag(
        cx,
        "tab-select-1",
        point(area.right() - px(14.), area.center().y),
        Some("pane-preview-2"),
    );
    settle(&view, cx);
    click(cx, "terminal-pane-2");
    settle(&view, cx);
    let area = rect(cx, "terminal-viewport-1");
    let start = point(area.left() + px(16.25), area.top() + px(12.25));
    let none = Modifiers::none();
    cx.update(|_, cx| {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string("DO-NOT-PASTE".into()))
    });
    for button in [Left, Middle, Right] {
        cx.simulate_mouse_down(start, button, none);
        cx.run_until_parked();
        cx.simulate_mouse_up(start, button, none);
        cx.run_until_parked();
    }
    cx.simulate_event(ScrollEvent {
        position: start,
        delta: ScrollDelta::Lines(point(0., 1.)),
        ..Default::default()
    });
    cx.run_until_parked();
    let path = root.path().join("mouse");
    let expected =
        b"\x1b[<0;1;1M\x1b[<0;1;1m\x1b[<1;1;1M\x1b[<1;1;1m\x1b[<2;1;1M\x1b[<2;1;1m\x1b[<64;1;1M";
    wait_for(&view, cx, |_| {
        fs::read(&path).is_ok_and(|bytes| bytes.len() >= expected.len())
    });
    assert_eq!(fs::read(&path).unwrap(), expected);
    let shift = Modifiers {
        shift: true,
        ..none
    };
    let end = start + point(px(87.), px(0.));
    cx.simulate_mouse_down(start, Left, shift);
    cx.simulate_mouse_move(end, Left, shift);
    cx.simulate_mouse_up(end, Left, shift);
    cx.run_until_parked();
    let text = cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap());
    assert!(text.starts_with("READY"), "{text:?}");
    cx.simulate_input("Z");
    wait_for(&view, cx, |_| {
        fs::read(&path).is_ok_and(|bytes| bytes.ends_with(b"Z"))
    });
    assert_eq!(
        fs::read(&path).unwrap(),
        [expected.as_slice(), b"Z"].concat()
    );
    assert!(fs::read(root.path().join("two")).unwrap().is_empty());
}

fn active_screen(app: &RiftApp) -> rift_core::TerminalSnapshot {
    let TabKind::LocalTerminal { session, .. } = &app.active_tab().unwrap().kind else {
        unreachable!()
    };
    session.snapshot()
}

#[gpui::test]
#[ignore = "requires btop on PATH"]
fn btop_menu_opens_and_closes_on_a_real_pty(cx: &mut TestAppContext) {
    let (root, view, cx) = open(cx, &["printf 'READY'; exec cat > one"]);
    fs::create_dir(root.path().join("btop")).unwrap();
    fs::write(
        root.path().join("btop/btop.conf"),
        "shown_boxes = \"cpu mem\"\nshow_disks = false\ndisable_mouse = false\n",
    )
    .unwrap();
    view.update(cx, |app, cx| {
        app.open_embedded_local_terminal(
            "monitor".into(),
            LocalTerminalConfig {
                shell: Some("/bin/sh".into()),
                args: vec!["-c".into(), "exec btop".into()],
                working_dir: Some(root.path().to_owned()),
                env: [
                    ("HOME".into(), root.path().display().to_string()),
                    ("XDG_CONFIG_HOME".into(), root.path().display().to_string()),
                    ("LANG".into(), "en_US.UTF-8".into()),
                    ("LC_ALL".into(), "en_US.UTF-8".into()),
                ]
                .into(),
                ..Default::default()
            },
        );
        cx.notify();
    });
    wait_for(&view, cx, |app| {
        let screen = active_screen(app);
        screen.mouse_tracking && screen.lines[0].contains("menu")
    });
    let viewport = rect(cx, "terminal-viewport");
    let screen = view.read_with(cx, |app, _| active_screen(app));
    let first = &screen.lines[0];
    let col = first.split("menu").next().unwrap().chars().count() + 1;
    let cw = f32::from(viewport.size.width - px(32.)) / f32::from(screen.cols);
    let at = point(
        viewport.left() + px(16. + cw * (col as f32 + 0.4)),
        viewport.top() + px(16.),
    );
    const HELP: &str = "┬ ┬┌─┐┬  ┌─┐";
    cx.simulate_click(at, Modifiers::none());
    wait_for(&view, cx, |app| {
        active_screen(app)
            .lines
            .iter()
            .any(|row| row.contains(HELP))
    });
    let menu = view.read_with(cx, |app, _| active_screen(app));
    let help_row = menu
        .lines
        .iter()
        .position(|row| row.contains(HELP))
        .unwrap();
    let height = f32::from(viewport.size.height - px(24.)) / f32::from(screen.rows);
    let help = point(
        viewport.center().x,
        viewport.top() + px(12. + height * (help_row as f32 + 1.4)),
    );
    cx.simulate_click(help, Modifiers::none());
    wait_for(&view, cx, |app| {
        active_screen(app)
            .lines
            .iter()
            .any(|s| s.contains("╦ ╦╔═╗"))
    });
    cx.simulate_click(help, Modifiers::none());
    wait_for(&view, cx, |app| {
        let snapshot = active_screen(app);
        !snapshot.lines.iter().any(|row| row.contains(HELP))
            && snapshot
                .lines
                .iter()
                .any(|l| l.contains("help") || l.contains("Help"))
    });
    cx.simulate_keystrokes("escape");
    wait_for(&view, cx, |app| {
        active_screen(app)
            .lines
            .iter()
            .any(|row| row.contains(HELP))
    });
    cx.simulate_keystrokes("escape");
    wait_for(&view, cx, |app| {
        !active_screen(app)
            .lines
            .iter()
            .any(|row| row.contains(HELP))
    });
    cx.simulate_input("q");
    wait_for(&view, cx, |app| !active_screen(app).mouse_tracking);
}

#[gpui::test]
fn program_mouse_motion_is_cell_based_and_releases_outside(cx: &mut TestAppContext) {
    let (root, view, cx) = open(cx, &[MOUSE]);
    let area = rect(cx, "terminal-viewport");
    let start = point(area.left() + px(16.3), area.top() + px(12.3));
    let end = start + point(px(35.), px(21.));
    cx.simulate_mouse_down(start, Left, Modifiers::none());
    for delta in [0., 0.1, 0.2] {
        cx.simulate_mouse_move(end + point(px(delta), px(0.)), Left, Modifiers::none());
    }
    cx.simulate_mouse_up(point(area.left(), px(1.)), Left, Modifiers::none());
    cx.simulate_input("Z");
    let output = root.path().join("mouse");
    wait_for(&view, cx, |_| {
        fs::read(&output).is_ok_and(|bytes| bytes.ends_with(b"Z"))
    });
    let bytes = fs::read_to_string(&output).unwrap();
    assert_eq!(bytes.matches("\x1b[<32;").count(), 1, "{bytes:?}");
    assert!(
        bytes.starts_with("\x1b[<0;1;1M") && bytes.ends_with("\x1b[<0;1;1mZ"),
        "{bytes:?}"
    );
}

#[path = "../../../tools/storage_fixtures.rs"]
mod fixtures;

#[gpui::test]
#[ignore = "requires the loopback SSH fixture"]
fn ssh_mouse_split_resize_and_exit_use_exactly_one_login(cx: &mut TestAppContext) {
    use rift_core::{ConnectionConfig, ConnectionProfile, SshAuth, SshConfig};
    let svc = fixtures::start(false);
    assert!(!svc.password.is_empty());
    let recording = svc.base.join("a.mouse-input");
    fs::write(&recording, []).unwrap();
    let (_root, view, cx) = open(cx, &[FIRST]);
    view.update(cx, |app, cx| {
        app.set_ssh_options(rift_desktop::SshOptions {
            isolated_hosts: Some(svc.base.join("pretrusted")),
        });
        app.open_profile_async(
            ConnectionProfile::new(
                "test",
                "远程",
                ConnectionConfig::Ssh(SshConfig {
                    host: "127.0.0.1".into(),
                    port: svc.ports[0],
                    username: "fixture".into(),
                    auth: SshAuth::PrivateKey {
                        key_path: svc.base.join("identity"),
                        has_passphrase: false,
                    },
                    ..Default::default()
                }),
            ),
            cx,
        );
    });
    wait_for(&view, cx, |app| active_screen(app).mouse_tracking);
    let full_rows = view.read_with(cx, |app, _| active_screen(app).rows);
    let size_matches = |app: &RiftApp| {
        let s = active_screen(app);
        let expected = format!("{} {}", s.cols, s.rows);
        fs::read_to_string(svc.base.join("a.sizes"))
            .is_ok_and(|log| log.lines().last() == Some(&expected))
    };
    let connection = view.read_with(cx, |app, _| {
        app.active_tab().unwrap().ssh_session().unwrap().clone()
    });
    let area = rect(cx, "terminal-viewport");
    drag(
        cx,
        "tab-select-1",
        point(area.center().x, area.top() + px(52.)),
        Some("pane-preview-2"),
    );
    settle(&view, cx);
    let first = rect(cx, "terminal-pane-1");
    let second = rect(cx, "terminal-pane-2");
    assert!(first.bottom() <= second.top() + px(1.));
    let viewport = rect(cx, "terminal-viewport-2");
    let origin = point(viewport.left() + px(16.5), viewport.top() + px(12.5));
    cx.simulate_click(origin, Modifiers::none());
    wait_for(&view, cx, |_| fs::read(&recording).unwrap().ends_with(b"m"));
    assert_eq!(fs::read(&recording).unwrap(), b"\x1b[<0;1;1M\x1b[<0;1;1m");
    wait_for(&view, cx, size_matches);
    let split_rows = view.read_with(cx, |app, _| active_screen(app).rows);
    assert!(split_rows < full_rows);
    let divider = rect(cx, "pane-divider-1").center();
    drag(cx, "pane-divider-1", divider + point(px(0.), px(73.)), None);
    settle(&view, cx);
    assert!(rect(cx, "terminal-pane-1").size.height > first.size.height + px(40.));
    wait_for(&view, cx, |app| {
        active_screen(app).rows < split_rows && size_matches(app)
    });
    cx.simulate_input("q");
    wait_for(&view, cx, |app| {
        !active_screen(app).mouse_tracking
            && active_screen(app).lines.concat().contains("shell ready")
    });
    cx.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("paste".into())));
    let viewport = rect(cx, "terminal-viewport");
    cx.simulate_mouse_down(viewport.center(), Right, Modifiers::none());
    cx.simulate_mouse_up(viewport.center(), Right, Modifiers::none());
    wait_for(&view, cx, |_| {
        fs::read(&recording).unwrap().ends_with(b"qpaste")
    });
    click(cx, "tab-close-1");
    settle(&view, cx);
    assert!(cx.debug_bounds("pane-divider-1").is_none());
    wait_for(&view, cx, |app| {
        active_screen(app).rows == full_rows && size_matches(app)
    });
    view.read_with(cx, |app, _| {
        assert_eq!(app.tabs().len(), 1);
        assert_eq!(app.active_tab().unwrap().ssh_session(), Some(&connection));
    });
    for file in ["a.logins", "a.shells", "a.hardware-checks"] {
        assert_eq!(
            fs::read_to_string(svc.base.join(file))
                .unwrap()
                .lines()
                .count(),
            1
        );
    }
    view.update(cx, |app, cx| app.close_tab_async(0, cx));
}

#[gpui::test]
fn escaping_a_split_preview_does_not_send_escape_or_change_sessions(cx: &mut TestAppContext) {
    let (root, view, cx) = open(cx, &[FIRST, SECOND]);
    let original = view.read_with(cx, |app, _| pids(app));
    let start = rect(cx, "tab-select-1").center();
    let area = rect(cx, "terminal-viewport");
    let target = point(area.left() + px(70.), area.center().y);
    let none = Modifiers::none();
    cx.simulate_mouse_down(start, Left, none);
    cx.simulate_mouse_move(start + point(px(2.), px(12.)), Left, none);
    cx.run_until_parked();
    cx.simulate_mouse_move(target, Left, none);
    cx.run_until_parked();
    assert!(rect(cx, "pane-preview-2").contains(&target));
    cx.simulate_keystrokes("escape");
    cx.simulate_mouse_up(target, Left, none);
    settle(&view, cx);
    assert!(cx.debug_bounds("pane-preview-2").is_none());
    assert!(cx.debug_bounds("pane-divider-1").is_none());
    assert_eq!(rect(cx, "terminal-viewport").size, area.size);
    assert_eq!(view.read_with(cx, |app, _| pids(app)), original);
    cx.simulate_input("ok");
    wait_for(&view, cx, |_| {
        fs::read(root.path().join("two")).is_ok_and(|b| b.ends_with(b"ok"))
    });
    assert_eq!(fs::read(root.path().join("two")).unwrap(), b"ok");
    assert!(fs::read(root.path().join("one")).unwrap().is_empty());
}

#[gpui::test]
fn moving_a_tab_between_groups_and_closing_a_background_leaf_preserves_focus(
    cx: &mut TestAppContext,
) {
    let (_root, view, cx) = open(
        cx,
        &[
            FIRST,
            SECOND,
            "printf 'READY'; exec cat > three",
            "printf 'READY'; exec cat > four",
        ],
    );
    let original = view.read_with(cx, |app, _| pids(app));
    let area = rect(cx, "terminal-viewport");
    let left = point(area.left() + px(76.), area.center().y);
    drag(cx, "tab-select-1", left, Some("pane-preview-4"));
    settle(&view, cx);
    click(cx, "tab-select-2");
    settle(&view, cx);
    assert!(cx.debug_bounds("terminal-pane-4").is_none());
    drag(cx, "tab-select-3", left, Some("pane-preview-2"));
    settle(&view, cx);
    let a = rect(cx, "terminal-pane-3");
    let top = point(a.center().x, a.top() + px(30.));
    drag(cx, "tab-select-1", top, Some("pane-preview-3"));
    settle(&view, cx);
    assert!(rect(cx, "terminal-pane-1").bottom() <= rect(cx, "terminal-pane-3").top() + px(1.));
    assert_eq!(view.read_with(cx, |app, _| pids(app)), original);
    click(cx, "tab-select-4");
    settle(&view, cx);
    assert_eq!(rect(cx, "terminal-viewport").size, area.size);
    click(cx, "tab-select-2");
    settle(&view, cx);
    click(cx, "tab-close-1");
    settle(&view, cx);
    assert_eq!(view.read_with(cx, |app, _| app.active_tab().unwrap().id), 2);
    assert!(rect(cx, "terminal-pane-3").right() <= rect(cx, "terminal-pane-2").left() + px(1.));
    assert!(cx.debug_bounds("terminal-pane-1").is_none());
    assert_eq!(view.read_with(cx, |app, _| pids(app)), original[1..]);
}

#[gpui::test]
fn trackpad_over_an_inactive_program_stays_local_to_that_pane(cx: &mut TestAppContext) {
    let (root, view, cx) = open(cx, &[MOUSE, SECOND]);
    let area = rect(cx, "terminal-viewport");
    drag(
        cx,
        "tab-select-1",
        point(area.right() - px(20.), area.center().y),
        Some("pane-preview-2"),
    );
    settle(&view, cx);
    click(cx, "terminal-pane-2");
    settle(&view, cx);
    let area = rect(cx, "terminal-viewport-1");
    let start = point(area.left() + px(16.25), area.top() + px(12.25));
    for amount in [0.55, 0.55, -0.35, -0.7] {
        cx.simulate_event(ScrollEvent {
            position: start,
            delta: ScrollDelta::Lines(point(0., amount)),
            ..Default::default()
        });
        cx.run_until_parked();
    }
    assert_eq!(view.read_with(cx, |app, _| app.active_tab().unwrap().id), 2);
    cx.simulate_input("left");
    wait_for(&view, cx, |_| {
        fs::read(root.path().join("two")).is_ok_and(|b| b == b"left")
            && fs::read(root.path().join("mouse")).is_ok_and(|b| b.ends_with(b"M"))
    });
    assert_eq!(
        fs::read(root.path().join("mouse")).unwrap(),
        b"\x1b[<64;1;1M\x1b[<65;1;1M"
    );
}
