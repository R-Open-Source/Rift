//! A split groups stable tab ids. The tabs themselves keep their PTYs, SSH
//! channels, file panels, scrollback, sharing grants and reconnect generations.
use super::*;
use crate::terminal_view::TerminalViewState;
use gpui::{AppContext, Bounds, DragMoveEvent, MouseDownEvent, Pixels, Render, relative};
use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

type View = Rc<RefCell<TerminalViewState>>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

impl Side {
    fn at(position: gpui::Point<Pixels>, b: Bounds<Pixels>) -> Self {
        let x = f32::from(position.x - b.left()) / f32::from(b.size.width).max(1.);
        let y = f32::from(position.y - b.top()) / f32::from(b.size.height).max(1.);
        // Reserve a broad middle band for the more common side-by-side split.
        if (y - 0.5).abs() > 0.24 && (y - 0.5).abs() > (x - 0.5).abs() {
            if y < 0.5 { Self::Top } else { Self::Bottom }
        } else if x < 0.5 {
            Self::Left
        } else {
            Self::Right
        }
    }
    fn vertical(self) -> bool {
        matches!(self, Self::Top | Self::Bottom)
    }
    fn first(self) -> bool {
        matches!(self, Self::Top | Self::Left)
    }
}

enum Tile {
    Leaf(u64),
    Split {
        id: u64,
        vertical: bool,
        ratio: f32,
        a: Box<Tile>,
        b: Box<Tile>,
    },
}

impl Tile {
    fn contains(&self, tab: u64) -> bool {
        match self {
            Self::Leaf(id) => *id == tab,
            Self::Split { a, b, .. } => a.contains(tab) || b.contains(tab),
        }
    }
    fn collect(&self, out: &mut Vec<u64>) {
        match self {
            Self::Leaf(id) => out.push(*id),
            Self::Split { a, b, .. } => {
                a.collect(out);
                b.collect(out)
            }
        }
    }
    fn assign_leaves(&mut self, ids: &mut impl Iterator<Item = u64>) {
        match self {
            Self::Leaf(id) => *id = ids.next().expect("one id per existing pane"),
            Self::Split { a, b, .. } => {
                a.assign_leaves(ids);
                b.assign_leaves(ids);
            }
        }
    }
    fn edge(&self, first: bool) -> u64 {
        match self {
            Self::Leaf(id) => *id,
            Self::Split { a, b, .. } => {
                if first {
                    a.edge(first)
                } else {
                    b.edge(first)
                }
            }
        }
    }
    fn split(&mut self, id: u64, target: u64, added: u64, side: Side) {
        match self {
            Self::Leaf(old) => {
                debug_assert_eq!(*old, target);
                let (first, second) = if side.first() {
                    (added, target)
                } else {
                    (target, added)
                };
                *self = Self::Split {
                    id,
                    vertical: side.vertical(),
                    ratio: 0.5,
                    a: Box::new(Self::Leaf(first)),
                    b: Box::new(Self::Leaf(second)),
                };
            }
            Self::Split { a, b, .. } => {
                let branch = if a.contains(target) { a } else { b };
                branch.split(id, target, added, side);
            }
        }
    }

    // Collapse the parent of the removed leaf and return its nearest neighbour.
    fn remove(&mut self, tab: u64) -> Option<u64> {
        let Self::Split { a, b, .. } = self else {
            return None;
        };
        let first = a.contains(tab);
        let (branch, sibling) = if first { (a, b) } else { (b, a) };
        if let Self::Leaf(id) = **branch {
            if tab != id {
                return None;
            }
            let next = sibling.edge(first);
            *self = std::mem::replace(&mut **sibling, Self::Leaf(next));
            return Some(next);
        }
        branch.remove(tab)
    }

    fn min_size(&self, across_height: bool) -> f32 {
        match self {
            Self::Leaf(_) => {
                if across_height {
                    112.
                } else {
                    186.
                }
            }
            Self::Split { vertical, a, b, .. } => {
                let (a, b) = (a.min_size(across_height), b.min_size(across_height));
                if *vertical == across_height {
                    a + b
                } else {
                    a.max(b)
                }
            }
        }
    }

