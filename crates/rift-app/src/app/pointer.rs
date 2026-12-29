//! Report cell events to applications that requested the mouse. A Shift press
//! remains a local text selection for its full lifetime, even outside the pane.
use super::*;
use gpui::{Modifiers, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ScrollDelta};
use rift_terminal::{MouseAction, MouseButton as Button, MouseModifiers, MouseProtocol};

type Cell = (u16, u16);

#[derive(Clone, Copy, PartialEq)]
struct Press {
    tab: u64,
    generation: u64,
    button: Button,
    protocol: MouseProtocol,
}

#[derive(Default)]
pub(super) struct Pointer {
    held: Option<Press>,
    last: Option<(u64, Cell, MouseAction, Modifiers)>,
    wheel: Option<(u64, bool, f32)>,
}

fn button(b: MouseButton) -> Option<Button> {
    match b {
        MouseButton::Left => Some(Button::Left),
        MouseButton::Middle => Some(Button::Middle),
        MouseButton::Right => Some(Button::Right),
        _ => None,
    }
}

fn modifiers(m: Modifiers) -> MouseModifiers {
    MouseModifiers {
        alt: m.alt,
        control: m.control,
        shift: false,
    }
}

impl Pointer {
    fn steps(&mut self, id: u64, delta: ScrollDelta, height: f32) -> Option<(MouseAction, usize)> {
        let (x, y) = match delta {
            ScrollDelta::Lines(v) => (v.x, v.y),
            ScrollDelta::Pixels(v) => (f32::from(v.x) / height, f32::from(v.y) / height),
        };
        let horizontal = x.abs() > y.abs();
        let value = if horizontal { x } else { y };
        if !value.is_finite() || value == 0. {
            return None;
        }
        let remainder = self
            .wheel
            .filter(|&(tab, h, rem)| tab == id && h == horizontal && rem * value > 0.)
            .map_or(0., |(_, _, r)| r);
        let total = value + remainder;
        self.wheel = Some((id, horizontal, total.fract()));
        let action = match (horizontal, total.is_sign_positive()) {
            (false, true) => MouseAction::WheelUp,
            (false, false) => MouseAction::WheelDown,
            (true, true) => MouseAction::WheelLeft,
            (true, false) => MouseAction::WheelRight,
        };
        let steps = total.abs().min(32.) as usize;
        (steps > 0).then_some((action, steps))
    }
}

impl RiftApp {
    fn terminal_protocol(&self, tab: u64) -> Option<MouseProtocol> {
        let t = self.tabs.iter().find(|t| t.id == tab)?;
        let TabKind::LocalTerminal { session, .. } = &t.kind else {
            return None;
        };
        session.mouse_protocol()
    }

    fn send_pointer(&mut self, id: u64, bytes: &[u8], cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.iter().find(|t| t.id == id)
            && let Err(e) = tab.write_terminal_bytes(bytes)
        {
            self.status_message = format!("终端未接收鼠标事件，{e}");
            cx.notify();
        }
    }

    pub(super) fn terminal_press(
        &mut self,
        id: u64,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.show_new_profile_modal || self.ui.menu_open() || cx.has_active_drag() {
            return;
        }
        if !self.focus_terminal_pane(id, window, cx) {
            return;
        }
        self.pointer = Pointer::default();
        if !event.modifiers.shift
            && let Some(protocol) = self.terminal_protocol(id)
            && let Some(button) = button(event.button)
        {
            cx.stop_propagation();
            self.set_focused_target(FocusedTarget::TerminalViewport);
            window.focus(&self.focus_handle, cx);
            if event.first_mouse || self.composing_text() {
                cx.notify();
                return;
            }
            self.cancel_terminal_gesture();
            self.file_ui.picked = None;
            self.terminal_view_state.borrow_mut().clear_selection();
            let cell = self
                .terminal_view_state
                .borrow()
                .mouse_cell(id, event.position, false);
            if let Some((x, y)) = cell
                && let Some(bytes) =
                    protocol.report(MouseAction::Down(button), x, y, modifiers(event.modifiers))
            {
                self.pointer.last =
                    Some((id, (x, y), MouseAction::Move(Some(button)), event.modifiers));
                self.pointer.held = Some(Press {
                    tab: id,
                    generation: self.active_tab().unwrap().operation_id,
                    button,
                    protocol,
                });
                self.send_pointer(id, &bytes, cx);
            }
            cx.notify();
        } else {
            match event.button {
                MouseButton::Left => self.begin_terminal_selection(event, None, window, cx),
                MouseButton::Right => self.terminal_right_click(event, window, cx),
                _ => {}
            }
        }
    }

