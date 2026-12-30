//! Native editing and IME integration shared by every workspace field.
#[path = "private_key_input.rs"]
mod private_key_input;
use std::ops::Range;
use zeroize::{Zeroize, Zeroizing};

use gpui::{
    App, Bounds, ClipboardItem, ContentMask, Context, Element, ElementId, ElementInputHandler,
    Entity, EntityInputHandler, GlobalElementId, InspectorElementId, IntoElement, LayoutId,
    PaintQuad, Pixels, Point, ShapedLine, SharedString, Style, TextRun, UTF16Selection,
    UnderlineStyle, Window, canvas, div, fill, point, prelude::*, px, relative, size,
};
use rift_core::ShellSession;
use unicode_segmentation::UnicodeSegmentation;

use super::{FocusedTarget, KeyDownEvent, RiftApp, ThemePalette};

pub(super) fn field_label(target: FocusedTarget) -> Option<&'static str> {
    Some(match target {
        FocusedTarget::ForwardName => "规则名称",
        FocusedTarget::BindHost => "监听地址",
        FocusedTarget::BindPort => "监听端口",
        FocusedTarget::TargetHost => "目标主机",
        FocusedTarget::TargetPort => "目标端口",
        FocusedTarget::ProfileName => "连接名称",
        FocusedTarget::ProfileGroup => "分组",
        FocusedTarget::ProfileTags => "标签",
        FocusedTarget::ProfilePassword => "登录密码",
        FocusedTarget::ProfileAccessId => "访问密钥 ID",
        FocusedTarget::ProfileToken => "会话令牌",
        FocusedTarget::KeyConfirmation => "确认口令",
        FocusedTarget::PrivateKeyText => "私钥 *",
        FocusedTarget::PublicKeyText => "公钥（可选）",
        FocusedTarget::CertificateText => "证书（可选）",
        FocusedTarget::ProfileHost => "主机地址",
        FocusedTarget::ProfilePort => "端口",
        FocusedTarget::ProfileUsername => "用户名",
        FocusedTarget::ProfileKeyPath => "私钥路径",
        FocusedTarget::ProfileJumpHost => "跳板机",
        FocusedTarget::ProfileRemotePath => "远程目录",
        FocusedTarget::ProfileSmbShare => "共享名称",
        FocusedTarget::ProfileSmbDomain => "域",
        FocusedTarget::ProfileS3Bucket => "存储桶",
        FocusedTarget::ProfileS3Region => "区域",
        FocusedTarget::ProfileS3Endpoint => "服务地址",
        FocusedTarget::ProfileS3Prefix => "路径前缀",
        FocusedTarget::ProfileLocalShell => "Shell 程序",
        FocusedTarget::ProfileLocalCwd => "工作目录",
        FocusedTarget::CustomTermId => "终端标识",
        FocusedTarget::CustomTermName => "显示名称",
        FocusedTarget::CustomTermProgram => "可执行程序",
        FocusedTarget::CustomTermBaseArgs => "启动参数",
        FocusedTarget::CustomTermCwdArgs => "工作目录参数",
        FocusedTarget::CustomTermExecArgs => "执行命令参数",
        _ => return None,
    })
}

impl FocusedTarget {
    pub(super) fn key_area(self) -> bool {
        matches!(
            self,
            Self::PrivateKeyText | Self::PublicKeyText | Self::CertificateText
        )
    }

    pub(super) fn is_secret(self) -> bool {
        matches!(
            self,
            Self::AuthSecret
                | Self::PairCode
                | Self::ReignCode
                | Self::AuthToken
                | Self::ProfilePassword
                | Self::ProfileAccessId
                | Self::ProfileToken
                | Self::KeyConfirmation
                | Self::PrivateKeyText
        )
    }
}

#[derive(Clone, Copy)]
pub(super) enum EditAction {
    Cut,
    Copy,
    Paste,
    SelectAll,
}