    fn resize(&mut self, id: u64, value: f32, total: f32) -> bool {
        let Self::Split {
            id: key,
            vertical,
            ratio,
            a,
            b,
        } = self
        else {
            return false;
        };
        if id != *key {
            return a.resize(id, value, total) || b.resize(id, value, total);
        }
        let (left, right) = (a.min_size(*vertical), b.min_size(*vertical));
        let len = total.max(left + right);
        *ratio = value.clamp(left / len, (1. - right / len).max(left / len));
        true
    }
}

#[derive(Default)]
pub(super) struct Panes {
    groups: Vec<Tile>,
    ranks: BTreeMap<u64, usize>,
    serial: u64,
    views: BTreeMap<u64, View>,
    preview: Option<(u64, u64, Side)>,
    last: Option<u64>,
    previous: Option<u64>,
}

impl Panes {
    // The floating controls sit above the whole workspace. A pane can
    // still draw under them while keyboard focus is in another pane.
    pub(super) fn occupied(&self, area: Bounds<Pixels>) -> bool {
        self.views
            .values()
            .any(|view| view.borrow().occupied(area, ""))
    }
    fn group(&self, id: u64) -> Option<&Tile> {
        self.groups.iter().find(|node| node.contains(id))
    }
    pub(super) fn together(&self, a: u64, b: u64) -> bool {
        self.group(a).is_some_and(|g| g.contains(b))
    }
    pub(super) fn split(&self, id: u64) -> bool {
        self.group(id).is_some()
    }
    pub(super) fn root(&self, id: u64) -> u64 {
        self.group(id).map_or(id, |g| g.edge(true))
    }
    // Session ownership and pending callbacks use the original storage slots.
    // Navigation keeps only stable ids, appending newly opened sessions lazily.
    pub(super) fn ordered_indices(&self, tabs: &[WorkspaceTab]) -> Vec<usize> {
        let mut indices: Vec<_> = (0..tabs.len()).collect();
        if !self.ranks.is_empty() {
            indices.sort_by_key(|&i| self.ranks.get(&tabs[i].id).copied().unwrap_or(usize::MAX));
        }
        indices
    }

    pub(super) fn edges(&self, id: u64) -> (u64, u64) {
        self.group(id)
            .map_or((id, id), |g| (g.edge(true), g.edge(false)))
    }

    fn place(&mut self, tabs: &[WorkspaceTab], moved: &[u64], anchor: u64, after: bool) {
        let mut order: Vec<_> = self
            .ordered_indices(tabs)
            .into_iter()
            .map(|i| tabs[i].id)
            .filter(|id| !moved.contains(id))
            .collect();
        let Some(i) = order.iter().position(|id| *id == anchor) else {
            return;
        };
        let at = i + usize::from(after);
        order.splice(at..at, moved.iter().copied());
        self.ranks = order.into_iter().zip(0..).collect();
    }

    pub(super) fn reorder(&mut self, tabs: &[WorkspaceTab], from: u64, to: u64, after: bool) {
        if from == to || !tabs.iter().any(|t| t.id == from) || !tabs.iter().any(|t| t.id == to) {
            return;
        }
        if let Some(group) = self
            .groups
            .iter_mut()
            .find(|g| g.contains(from) && g.contains(to))
        {
            // Move one leaf within the existing layout, keeping divider ratios
            // and each live terminal's view, input and history attached to its id.
            let mut members = Vec::new();
            group.collect(&mut members);
            members.retain(|&id| id != from);
            let index = members.iter().position(|&id| id == to).unwrap();
            members.insert(index + usize::from(after), from);
            group.assign_leaves(&mut members.into_iter());
            self.place(tabs, &[from], to, after);
        } else {
            let mut moved = Vec::new();
            match self.group(from) {
                Some(group) => group.collect(&mut moved),
                None => moved.push(from),
            }
            let (first, last) = self.edges(to);
            self.place(tabs, &moved, if after { last } else { first }, after);
        }
    }

    pub(super) fn duplicated(&mut self, tabs: &[WorkspaceTab], original: u64, id: u64) {
        let last = self.edges(original).1;
        self.place(tabs, &[id], last, true);
    }

    pub(super) fn closed(&mut self, id: u64) -> Option<u64> {
        self.ranks.remove(&id);
        self.detach(id)
    }

