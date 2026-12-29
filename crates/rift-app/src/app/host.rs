//! Connection and reusable credential editing. The serializable drafts never contain a
//! password. A saved identity can only fill a host after explicit selection.
mod address;
mod choices;
mod dropdown;
mod keys;
pub(super) mod view;
use super::*;
use rift_core::LoginIdentity;
use rift_desktop::{CredentialVault, LoginKey, StoredLogin};
use zeroize::Zeroizing;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Picker {
    Gateway,
    Key,
    Identity,
    Group,
    Tags,
    Value(FocusedTarget),
}

// Only one sheet is visible. When creating a dependency in place, move
// (never clone) the underlying draft, including its masked password and scroll.
struct ParentForm {
    draft: ConnectionDraft,
    editing: Option<String>,
    form: HostForm,
}

#[derive(Default)]
pub(super) struct HostForm {
    parent: Option<Box<ParentForm>>,
    address: address::AddressFill,
    pub(super) copy_of: Option<String>,
    pub(super) copy_credentials: bool,
    pub(super) secret: Zeroizing<String>,
    pub(super) access_id: Zeroizing<String>,
    pub(super) token: Zeroizing<String>,
    pub(super) confirm: Zeroizing<String>,
    pub(super) creating_key: bool,
    pub(super) key_text: Option<rift_desktop::SshKeyImport>,
    pub(super) search: String,
    pub(super) picker: Option<Picker>,
    pub(super) saving: bool,
    pub(super) identity: Option<LoginIdentity>,
    pub(super) selected: Option<LoginIdentity>,
    pub(super) scroll: gpui::ScrollHandle,
    pub(super) cursor: usize,
    pub(super) choices_scroll: gpui::ScrollHandle,
    current_value: Option<String>,
    anchors: dropdown::Anchors,
}

impl HostForm {
    pub(super) fn nested(&self) -> bool {
        self.parent.is_some()
    }

    fn parent_profile_id(&self) -> Option<&str> {
        let mut current = self;
        while let Some(parent) = &current.parent {
            if let Some(id) = &parent.editing {
                return Some(id);
            }
            current = &parent.form;
        }
        None
    }

    pub(super) fn reset_choice(&mut self) {
        self.selected = None;
    }
}

// Profile persistence follows the vault writes. If a later write or the
// profile save fails, restore every affected slot, including SSH passphrases.
#[derive(Default)]
struct LoginRollback(Vec<(LoginKey, Option<StoredLogin>)>);

impl LoginRollback {
    fn apply(
        vault: &CredentialVault,
        changes: Vec<(LoginKey, StoredLogin)>,
    ) -> Result<Self, String> {
        let mut rollback = Self::default();
        for (key, login) in changes {
            let result = vault.stored_login(&key).and_then(|old| {
                vault.save_login(&key, &login)?;
                Ok(old)
            });
            match result {
                Ok(old) => rollback.0.push((key, old)),
                Err(error) => {
                    rollback.restore(vault)?;
                    return Err(error);
                }
            }
        }
        Ok(rollback)
    }

    fn restore(self, vault: &CredentialVault) -> Result<(), String> {
        let mut result = Ok(());
        for (key, old) in self.0.into_iter().rev() {
            let restored = match old {
                Some(login) => vault.save_login(&key, &login),
                None => vault.forget(&key),
            };
            result = result.and(restored);
        }
        result
    }
}

// The first saved gateway may itself use a manually specified jump chain.
fn route_labels(saved: &[ConnectionProfile], target: &ConnectionProfile) -> Vec<String> {
    let mut labels = Vec::new();
    if let ConnectionConfig::Ssh(config) = &saved.first().unwrap_or(target).config
        && let Some(prefix) = &config.jump_host
    {
        labels.extend(prefix.split(',').map(|hop| hop.trim().to_owned()));
    }
    labels.extend(saved.iter().map(|hop| hop.name.clone()));
    labels
}

impl RiftApp {
    pub(super) fn ssh_route_hint(&self, profile: &ConnectionProfile) -> Option<String> {
        let ConnectionConfig::Ssh(cfg) = &profile.config else {
            return None;
        };
        if cfg.jump_profile_id.is_none() && cfg.jump_host.is_none() {
            return None;
        }
        let endpoint = profile.endpoint_summary();
        let address = endpoint.trim_start_matches("ssh://");
        Some(match self.store.ssh_gateways(profile) {
            Ok(hops) => {
                let path = route_labels(&hops, profile).join("  →  ");
                format!("本机  →  {path}  →  {address}")
            }
            Err(e) => format!("{address}  ·  {e}"),
        })
    }

    pub(super) fn open_key_form(&mut self) {
        self.open_new_profile_modal(Some(ProtocolKind::Ssh));
        self.host_form.creating_key = true;
        self.focused_target = FocusedTarget::ProfileName;
    }

    pub(super) fn open_key_import(&mut self) {
        self.open_key_form();
        self.host_form.key_text = Some(Default::default());
    }

    fn create_from_picker(&mut self, kind: Picker) {
        self.close_host_picker();
        let parent = Box::new(ParentForm {
            draft: std::mem::take(&mut self.draft),
            editing: self.editing_profile_id.take(),
            form: std::mem::take(&mut self.host_form),
        });
        let protocol = parent.draft.protocol;
        match kind {
            Picker::Gateway => self.open_new_profile_modal(Some(ProtocolKind::Ssh)),
            Picker::Key => self.open_key_form(),
            Picker::Identity => self.new_identity(protocol),
            _ => unreachable!("only SSH credentials and gateways use nested forms"),
        }
        self.host_form.parent = Some(parent);
    }

    pub(super) fn restore_parent_form(&mut self) -> bool {
        let Some(parent) = self.host_form.parent.take() else {
            return false;
        };
        self.editing_profile_id = parent.editing;
        self.draft = parent.draft;
        self.host_form = parent.form;
        self.focused_target = FocusedTarget::None;
        true
    }

    pub(super) fn new_identity(&mut self, protocol: ProtocolKind) {
        let username = if protocol == ProtocolKind::S3 {
            String::new()
        } else {
            ConnectionDraft::for_protocol(protocol).username
        };
        self.open_identity(LoginIdentity {
            protocol,
            id: uuid::Uuid::new_v4().to_string(),
            name: String::new(),
            username,
            key_path: None,
            has_password: false,
        });
    }

    pub(super) fn open_identity(&mut self, identity: LoginIdentity) {
        self.open_new_profile_modal(Some(identity.protocol));
        self.draft.name = identity.name.clone();
        self.draft.username = identity.username.clone();
        self.draft.key_path = identity
            .key_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.host_form.identity = Some(identity);
        self.focused_target = FocusedTarget::ProfileName;
    }

    pub(super) fn fill_identity(&mut self, identity: LoginIdentity) {
        if identity.protocol != self.draft.protocol {
            return;
        }
        self.hide_credential();
        self.draft.username.clone_from(&identity.username);
        self.profile_field_edited(FocusedTarget::ProfileUsername);
        self.draft.key_path = identity
            .key_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.host_form.secret = Default::default();
        self.host_form.access_id = Default::default();
        self.host_form.token = Default::default();
        self.host_form.selected = Some(identity);
        self.close_host_picker();
    }

    pub(super) fn close_host_picker(&mut self) {
        let picker = self.host_form.picker.take();
        self.host_form.search.clear();
        self.host_form.current_value = None;
        if self.focused_target == FocusedTarget::HostPickerSearch {
            self.focused_target = picker
                .and_then(Picker::input)
                .filter(|&target| {
                    target != FocusedTarget::ProfileJumpHost || self.draft.jump_profile_id.is_none()
                })
                .unwrap_or(FocusedTarget::None);
        }
        self.sync_text_editor();
    }

