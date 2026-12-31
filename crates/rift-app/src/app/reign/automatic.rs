//! The driver lives with the paired account, independently of which tab has
//! focus. A tick only compares local metadata. An idle check reads the remote
//! directory revision, not the encrypted document or every local password.
use super::*;
use rift_core::LoginIdentity;

const PROBE_AFTER: u32 = 60;
const QUIET_TICKS: u32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Pass {
    Check,
    Merge,
}

#[derive(Default)]
pub(super) struct Automatic {
    timer: Option<gpui::Task<()>>,
    observed: Option<Snapshot>,
    dirty: bool,
    quiet: u32,
    idle: u32,
    retry: u32,
    failures: u8,
    pub(super) paused: bool,
    pub(super) running: bool,
}

struct Snapshot {
    source: ProfileStore,
    identities: Vec<LoginIdentity>,
    changes: u64,
}
impl Snapshot {
    fn new(app: &RiftApp) -> Self {
        Self {
            source: app.store.clone(),
            identities: app.settings.settings().login_identities.clone(),
            changes: app.vault.change_serial(),
        }
    }
    fn matches(&self, app: &RiftApp) -> bool {
        self.changes == app.vault.change_serial()
            && self.identities == app.settings.settings().login_identities
            && self.source.profiles() == app.store.profiles()
            && self.source.groups() == app.store.groups()
            && self.source.sync_index() == app.store.sync_index()
    }
}

impl Automatic {
    pub(super) fn stop(&mut self) {
        *self = Self::default();
    }
    pub(super) fn completed(&mut self) {
        self.failures = 0;
        self.retry = 0;
        self.paused = false;
        self.idle = 0;
    }
    pub(super) fn failed(&mut self, blocked: bool) {
        self.paused = blocked;
        self.dirty = true;
        self.retry = (10_u32 << self.failures.min(5)).min(300);
        self.failures = self.failures.saturating_add(1);
    }
    pub(super) fn checked(&mut self, changed: bool) {
        self.idle = 0;
        if changed {
            self.dirty = true;
        }
    }
    fn tick(&mut self, changed: bool) -> Option<Pass> {
        if changed {
            self.dirty = true;
            self.quiet = QUIET_TICKS;
        }
        if self.paused || self.running {
            return None;
        }
        if self.retry > 0 {
            self.retry -= 1;
            return None;
        }
        if self.dirty {
            if self.quiet > 0 {
                self.quiet -= 1;
                return None;
            }
            return Some(Pass::Merge);
        }
        self.idle += 1;
        (self.idle >= PROBE_AFTER).then_some(Pass::Check)
    }
}