#[derive(Default)]
pub(super) struct TextEditor {
    pub(super) menu: Option<Point<Pixels>>,
    target: FocusedTarget,
    source_tab: Option<u64>,
    content: String,
    selection: Range<usize>,
    reversed: bool,
    marked: Option<Range<usize>>,
    layout: Option<ShapedLine>,
    key_views: Vec<private_key_input::KeyView>,
    bounds: Option<Bounds<Pixels>>,
    scroll_x: Pixels,
    fields: Vec<(FocusedTarget, ShapedLine, Bounds<Pixels>, Pixels)>,
    pub(super) selecting: bool,
}

impl Drop for TextEditor {
    fn drop(&mut self) {
        self.clear_secret();
    }
}

impl TextEditor {
    pub(super) fn reveal_form_field(&self, target: FocusedTarget, scroll: &gpui::ScrollHandle) {
        let field = if target.key_area() {
            self.key_view(target).map(|view| &view.bounds)
        } else {
            self.fields
                .iter()
                .find(|(id, ..)| *id == target)
                .map(|(_, _, bounds, _)| bounds)
        };
        let Some(field) = field else {
            return;
        };
        let view = scroll.bounds();
        let mut pos = scroll.offset();
        // Keep the label above the field and its bottom border in the viewport.
        let top = field.top() - px(30.);
        let bottom = field.bottom() + px(10.);
        if top < view.top() {
            pos.y += view.top() - top;
        } else if bottom > view.bottom() {
            pos.y -= bottom - view.bottom();
        } else {
            return;
        }
        pos.y = pos.y.clamp(-scroll.max_offset().y, px(0.));
        scroll.set_offset(pos);
    }

    pub(super) fn clear_secret(&mut self) {
        if self.target.is_secret() {
            zeroize::Zeroize::zeroize(&mut self.content);
            self.marked = None;
            self.selection = 0..0;
        }
    }

    fn sync(&mut self, target: FocusedTarget, content: &str) {
        if self.target != target || self.content != content {
            self.menu = None;
            if self.target != target {
                if let Some((_, line, bounds, scroll)) =
                    self.fields.iter().find(|(field, _, _, _)| *field == target)
                {
                    self.layout = Some(line.clone());
                    self.bounds = Some(*bounds);
                    self.scroll_x = *scroll;
                } else {
                    self.layout = None;
                    self.bounds = None;
                    self.scroll_x = px(0.);
                }
            }
            self.clear_secret();
            self.target = target;
            self.content = content.to_owned();
            self.selection = content.len()..content.len();
            self.reversed = false;
            self.marked = None;
            self.selecting = false;
            if self
                .layout
                .as_ref()
                .is_some_and(|line| line.text.as_ref() != content)
            {
                self.layout = None;
            }
        }
    }

    fn cursor(&self) -> usize {
        if self.reversed {
            self.selection.start
        } else {
            self.selection.end
        }
    }

    pub(super) fn move_to(&mut self, offset: usize, extend: bool) {
        let offset = clamp_boundary(&self.content, offset);
        let anchor = if extend {
            if self.reversed {
                self.selection.end
            } else {
                self.selection.start
            }
        } else {
            offset
        };
        self.selection = anchor.min(offset)..anchor.max(offset);
        self.reversed = offset < anchor;
        self.marked = None;
    }

    pub(super) fn select_all(&mut self) {
        self.selection = 0..self.content.len();
        self.reversed = false;
    }

    pub(super) fn index_at(&self, position: Point<Pixels>) -> usize {
        if self.target.key_area() {
            return self.key_index_at(position);
        }
        match (&self.layout, self.bounds) {
            (Some(line), Some(bounds)) => clamp_boundary(
                &self.content,
                line.closest_index_for_x(position.x - bounds.left() + self.scroll_x),
            ),
            _ => self.content.len(),
        }
    }

    fn previous(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .rev()
            .find_map(|(i, _)| (i < offset).then_some(i))
            .unwrap_or(0)
    }

    fn next(&self, offset: usize) -> usize {
        self.content
            .grapheme_indices(true)
            .find_map(|(i, _)| (i > offset).then_some(i))
            .unwrap_or(self.content.len())
    }

