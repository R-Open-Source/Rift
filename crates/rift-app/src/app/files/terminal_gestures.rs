//! Terminal gestures are decided at mouse-down. The GPUI file drag handler
//! must never get a pending press when the user wants to copy terminal text.
use super::*;
use crate::terminal_listing::{self, ListingItem};
use rift_core::TerminalSnapshot;
use std::ops::Range;

#[derive(Default, Debug, Copy, Clone, PartialEq, Eq)]
pub(in crate::app) enum TerminalIntent {
    #[default]
    Copy,
    Select,
    Drag,
    Open,
}

impl TerminalIntent {
    pub(in crate::app) fn for_modifiers(mods: gpui::Modifiers, cx: &gpui::App) -> Self {
        // The pointing action wins even when a multi-selection already
        // exists. Shift can start a drag before Ctrl / Command is released.
        if mods.alt {
            Self::Open
        } else if mods.shift {
            Self::Drag
        } else if mods.secondary(cx) {
            Self::Select
        } else {
            Self::Copy
        }
    }
}

pub(super) enum SelectionDrag {
    Text {
        file: Option<Box<ListingItem>>,
        caret: Option<crate::terminal_view::CaretMove>,
    },
    Files,
}

pub(super) struct Listing {
    pub(super) tab: u64,
    pub(super) pid: Option<u32>,
    pub(super) directory: Option<Arc<str>>,
    pub(super) items: Vec<ListingItem>,
}

type Span = (usize, Range<usize>);

pub(super) fn overlaps((row, range): &Span, (line, span): &Span) -> bool {
    row == line && range.start < span.end && span.start < range.end
}

impl Listing {
    pub(super) fn pick(&self, items: Vec<ListingItem>) -> TerminalPick {
        TerminalPick::new(self.tab, self.pid, items.into(), self.directory.as_deref())
    }

    /// Intersect cells, not the string on the clipboard. A selection can
    /// contain permissions, dates, table padding and parts of two filenames.
    pub(super) fn in_selection(&self, spans: &[Span]) -> Vec<ListingItem> {
        let mut selected = Vec::new();
        for item in &self.items {
            if item
                .spans
                .iter()
                .any(|span| spans.iter().any(|s| overlaps(span, s)))
                && !selected
                    .iter()
                    .any(|e: &ListingItem| e.name == item.name && e.shares_parent(item))
            {
                selected.push(item.clone());
            }
        }
        selected
    }
}

impl RiftApp {
    pub(super) fn terminal_listing(
        &self,
        tab: &WorkspaceTab,
        screen: &TerminalSnapshot,
    ) -> Option<Listing> {
        let TabKind::LocalTerminal {
            session, config, ..
        } = &tab.kind
        else {
            return None;
        };
        if session.remote().is_some()
            || screen.alternate_screen
            || (screen.mouse_tracking && screen.scrollback_offset == 0)
            || !screen.alive
            || (tab.protocol() == ProtocolKind::Ssh && tab.ssh_session().is_none())
        {
            return None;
        }
        let names = if tab.protocol() == ProtocolKind::Ssh
            && let Some(panel) = tab.files().map(|b| &b.panes[RIGHT])
            && panel.ssh_session.as_ref() == tab.ssh_session()
            && !panel.choose_server
            && screen
                .reported_directory
                .as_ref()
                .is_none_or(|d| d == &panel.current_path)
        {
            panel.terminal_names()
        } else {
            &self.file_ui.shell_names
        };
        let directory = if tab.protocol() == ProtocolKind::Ssh {
            screen
                .reported_directory
                .clone()
                .filter(|_| screen.scrollback_offset == 0)
        } else {
            self.file_ui
                .shell_directory
                .as_ref()
                .filter(|(id, _)| *id == tab.id)
                .map(|(_, s)| s.clone())
                .or_else(|| config.working_dir.as_deref()?.to_str().map(str::to_owned))
        };
        let mut listing = Listing {
            tab: tab.id,
            pid: session.process_id(),
            directory: directory.map(Arc::from),
            items: terminal_listing::detect(screen, names),
        };
        // A single explicit path in unrecognized output is still draggable.
        // Do not replace real filenames with a fragment or a whole ls row.
        if self.file_ui.picked.is_none()
            && let Some(manual) = self
                .terminal_view_state
                .borrow()
                .selected_path(tab.id, screen)
            && !listing.items.iter().any(|item| {
                item.spans
                    .iter()
                    .any(|span| manual.spans.iter().any(|s| overlaps(s, span)))
            })
        {
            let at = listing
                .items
                .partition_point(|i| i.location() < manual.location());
            listing.items.insert(at, manual);
        }
        Some(listing)
    }

