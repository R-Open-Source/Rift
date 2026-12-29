//! Values offered by the connection editor. Only non-secret fields from
//! compatible saved profiles are eligible for history suggestions.
use super::view::auth_kind;
use super::*;
use FocusedTarget::{
    ProfileGroup, ProfileHost, ProfileJumpHost, ProfileKeyPath, ProfileLocalCwd, ProfileLocalShell,
    ProfilePort, ProfileRemotePath, ProfileS3Bucket, ProfileS3Endpoint, ProfileS3Prefix,
    ProfileS3Region, ProfileSmbDomain, ProfileSmbShare, ProfileTags, ProfileUsername,
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone)]
pub(super) enum Choice {
    Gateway(String),
    PrivateKey(PathBuf),
    Identity(LoginIdentity),
    Group(String),
    Tag(String),
    Field(FocusedTarget, String),
}

pub(super) struct Row {
    pub title: String,
    pub detail: String,
    pub id: String,
    pub choice: Choice,
}

impl Row {
    fn plain(id: String, title: &str, choice: Choice) -> Self {
        Self {
            id,
            title: title.to_owned(),
            detail: String::new(),
            choice,
        }
    }
}

impl Picker {
    pub(super) fn input(self) -> Option<FocusedTarget> {
        match self {
            Self::Group => Some(ProfileGroup),
            Self::Tags => Some(ProfileTags),
            Self::Value(t) => Some(t),
            Self::Key => Some(ProfileKeyPath),
            Self::Gateway => Some(ProfileJumpHost),
            Self::Identity => None,
        }
    }

    pub(super) fn separate_search(self) -> bool {
        matches!(self, Self::Gateway | Self::Key | Self::Identity)
    }
}

impl RiftApp {
    pub(in crate::app) fn input_picker(&self, field: FocusedTarget) -> Option<Picker> {
        if !self.show_new_profile_modal || self.host_form.creating_key {
            return None;
        }
        match field {
            ProfileGroup => Some(Picker::Group),
            ProfileTags => Some(Picker::Tags),
            FocusedTarget::ProfilePassword
                if self.host_form.identity.is_none()
                    && matches!(
                        self.draft.protocol,
                        ProtocolKind::Ssh | ProtocolKind::Smb | ProtocolKind::S3
                    ) =>
            {
                Some(Picker::Identity)
            }
            ProfileKeyPath => Some(Picker::Key),
            ProfileJumpHost => Some(Picker::Gateway),
            ProfilePort | ProfileS3Region | ProfileLocalShell => Some(Picker::Value(field)),
            ProfileUsername if self.draft.protocol != ProtocolKind::Smb => {
                Some(Picker::Value(field))
            }
            ProfileHost | ProfileUsername | ProfileS3Bucket | ProfileS3Endpoint
            | ProfileS3Prefix | ProfileSmbDomain | ProfileSmbShare | ProfileRemotePath
            | ProfileLocalCwd => self
                .history_values(field)
                .next()
                .map(|_| Picker::Value(field)),
            _ => None,
        }
    }

    fn saved_values(&self, field: FocusedTarget) -> BTreeSet<String> {
        let protocol = self.draft.protocol;
        let mut values = BTreeSet::<String>::new();
        let ssh = |protocol| matches!(protocol, ProtocolKind::Ssh | ProtocolKind::Sftp);
        match field {
            ProfilePort => {
                if let Some(port) = protocol.default_port() {
                    values.insert(port.to_string());
                }
                if ssh(protocol) {
                    values.insert("2222".into());
                }
            }
            ProfileLocalShell => {
                let shell = rift_core::resolve_default_shell(&LocalTerminalConfig::default());
                values.insert(shell);
                #[cfg(unix)]
                for path in ["/bin/zsh", "/bin/bash", "/bin/sh"] {
                    if std::path::Path::new(path).is_file() {
                        values.insert(path.into());
                    }
                }
                #[cfg(windows)]
                values.extend(["cmd.exe".into(), "powershell.exe".into()]);
            }
            ProfileS3Region => {
                values.extend(
                    [
                        "us-east-1",
                        "us-east-2",
                        "us-west-1",
                        "us-west-2",
                        "ap-east-1",
                        "ap-northeast-1",
                        "ap-southeast-1",
                        "ap-southeast-2",
                        "cn-north-1",
                        "cn-northwest-1",
                        "eu-central-1",
                        "eu-west-1",
                        "auto",
                    ]
                    .map(str::to_owned),
                );
            }
            ProfileUsername if ssh(protocol) => {
                values.insert(ConnectionDraft::for_protocol(protocol).username);
                values.extend(
                    self.settings
                        .settings()
                        .login_identities
                        .iter()
                        .filter(|id| id.protocol == ProtocolKind::Ssh)
                        .map(|id| id.username.clone()),
                );
            }
            _ => {}
        }
        if field == ProfilePort {
            for p in self
                .store
                .profiles()
                .iter()
                .filter(|p| p.kind() == protocol || (ssh(p.kind()) && ssh(protocol)))
            {
                let port = match &p.config {
                    ConnectionConfig::Ssh(c) => c.port,
                    ConnectionConfig::Sftp(c) => c.port,
                    ConnectionConfig::Smb(c) => c.port,
                    _ => continue,
                };
                values.insert(port.to_string());
            }
        } else {
            values.extend(self.history_values(field).map(str::to_owned));
        }
        values
    }