    pub(super) fn terminal_release(
        &mut self,
        id: u64,
        event: &MouseUpEvent,
        inside: bool,
        cx: &mut Context<Self>,
    ) {
        if self.active_tab().is_none_or(|t| t.id != id) {
            return;
        }
        if let Some(held) = self.pointer.held
            && held.tab == id
            && Some(held.button) == button(event.button)
        {
            self.pointer.held = None;
            self.pointer.last = None;
            if inside {
                cx.stop_propagation();
            }
            let cell = self
                .terminal_view_state
                .borrow()
                .mouse_cell(id, event.position, true);
            if self
                .active_tab()
                .is_some_and(|t| t.operation_id == held.generation)
                && self.terminal_protocol(id) == Some(held.protocol)
                && let Some((x, y)) = cell
                && let Some(bytes) = held.protocol.report(
                    MouseAction::Up(held.button),
                    x,
                    y,
                    modifiers(event.modifiers),
                )
            {
                self.send_pointer(id, &bytes, cx);
            }
        } else if event.button == MouseButton::Left {
            self.finish_terminal_selection(inside && event.modifiers == Modifiers::none(), cx)
        }
    }

    pub(super) fn terminal_motion(&mut self, id: u64, e: &MouseMoveEvent, cx: &mut Context<Self>) {
        if self.show_new_profile_modal
            || self.ui.menu_open()
            || cx.has_active_drag()
            || self.focused_target != FocusedTarget::TerminalViewport
            || e.modifiers.shift
            || self.active_tab().is_none_or(|t| t.id != id)
            || self.terminal_view_state.borrow().is_selecting()
        {
            return;
        }
        let Some(protocol) = self.terminal_protocol(id) else {
            return;
        };
        if !protocol.motion(e.pressed_button.is_some()) {
            return;
        }
        let pressed = e.pressed_button.and_then(button);
        if let Some(b) = pressed {
            if !self.pointer.held.is_some_and(|h| {
                h.tab == id
                    && h.protocol == protocol
                    && h.button == b
                    && self
                        .active_tab()
                        .is_some_and(|t| t.operation_id == h.generation)
            }) {
                return;
            }
        } else if e.pressed_button.is_some() {
            return;
        }
        let Some(cell) =
            self.terminal_view_state
                .borrow()
                .mouse_cell(id, e.position, pressed.is_some())
        else {
            return;
        };
        let action = MouseAction::Move(pressed);
        let current = (id, cell, action, e.modifiers);
        if self.pointer.last == Some(current) {
            return;
        }
        self.pointer.last = Some(current);
        if let Some(bytes) = protocol.report(action, cell.0, cell.1, modifiers(e.modifiers)) {
            self.send_pointer(id, &bytes, cx);
        }
    }

    pub(super) fn terminal_wheel(
        &mut self,
        id: u64,
        event: &gpui::ScrollEvent,
        cx: &mut Context<Self>,
    ) {
        let active = self.active_tab().is_some_and(|t| t.id == id);
        let zoom = workspace::zoom_modifier(event.modifiers)
            && !event.modifiers.shift
            && self.shortcut_enabled(if event.delta.pixel_delta(px(1.)).y > px(0.) {
                "zoom-in"
            } else {
                "zoom-out"
            });
        let view = self.view_for_terminal(id);
        if !zoom
            && !event.modifiers.shift
            && !view.borrow().is_selecting()
            && let Some(protocol) = self.terminal_protocol(id)
        {
            cx.stop_propagation();
            let cell = view.borrow().mouse_cell(id, event.position, false);
            if let Some((x, y)) = cell
                && let Some((action, n)) =
                    self.pointer
                        .steps(id, event.delta, view.borrow().cell_height())
                && let Some(bytes) = protocol.report(action, x, y, modifiers(event.modifiers))
            {
                self.send_pointer(id, &bytes.repeat(n), cx);
            }
            return;
        }
        self.pointer.wheel = None;
        if active || zoom {
            self.scroll_terminal_wheel(event, cx);
        } else if let Some(TabKind::LocalTerminal { session, .. }) =
            self.tabs.iter().find(|tab| tab.id == id).map(|t| &t.kind)
        {
            let lines = view.borrow_mut().scroll_lines(event.delta);
            if lines != 0 {
                session.scroll(lines);
                cx.notify();
            }
            cx.stop_propagation();
        }
    }
}