    fn detach(&mut self, id: u64) -> Option<u64> {
        let i = self.groups.iter().position(|g| g.contains(id))?;
        let next = self.groups[i].remove(id);
        if matches!(self.groups[i], Tile::Leaf(_)) {
            self.groups.remove(i);
        }
        self.preview = None;
        next
    }
    fn dock(&mut self, tabs: &[WorkspaceTab], id: u64, target: u64, side: Side) {
        if id == target {
            return;
        }
        self.detach(id);
        self.place(tabs, &[id], target, !side.first());
        self.serial += 1;
        if let Some(group) = self.groups.iter_mut().find(|g| g.contains(target)) {
            group.split(self.serial, target, id, side);
        } else {
            let mut group = Tile::Leaf(target);
            group.split(self.serial, target, id, side);
            self.groups.push(group);
        }
        self.preview = None;
    }
    fn resize(&mut self, id: u64, ratio: f32, total: f32) {
        for g in &mut self.groups {
            if g.resize(id, ratio, total) {
                break;
            }
        }
    }
}

impl RiftApp {
    pub(super) fn view_for_terminal(&self, id: u64) -> View {
        self.panes
            .views
            .get(&id)
            .unwrap_or(&self.terminal_view_state)
            .clone()
    }

    pub(super) fn prepare_panes(&mut self, cx: &mut Context<Self>) {
        if !cx.has_active_drag() {
            self.panes.preview = None;
        }
        let Some(active) = self
            .active_tab()
            .filter(|t| matches!(t.kind, TabKind::LocalTerminal { .. }))
            .map(|t| t.id)
        else {
            self.panes.views.clear();
            return;
        };
        if self.panes.last != Some(active) {
            self.panes.previous = self.panes.last.replace(active);
        }
        let mut visible = Vec::new();
        if let Some(group) = self.panes.group(active) {
            group.collect(&mut visible);
        }
        if visible.is_empty() {
            if let Some(view) = self.panes.views.remove(&active) {
                self.terminal_view_state = view;
            }
            self.panes.views.clear();
            return;
        }
        self.panes.views.retain(|id, _| visible.contains(id));
        for id in visible {
            self.panes.views.entry(id).or_insert_with(|| {
                let current = self.terminal_view_state.borrow();
                if current.belongs_to(id) {
                    self.terminal_view_state.clone()
                } else {
                    Rc::new(RefCell::new(current.sibling()))
                }
            });
        }
        self.terminal_view_state = self.view_for_terminal(active);
    }

    pub(super) fn focus_terminal_pane(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(active) = self.active_tab().map(|t| t.id) else {
            return false;
        };
        if id == active {
            return true;
        }
        if !self.panes.together(id, active) {
            return false;
        }
        let Some(index) = self.tabs.iter().position(|tab| tab.id == id) else {
            return false;
        };
        self.cancel_terminal_gesture();
        self.file_ui.picked = None;
        self.pointer = Default::default();
        self.select_tab(index);
        self.terminal_view_state = self.view_for_terminal(id);
        window.focus(&self.focus_handle, cx);
        cx.notify();
        true
    }
}

#[derive(Clone)]
pub(super) struct TabDrag(pub(super) u64);
struct TabPreview {
    label: String,
    icon: Icon,
    offset: gpui::Point<Pixels>,
    p: ThemePalette,
}
impl Render for TabPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let p = self.p;
        div().relative().child(
            div()
                .absolute()
                .left(self.offset.x + px(12.))
                .top(self.offset.y + px(12.))
                .h(px(31.))
                .max_w(px(260.))
                .px(px(11.))
                .rounded(px(9.))
                .flex()
                .items_center()
                .gap(px(7.))
                .shadow_md()
                .border_1()
                .border_color(p.accent.opacity(0.55))
                .bg(p.bg_elevated.opacity(0.95))
                .text_size(px(12.))
                .text_color(p.text_primary)
                .child(self.icon.draw(15., p.accent))
                .child(div().truncate().child(self.label.clone())),
        )
    }
}
struct Resize(u64);
impl Render for Resize {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

impl RiftApp {
    pub(super) fn draggable_session(
        &self,
        el: gpui::Stateful<gpui::Div>,
        id: u64,
        label: String,
        icon: Icon,
        p: ThemePalette,
    ) -> gpui::Stateful<gpui::Div> {
        el.on_drag(TabDrag(id), move |_, offset, _, cx| {
            cx.new(|_| TabPreview {
                label: label.clone(),
                icon,
                offset,
                p,
            })
        })
    }