    fn history_values(&self, field: FocusedTarget) -> impl Iterator<Item = &str> {
        let protocol = self.draft.protocol;
        let ssh = |p| matches!(p, ProtocolKind::Ssh | ProtocolKind::Sftp);
        self.store.profiles().iter().filter_map(move |p| {
            if protocol != p.kind() && !(ssh(protocol) && ssh(p.kind())) {
                return None;
            }
            use ConnectionConfig::*;
            let v: &str = match (&p.config, field) {
                (Ssh(c), ProfileHost) => &c.host,
                (Sftp(c), ProfileHost) => &c.host,
                (Smb(c), ProfileHost) => &c.host,
                (Ssh(c), ProfileUsername) => &c.username,
                (Sftp(c), ProfileUsername) => &c.username,
                (Smb(c), ProfileUsername) => c.username.as_deref().unwrap_or_default(),
                (Smb(c), ProfileSmbDomain) => c.domain.as_deref().unwrap_or_default(),
                (Smb(c), ProfileSmbShare) => &c.share,
                (Smb(c), ProfileRemotePath) => &c.remote_path,
                (Sftp(c), ProfileRemotePath) => &c.remote_path,
                (S3(c), ProfileS3Bucket) => &c.bucket,
                (S3(c), ProfileS3Region) => &c.region,
                (S3(c), ProfileS3Endpoint) => c.endpoint.as_deref().unwrap_or_default(),
                (S3(c), ProfileS3Prefix) => &c.prefix,
                (LocalTerminal(c), ProfileLocalShell) => c.shell.as_deref().unwrap_or_default(),
                (LocalTerminal(c), ProfileLocalCwd) => c
                    .working_dir
                    .as_ref()
                    .and_then(|dir| dir.to_str())
                    .unwrap_or_default(),
                _ => return None,
            };
            (!v.trim().is_empty()).then_some(v)
        })
    }

