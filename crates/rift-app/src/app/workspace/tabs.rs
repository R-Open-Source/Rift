//! The menu targets a stable session id. Opening it never switches sessions.
use super::*;

// The hit target is an insertion edge, not a storage index. Resolve it
// again on release, since a tab may close or scroll underneath a drag.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Insertion {
    pub(super) id: u64,
    pub(super) after: bool,
}

impl RiftApp {
    pub(super) fn navigation_indices(&self, horizontal: bool) -> Vec<usize> {
        self.panes
            .ordered_indices(&self.tabs)
            .into_iter()
            .filter(|&i| {
                self.listed_session(&self.tabs[i])
                    || (horizontal && self.active_tab == Some(i) && is_utility(&self.tabs[i]))
            })
            .collect()
    }

    pub(in crate::app) fn adjacent_session(&self, index: usize) -> Option<u64> {
        let ids = self.navigation_indices(false);
        let i = ids.iter().position(|&n| n == index)?;
        ids.get(i + 1)
            .or_else(|| ids.get(i.checked_sub(1)?))
            .map(|&n| self.tabs[n].id)
    }

    pub(super) fn navigation_scroll(&self) -> &ScrollHandle {
        if self.sidebar_collapsed() {
            &self.ui.tab_scroll
        } else {
            &self.ui.session_scroll
        }
    }

    fn insertion_at(&self, from: u64, pos: Point<Pixels>) -> Option<Insertion> {
        let scroll = self.navigation_scroll();
        let horizontal = self.sidebar_collapsed();
        let mut drop_zone = scroll.bounds();
        // The blank drag area after "+" also accepts a drop at the end.
        if horizontal {
            drop_zone.size.width = self.ui.tab_tail.bounds().right() - drop_zone.left();
        }
        if !drop_zone.contains(&pos) {
            return None;
        }
        let axis = |pt: Point<Pixels>| if horizontal { pt.x } else { pt.y };
        // GPUI stores child bounds before applying the scroll translation.
        let cursor = axis(pos) - axis(scroll.offset());
        let indices = self.navigation_indices(horizontal);
        let source = indices.iter().position(|&i| self.tabs[i].id == from)?;
        let mut at = 0;
        while at < indices.len() {
            let id = self.tabs[indices[at]].id;
            let last = if self.panes.together(from, id) {
                at
            } else {
                let end = self.panes.edges(id).1;
                at + indices[at..].iter().position(|&i| self.tabs[i].id == end)?
            };
            let start = axis(scroll.bounds_for_item(at)?.origin);
            let bounds = scroll.bounds_for_item(last)?;
            let end = if horizontal {
                bounds.right()
            } else {
                bounds.bottom()
            };
            if cursor <= end + px(1.5) || last + 1 == indices.len() {
                let center = (start + end) * 0.5;
                let after = cursor > center || (cursor == center && source < at);
                let target = self.tabs[indices[if after { last } else { at }]].id;
                return (target != from).then_some(Insertion { id: target, after });
            }
            at = last + 1;
        }
        None
    }

    pub(super) fn update_tab_drag(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !cx.has_active_drag() {
            self.ui.dragged_tab = None;
        }
        let pos = window.mouse_position();
        self.ui.insertion = None;
        let Some(id) = self.ui.dragged_tab else {
            return;
        };
        let scroll = self.navigation_scroll();
        let bounds = scroll.bounds();
        if !bounds.contains(&pos) {
            self.ui.insertion = self.insertion_at(id, pos);
            return;
        }
        // Continue scrolling while the pointer is held at either edge.
        let step = |p: Pixels, start: Pixels, end: Pixels, offset: Pixels, max: Pixels| {
            let delta = (px(22.) - (p - start)).max(px(0.)) - (px(22.) - (end - p)).max(px(0.));
            (offset + delta * 0.55).clamp(-max, px(0.))
        };
        let old = scroll.offset();
        let max = scroll.max_offset();
        let mut next = old;
        if self.sidebar_collapsed() {
            next.x = step(pos.x, bounds.left(), bounds.right(), old.x, max.x);
        } else {
            next.y = step(pos.y, bounds.top(), bounds.bottom(), old.y, max.y);
        }
        if next != old {
            scroll.set_offset(next);
            window.request_animation_frame();
        }
        self.ui.insertion = self.insertion_at(id, pos);
    }