    fn replace(&mut self, range: Range<usize>, text: &str) {
        let start = clamp_boundary(&self.content, range.start);
        let end = clamp_boundary(&self.content, range.end).max(start);
        if self.target.is_secret() {
            let mut changed =
                String::with_capacity(self.content.len() - (end - start) + text.len());
            changed.push_str(&self.content[..start]);
            changed.push_str(text);
            changed.push_str(&self.content[end..]);
            self.content.zeroize();
            self.content = changed;
        } else {
            self.content.replace_range(start..end, text);
        }
        self.selection = start + text.len()..start + text.len();
        self.reversed = false;
        self.marked = None;
    }

    fn utf16_to_bytes(&self, range: Range<usize>) -> Range<usize> {
        let start = byte_from_utf16(&self.content, range.start);
        start..byte_from_utf16(&self.content, range.end).max(start)
    }

    fn to_utf16(&self, range: Range<usize>) -> Range<usize> {
        utf16_from_byte(&self.content, range.start)..utf16_from_byte(&self.content, range.end)
    }
}

fn clamp_boundary(text: &str, offset: usize) -> usize {
    let mut offset = offset.min(text.len());
    while !text.is_char_boundary(offset) {
        offset -= 1;
    }
    offset
}

fn byte_from_utf16(text: &str, offset: usize) -> usize {
    let mut count = 0;
    for (i, ch) in text.char_indices() {
        if count >= offset {
            return i;
        }
        count += ch.len_utf16();
    }
    text.len()
}

fn utf16_from_byte(text: &str, offset: usize) -> usize {
    text[..clamp_boundary(text, offset)].encode_utf16().count()
}

impl RiftApp {
    /// Report rejected input without blocking or silently discarding it.
    pub(super) fn write_terminal_input(&mut self, bytes: &[u8]) -> bool {
        let result = self
            .active_tab()
            .ok_or_else(|| "当前没有可输入的终端".to_string())
            .and_then(|tab| tab.write_terminal_bytes(bytes));
        match result {
            Ok(()) => {
                self.file_ui.picked = None;
                self.cancel_terminal_gesture();
                let mut view = self.terminal_view_state.borrow_mut();
                view.clear_selection();
                view.cancel_scroll();
                true
            }
            Err(err) => {
                self.status_message = format!("终端未接收输入，请稍后重试：{err}");
                false
            }
        }
    }

    /// Only committed text replaces a live command selection. Cursor keys,
    /// control sequences, and IME preedit must never erase the selection.
    fn commit_terminal_text(&mut self, text: &str) -> bool {
        if text.is_empty() {
            return true;
        }
        let bytes = text.as_bytes();
        let edit = {
            let view = self.terminal_view_state.borrow();
            if view.has_text_selection()
                && self.file_ui.picked.is_none()
                && let Some(tab) = self.active_tab()
                && let crate::TabKind::LocalTerminal { session, .. } = &tab.kind
            {
                let keys = view.selection_edit_keys(tab.id, &session.snapshot(), bytes);
                // An edit that raced a shell redraw must not turn into an
                // ordinary insertion at the shell's previous cursor position.
                if keys.is_none() && view.command_selected(tab.id) {
                    self.status_message = "命令已变化，请重新选择后输入".into();
                    return false;
                }
                keys
            } else {
                None
            }
        };
        self.write_terminal_input(edit.as_deref().unwrap_or(bytes))
    }

    pub(super) fn paste_terminal(&mut self, cx: &mut Context<Self>) {
        let Some(crate::TabKind::LocalTerminal { session, .. }) =
            self.active_tab().map(|t| &t.kind)
        else {
            return;
        };
        if !session.is_alive() || session.remote().is_some_and(|s| !s.status().writable) {
            return;
        }
        if let Some(text) = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .filter(|s| !s.is_empty())
        {
            let text = if session.snapshot().bracketed_paste {
                // Pasted bytes cannot close the bracketed region themselves.
                format!("\x1b[200~{}\x1b[201~", text.replace(['\x1b', '\u{9b}'], ""))
            } else {
                text
            };
            if !self.commit_terminal_text(&text) {
                self.status_message.push_str("（剪贴板内容仍保留）");
            }
            cx.notify();
        }
    }