    /// A resize changes the physical row of every item after a new wrap.
    /// Keep the original paths and metadata, updating only their hit areas.
    pub(in crate::app) fn reanchor_terminal_selection(&mut self, tab_id: u64) {
        let Some((pick, false)) = &self.file_ui.picked else {
            return;
        };
        let Some(tab) = self
            .active_tab()
            .filter(|t| t.id == tab_id && t.id == pick.tab)
        else {
            return;
        };
        let TabKind::LocalTerminal { session, .. } = &tab.kind else {
            return;
        };
        let Some(listing) = self.terminal_listing(tab, &session.snapshot()) else {
            return;
        };
        if pick.pid != listing.pid {
            return;
        }

        let mut items = pick.items.to_vec();
        for original in &mut items {
            let mut matching = listing.items.iter().filter(|fresh| {
                fresh.name == original.name
                    && fresh.display == original.display
                    && fresh.shares_parent(original)
                    && fresh.bytes == original.bytes
                    && fresh.kind.zip(original.kind).is_none_or(|(a, b)| a == b)
                    && fresh.source_directory(listing.directory.as_deref()) == pick.parent(original)
            });
            // Repeated paths in the same history are ambiguous. Never move
            // the highlight onto an arbitrary occurrence.
            if let Some(hit) = matching.next()
                && matching.next().is_none()
            {
                original.spans.clone_from(&hit.spans);
                original.offset = hit.offset;
            }
        }
        items.sort_by_key(ListingItem::location);
        if let Some((pick, _)) = &mut self.file_ui.picked {
            pick.items = items.into();
        }
    }

    pub(in crate::app) fn terminal_gesture_hint(&self, cx: &gpui::App) -> Option<String> {
        if self.file_ui.opening.is_some() {
            return Some(
                if self
                    .active_tab()
                    .is_some_and(|t| t.protocol() == ProtocolKind::Ssh)
                {
                    "正在打开远程文件…  ·  Esc 取消"
                } else {
                    "正在打开…  ·  Esc 取消"
                }
                .into(),
            );
        }
        let count = self.file_ui.selection_count.get();
        let picked = self.file_ui.picked.as_ref();
        let (multi, open) = if cx.platform_info().is_mac() {
            ("⌘", "⌥ Option")
        } else {
            ("Ctrl", "Alt")
        };
        match self.file_ui.intent {
            TerminalIntent::Open => Some(format!("{open} 点按  ·  用系统打开单个文件或目录")),
            TerminalIntent::Select if picked.is_some() => Some(format!(
                "已选 {count} 项  ·  {multi} 点按增减  ·  Shift 拖动发送"
            )),
            TerminalIntent::Select => Some(format!(
                "{multi} 点按多选  ·  Shift 拖动发送  ·  {open} 点按打开"
            )),
            TerminalIntent::Drag if count > 0 => {
                Some(format!("Shift 拖动选区发送 {count} 项  ·  Esc 取消"))
            }
            TerminalIntent::Drag => Some(format!("Shift 拖动发送  ·  {multi} 点按多选")),
            TerminalIntent::Copy if picked.is_none() && count > 0 => Some(format!(
                "已复制文字  ·  Shift 拖动发送 {count} 项  ·  {open} 点按打开"
            )),
            TerminalIntent::Copy if picked.is_some_and(|(_, dragging)| !dragging) => {
                Some(format!("已选 {count} 项  ·  Shift 拖动发送  ·  Esc 取消"))
            }
            _ => None,
        }
    }

    pub(in crate::app) fn cancel_terminal_gesture(&mut self) -> bool {
        self.file_ui.selection_scroll = None;
        let opening = self.file_ui.cancel_open();
        let dragging = self.file_ui.selection_drag.take().is_some();
        if dragging {
            self.terminal_view_state.borrow_mut().clear_selection();
        }
        if opening {
            self.status_message.clear();
        }
        opening || dragging
    }

    pub(in crate::app) fn begin_terminal_selection(
        &mut self,
        e: &MouseDownEvent,
        click: Option<ListingItem>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_terminal_gesture();
        self.file_ui.picked = None;
        self.set_focused_target(FocusedTarget::TerminalViewport);
        window.focus(&self.focus_handle, cx);
        let selecting_files =
            TerminalIntent::for_modifiers(e.modifiers, cx) == TerminalIntent::Select;
        let expand_click = !selecting_files
            && e.modifiers == gpui::Modifiers::none()
            && (e.click_count >= 3
                || (e.click_count == 2
                    && (click.is_none()
                        || self
                            .terminal_view_state
                            .borrow()
                            .caret_move(e.position)
                            .is_some())));
        self.file_ui.selection_drag = Some(if selecting_files {
            SelectionDrag::Files
        } else {
            let plain = e.click_count == 1
                && !e.first_mouse
                && e.modifiers == gpui::Modifiers::none()
                && !self.composing_text();
            SelectionDrag::Text {
                file: click.map(Box::new),
                caret: if plain {
                    self.terminal_view_state.borrow().caret_move(e.position)
                } else {
                    None
                },
            }
        });
        let mut view = self.terminal_view_state.borrow_mut();
        view.start_selection(e.position, false);
        if expand_click {
            view.expand_click(e.position, e.click_count >= 3);
        }
        cx.stop_propagation();
        cx.notify();
    }