impl RiftApp {
    pub(super) fn retry_restore(&mut self, cx: &mut Context<Self>) {
        let serial = self.reign.serial;
        self.reign.auto.failed(false);
        let wait = Duration::from_secs(self.reign.auto.retry.into());
        self.reign.auto.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |app, cx| {
                if app.reign.serial == serial
                    && app.reign.login.is_none()
                    && app.reign.request.is_none()
                    && app.reign.password.is_empty()
                    && app.settings.settings().reign_authorized
                    && app.settings.settings().reign_auto_sync
                {
                    app.restore_reign(false, cx)
                }
            });
        }));
    }
    pub(super) fn arm_sync(&mut self, cx: &mut Context<Self>) {
        self.reign.auto.stop();
        if !self.settings.settings().reign_auto_sync
            || (self.reign.directory.is_none() && !self.reign.directory_pending)
            || !self.reign.login.as_ref().is_some_and(|u| u.sync_enabled())
        {
            return;
        }
        if !self.reign.reviewed && !self.reign.directory_pending {
            self.reign.auto.paused = true;
            self.reign.note = "请先确认本机连接库与当前账号的首次合并".into();
        }
        self.reign.auto.timer = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this.update(cx, |app, cx| app.sync_tick(cx)).is_err() {
                    break;
                }
            }
        }));
    }

    pub(super) fn sync_committed(&mut self, cx: &mut Context<Self>) {
        self.reign.reviewed = true;
        if self.settings.settings().reign_auto_sync && self.reign.auto.timer.is_none() {
            self.arm_sync(cx);
        }
        if self.reign.auto.timer.is_some() {
            let snapshot = Snapshot::new(self);
            self.reign.auto.observed = Some(snapshot);
        }
        self.reign.auto.dirty = false;
        self.reign.auto.completed();
    }

    pub(super) fn sync_tick(&mut self, cx: &mut Context<Self>) {
        if !self.settings.settings().reign_auto_sync
            || self.reign.busy()
            || self.reign.auto.paused
            || self.reign.request.is_some()
            || self.reign.review.is_some()
            || self.reign.confirm.is_some()
            || self.reign.include_keys
            || self.show_new_profile_modal
            || self.management.blocks_restart()
            || self.management.remove_identity.is_some()
            || !self
                .reign
                .login
                .as_ref()
                .is_some_and(|user| user.sync_enabled())
        {
            return;
        }
        if self.reign.directory_pending {
            if self.reign.auto.retry > 0 {
                self.reign.auto.retry -= 1;
            } else {
                self.run_reign(Action::Auto(Pass::Check), cx);
            }
            return;
        }
        if !self.reign.reviewed || self.reign.directory.is_none() {
            return;
        }
        let changed = !self
            .reign
            .auto
            .observed
            .as_ref()
            .is_some_and(|s| s.matches(self));
        if changed {
            self.reign.auto.observed = Some(Snapshot::new(self))
        }
        if let Some(pass) = self.reign.auto.tick(changed) {
            self.run_reign(Action::Auto(pass), cx);
        }
    }
    pub(super) fn toggle_auto_sync(&mut self, cx: &mut Context<Self>) {
        if self.reign.busy() {
            return;
        }
        let enabled = !self.settings.settings().reign_auto_sync;
        self.settings.settings_mut().reign_auto_sync = enabled;
        if let Err(error) = self.settings.save() {
            self.settings.settings_mut().reign_auto_sync = !enabled;
            self.reign.failed = true;
            self.reign.note = format!("无法保存自动同步设置，{error}");
        } else {
            self.reign.failed = false;
            if enabled && self.reign.directory.is_some() && self.store.sync_index().is_none() {
                // Opting in on an already-paired device with no prior owner
                // is equivalent to choosing automatic sync while pairing.
                self.reign.reviewed = true;
            }
            self.reign.note = if enabled {
                "自动同步已开启"
            } else {
                "自动同步已关闭"
            }
            .into();
            self.arm_sync(cx);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn changes_are_coalesced_and_idle_only_checks_the_revision() {
        let mut s = Automatic::default();
        assert_eq!(s.tick(true), None);
        assert_eq!(s.tick(true), None);
        assert_eq!(s.tick(false), None);
        assert_eq!(s.tick(false), Some(Pass::Merge));
        s.running = true;
        assert_eq!(s.tick(false), None);
        s.running = false;
        s.completed();
        s.dirty = false;
        for _ in 1..PROBE_AFTER {
            assert_eq!(s.tick(false), None);
        }
        assert_eq!(s.tick(false), Some(Pass::Check));
    }
    #[test]
    fn failed_requests_back_off_but_locked_or_rejected_items_require_an_action() {
        let mut s = Automatic::default();
        s.failed(false);
        for _ in 0..10 {
            assert_eq!(s.tick(false), None)
        }
        assert_eq!(s.tick(false), Some(Pass::Merge));
        for _ in 0..7 {
            s.failed(false);
        }
        assert_eq!(s.retry, 300);
        s.failed(true);
        for _ in 0..1000 {
            assert_eq!(s.tick(false), None)
        }
        s.completed();
        assert_eq!(s.failures, 0);
        assert!(!s.paused);
    }
}