    pub(super) fn sync_text_editor(&mut self) {
        if self.focused_target == FocusedTarget::TerminalViewport {
            let source_tab = self.active_tab().map(|tab| tab.id);
            if self.text_editor.target != self.focused_target
                || self.text_editor.source_tab != source_tab
            {
                self.text_editor.sync(self.focused_target, "");
                self.text_editor.content.clear();
                self.text_editor.marked = None;
                self.text_editor.selection = 0..0;
                self.text_editor.source_tab = source_tab;
            }
        } else {
            let content = Zeroizing::new(self.focused_string_mut().cloned().unwrap_or_default());
            let source_tab = (self.focused_target == FocusedTarget::TerminalCommand)
                .then(|| self.active_tab().map(|tab| tab.id))
                .flatten();
            if self.text_editor.source_tab != source_tab {
                self.text_editor.clear_secret();
                self.text_editor.target = FocusedTarget::None;
            }
            self.text_editor.sync(self.focused_target, &content);
            self.text_editor.source_tab = source_tab;
        }
    }

    fn field_input(&mut self, text: &str, range: &Range<usize>) -> Option<Zeroizing<String>> {
        if self.host_form.key_text.is_some()
            && !self.focused_target.is_secret()
            && (text.contains("PRIVATE KEY-----")
                || text.trim_start().starts_with("PuTTY-User-Key-File-"))
        {
            self.draft.error = Some("请将私钥粘贴到「私钥」框".into());
            return None;
        }
        if self.focused_target.key_area() {
            let private = self.focused_target == FocusedTarget::PrivateKeyText;
            let limit = if private { 1024 * 1024 } else { 65536 };
            if self.text_editor.content.len().saturating_sub(range.len()) + text.len() > limit {
                self.draft.error = Some(
                    if private {
                        "私钥文件不能超过 1 MB"
                    } else {
                        "公钥或证书不能超过 64 KB"
                    }
                    .into(),
                );
                return None;
            }
            self.draft.error = None;
            let mut clean = Zeroizing::new(String::with_capacity(text.len()));
            let mut chars = text.chars().peekable();
            while let Some(ch) = chars.next() {
                if ch == '\r' {
                    chars.next_if_eq(&'\n');
                    clean.push('\n');
                } else {
                    clean.push(ch);
                }
            }
            Some(clean)
        } else {
            Some(Zeroizing::new(text.replace(['\r', '\n'], " ")))
        }
    }

    fn store_edited_text(&mut self) {
        let secret = self.focused_target.is_secret();
        let mut text = Zeroizing::new(self.text_editor.content.clone());
        if let Some(value) = self.focused_string_mut() {
            if *value == *text {
                return;
            }
            if secret {
                value.zeroize();
            }
            *value = std::mem::take(&mut *text);
        }
        if (self.focused_target.key_area() || self.focused_target == FocusedTarget::ProfileName)
            && let Some(key) = self.host_form.key_text.as_mut()
        {
            key.detach();
        }
        if self.text_editor.marked.is_none() {
            self.profile_field_edited(self.focused_target);
        }
        if self.focused_target == FocusedTarget::ConnectionSearch && !self.showing_credentials() {
            self.reset_library_cursor();
        } else if self.focused_target == FocusedTarget::GroupQuery {
            self.ui.groups.reset_cursor();
        } else if self.focused_target == FocusedTarget::SessionSearch {
            self.reset_session_cursor();
        } else if self.focused_target == FocusedTarget::FontSearch {
            self.fonts.reset_search();
        }
        if self.host_form.picker.is_some() {
            self.filter_choices();
        }
        if matches!(
            self.focused_target,
            FocusedTarget::ProfilePassword
                | FocusedTarget::ProfileAccessId
                | FocusedTarget::ProfileToken
                | FocusedTarget::ProfileUsername
        ) {
            self.host_form.reset_choice();
        }
        if let FocusedTarget::FileFilter(side) = self.focused_target
            && let Some(pane) = self.file_pane_mut(side)
        {
            pane.retain_visible_selection();
        }
    }