    pub(super) fn set_host_protocol(&mut self, protocol: ProtocolKind) {
        if self.draft.protocol != protocol {
            self.hide_credential();
            if let Some(identity) = &self.host_form.identity {
                if self.host_form.nested()
                    || !identity.name.is_empty()
                    || !matches!(
                        protocol,
                        ProtocolKind::Ssh | ProtocolKind::Smb | ProtocolKind::S3
                    )
                {
                    return;
                }
                let name = std::mem::take(&mut self.draft.name);
                self.new_identity(protocol);
                self.draft.name = name;
                return;
            }
            self.host_form = Default::default();
            self.draft.set_protocol(protocol);
            self.text_editor.clear_secret();
        }
        self.focused_target = if protocol == ProtocolKind::Ssh && self.host_form.identity.is_none()
        {
            FocusedTarget::ProfileHost
        } else {
            FocusedTarget::ProfileName
        };
    }

    fn identity_draft(&self) -> Result<LoginIdentity, String> {
        let mut id = self.host_form.identity.clone().ok_or("未选中身份")?;
        id.username = if id.protocol == ProtocolKind::S3 {
            String::new()
        } else {
            self.draft.username.trim().to_owned()
        };
        id.name = self.draft.name.trim().to_owned();
        id.key_path = (id.protocol == ProtocolKind::Ssh && !self.draft.key_path.trim().is_empty())
            .then(|| PathBuf::from(self.draft.key_path.trim()));
        id.has_password |= !self.host_form.secret.is_empty();
        id.validate().map_err(|e| e.to_string())?;
        Ok(id)
    }

    fn store_identity(&mut self, identity: LoginIdentity) -> bool {
        let fill = self.host_form.nested().then(|| identity.clone());
        let mut next = self.settings.clone();
        let records = &mut next.settings_mut().login_identities;
        if let Some(current) = records.iter_mut().find(|r| r.id == identity.id) {
            *current = identity;
        } else {
            records.push(identity);
        }
        if let Err(e) = next.save() {
            self.draft.error = Some(e.to_string());
            return false;
        }
        self.settings = next;
        self.close_new_profile_modal();
        if let Some(identity) = fill {
            self.fill_identity(identity);
            self.draft.error = None;
        }
        true
    }

    fn commit_form(&mut self, identity: Option<LoginIdentity>) -> bool {
        match identity {
            Some(entry) => self.store_identity(entry),
            None => self.save_new_profile(),
        }
    }