    pub(super) fn draggable_list(
        &self,
        list: gpui::Stateful<gpui::Div>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        list.on_drag_move::<panes::TabDrag>(cx.listener(
            |app, e: &gpui::DragMoveEvent<panes::TabDrag>, _, cx| {
                let id = e.drag(cx).0;
                if e.bounds.contains(&e.event.position) || app.ui.dragged_tab.is_some() {
                    app.ui.dragged_tab = Some(id);
                    cx.notify();
                }
            },
        ))
        .on_drop(cx.listener(|app, drag: &panes::TabDrag, window, cx| {
            app.ui.dragged_tab = None;
            app.ui.insertion = None;
            if let Some(target) = app.insertion_at(drag.0, window.mouse_position()) {
                app.panes
                    .reorder(&app.tabs, drag.0, target.id, target.after);
            }
            cx.stop_propagation();
            cx.notify();
        }))
    }
}

#[derive(Clone, Copy)]
pub(super) enum Action {
    Duplicate,
    Rename,
    Close,
}

impl RiftApp {
    pub(super) fn session_action(
        &mut self,
        id: u64,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.restore_workspace_focus();
        window.focus(&self.focus_handle, cx);
        cx.notify();
        let Some(index) = self.tabs.iter().position(|tab| tab.id == id) else {
            return;
        };
        let TabKind::LocalTerminal { session, ssh, .. } = &self.tabs[index].kind else {
            return;
        };
        match action {
            Action::Rename => {
                self.select_tab(index);
                self.start_tab_rename();
            }
            Action::Close => self.close_tab_async(index, cx),
            // A shared terminal is a view of a peer's process. It cannot be
            // forked here, and must never silently turn into a local shell.
            Action::Duplicate if session.remote().is_some() => {}
            Action::Duplicate => {
                if ssh.is_none()
                    && session.is_alive()
                    && let Some(pid) = session.process_id()
                {
                    cx.spawn(async move |this, cx| {
                        let cwd = cx.background_executor().spawn(async move {
                            files::cwd_for_pid(pid).map(PathBuf::from).filter(|p| p.is_dir())
                        }).await;
                        let _ = this.update(cx, |app, cx| {
                            if app.tabs.iter().find(|t| t.id == id).is_some_and(|t| {
                                matches!(&t.kind, TabKind::LocalTerminal { session, .. } if session.process_id() == Some(pid))
                            }) {
                                app.duplicate_terminal(id, cwd, cx);
                            }
                        });
                    }).detach();
                } else {
                    self.duplicate_terminal(id, None, cx);
                }
            }
        }
    }

    fn duplicate_terminal(&mut self, id: u64, cwd: Option<PathBuf>, cx: &mut Context<Self>) {
        let Some(index) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        let next = self.alloc_tab_id();
        let source = &self.tabs[index];
        let TabKind::LocalTerminal { config, ssh, .. } = &source.kind else {
            return;
        };
        let mut config = config.clone();
        if let Some(path) = cwd {
            config.working_dir = Some(path);
        }
        let link = ssh
            .as_ref()
            .map(|s| s.restart(self.make_wake()).map(Arc::new))
            .transpose();
        // Copy launch settings, never live PTYs, pending input, forwarded ports
        // or file panels. Rift retains the original route and vault scope.
        match link.and_then(|link| {
            WorkspaceTab::open_shell(
                next,
                source.title.clone(),
                config,
                Some(self.make_wake()),
                link,
                self.initial_terminal_size(),
            )
        }) {
            Ok(mut tab) => {
                tab.alias.clone_from(&source.alias);
                tab.source_profile.clone_from(&source.source_profile);
                if let Some(profile) = &tab.source_profile {
                    self.remember_profile(profile);
                }
                self.tabs.insert(index + 1, tab);
                self.panes.duplicated(&self.tabs, id, next);
                self.ui.return_tabs.insert(next, id);
                self.select_tab(index + 1);
            }
            Err(e) => self.status_message = format!("复制会话失败，{e}"),
        }
        cx.notify();
    }
}