    pub(super) fn choices(&self, picker: Picker) -> Vec<Row> {
        let editing = self
            .editing_profile_id
            .as_deref()
            .or_else(|| self.host_form.parent_profile_id());
        let mut rows: Vec<Row> = match picker {
            Picker::Gateway => self
                .store
                .profiles()
                .iter()
                .filter(|p| p.kind() == ProtocolKind::Ssh && editing != Some(p.id.as_str()))
                .filter_map(|p| {
                    let prior = self.store.ssh_gateways(p).ok()?;
                    if prior.iter().any(|hop| Some(hop.id.as_str()) == editing) {
                        return None;
                    }
                    let mut detail = p.endpoint_summary();
                    let names = route_labels(&prior, p);
                    if !names.is_empty() {
                        detail.push_str(&format!("  ·  经 {}", names.join(" → ")));
                    }
                    Some(Row {
                        title: p.name.clone(),
                        detail,
                        id: format!("host-via-{}", p.id),
                        choice: Choice::Gateway(p.id.clone()),
                    })
                })
                .collect(),
            Picker::Key => self
                .known_keys()
                .into_iter()
                .enumerate()
                .map(|(i, (path, kind))| Row {
                    title: path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned(),
                    detail: format!("{kind}  ·  {}", path.display()),
                    id: format!("host-key-{i}"),
                    choice: Choice::PrivateKey(path),
                })
                .collect(),
            Picker::Identity => self
                .settings
                .settings()
                .login_identities
                .iter()
                .filter(|s| {
                    s.protocol == self.draft.protocol
                        && !self.management.removing_identities.contains(&s.id)
                })
                .map(|s| Row {
                    title: s.name.clone(),
                    detail: auth_kind(s),
                    id: format!("host-identity-{}", s.id),
                    choice: Choice::Identity(s.clone()),
                })
                .collect(),
            Picker::Group => self
                .store
                .groups()
                .iter()
                .map(|name| {
                    Row::plain(
                        format!("host-group-{name}"),
                        name,
                        Choice::Group(name.clone()),
                    )
                })
                .collect(),
            Picker::Tags => {
                let mut tags = BTreeMap::new();
                for t in self
                    .store
                    .profiles()
                    .iter()
                    .flat_map(|p| p.tags.iter().map(String::as_str))
                    .chain(self.draft.tags.split([',', '，']).filter(|name| {
                        self.host_form.search.is_empty()
                            || name.trim() != self.host_form.search.trim()
                    }))
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
                {
                    tags.entry(t.to_lowercase()).or_insert(t);
                }
                tags.into_values()
                    .map(|name| {
                        Row::plain(format!("host-tag-{name}"), name, Choice::Tag(name.into()))
                    })
                    .collect()
            }
            Picker::Value(t) => self
                .saved_values(t)
                .into_iter()
                .enumerate()
                .map(|(i, value)| {
                    Row::plain(
                        format!("host-option-{i}"),
                        &value,
                        Choice::Field(t, value.clone()),
                    )
                })
                .collect(),
        };
        let query = self.host_form.search.trim();
        let filter = query.to_lowercase();
        if !filter.is_empty() {
            rows.retain(|r| {
                r.title.to_lowercase().contains(&filter)
                    || r.detail.to_lowercase().contains(&filter)
            });
        }
        rows.sort_by_cached_key(|r| ConnectionName::new(&r.title));
        if picker == Picker::Tags
            && !query.is_empty()
            && !rows.iter().any(|row| row.title.to_lowercase() == filter)
        {
            rows.push(Row::plain(
                "host-create-tag-value".into(),
                &format!("添加「{query}」"),
                Choice::Tag(query.into()),
            ));
        }
        if picker == Picker::Group {
            if query.is_empty() {
                let draft = self.draft.group.trim();
                if !draft.is_empty() && !self.store.groups().contains(draft) {
                    rows.push(Row::plain(
                        "host-draft-group".into(),
                        draft,
                        Choice::Group(draft.into()),
                    ));
                }
                rows.insert(
                    0,
                    Row::plain(
                        "host-clear-group".into(),
                        "未分组",
                        Choice::Group(String::new()),
                    ),
                );
            } else if !self.store.groups().contains(query) {
                rows.push(Row::plain(
                    "host-create-group-value".into(),
                    &format!("新建「{query}」"),
                    Choice::Group(query.into()),
                ));
            }
        }
        rows
    }

    pub(super) fn pick(&mut self, choice: Choice) {
        self.draft.error = None;
        match choice {
            Choice::Gateway(id) => {
                self.draft.jump_profile_id = Some(id);
                self.draft.jump_host.clear();
            }
            Choice::PrivateKey(path) => self.draft.key_path = path.to_string_lossy().into_owned(),
            Choice::Identity(identity) => self.fill_identity(identity),
            Choice::Group(name) => self.draft.group = name,
            Choice::Tag(name) => {
                let mut tags: Vec<_> = self
                    .draft
                    .tags
                    .split([',', '，'])
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .collect();
                let pending = self.host_form.search.trim();
                if !pending.is_empty() && tags.last() == Some(&pending) {
                    tags.pop();
                }
                if let Some(i) = tags
                    .iter()
                    .position(|t| t.to_lowercase() == name.to_lowercase())
                {
                    if pending.is_empty() {
                        tags.remove(i);
                    }
                } else {
                    tags.push(&name);
                }
                self.draft.tags = tags.join(", ");
                self.host_form.search.clear();
                self.focused_target = ProfileTags;
                self.sync_text_editor();
                return;
            }
            Choice::Field(t, value) => {
                self.focused_target = t;
                if t == ProfileUsername && value != self.draft.username {
                    self.host_form.reset_choice();
                }
                if let Some(target) = self.focused_string_mut() {
                    *target = value;
                    self.profile_field_edited(t);
                }
            }
        }
        self.close_host_picker();
    }
}