    pub(super) fn input_context_menu(
        &mut self,
        target: FocusedTarget,
        event: &gpui::MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        if self.host_form.saving || cx.has_active_drag() {
            return;
        }
        self.focused_target = target;
        self.sync_text_editor();
        let editor = &mut self.text_editor;
        editor.selecting = false;
        if editor.selection.is_empty() && editor.marked.is_none() {
            editor.move_to(editor.index_at(event.position), false);
        }
        editor.menu = Some(event.position);
        window.focus(&self.focus_handle, cx);
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    pub(super) fn can_copy_input(&self) -> bool {
        self.focused_target == self.text_editor.target
            && !self.focused_target.is_secret()
            && !self.text_editor.selection.is_empty()
    }

    pub(super) fn edit_action(
        &mut self,
        action: EditAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.text_editor.menu = None;
        self.sync_text_editor();
        let can_copy = self.can_copy_input();
        let editor = &mut self.text_editor;
        match action {
            EditAction::SelectAll => editor.select_all(),
            EditAction::Copy | EditAction::Cut if can_copy => {
                cx.write_to_clipboard(ClipboardItem::new_string(
                    editor.content[editor.selection.clone()].to_string(),
                ));
                if matches!(action, EditAction::Cut) {
                    editor.replace(editor.selection.clone(), "");
                    self.store_edited_text();
                }
            }
            EditAction::Paste => {
                if let Some(text) = cx
                    .read_from_clipboard()
                    .and_then(|item| item.text())
                    .filter(|s| !s.is_empty())
                {
                    let range = editor
                        .marked
                        .clone()
                        .unwrap_or_else(|| editor.selection.clone());
                    let text = Zeroizing::new(text);
                    if let Some(text) = self.field_input(&text, &range) {
                        self.text_editor.replace(range, &text);
                        self.store_edited_text();
                    }
                }
            }
            _ => {}
        }
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    pub(super) fn edit_text_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.sync_text_editor();
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let shortcut = mods.platform || (mods.control && !cfg!(target_os = "macos"));
        if shortcut {
            let action = match key {
                "a" => Some(EditAction::SelectAll),
                "c" => Some(EditAction::Copy),
                "x" => Some(EditAction::Cut),
                "v" => Some(EditAction::Paste),
                _ => None,
            };
            if let Some(action) = action {
                self.edit_action(action, window, cx);
                return true;
            }
        }
        let editor = &mut self.text_editor;
        match key {
            "enter" if editor.target.key_area() => {
                let range = editor.selection.clone();
                if let Some(text) = self.field_input("\n", &range) {
                    self.text_editor.replace(range, &text);
                }
            }
            "up" | "down" | "home" | "end" if editor.target.key_area() => {
                editor.move_key_line(key, mods.shift);
            }
            "left" | "right" | "home" | "end" => {
                let to = match key {
                    "home" => 0,
                    "end" => editor.content.len(),
                    "left" if mods.platform => 0,
                    "right" if mods.platform => editor.content.len(),
                    "left" if !mods.shift && !editor.selection.is_empty() => editor.selection.start,
                    "right" if !mods.shift && !editor.selection.is_empty() => editor.selection.end,
                    "left" => editor.previous(editor.cursor()),
                    _ => editor.next(editor.cursor()),
                };
                editor.move_to(to, mods.shift);
            }
            "backspace" | "delete" => {
                let range = if !editor.selection.is_empty() {
                    editor.selection.clone()
                } else if key == "backspace" && (mods.platform || mods.control) {
                    0..editor.cursor()
                } else if key == "backspace" {
                    editor.previous(editor.cursor())..editor.cursor()
                } else {
                    editor.cursor()..editor.next(editor.cursor())
                };
                editor.replace(range, "");
            }
            "u" if mods.control => editor.replace(0..editor.cursor(), ""),
            _ => return false,
        }
        self.store_edited_text();
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
        true
    }

    pub(super) fn composing_text(&self) -> bool {
        self.text_editor.target == self.focused_target && self.text_editor.marked.is_some()
    }

    pub(super) fn terminal_preedit(&self) -> &str {
        if self.focused_target == FocusedTarget::TerminalViewport
            && self.text_editor.marked.is_some()
            && self.text_editor.source_tab == self.active_tab().map(|tab| tab.id)
        {
            &self.text_editor.content
        } else {
            ""
        }
    }

    pub(super) fn render_terminal_input_bridge(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let entity = cx.entity();
        div()
            .absolute()
            .inset_0()
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, (), window, cx| {
                        let app = entity.read(cx);
                        if app.focused_target == FocusedTarget::TerminalViewport
                            && !app.show_new_profile_modal
                        {
                            let focus = app.focus_handle.clone();
                            window.handle_input(
                                &focus,
                                ElementInputHandler::new(bounds, entity.clone()),
                                cx,
                            );
                        }
                    },
                )
                .size_full(),
            )
            .into_any_element()
    }
}