    fn is_terminal_id(&self, id: u64) -> bool {
        self.tabs
            .iter()
            .any(|t| t.id == id && matches!(t.kind, TabKind::LocalTerminal { .. }))
    }

    // A drag of the active tab onto its own single viewport uses the
    // previous terminal as its neighbour. Never duplicate a PTY.
    fn dock_target(&self, from: u64, over: u64) -> Option<u64> {
        if !self.is_terminal_id(from) || !self.is_terminal_id(over) {
            return None;
        }
        if from != over {
            return Some(over);
        }
        if self.panes.split(from) {
            return None;
        }
        self.panes
            .previous
            .filter(|&id| id != from && self.is_terminal_id(id))
            .or_else(|| {
                self.tabs
                    .iter()
                    .rev()
                    .find(|t| t.id != from && matches!(t.kind, TabKind::LocalTerminal { .. }))
                    .map(|t| t.id)
            })
    }

    fn drop_on_terminal(
        &mut self,
        from: u64,
        over: u64,
        side: Side,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.panes.preview = None;
        let Some(target) = self.dock_target(from, over) else {
            return;
        };
        self.cancel_terminal_gesture();
        self.file_ui.picked = None;
        self.pointer = Default::default();
        self.panes.dock(&self.tabs, from, target, side);
        if let Some(index) = self.tabs.iter().position(|t| t.id == from) {
            self.select_tab(index);
            window.focus(&self.focus_handle, cx);
        }
        cx.notify();
    }

    pub(super) fn detach_pane(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sibling) = self.panes.detach(id) else {
            return;
        };
        self.panes
            .place(&self.tabs, &[id], self.panes.edges(sibling).1, true);
        self.cancel_terminal_gesture();
        self.file_ui.picked = None;
        self.pointer = Default::default();
        if let Some(index) = self.tabs.iter().position(|t| t.id == id) {
            self.select_tab(index);
            window.focus(&self.focus_handle, cx);
        }
        cx.notify();
    }

    pub(super) fn render_pane_group(
        &self,
        tab: &WorkspaceTab,
        width: f32,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match self.panes.group(tab.id) {
            Some(group) => self.render_tile(group, width, p, cx),
            None => self.render_leaf(tab, width, p, cx),
        }
    }

    fn render_tile(
        &self,
        node: &Tile,
        width: f32,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match node {
            Tile::Leaf(id) => self
                .tabs
                .iter()
                .find(|t| t.id == *id)
                .map(|t| self.render_leaf(t, width, p, cx))
                .unwrap_or_else(|| div().into_any_element()),
            Tile::Split {
                id,
                vertical,
                ratio,
                a,
                b,
            } => {
                let (id, vertical, ratio) = (*id, *vertical, *ratio);
                let pane = |fraction: f32| {
                    let area = div()
                        .flex()
                        .flex_col()
                        .min_h(px(0.))
                        .min_w(px(0.))
                        .overflow_hidden();
                    if vertical {
                        area.w_full().h(relative(fraction))
                    } else {
                        area.h_full().w(relative(fraction))
                    }
                };
                let first =
                    self.render_tile(a, if vertical { width } else { width * ratio }, p, cx);
                let second = self.render_tile(
                    b,
                    if vertical {
                        width
                    } else {
                        width * (1. - ratio)
                    },
                    p,
                    cx,
                );
                let handle = div()
                    .id(("pane-divider", id))
                    .debug_selector(move || format!("pane-divider-{id}"))
                    .absolute()
                    .flex()
                    .justify_center()
                    .items_center()
                    .occlude()
                    .when(vertical, |s| {
                        s.left_0()
                            .top(relative(ratio))
                            .mt(px(-4.))
                            .w_full()
                            .h(px(8.))
                            .cursor_row_resize()
                    })
                    .when(!vertical, |s| {
                        s.top_0()
                            .left(relative(ratio))
                            .ml(px(-4.))
                            .h_full()
                            .w(px(8.))
                            .cursor_col_resize()
                    })
                    .hover(move |s| s.bg(p.accent.opacity(0.15)))
                    .child(if vertical {
                        div().w_full().h(px(1.)).bg(p.border)
                    } else {
                        div().w(px(1.)).h_full().bg(p.border)
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |app, e: &MouseDownEvent, _, cx| {
                            if e.click_count >= 2 {
                                app.panes.resize(id, 0.5, f32::MAX);
                                cx.notify();
                            }
                        }),
                    )
                    .on_drag(Resize(id), move |_, _, _, cx| cx.new(|_| Resize(id)));
                div()
                    .id(("split", id))
                    .size_full()
                    .min_w(px(0.))
                    .min_h(px(0.))
                    .relative()
                    .flex()
                    .when(vertical, |s| s.flex_col())
                    .when(!vertical, |s| s.flex_row())
                    .child(pane(ratio).child(first))
                    .child(pane(1. - ratio).child(second))
                    .child(handle)
                    .on_drag_move::<Resize>(cx.listener(
                        move |app, e: &DragMoveEvent<Resize>, _, cx| {
                            if e.drag(cx).0 != id {
                                return;
                            }
                            let bounds = e.bounds;
                            let (offset, total) = if vertical {
                                (e.event.position.y - bounds.top(), bounds.size.height)
                            } else {
                                (e.event.position.x - bounds.left(), bounds.size.width)
                            };
                            let length = f32::from(total).max(1.);
                            app.panes.resize(id, f32::from(offset) / length, length);
                            cx.notify();
                        },
                    ))
                    .into_any_element()
            }
        }
    }