    // A drag can leave the viewport over the title bar or the file panel.
    // Keep tracking only the press that actually began in this terminal.
    pub(in crate::app) fn terminal_selection_events(
        &self,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let moving = cx.listener(|app, e: &gpui::MouseMoveEvent, _, cx| {
            if app.file_ui.selection_drag.is_none() {
                return;
            }
            if !e.dragging() {
                app.cancel_terminal_gesture();
                cx.notify();
                return;
            }
            app.extend_terminal_selection(e.position, cx);
            cx.stop_propagation();
        });
        gpui::canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                window.on_mouse_event(move |event: &gpui::MouseMoveEvent, phase, window, cx| {
                    if phase == gpui::DispatchPhase::Capture {
                        moving(event, window, cx);
                    }
                });
            },
        )
        .absolute()
        .inset_0()
    }

    fn extend_terminal_selection(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let mut view = self.terminal_view_state.borrow_mut();
        if !view.extend_selection(position) {
            return;
        }
        if view.selection_scroll_step() == 0 {
            self.file_ui.selection_scroll = None;
        } else if self.file_ui.selection_scroll.is_none() {
            self.file_ui.selection_scroll = Some(cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(45))
                        .await;
                    let keep = this.update(cx, |app, cx| {
                        let step = app.terminal_view_state.borrow().selection_scroll_step();
                        if step == 0
                            || app.file_ui.selection_drag.is_none()
                            || app.focused_target != FocusedTarget::TerminalViewport
                            || !app.scroll_terminal(step, cx)
                        {
                            app.file_ui.selection_scroll = None;
                            return false;
                        }
                        true
                    });
                    if !keep.unwrap_or(false) {
                        break;
                    }
                }
            }));
        }
        cx.notify();
    }

    fn scroll_terminal(&self, lines: i32, cx: &mut Context<Self>) -> bool {
        if lines == 0 {
            return false;
        }
        let Some(TabKind::LocalTerminal { session, .. }) = self.active_tab().map(|tab| &tab.kind)
        else {
            return false;
        };
        session.scroll(lines);
        cx.notify();
        true
    }

    pub(in crate::app) fn scroll_terminal_wheel(
        &mut self,
        event: &gpui::ScrollEvent,
        cx: &mut Context<Self>,
    ) {
        if crate::app::workspace::zoom_modifier(event.modifiers)
            && !event.modifiers.shift
            && self.file_ui.selection_drag.is_none()
            && self.shortcut_enabled(if event.delta.pixel_delta(px(1.)).y > px(0.) {
                "zoom-in"
            } else {
                "zoom-out"
            })
        {
            let steps = self
                .terminal_view_state
                .borrow_mut()
                .zoom_steps(event.delta);
            if steps != 0 {
                self.adjust_terminal_font_size(steps as f32);
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }
        let lines = self
            .terminal_view_state
            .borrow_mut()
            .scroll_lines(event.delta);
        if self.file_ui.selection_drag.is_some() {
            self.extend_terminal_selection(event.position, cx);
        }
        if self.scroll_terminal(lines, cx) {
            cx.stop_propagation();
        }
    }

    pub(in crate::app) fn finish_terminal_selection(
        &mut self,
        plain_release: bool,
        cx: &mut Context<Self>,
    ) {
        self.file_ui.selection_scroll = None;
        let Some(drag) = self.file_ui.selection_drag.take() else {
            return;
        };
        let mut view = self.terminal_view_state.borrow_mut();
        if !view.is_selecting() {
            return;
        }
        let selected = view.end_selection();
        match drag {
            SelectionDrag::Text {
                caret: Some(caret), ..
            } if !selected => {
                // File overlays on the current command must not steal a click
                // or replace the clipboard. Dragging selects the command for editing.
                drop(view);
                if plain_release
                    && !self.composing_text()
                    && self.focused_target == FocusedTarget::TerminalViewport
                    && let Some(tab) = self.active_tab()
                    && let TabKind::LocalTerminal { session, .. } = &tab.kind
                    && let Some(keys) = caret.keys(tab.id, &session.snapshot())
                {
                    self.write_terminal_input(&keys);
                }
            }
            SelectionDrag::Text { file, .. } => {
                if !selected && let Some(file) = file {
                    view.select_listing_items(std::slice::from_ref(&file));
                }
                // The user might have copied a replacement before dragging.
                // Auto-copy only output, file links and read-only selections.
                if let Some(tab) = self.active_tab()
                    && let TabKind::LocalTerminal { session, .. } = &tab.kind
                    && (!selected
                        || session.remote().is_some_and(|s| !s.status().writable)
                        || view.selection_edit(tab.id, &session.snapshot()).is_none())
                    && let Some(text) = view.clipboard_text(session).filter(|s| !s.is_empty())
                {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                }
            }
            SelectionDrag::Files => {
                let spans = view.selection_spans();
                drop(view);
                if selected
                    && let Some(tab) = self.active_tab()
                    && let TabKind::LocalTerminal { session, .. } = &tab.kind
                    && let Some(listing) = self.terminal_listing(tab, &session.snapshot())
                {
                    let files = listing.in_selection(&spans);
                    if !files.is_empty() {
                        self.file_ui.picked = Some((listing.pick(files), false));
                    }
                }
                self.terminal_view_state.borrow_mut().clear_selection();
            }
        }
        cx.notify();
    }
}