impl EntityInputHandler for RiftApp {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        self.sync_text_editor();
        if self.focused_target.is_secret() {
            return None;
        }
        let range = self.text_editor.utf16_to_bytes(range);
        *actual = Some(self.text_editor.to_utf16(range.clone()));
        Some(self.text_editor.content[range].to_string())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        self.sync_text_editor();
        Some(UTF16Selection {
            range: self
                .text_editor
                .to_utf16(self.text_editor.selection.clone()),
            reversed: self.text_editor.reversed,
        })
    }

    fn set_selected_text_range(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_text_editor();
        self.text_editor.selection = self.text_editor.utf16_to_bytes(range);
        self.text_editor.reversed = false;
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        self.sync_text_editor();
        Some(self.text_editor.content.encode_utf16().count())
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        if self.text_editor.target != self.focused_target
            || (matches!(
                self.focused_target,
                FocusedTarget::TerminalViewport | FocusedTarget::TerminalCommand
            ) && self.text_editor.source_tab != self.active_tab().map(|tab| tab.id))
        {
            return None;
        }
        self.text_editor
            .marked
            .clone()
            .map(|r| self.text_editor.to_utf16(r))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sync_text_editor();
        // Native unmark commits the current composition. Terminal preedit must not
        // reach the PTY until this point or an explicit replacement commit.
        if self.focused_target == FocusedTarget::TerminalViewport
            && self.text_editor.marked.is_some()
        {
            let text = self.text_editor.content.clone();
            if !self.commit_terminal_text(&text) {
                cx.notify();
                return;
            }
            self.text_editor.content.clear();
            self.text_editor.selection = 0..0;
        }
        if self.text_editor.marked.take().is_some() {
            self.profile_field_edited(self.focused_target);
        }
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_text_editor();
        if self.focused_target == FocusedTarget::TerminalViewport {
            if self.commit_terminal_text(text) {
                self.text_editor.content.clear();
                self.text_editor.selection = 0..0;
                self.text_editor.marked = None;
            } else if self.text_editor.marked.is_some() {
                // Keep an already-visible IME composition available for retry.
                self.text_editor.content = text.to_owned();
                self.text_editor.selection = text.len()..text.len();
                self.text_editor.marked = Some(0..text.len());
            }
        } else if self.focused_string_mut().is_some() {
            let committing = self.text_editor.marked.is_some();
            let range = range
                .map(|r| self.text_editor.utf16_to_bytes(r))
                .or_else(|| self.text_editor.marked.clone())
                .unwrap_or_else(|| self.text_editor.selection.clone());
            let Some(text) = self.field_input(text, &range) else {
                cx.notify();
                return;
            };
            self.text_editor.replace(range, &text);
            self.store_edited_text();
            if committing {
                // Committing a verbatim preedit has no content change to report.
                self.profile_field_edited(self.focused_target);
            }
        }
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_text_editor();
        let range = range
            .map(|r| self.text_editor.utf16_to_bytes(r))
            .or_else(|| self.text_editor.marked.clone())
            .unwrap_or_else(|| self.text_editor.selection.clone());
        let Some(text) = self.field_input(text, &range) else {
            cx.notify();
            return;
        };
        let start = range.start;
        self.text_editor.replace(range, &text);
        if !text.is_empty() {
            self.text_editor.marked = Some(start..start + text.len());
        }
        if let Some(selected) = selected {
            self.text_editor.selection = start + byte_from_utf16(&text, selected.start)
                ..start + byte_from_utf16(&text, selected.end);
        }
        self.store_edited_text();
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        if self.focused_target == FocusedTarget::TerminalViewport {
            return self
                .terminal_view_state
                .borrow()
                .cursor_bounds()
                .or_else(|| Some(Bounds::new(bounds.origin, size(px(1.), px(20.)))));
        }
        let editor = &self.text_editor;
        if self.focused_target.key_area() {
            return editor.key_bounds(editor.utf16_to_bytes(range));
        }
        let line = editor.layout.as_ref()?;
        let bounds = editor.bounds.unwrap_or(bounds);
        let range = editor.utf16_to_bytes(range);
        Some(Bounds::from_corners(
            point(
                bounds.left() + line.x_for_index(range.start) - editor.scroll_x,
                bounds.top(),
            ),
            point(
                bounds.left() + line.x_for_index(range.end) - editor.scroll_x,
                bounds.bottom(),
            ),
        ))
    }

    fn selection_bounds_for_range(
        &mut self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Bounds<Pixels>> {
        self.bounds_for_range(range, bounds, window, cx)
            .into_iter()
            .collect()
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        Some(utf16_from_byte(
            &self.text_editor.content,
            self.text_editor.index_at(point),
        ))
    }
}