    fn render_leaf(
        &self,
        tab: &WorkspaceTab,
        width: f32,
        p: ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = tab.id;
        let active = self.active_tab().is_some_and(|t| t.id == id);
        let preview = self
            .panes
            .preview
            .filter(|&(_, over, _)| over == id && cx.has_active_drag())
            .map(|v| v.2);
        let bounds = Rc::new(std::cell::Cell::new(Bounds::default()));
        let marker = bounds.clone();
        let viewport = self.render_terminal_tab(tab, width, p, cx);
        div()
            .id(("pane", id))
            .debug_selector(move || format!("terminal-pane-{id}"))
            .size_full()
            .min_w(px(0.))
            .min_h(px(0.))
            .flex()
            .flex_col()
            .relative()
            .overflow_hidden()
            .child(viewport)
            .child(
                gpui::canvas(move |rect, _, _| marker.set(rect), |_, _, _, _| {})
                    .absolute()
                    .inset_0(),
            )
            .when(self.panes.split(id) && active, |s| {
                s.child(
                    div()
                        .debug_selector(move || format!("pane-active-{id}"))
                        .absolute()
                        .top_0()
                        .left_0()
                        .h(px(2.))
                        .w_full()
                        .bg(p.accent.opacity(0.68)),
                )
            })
            .when_some(preview, |s, side| {
                let vertical = side.vertical();
                let overlay = div()
                    .absolute()
                    .debug_selector(move || format!("pane-preview-{id}"))
                    .when(vertical, |s| s.left_0().w_full().h(relative(0.5)))
                    .when(!vertical, |s| s.top_0().h_full().w(relative(0.5)))
                    .when(vertical && side.first(), |s| s.top_0())
                    .when(vertical && !side.first(), |s| s.bottom_0())
                    .when(!vertical && side.first(), |s| s.left_0())
                    .when(!vertical && !side.first(), |s| s.right_0())
                    .p(px(5.))
                    .child(
                        div()
                            .size_full()
                            .rounded(px(10.))
                            .border_1()
                            .border_color(p.accent.opacity(0.72))
                            .bg(p.accent.opacity(0.14)),
                    );
                s.child(overlay)
            })
            .on_drag_move::<TabDrag>(cx.listener(move |app, e: &DragMoveEvent<TabDrag>, _, cx| {
                let drag = e.drag(cx).0;
                let pos = e.event.position;
                let old = app.panes.preview;
                if e.bounds.contains(&pos) && app.dock_target(drag, id).is_some() {
                    app.panes.preview = Some((drag, id, Side::at(pos, e.bounds)));
                } else if old.is_some_and(|(_, over, _)| over == id) {
                    app.panes.preview = None;
                }
                if old != app.panes.preview {
                    cx.notify();
                }
            }))
            .on_drop(cx.listener(move |app, d: &TabDrag, w, cx| {
                let pos = w.mouse_position();
                let rect = bounds.get();
                if rect.contains(&pos) {
                    app.drop_on_terminal(d.0, id, Side::at(pos, rect), w, cx);
                    cx.stop_propagation();
                }
            }))
            .into_any_element()
    }
}