    pub(super) fn submit_profile(&mut self, cx: &mut Context<Self>) {
        if self.host_form.saving {
            return;
        }
        if self.host_form.creating_key {
            self.create_keypair(cx);
            return;
        }
        self.hide_credential();
        let identity = if self.host_form.identity.is_some() {
            match self.identity_draft() {
                Ok(record) => Some(record),
                Err(e) => {
                    self.draft.error = Some(e);
                    return;
                }
            }
        } else {
            None
        };
        let from = self
            .host_form
            .selected
            .as_ref()
            .filter(|s| {
                s.has_password
                    && s.protocol == self.draft.protocol
                    && (s.protocol == ProtocolKind::S3 || s.username == self.draft.username)
            })
            .map(LoginKey::for_identity);
        let empty = self.host_form.secret.is_empty()
            && self.host_form.access_id.is_empty()
            && self.host_form.token.is_empty();
        let inherit = self.host_form.copy_credentials && self.host_form.selected.is_none();
        if empty && from.is_none() && !inherit {
            self.commit_form(identity);
            return;
        }
        if !empty
            && self.draft.protocol == ProtocolKind::S3
            && (self.host_form.access_id.trim().is_empty() || self.host_form.secret.is_empty())
        {
            self.draft.error = Some("请同时填写访问密钥 ID 和访问密钥".into());
            return;
        }
        if (!empty || from.is_some())
            && self.draft.protocol == ProtocolKind::Smb
            && self.draft.username.trim().is_empty()
        {
            self.draft.error = Some("保存 SMB 密码时请填写用户名".into());
            return;
        }
        let mut duplicate = None;
        let dest = if let Some(record) = &identity {
            LoginKey::for_identity(record)
        } else {
            let profile = match self.pending_profile().and_then(|p| {
                if p.kind() == ProtocolKind::Ssh {
                    self.store.ssh_gateways(&p)?;
                }
                Ok(p)
            }) {
                Ok(p) => p,
                Err(e) => {
                    self.draft.error = Some(e.to_string());
                    return;
                }
            };
            if inherit {
                let Some(src) = self
                    .host_form
                    .copy_of
                    .as_deref()
                    .and_then(|id| self.store.get(id))
                else {
                    self.draft.error = Some("原连接已不存在".into());
                    return;
                };
                duplicate = Some((src.clone(), profile.clone()));
            }
            let key = if profile.kind() == ProtocolKind::Ssh {
                LoginKey::ssh_password(&profile)
            } else {
                LoginKey::for_profile(&profile)
            };
            let Some(key) = key else {
                self.draft.error = Some("本地终端无需登录凭据".into());
                return;
            };
            key
        };
        self.draft.error = None;
        self.host_form.saving = true;
        self.focused_target = FocusedTarget::None;
        self.text_editor.clear_secret();
        let password = self.host_form.secret.clone();
        let access_id = self.host_form.access_id.clone();
        let token = self.host_form.token.clone();
        let vault = self.vault.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let storage = vault.clone();
            let expected_copy = duplicate.as_ref().map(|(_, dst)| dst.clone());
            let result = cx
                .background_executor()
                .spawn(async move {
                    let login = if !empty {
                        Some(StoredLogin::new(access_id.trim(), &password, &token)?)
                    } else if let Some(source) = from {
                        Some(
                            storage
                                .stored_login(&source)?
                                .ok_or("找不到通用凭据，请在「登录凭据」中更新")?,
                        )
                    } else {
                        None
                    };
                    let mut changes = match &duplicate {
                        Some((src, dst)) => storage.duplicate_logins(src, dst, login.is_none())?,
                        None => Vec::new(),
                    };
                    if let Some(login) = login {
                        changes.push((dest, login));
                    }
                    LoginRollback::apply(&storage, changes)
                })
                .await;
            match result {
                Err(e) => {
                    let _ = this.update(cx, |app, cx| {
                        app.host_form.saving = false;
                        app.draft.error = Some(format!("凭据未保存，{e}"));
                        cx.notify();
                    });
                }
                Ok(previous) => {
                    let committed = this
                        .update(cx, |app, cx| {
                            // The store may have changed while the keychain was open.
                            let result = if expected_copy.as_ref().is_some_and(|expected| {
                                app.pending_profile().as_ref().ok() != Some(expected)
                            }) {
                                app.draft.error = Some("连接已变更，请重新保存副本".into());
                                false
                            } else {
                                app.commit_form(identity)
                            };
                            cx.notify();
                            result
                        })
                        .unwrap_or(false);
                    if !committed {
                        // A failed TOML write must not replace an existing password.
                        let restored = cx
                            .background_executor()
                            .spawn(async move { previous.restore(&vault) })
                            .await;
                        let _ = this.update(cx, |app, cx| {
                            app.host_form.saving = false;
                            if let Err(e) = restored {
                                app.draft.error =
                                    Some(format!("无法恢复原凭据，请检查系统凭据存储。{e}"));
                            }
                            cx.notify();
                        });
                    }
                }
            }
        })
        .detach();
    }

    fn remove_identity_record(&mut self, id: &str) -> Result<(), String> {
        let mut next = self.settings.clone();
        next.settings_mut().login_identities.retain(|r| r.id != id);
        next.save().map_err(|e| e.to_string())?;
        self.settings = next;
        Ok(())
    }

    pub(super) fn delete_identity(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(record) = self
            .settings
            .settings()
            .login_identities
            .iter()
            .find(|r| r.id == id)
        else {
            return;
        };
        self.management.remove_identity = None;
        self.management.credential_error = None;
        cx.notify();
        if !record.has_password {
            self.management.credential_error = self.remove_identity_record(&id).err();
            return;
        }
        if !self.management.removing_identities.insert(id.clone()) {
            return;
        }
        // Retain the record if the OS store is locked. If writing settings
        // fails, restore the old secret before enabling another edit.
        let vault = self.vault.clone();
        let key = LoginKey::for_identity(record);
        cx.spawn(async move |this, cx| {
            let storage = vault.clone();
            let original = key.clone();
            let removed = cx
                .background_executor()
                .spawn(async move {
                    let previous = storage.stored_login(&original)?;
                    storage.forget(&original)?;
                    Ok::<_, String>(previous)
                })
                .await;
            let error = match removed {
                Err(e) => Some(format!("未能清除通用凭据，{e}")),
                Ok(previous) => {
                    let failure = this
                        .update(cx, |app, _| app.remove_identity_record(&id))
                        .unwrap_or_else(|_| Err("未能保存身份更改".into()))
                        .err();
                    if failure.is_some()
                        && let Some(old) = previous
                        && let Err(e) = cx
                            .background_executor()
                            .spawn(async move { vault.save_login(&key, &old) })
                            .await
                    {
                        Some(format!("无法恢复原凭据，请检查系统凭据存储。{e}"))
                    } else {
                        failure
                    }
                }
            };
            let _ = this.update(cx, |app, cx| {
                app.management.removing_identities.remove(&id);
                if error.is_some() {
                    app.management.credential_error = error;
                }
                cx.notify();
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Modifiers, TestAppContext, VisualTestContext, size};
    use std::fs;

    fn click(cx: &mut VisualTestContext, selector: &'static str) {
        let bounds = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("missing {selector}"));
        cx.simulate_click(bounds.center(), Modifiers::none());
        cx.run_until_parked();
    }

    fn right_click(cx: &mut VisualTestContext, id: &'static str) {
        let at = cx.debug_bounds(id).unwrap().center();
        cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
    }

    fn replace_input(cx: &mut VisualTestContext, text: &str) {
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-a"
        } else {
            "ctrl-a"
        });
        cx.simulate_input(text);
        cx.run_until_parked();
    }

    #[gpui::test]
    fn ssh_label_fills_untouched_fields_and_tracks_typing_and_paste(cx: &mut TestAppContext) {
        let (view, cx) = cx.add_window_view(|window, cx| {
            let app = RiftApp::new(ProfileStore::new_in_memory(), cx);
            window.focus(&app.focus_handle, cx);
            app
        });
        cx.simulate_resize(size(px(1060.), px(780.)));
        cx.run_until_parked();
        click(cx, "btn-new-profile");
        click(cx, "modal-profile-name");
        for part in ["no", "va@192", ".0.2", ".103"] {
            cx.simulate_input(part);
        }
        let check = |cx: &mut VisualTestContext, user: &str, host: &str, port: &str| {
            view.read_with(cx, |app, _| {
                let d = &app.draft;
                assert_eq!(
                    (d.username.as_str(), d.host.as_str(), d.port.as_str()),
                    (user, host, port)
                );
            });
        };
        check(cx, "nova", "192.0.2.103", "22");
        cx.simulate_input(":9922");
        check(cx, "nova", "192.0.2.103", "9922");
        cx.simulate_input("3");
        assert!(view.read_with(cx, |app, _| app.draft.host.is_empty()
            && app.pending_profile().is_err()));
        cx.simulate_keystrokes("backspace");
        check(cx, "nova", "192.0.2.103", "9922");
        replace_input(cx, "deploy@node.example");
        check(cx, "deploy", "node.example", "22");
        click(cx, "modal-port");
        replace_input(cx, "3322");
        click(cx, "modal-username");
        replace_input(cx, "manual");
        click(cx, "modal-profile-name");
        replace_input(cx, "ssh://other@[2001:db8::2]:2002");
        check(cx, "manual", "2001:db8::2", "3322");
        click(cx, "modal-host");
        replace_input(cx, "manual.example");
        click(cx, "modal-profile-name");
        replace_input(cx, "auto@auto.example:9922");
        check(cx, "manual", "manual.example", "3322");
        replace_input(cx, "测试环境");
        click(cx, "modal-save");
        assert!(
            view.read_with(cx, |app, _| app.store.profiles()[0].endpoint_summary()
                == "ssh://manual@manual.example:3322")
        );
        click(cx, "btn-new-profile");
        cx.update(|_, cx| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string("ops@node.test:8000".into()))
        });
        right_click(cx, "modal-profile-name");
        click(cx, "input-paste");
        check(cx, "ops", "node.test", "8000");
        right_click(cx, "modal-profile-name");
        click(cx, "input-select-all");
        cx.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("other".into())));
        right_click(cx, "modal-profile-name");
        click(cx, "input-copy");
        assert_eq!(
            cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap()),
            "ops@node.test:8000"
        );
        right_click(cx, "modal-profile-name");
        click(cx, "input-cut");
        assert!(view.read_with(cx, |app, _| app.draft.name.is_empty()));
        right_click(cx, "modal-ssh-password");
        click(cx, "input-paste");
        assert!(view.read_with(cx, |app, _| app.host_form.secret.as_str()
            == "ops@node.test:8000"));
        right_click(cx, "modal-ssh-password");
        assert!(cx.debug_bounds("input-copy").is_none() && cx.debug_bounds("input-cut").is_none());
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("input-paste").is_none() && cx.debug_bounds("modal-save").is_some()
        );
    }

    #[gpui::test]
    fn ssh_suggestions_wait_for_ime_commit_and_respect_dropdown_choices(cx: &mut TestAppContext) {
        use gpui::EntityInputHandler;
        let (view, cx) =
            cx.add_window_view(|_, cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
        view.update_in(cx, |app, window, cx| {
            app.open_new_profile_modal(Some(ProtocolKind::Ssh));
            app.focused_target = FocusedTarget::ProfileName;
            app.replace_and_mark_text_in_range(None, "ops@staging", None, window, cx);
            assert!(app.draft.host.is_empty());
            app.replace_text_in_range(None, "ops@staging", window, cx);
            assert_eq!(app.draft.host, "staging");
            app.pick(choices::Choice::Field(
                FocusedTarget::ProfilePort,
                "8899".into(),
            ));
            app.pick(choices::Choice::Field(
                FocusedTarget::ProfileUsername,
                "operator".into(),
            ));
            app.focused_target = FocusedTarget::ProfileName;
            app.replace_text_in_range(Some(0..11), "git@build.example:2345", window, cx);
            assert_eq!(app.draft.host, "build.example");
            assert_eq!(app.draft.port, "8899");
            assert_eq!(app.draft.username, "operator");
            app.open_key_form();
            app.replace_text_in_range(None, "dev@unrelated.example", window, cx);
            assert!(app.draft.host.is_empty());
            app.new_identity(ProtocolKind::Ssh);
            app.replace_text_in_range(None, "dev@unrelated.example", window, cx);
            assert!(app.draft.host.is_empty());
        });
    }

    #[gpui::test]
    fn right_click_duplicates_independent_logins_only_on_save(cx: &mut TestAppContext) {
        let mut store = ProfileStore::new_in_memory();
        store.create_group("研发").unwrap();
        let mut src = parse_quick_uri("ssh://dev@build.example:2222").unwrap();
        src.id = "builder".into();
        src.name = "构建机".into();
        src.group = Some("研发".into());
        src.tags = vec!["build".into()];
        src.notes = "说明".into();
        if let ConnectionConfig::Ssh(ssh) = &mut src.config {
            ssh.jump_host = Some("relay@gateway".into());
            ssh.keepalive_secs = 75;
            ssh.auth = rift_core::SshAuth::PrivateKey {
                key_path: "/tmp/demo-key".into(),
                has_passphrase: true,
            };
        }
        store.add(src.clone()).unwrap();
        let (view, cx) = cx.add_window_view(|window, cx| {
            let app = RiftApp::new(store, cx);
            window.focus(&app.focus_handle, cx);
            app.vault
                .set_password(&LoginKey::ssh_password(&src).unwrap(), "private fixture")
                .unwrap();
            app.vault
                .set_password(&LoginKey::ssh_passphrase(&src).unwrap(), "key fixture")
                .unwrap();
            app
        });
        cx.simulate_resize(size(px(1190.), px(780.)));
        cx.run_until_parked();
        right_click(cx, "open-builder");
        click(cx, "copy-address-builder");
        assert_eq!(
            cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap()),
            "ssh://dev@build.example:2222"
        );
        right_click(cx, "open-builder");
        click(cx, "duplicate-builder");
        assert!(view.read_with(cx, |app, _| app.draft.name == "构建机 副本"
            && !app.is_editing_profile()
            && app.tabs.is_empty()));
        let pending = view.read_with(cx, |app, _| {
            assert!(app.host_form.copy_credentials && app.host_form.secret.is_empty());
            app.pending_profile().unwrap()
        });
        click(cx, "modal-cancel");
        assert_eq!(view.read_with(cx, |app, _| app.store.profiles().len()), 1);
        assert!(!view.read_with(cx, |app, _| app.vault.contains_profile(&pending).unwrap()));
        click(cx, "library-list");
        right_click(cx, "open-builder");
        click(cx, "duplicate-builder");
        click(cx, "modal-save");
        view.read_with(cx, |app, _| {
            assert_eq!(app.store.profiles().len(), 2);
            assert_eq!(app.store.get("builder"), Some(&src));
            let copy = &app.store.profiles()[1];
            assert_ne!(copy.id, src.id);
            assert_eq!(copy.config, src.config);
            assert_eq!(copy.tags, src.tags);
            assert_eq!(copy.notes, src.notes);
            assert_eq!(copy.group, src.group);
            assert!(app.vault.contains_profile(&src).unwrap());
            let password = LoginKey::ssh_password(copy).unwrap();
            let key = LoginKey::ssh_passphrase(copy).unwrap();
            assert_eq!(
                &**app.vault.read_password(&password).unwrap().unwrap(),
                "private fixture"
            );
            assert_eq!(
                &**app.vault.read_password(&key).unwrap().unwrap(),
                "key fixture"
            );
            app.vault.forget_profile(copy).unwrap();
            assert!(!app.vault.contains_profile(copy).unwrap());
            assert_eq!(
                &**app
                    .vault
                    .read_password(&LoginKey::ssh_password(&src).unwrap())
                    .unwrap()
                    .unwrap(),
                "private fixture"
            );
        });
        click(cx, "profile-more-builder");
        click(cx, "duplicate-builder");
        assert_eq!(
            view.read_with(cx, |app, _| app.draft.name.clone()),
            "构建机 副本 2"
        );
        // The suggested label is selected. Typing a new destination replaces it.
        cx.simulate_input("ops@release.test:9922");
        click(cx, "modal-save");
        assert_eq!(
            view.read_with(cx, |app, _| app.store.profiles()[2].endpoint_summary()),
            "ssh://ops@release.test:9922"
        );
        view.read_with(cx, |app, _| {
            assert!(app.tabs.is_empty());
            let new_host = &app.store.profiles()[2];
            assert_eq!(
                &**app
                    .vault
                    .read_password(&LoginKey::ssh_password(new_host).unwrap())
                    .unwrap()
                    .unwrap(),
                "private fixture"
            );
        });
        right_click(cx, "open-builder");
        click(cx, "duplicate-builder");
        click(cx, "copy-credentials");
        click(cx, "modal-save");
        view.read_with(cx, |app, _| {
            assert!(
                !app.vault
                    .contains_profile(&app.store.profiles()[3])
                    .unwrap()
            )
        });
        right_click(cx, "open-builder");
        click(cx, "duplicate-builder");
        click(cx, "modal-ssh-password");
        cx.simulate_input("replacement");
        click(cx, "modal-save");
        view.read_with(cx, |app, _| {
            let copy = &app.store.profiles()[4];
            assert_eq!(
                &**app
                    .vault
                    .read_password(&LoginKey::ssh_password(copy).unwrap())
                    .unwrap()
                    .unwrap(),
                "replacement"
            );
            assert_eq!(
                &**app
                    .vault
                    .read_password(&LoginKey::ssh_passphrase(copy).unwrap())
                    .unwrap()
                    .unwrap(),
                "key fixture"
            );
            assert_eq!(
                &**app
                    .vault
                    .read_password(&LoginKey::ssh_password(&src).unwrap())
                    .unwrap()
                    .unwrap(),
                "private fixture"
            );
        });
    }

    #[gpui::test]
    fn duplicate_storage_logins_never_reach_the_form_or_profile_file(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("connections.toml");
        let mut store = ProfileStore::new_in_memory();
        for (id, uri) in [
            ("bucket", "s3://demo/dir?endpoint=https://s3.example.net"),
            ("share", "smb://dev@files.example.net/docs"),
            ("files", "sftp://dev@files.example.net/src"),
        ] {
            let mut profile = parse_quick_uri(uri).unwrap();
            profile.id = id.into();
            store.add(profile).unwrap();
        }
        store.save_to_path(&path).unwrap();
        let (view, cx) = cx.add_window_view(|_, cx| {
            RiftApp::new(ProfileStore::load_from_path(&path).unwrap(), cx)
        });
        for id in ["bucket", "share", "files"] {
            let dest = view.update(cx, |app, cx| {
                let key = LoginKey::for_profile(app.store.get(id).unwrap()).unwrap();
                let login = if id == "bucket" {
                    StoredLogin::new("fixture-id", "fixture-password", "fixture-token")
                } else {
                    StoredLogin::new("", "fixture-password", "")
                }
                .unwrap();
                app.vault.save_login(&key, &login).unwrap();
                app.duplicate_profile(id);
                assert!(
                    app.host_form.secret.is_empty()
                        && app.host_form.access_id.is_empty()
                        && app.host_form.token.is_empty()
                );
                let dest = app.pending_profile().unwrap();
                app.submit_profile(cx);
                dest
            });
            cx.run_until_parked();
            view.read_with(cx, |app, _| {
                assert!(!app.show_new_profile_modal, "{:?}", app.draft.error);
                assert_eq!(app.store.get(&dest.id), Some(&dest));
                let login = app
                    .vault
                    .load(&LoginKey::for_profile(&dest).unwrap())
                    .unwrap()
                    .unwrap();
                assert_eq!(login.password, "fixture-password");
                if id == "bucket" {
                    assert_eq!(login.username, "fixture-id");
                    assert_eq!(login.token, "fixture-token");
                }
            });
        }
        assert!(!fs::read_to_string(path).unwrap().contains("fixture-"));
    }

    #[gpui::test]
    fn failed_duplicate_restores_both_ssh_slots(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("connections.toml");
        let mut store = ProfileStore::load_or_default(&path).unwrap();
        let mut src = parse_quick_uri("ssh://dev@build.example").unwrap();
        if let ConnectionConfig::Ssh(config) = &mut src.config {
            config.auth = rift_core::SshAuth::PrivateKey {
                key_path: "/tmp/fixture".into(),
                has_passphrase: true,
            };
        }
        store.add(src.clone()).unwrap();
        fs::create_dir(&path).unwrap();
        let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(store, cx));
        let copy = view.update(cx, |app, cx| {
            app.vault
                .set_password(&LoginKey::ssh_password(&src).unwrap(), "pw")
                .unwrap();
            app.vault
                .set_password(&LoginKey::ssh_passphrase(&src).unwrap(), "key")
                .unwrap();
            app.duplicate_profile(&src.id);
            let copy = app.pending_profile().unwrap();
            app.vault
                .set_password(&LoginKey::ssh_password(&copy).unwrap(), "old")
                .unwrap();
            app.submit_profile(cx);
            copy
        });
        cx.run_until_parked();
        view.read_with(cx, |app, _| {
            assert!(!app.host_form.saving && app.draft.error.is_some());
            assert!(app.store.get(&copy.id).is_none());
            assert_eq!(
                &**app
                    .vault
                    .read_password(&LoginKey::ssh_password(&copy).unwrap())
                    .unwrap()
                    .unwrap(),
                "old"
            );
            assert!(
                app.vault
                    .read_password(&LoginKey::ssh_passphrase(&copy).unwrap())
                    .unwrap()
                    .is_none()
            );
            assert!(app.vault.contains_profile(&src).unwrap());
        });
    }

    #[gpui::test]
    fn host_chooser_identity_password_and_route_survive_reopening(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("connections.toml");
        let prefs = tmp.path().join("settings.toml");
        let mut store = ProfileStore::load_or_default(&path).unwrap();
        for (name, uri) in [
            ("jump", "ssh://relay@gateway.example:2202"),
            ("s3", "s3://dev-bucket?endpoint=https://storage.example"),
        ] {
            let mut p = parse_quick_uri(uri).unwrap();
            p.id = name.into();
            store.add(p).unwrap();
        }
        let (view, cx) = cx.add_window_view(|window, cx| {
            let app = RiftApp::with_dependencies(
                store,
                SettingsStore::load_or_default(&prefs).unwrap(),
                Arc::new(SystemTerminalLauncher),
                cx,
            );
            window.focus(&app.focus_handle, cx);
            app
        });
        cx.simulate_resize(size(px(1260.), px(780.)));
        cx.run_until_parked();
        click(cx, "library-credentials");
        for id in ["keychain-identities", "keychain-keys"] {
            assert!(cx.debug_bounds(id).is_some());
        }
        assert!(cx.debug_bounds("keychain-credentials").is_none());
        click(cx, "credential-new");
        assert!(cx.debug_bounds("modal-host").is_none());
        click(cx, "modal-profile-name");
        cx.simulate_input("开发身份");
        click(cx, "modal-username");
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-a"
        } else {
            "ctrl-a"
        });
        cx.simulate_input("operator");
        click(cx, "modal-ssh-password");
        cx.simulate_input("fixture-secret");
        cx.run_until_parked();
        click(cx, "modal-save");
        let identity = view.read_with(cx, |app, _| {
            assert!(!app.show_new_profile_modal, "{:?}", app.draft.error);
            assert!(app.host_form.secret.is_empty());
            app.settings.settings().login_identities[0].clone()
        });
        assert_eq!(identity.name, "开发身份");
        assert!(identity.has_password);
        assert_eq!(identity.username, "operator");
        click(cx, "library-connections");
        view.update(cx, |app, cx| {
            app.open_new_profile_modal(Some(ProtocolKind::Ssh));
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |app, _| app.focused_target),
            FocusedTarget::ProfileHost
        );
        cx.simulate_input("node.example");
        click(cx, "modal-profile-name");
        cx.simulate_input("test-host");
        click(cx, "modal-profile-tags");
        cx.simulate_input("dev, 开发，dev");
        let password = cx.debug_bounds("modal-ssh-password").unwrap();
        let picker = cx.debug_bounds("host-identities").unwrap();
        assert!(password.contains(&picker.center()) && picker.center().x > password.center().x);
        click(cx, "host-identities");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        view.read_with(cx, |app, _| {
            assert!(app.host_form.secret.is_empty());
            assert_eq!(app.host_form.selected.as_ref(), Some(&identity));
        });
        click(cx, "credential-unselect");
        assert!(view.read_with(cx, |app, _| app.host_form.selected.is_none()));
        click(cx, "host-identities");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        click(cx, "modal-ssh-password");
        cx.simulate_input("one-off");
        view.read_with(cx, |app, _| {
            assert!(app.host_form.selected.is_none());
            assert_eq!(app.host_form.secret.as_str(), "one-off");
        });
        click(cx, "host-identities");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |app, _| app.draft.username.clone()),
            "operator"
        );
        click(cx, "host-gateways");
        assert!(cx.debug_bounds("host-via-s3").is_none());
        assert!(cx.debug_bounds("host-via-local-default").is_none());
        click(cx, "host-via-jump");
        assert!(cx.debug_bounds("host-selected-gateway").is_some());
        assert!(cx.debug_bounds("host-route").is_some());
        click(cx, "modal-key-path");
        cx.simulate_keystrokes("tab");
        assert_eq!(
            view.read_with(cx, |app, _| app.focused_target),
            FocusedTarget::ProfileName
        );
        click(cx, "modal-save");
        let store = ProfileStore::load_from_path(&path).unwrap();
        let dest = store
            .profiles()
            .iter()
            .find(|p| p.name == "test-host")
            .unwrap();
        assert_eq!(dest.tags, ["dev", "开发"]);
        let route = store.ssh_gateways(dest).unwrap();
        assert_eq!(route[0].id, "jump");
        for file in [&path, &prefs] {
            assert!(!fs::read_to_string(file).unwrap().contains("fixture-secret"));
        }
        view.update(cx, |app, cx| {
            let login = LoginKey::ssh_password(dest).unwrap();
            assert_eq!(
                &**app.vault.read_password(&login).unwrap().unwrap(),
                "fixture-secret"
            );
            assert!(!app.vault.contains_profile(&route[0]).unwrap());
            let hint = app.ssh_route_hint(dest).unwrap();
            assert!(hint.contains(&route[0].name) && hint.contains("operator@node.example"));
            app.open_edit_profile(&dest.id);
            assert!(app.host_form.secret.is_empty());
            cx.notify();
        });
        cx.run_until_parked();
        click(cx, "host-direct");
        click(cx, "modal-jump-host");
        cx.simulate_input("user@jump.example:9922");
        click(cx, "modal-save");
        let reopened = ProfileStore::load_from_path(&path).unwrap();
        let ConnectionConfig::Ssh(saved) = &reopened.get(&dest.id).unwrap().config else {
            panic!()
        };
        assert_eq!(saved.jump_host.as_deref(), Some("user@jump.example:9922"));
        assert!(saved.jump_profile_id.is_none());
        view.read_with(cx, |app, _| {
            assert!(!app.vault.contains_profile(dest).unwrap());
            assert!(
                !app.vault
                    .contains_profile(reopened.get(&dest.id).unwrap())
                    .unwrap()
            );
        });
    }

    #[gpui::test]
    fn a_first_gateway_and_its_identity_can_be_created_without_losing_the_target(
        cx: &mut TestAppContext,
    ) {
        let (view, cx) = cx.add_window_view(|window, cx| {
            let app = RiftApp::new(ProfileStore::new_in_memory(), cx);
            window.focus(&app.focus_handle, cx);
            app
        });
        cx.simulate_resize(size(px(1260.), px(780.)));
        view.update(cx, |app, cx| {
            app.open_new_profile_modal(Some(ProtocolKind::Ssh));
            assert!(app.draft.username.is_empty());
            app.draft.host = "destination.example".into();
            app.draft.username = "operator".into();
            app.host_form.secret = Zeroizing::new("destination-only".into());
            cx.notify();
        });
        cx.run_until_parked();
        click(cx, "host-gateways");
        click(cx, "host-create-option");
        assert!(cx.debug_bounds("modal-proto-s3").is_none());
        view.read_with(cx, |app, _| {
            assert!(app.draft.host.is_empty());
            assert!(app.host_form.secret.is_empty());
        });
        cx.simulate_input("jump.example");
        click(cx, "host-keys");
        click(cx, "host-create-option");
        click(cx, "modal-cancel");
        assert_eq!(
            view.read_with(cx, |app, _| app.draft.host.clone()),
            "jump.example"
        );
        click(cx, "host-identities");
        click(cx, "host-create-option");
        cx.simulate_input("jump user");
        click(cx, "modal-username");
        cx.simulate_input("relay");
        click(cx, "modal-ssh-password");
        cx.simulate_input("jump-only");
        click(cx, "modal-save");
        assert!(view.read_with(cx, |app, _| app.host_form.selected.is_some()));
        click(cx, "modal-save");
        view.read_with(cx, |app, _| {
            assert_eq!(app.draft.host, "destination.example");
            assert_eq!(&**app.host_form.secret, "destination-only");
            assert_eq!(
                app.draft.jump_profile_id.as_deref(),
                Some(app.store.profiles()[0].id.as_str())
            );
        });
        click(cx, "modal-save");
        view.read_with(cx, |app, _| {
            assert!(!app.show_new_profile_modal);
            let [jump, target] = app.store.profiles() else {
                panic!()
            };
            assert_eq!(
                app.store.ssh_gateways(target).unwrap(),
                std::slice::from_ref(jump)
            );
            for (profile, pw) in [(target, "destination-only"), (jump, "jump-only")] {
                let key = LoginKey::ssh_password(profile).unwrap();
                assert_eq!(&**app.vault.read_password(&key).unwrap().unwrap(), pw);
            }
        });
    }

    #[gpui::test]
    fn create_key_with_both_passphrase_fields_blank(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let (view, cx) = cx.add_window_view(|window, cx| {
            let app = RiftApp::with_dependencies(
                ProfileStore::new_in_memory(),
                SettingsStore::load_or_default(tmp.path().join("prefs.toml")).unwrap(),
                Arc::new(SystemTerminalLauncher),
                cx,
            );
            window.focus(&app.focus_handle(cx), cx);
            app
        });
        cx.simulate_resize(size(px(1050.), px(720.)));
        cx.run_until_parked();
        click(cx, "library-credentials");
        click(cx, "credential-create-key");
        cx.simulate_input("id_Ran");
        assert!(cx.debug_bounds("key-passphrase-hint").is_some());
        click(cx, "modal-save");
        view.read_with(cx, |app, _| {
            assert!(!app.show_new_profile_modal, "{:?}", app.draft.error)
        });
        assert!(
            rift_desktop::read_public_key(&tmp.path().join("ssh-keys/id_Ran"))
                .unwrap()
                .starts_with("ssh-ed25519 ")
        );
    }

    #[gpui::test]
    fn manual_ssh_import_keeps_lines_masked_and_retries_without_clobbering(
        cx: &mut TestAppContext,
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let source = rift_desktop::generate_key(tmp.path(), "original", "").unwrap();
        let raw = fs::read_to_string(&source).unwrap();
        let dest = tmp.path().join("ssh-keys/work");
        let (view, cx) = cx.add_window_view(|window, cx| {
            let app = RiftApp::with_dependencies(
                ProfileStore::new_in_memory(),
                SettingsStore::load_or_default(tmp.path().join("prefs.toml")).unwrap(),
                Arc::new(SystemTerminalLauncher),
                cx,
            );
            window.focus(&app.focus_handle(cx), cx);
            app
        });
        cx.simulate_resize(size(px(1050.), px(720.)));
        cx.run_until_parked();
        click(cx, "library-credentials");
        click(cx, "credential-import-key");
        assert!(!cx.did_prompt_for_paths());
        assert!(cx.debug_bounds("host-identities").is_none());
        assert!(cx.debug_bounds("key-confirmation").is_none());
        cx.simulate_input("work");
        cx.simulate_keystrokes("tab");
        cx.simulate_input("first");
        cx.simulate_keystrokes("enter");
        cx.simulate_input("second");
        cx.simulate_keystrokes("up home");
        cx.simulate_input("a");
        cx.run_until_parked();
        view.read_with(cx, |app, _| {
            assert_eq!(app.focused_target, FocusedTarget::PrivateKeyText);
            assert!(app.focused_target.is_secret());
            assert!(app.host_form.key_text.as_ref().unwrap().private.as_str() == "afirst\nsecond");
        });
        click(cx, "modal-save");
        view.read_with(cx, |app, _| {
            assert!(app.show_new_profile_modal);
            assert!(app.draft.error.is_some());
        });
        assert!(!dest.exists());
        right_click(cx, "import-private-key");
        click(cx, "input-select-all");
        right_click(cx, "import-private-key");
        assert!(cx.debug_bounds("input-copy").is_none() && cx.debug_bounds("input-cut").is_none());
        cx.update(|_, cx| {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(raw.replace('\n', "\r\n")))
        });
        click(cx, "input-paste");
        view.read_with(cx, |app, _| {
            assert!(app.host_form.key_text.as_ref().unwrap().private.as_str() == raw);
            assert!(!app.can_copy_input());
        });
        click(cx, "modal-save");
        view.read_with(cx, |app, _| {
            assert!(!app.show_new_profile_modal, "{:?}", app.draft.error);
            assert!(app.host_form.key_text.is_none());
            assert_eq!(app.known_keys().get(&dest).unwrap(), "Ed25519");
        });
        assert!(fs::read_to_string(&dest).unwrap() == raw);
        click(cx, "credential-import-key");
        click(cx, "import-private-key");
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-v"
        } else {
            "ctrl-v"
        });
        cx.run_until_parked();
        assert!(view.read_with(cx, |app, _| {
            app.host_form.key_text.as_ref().unwrap().private.as_str() == raw
        }));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(view.read_with(cx, |app, _| app.host_form.key_text.is_none()));
    }

    #[gpui::test]
    fn drop_ssh_bundle_or_import_from_inside_a_connection(cx: &mut TestAppContext) {
        use gpui::{ExternalPaths, FileDropEvent, PlatformInput};
        let tmp = tempfile::tempdir().unwrap();
        let original = rift_desktop::generate_key(tmp.path(), "source.key", "").unwrap();
        let other = rift_desktop::generate_key(tmp.path(), "other", "").unwrap();
        let settings = tmp.path().join("prefs.toml");
        let (view, cx) = cx.add_window_view(|window, cx| {
            let app = RiftApp::with_dependencies(
                ProfileStore::new_in_memory(),
                SettingsStore::load_or_default(&settings).unwrap(),
                Arc::new(SystemTerminalLauncher),
                cx,
            );
            window.focus(&app.focus_handle(cx), cx);
            app
        });
        cx.simulate_resize(size(px(1140.), px(780.)));
        cx.run_until_parked();
        click(cx, "btn-new-profile");
        click(cx, "modal-host");
        cx.simulate_input("host.example");
        click(cx, "modal-username");
        cx.simulate_input("operator");
        click(cx, "host-keys");
        click(cx, "host-import-key");
        let position = cx.debug_bounds("key-import-file").unwrap().center();
        for event in [
            FileDropEvent::Entered {
                position,
                paths: ExternalPaths(vec![original.clone()].into()),
            },
            FileDropEvent::Pending { position },
            FileDropEvent::Submit { position },
        ] {
            cx.update(|window, app| {
                window.dispatch_event(PlatformInput::FileDrop(event), app);
            });
            cx.run_until_parked();
        }
        view.read_with(cx, |app, _| {
            assert_eq!(app.draft.name, "source.key");
            let bundle = app.host_form.key_text.as_ref().unwrap();
            assert_eq!(bundle.source(), Some(original.as_path()));
            assert_eq!(
                bundle.public,
                rift_desktop::read_public_key(&original).unwrap()
            );
        });
        assert!(!cx.did_prompt_for_paths());
        click(cx, "import-public-key");
        replace_input(cx, &rift_desktop::read_public_key(&other).unwrap());
        click(cx, "modal-save");
        assert!(view.read_with(cx, |app, _| {
            app.draft
                .error
                .as_ref()
                .is_some_and(|e| e.contains("公钥与私钥不匹配"))
        }));
        assert!(!tmp.path().join("ssh-keys/source.key").exists());
        click(cx, "import-public-key");
        replace_input(cx, &rift_desktop::read_public_key(&original).unwrap());
        click(cx, "modal-profile-name");
        replace_input(cx, "work");
        click(cx, "modal-save");
        view.read_with(cx, |app, _| {
            assert!(
                app.is_new_profile_modal_open() && !app.host_form.creating_key,
                "{:?}",
                app.draft.error
            );
            assert_eq!(app.draft.username, "operator");
            assert_eq!(app.draft.host, "host.example");
            assert_eq!(
                PathBuf::from(&app.draft.key_path),
                tmp.path().join("ssh-keys/work")
            );
        });
        assert!(original.exists());
        assert_eq!(
            rift_desktop::read_public_key(&original).unwrap(),
            rift_desktop::read_public_key(&tmp.path().join("ssh-keys/work")).unwrap()
        );
        click(cx, "modal-cancel");
        cx.simulate_resize(size(px(550.), px(450.)));
        view.update(cx, |app, cx| {
            app.open_key_import();
            cx.notify();
        });
        cx.run_until_parked();
        for field in [
            "import-private-key",
            "import-public-key",
            "import-certificate",
            "modal-ssh-password",
        ] {
            cx.simulate_keystrokes("tab");
            cx.run_until_parked();
            let bounds = cx.debug_bounds(field).unwrap();
            let panel = cx.debug_bounds("profile-fields").unwrap();
            assert!(
                panel.contains(&bounds.center()),
                "{field} {bounds:?} {panel:?}"
            );
            assert!(bounds.bottom() <= cx.debug_bounds("modal-save").unwrap().top());
        }
    }

    #[gpui::test]
    fn create_copy_and_import_a_key_in_the_vault(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let prefs = tmp.path().join("settings.toml");
        let (view, cx) = cx.add_window_view(|window, cx| {
            let app = RiftApp::with_dependencies(
                ProfileStore::new_in_memory(),
                SettingsStore::load_or_default(&prefs).unwrap(),
                Arc::new(SystemTerminalLauncher),
                cx,
            );
            window.focus(&app.focus_handle, cx);
            app
        });
        cx.simulate_resize(size(px(1260.), px(780.)));
        cx.run_until_parked();
        click(cx, "library-credentials");
        click(cx, "credential-create-key");
        cx.simulate_input("qa key");
        click(cx, "modal-ssh-password");
        let passphrase = "temporary credential";
        cx.simulate_input(passphrase);
        click(cx, "modal-save");
        assert!(view.read_with(cx, |app, _| app.draft.error.as_deref()
            == Some("两次输入的口令不一致")));
        click(cx, "key-confirmation");
        cx.simulate_input(passphrase);
        click(cx, "modal-save");
        let key = tmp.path().join("ssh-keys/qa key");
        view.read_with(cx, |app, _| {
            assert!(!app.show_new_profile_modal, "{:?}", app.draft.error);
            assert!(app.host_form.secret.is_empty() && app.host_form.confirm.is_empty());
            assert_eq!(app.known_keys().get(&key).unwrap(), "Ed25519");
        });
        click(cx, "copy-key-0");
        let public = rift_desktop::read_public_key(&key).unwrap();
        assert_eq!(
            cx.update(|_, app| app.read_from_clipboard().unwrap().text().unwrap()),
            public
        );
        click(cx, "credential-import-key");
        click(cx, "key-import-file");
        assert!(cx.did_prompt_for_paths());
        cx.simulate_path_prompt_response(|opts| {
            assert!(opts.files && opts.multiple && !opts.directories);
            Some(vec![rift_desktop::public_companion(&key)])
        });
        cx.run_until_parked();
        view.read_with(cx, |app, _| {
            assert_eq!(app.draft.name, "qa key");
            assert!(
                app.host_form
                    .key_text
                    .as_ref()
                    .is_some_and(|s| !s.public.is_empty())
            );
        });
        click(cx, "modal-ssh-password");
        cx.simulate_input(passphrase);
        click(cx, "modal-save");
        let stored = fs::read_to_string(&prefs).unwrap();
        assert!(!stored.contains(passphrase) && !stored.contains("BEGIN OPENSSH"));
        assert!(
            SettingsStore::load_or_default(&prefs)
                .unwrap()
                .settings()
                .ssh_keys
                .contains(&key)
        );
        click(cx, "credential-refresh");
        view.read_with(cx, |app, _| assert_eq!(app.known_keys().len(), 1));
        click(cx, "host-with-key-0");
        view.read_with(cx, |app, _| {
            assert!(app.show_new_profile_modal && !app.host_form.creating_key);
            assert_eq!(PathBuf::from(&app.draft.key_path), key);
        });
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        click(cx, "unpin-key-0");
        assert!(key.exists());
        view.read_with(cx, |app, _| {
            assert!(app.settings.settings().ssh_keys.is_empty());
            assert_eq!(
                app.known_keys().len(),
                1,
                "generated keys are discovered at rest"
            );
        });
    }

    #[gpui::test]
    fn identity_deletion_rolls_back_when_settings_cannot_be_saved(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("settings.toml");
        let mut settings = SettingsStore::load_or_default(&path).unwrap();
        settings
            .settings_mut()
            .login_identities
            .push(LoginIdentity {
                protocol: ProtocolKind::Ssh,
                id: "one".into(),
                name: "测试".into(),
                username: "user".into(),
                key_path: None,
                has_password: true,
            });
        fs::create_dir(&path).unwrap();
        let (view, cx) = cx.add_window_view(|_, cx| {
            RiftApp::with_dependencies(
                ProfileStore::new_in_memory(),
                settings,
                Arc::new(SystemTerminalLauncher),
                cx,
            )
        });
        let key = LoginKey::identity("one");
        view.update(cx, |app, cx| {
            app.vault.set_password(&key, "disposable").unwrap();
            app.delete_identity("one".into(), cx);
        });
        cx.run_until_parked();
        view.read_with(cx, |app, _| {
            assert_eq!(app.settings.settings().login_identities.len(), 1);
            assert_eq!(
                &**app.vault.read_password(&key).unwrap().unwrap(),
                "disposable"
            );
            assert!(app.management.credential_error.is_some());
        });
        fs::remove_dir(&path).unwrap();
        view.update(cx, |app, cx| app.delete_identity("one".into(), cx));
        cx.run_until_parked();
        view.read_with(cx, |app, _| {
            assert!(app.settings.settings().login_identities.is_empty());
            assert!(app.vault.read_password(&key).unwrap().is_none());
            assert!(app.management.credential_error.is_none());
        });
    }

    #[gpui::test]
    fn reusable_storage_logins_are_opt_in_scoped_and_independent(cx: &mut TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let prefs = dir.path().join("settings.toml");
        let path = dir.path().join("connections.toml");
        ProfileStore::new_in_memory().save_to_path(&path).unwrap();
        let (view, cx) = cx.add_window_view(|window, cx| {
            let app = RiftApp::with_dependencies(
                ProfileStore::load_or_default(&path).unwrap(),
                SettingsStore::load_or_default(&prefs).unwrap(),
                Arc::new(SystemTerminalLauncher),
                cx,
            );
            window.focus(&app.focus_handle, cx);
            app
        });
        cx.simulate_resize(size(px(1260.), px(820.)));
        cx.run_until_parked();
        click(cx, "library-credentials");
        click(cx, "credential-new");
        assert!(cx.debug_bounds("modal-proto-local").is_none());
        click(cx, "modal-proto-s3");
        assert!(cx.debug_bounds("modal-s3-bucket").is_none());
        assert!(cx.debug_bounds("modal-host").is_none());
        for (id, value) in [
            ("modal-profile-name", "构建凭据"),
            ("modal-s3-access-id", "test-access-id"),
            ("modal-storage-password", "test-secret-value"),
            ("modal-s3-token", "test-session-token"),
        ] {
            click(cx, id);
            cx.simulate_input(value);
        }
        click(cx, "modal-save");
        let saved = SettingsStore::load_or_default(&prefs).unwrap();
        let first = saved.settings().login_identities.first().unwrap().clone();
        assert_eq!(first.name, "构建凭据");
        assert_eq!(first.protocol, ProtocolKind::S3);
        assert!(first.username.is_empty());
        let shared = LoginKey::for_identity(&first);
        let check = |app: &RiftApp, key: &LoginKey| {
            let login = app.vault.load(key).unwrap().unwrap();
            assert!(
                login.username == "test-access-id"
                    && login.password == "test-secret-value"
                    && login.token == "test-session-token"
            );
        };
        view.read_with(cx, |app, _| {
            assert!(app.store.profiles().is_empty());
            check(app, &shared);
        });
        for bucket in ["demo-one", "demo-two"] {
            view.update(cx, |app, cx| {
                app.open_new_profile_modal(Some(ProtocolKind::S3));
                app.draft.s3_bucket = bucket.into();
                cx.notify();
            });
            cx.run_until_parked();
            click(cx, "host-identities");
            cx.simulate_keystrokes("enter");
            cx.run_until_parked();
            view.read_with(cx, |app, _| {
                assert!(app.host_form.selected.is_some());
                assert!(
                    app.host_form.access_id.is_empty()
                        && app.host_form.secret.is_empty()
                        && app.host_form.token.is_empty()
                );
            });
            click(cx, "modal-save");
            assert!(!view.read_with(cx, |app, _| app.show_new_profile_modal));
        }
        let store = ProfileStore::load_from_path(&path).unwrap();
        let [a, b] = store.profiles() else {
            panic!("two buckets")
        };
        let first_key = LoginKey::for_profile(a).unwrap();
        let second_key = LoginKey::for_profile(b).unwrap();
        view.update(cx, |app, cx| {
            check(app, &first_key);
            check(app, &second_key);
            app.open_edit_profile(&a.id);
            cx.notify();
        });
        cx.run_until_parked();
        for (id, value) in [
            ("modal-s3-access-id", "new-access-id"),
            ("modal-storage-password", "new-secret-value"),
        ] {
            click(cx, id);
            cx.simulate_input(value);
        }
        click(cx, "modal-save");
        view.update(cx, |app, cx| {
            assert!(!app.show_new_profile_modal);
            let login = app.vault.load(&first_key).unwrap().unwrap();
            assert!(
                login.username == "new-access-id"
                    && login.password == "new-secret-value"
                    && login.token.is_empty()
            );
            check(app, &second_key);
            check(app, &shared);
            app.open_new_profile_modal(Some(ProtocolKind::Smb));
            app.draft.host = "files.example.net".into();
            app.draft.smb_share = "demo".into();
            assert!(app.choices(Picker::Identity).is_empty());
            cx.notify();
        });
        cx.run_until_parked();
        click(cx, "host-identities");
        click(cx, "host-create-option");
        assert!(cx.debug_bounds("modal-proto-ssh").is_none());
        click(cx, "modal-profile-name");
        cx.simulate_input("共享盘");
        click(cx, "modal-username");
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-a"
        } else {
            "ctrl-a"
        });
        cx.simulate_input("guest");
        click(cx, "modal-storage-password");
        cx.simulate_input("test-smb-password");
        click(cx, "modal-save");
        view.read_with(cx, |app, _| {
            assert_eq!(app.draft.host, "files.example.net");
            assert_eq!(app.draft.username, "guest");
            assert_eq!(
                app.host_form.selected.as_ref().unwrap().protocol,
                ProtocolKind::Smb
            );
        });
        click(cx, "modal-save");
        view.update(cx, |app, cx| {
            assert_eq!(app.settings.settings().login_identities.len(), 2);
            let third_key = LoginKey::for_profile(&app.store.profiles()[2]).unwrap();
            assert!(
                app.vault
                    .read_password(&third_key)
                    .unwrap()
                    .unwrap()
                    .as_str()
                    == "test-smb-password"
            );
            app.delete_identity(first.id.clone(), cx);
        });
        cx.run_until_parked();
        view.read_with(cx, |app, _| {
            assert!(app.vault.load(&shared).unwrap().is_none());
            check(app, &second_key);
        });
        for file in [&path, &prefs] {
            let config = fs::read_to_string(file).unwrap();
            for value in [
                "test-access-id",
                "test-secret-value",
                "test-session-token",
                "new-access-id",
                "new-secret-value",
                "test-smb-password",
            ] {
                assert!(!config.contains(value));
            }
        }
    }

    #[gpui::test]
    fn credentials_do_not_escape_the_draft_or_a_failed_save(cx: &mut TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("broken.toml");
        let store = ProfileStore::load_or_default(&path).unwrap();
        fs::create_dir(&path).unwrap();
        let (view, cx) = cx.add_window_view(|_, cx| RiftApp::new(store, cx));
        let profile = view.update(cx, |app, cx| {
            app.open_new_profile_modal(Some(ProtocolKind::Ssh));
            app.draft.host = "demo.example".into();
            app.host_form.secret = Zeroizing::new("test-only".into());
            app.set_host_protocol(ProtocolKind::S3);
            assert!(app.host_form.secret.is_empty());
            app.set_host_protocol(ProtocolKind::Ssh);
            app.draft.username = "tester".into();
            app.host_form.secret = Zeroizing::new("test-only".into());
            let profile = app.pending_profile().unwrap();
            assert!(!format!("{:?}", app.draft).contains("test-only"));
            app.submit_profile(cx);
            profile
        });
        cx.run_until_parked();
        view.read_with(cx, |app, _| {
            assert!(
                app.show_new_profile_modal && !app.host_form.saving && app.draft.error.is_some()
            );
            assert!(app.store.get(&profile.id).is_none());
            assert!(!app.vault.contains_profile(&profile).unwrap());
        });
    }
}