pub(super) struct InputText {
    entity: Entity<RiftApp>,
    target: FocusedTarget,
    value: SharedString,
    placeholder: SharedString,
    palette: ThemePalette,
}

impl InputText {
    pub(super) fn new(
        entity: Entity<RiftApp>,
        target: FocusedTarget,
        value: &str,
        placeholder: &str,
        palette: ThemePalette,
    ) -> Self {
        Self {
            entity,
            target,
            // Retain byte offsets for the native UTF-8 selection and composition APIs.
            value: if target.is_secret() {
                "*".repeat(value.len()).into()
            } else {
                value.to_owned().into()
            },
            placeholder: placeholder.to_owned().into(),
            palette,
        }
    }
}

pub(super) struct InputPaint {
    line: ShapedLine,
    origin: Point<Pixels>,
    selection: Option<PaintQuad>,
    cursor: Option<PaintQuad>,
    scroll: Pixels,
    focused: bool,
}

impl Element for InputText {
    type RequestLayoutState = ();
    type PrepaintState = InputPaint;

    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> InputPaint {
        let focused = self.entity.read(cx).focused_target == self.target;
        if focused {
            self.entity.update(cx, |app, _| app.sync_text_editor());
        }
        let app = self.entity.read(cx);
        let editor = &app.text_editor;
        let style = window.text_style();
        let display = if self.value.is_empty() {
            self.placeholder.clone()
        } else {
            self.value.clone()
        };
        let run = TextRun {
            len: display.len(),
            font: style.font(),
            color: if self.value.is_empty() {
                self.palette.text_muted.into()
            } else {
                self.palette.text_primary.into()
            },
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = if focused {
            if let Some(marked) = &editor.marked {
                vec![
                    TextRun {
                        len: marked.start,
                        ..run.clone()
                    },
                    TextRun {
                        len: marked.len(),
                        underline: Some(UnderlineStyle {
                            color: Some(run.color),
                            thickness: px(1.),
                            wavy: false,
                        }),
                        ..run.clone()
                    },
                    TextRun {
                        len: display.len().saturating_sub(marked.end),
                        ..run
                    },
                ]
                .into_iter()
                .filter(|r| r.len > 0)
                .collect()
            } else {
                vec![run]
            }
        } else {
            vec![run]
        };
        let line = window.text_system().shape_line(
            display,
            style.font_size.to_pixels(window.rem_size()),
            &runs,
            None,
        );
        let mut scroll = if focused { editor.scroll_x } else { px(0.) };
        let cursor_x = line.x_for_index(editor.cursor().min(self.value.len()));
        if focused {
            if cursor_x < scroll {
                scroll = cursor_x;
            }
            if cursor_x > scroll + bounds.size.width - px(2.) {
                scroll = (cursor_x - bounds.size.width + px(2.)).max(px(0.));
            }
            scroll = scroll.min((line.width - bounds.size.width + px(2.)).max(px(0.)));
        }
        let origin = point(bounds.left() - scroll, bounds.top());
        let selection = (focused && !editor.selection.is_empty()).then(|| {
            fill(
                Bounds::from_corners(
                    point(
                        origin.x + line.x_for_index(editor.selection.start),
                        bounds.top(),
                    ),
                    point(
                        origin.x + line.x_for_index(editor.selection.end),
                        bounds.bottom(),
                    ),
                ),
                self.palette.accent_soft,
            )
        });
        let cursor = (focused && editor.selection.is_empty()).then(|| {
            fill(
                Bounds::new(
                    point(origin.x + cursor_x, bounds.top()),
                    size(px(1.5), bounds.size.height),
                ),
                self.palette.accent,
            )
        });
        InputPaint {
            line,
            origin,
            selection,
            cursor,
            scroll,
            focused,
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        prepaint: &mut InputPaint,
        window: &mut Window,
        cx: &mut App,
    ) {
        if prepaint.focused {
            let focus = self.entity.read(cx).focus_handle.clone();
            window.handle_input(
                &focus,
                ElementInputHandler::new(bounds, self.entity.clone()),
                cx,
            );
        }
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            if let Some(selection) = prepaint.selection.take() {
                window.paint_quad(selection);
            }
            let _ = prepaint.line.paint(
                prepaint.origin,
                bounds.size.height,
                gpui::TextAlign::Left,
                None,
                window,
                cx,
            );
            if prepaint.focused
                && self.entity.read(cx).focus_handle.is_focused(window)
                && let Some(cursor) = prepaint.cursor.take()
            {
                window.paint_quad(cursor);
            }
        });
        self.entity.update(cx, |app, _| {
            let geometry = (self.target, prepaint.line.clone(), bounds, prepaint.scroll);
            if let Some(field) = app
                .text_editor
                .fields
                .iter_mut()
                .find(|(target, _, _, _)| *target == self.target)
            {
                *field = geometry;
            } else {
                app.text_editor.fields.push(geometry);
            }
            if prepaint.focused {
                app.text_editor.layout = Some(prepaint.line.clone());
                app.text_editor.bounds = Some(bounds);
                app.text_editor.scroll_x = prepaint.scroll;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grapheme_selection_replaces_without_splitting_unicode() {
        let mut editor = TextEditor::default();
        editor.sync(FocusedTarget::SessionSearch, "Ae\u{301}🙂中Z");
        editor.move_to(editor.previous(editor.cursor()), false);
        assert_eq!(editor.cursor(), "Ae\u{301}🙂中".len());
        editor.move_to(editor.previous(editor.cursor()), true);
        editor.replace(editor.selection.clone(), "文");
        assert_eq!(editor.content, "Ae\u{301}🙂文Z");
        assert_eq!(editor.previous("Ae\u{301}".len()), 1);
    }

    #[test]
    fn native_utf16_ranges_handle_surrogate_pairs_and_clamp() {
        let mut editor = TextEditor::default();
        editor.sync(FocusedTarget::SessionSearch, "A🙂中Z");
        assert_eq!(editor.utf16_to_bytes(1..3), 1..5);
        assert_eq!(editor.to_utf16(1..5), 1..3);
        assert_eq!(editor.utf16_to_bytes(4..99), 8..9);
        editor.replace(editor.utf16_to_bytes(1..3), "汉");
        assert_eq!(editor.content, "A汉中Z");
    }
}
