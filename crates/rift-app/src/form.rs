use std::path::PathBuf;

use crate::argv::parse_args;

use rift_core::{
    ConnectionConfig, ConnectionProfile, CoreError, ExternalTerminalProfile, LocalTerminalConfig,
    ProfileStore, ProtocolKind, S3Config, SftpConfig, SmbConfig, SshAuth, SshConfig,
    TerminalPreset, TerminalTarget,
};

/// Editable form state for creating or updating a connection profile.
#[derive(Debug, Clone)]
pub struct ConnectionDraft {
    pub protocol: ProtocolKind,
    pub name: String,
    pub group: String,
    pub tags: String,
    pub host: String,
    pub port: String,
    pub username: String,
    pub key_path: String,
    pub jump_host: String,
    pub jump_profile_id: Option<String>,
    pub remote_path: String,
    pub smb_share: String,
    pub smb_domain: String,
    pub s3_bucket: String,
    pub s3_region: String,
    pub s3_endpoint: String,
    pub s3_prefix: String,
    pub s3_path_style: bool,
    pub local_shell: String,
    pub local_working_dir: String,
    /// Optional per-profile terminal override (`None` = use global default terminal).
    pub terminal_target: Option<TerminalTarget>,
    pub notes: String,
    pub error: Option<String>,
}

impl Default for ConnectionDraft {
    fn default() -> Self {
        Self::for_protocol(ProtocolKind::Ssh)
    }
}

impl ConnectionDraft {
    /// Copies the editable fields without losing the source profile's identity or hidden settings.
    /// Use [`Self::build_updated_profile`] when saving an existing profile.
    pub fn from_profile(profile: &ConnectionProfile) -> Self {
        let mut draft = Self::for_protocol(profile.kind());
        draft.name = profile.name.clone();
        draft.group = profile.group.clone().unwrap_or_default();
        draft.tags = profile.tags.join(", ");
        draft.notes = profile.notes.clone();
        draft.terminal_target = profile.terminal_target().cloned();
        match &profile.config {
            ConnectionConfig::LocalTerminal(config) => {
                draft.local_shell = config.shell.clone().unwrap_or_default();
                draft.local_working_dir = config
                    .working_dir
                    .as_ref()
                    .map(|path| path.to_string_lossy().into_owned())
                    .unwrap_or_default();
            }
            ConnectionConfig::Ssh(config) => {
                draft.host = config.host.clone();
                draft.port = config.port.to_string();
                draft.username = config.username.clone();
                draft.key_path = ssh_key_path(&config.auth);
                draft.jump_host = config.jump_host.clone().unwrap_or_default();
                draft.jump_profile_id = config.jump_profile_id.clone();
            }
            ConnectionConfig::Sftp(config) => {
                draft.host = config.host.clone();
                draft.port = config.port.to_string();
                draft.username = config.username.clone();
                draft.key_path = ssh_key_path(&config.auth);
                draft.remote_path = config.remote_path.clone();
            }
            ConnectionConfig::Smb(config) => {
                draft.host = config.host.clone();
                draft.port = config.port.to_string();
                draft.username = config.username.clone().unwrap_or_default();
                draft.smb_share = config.share.clone();
                draft.smb_domain = config.domain.clone().unwrap_or_default();
                draft.remote_path = config.remote_path.clone();
            }
            ConnectionConfig::S3(config) => {
                draft.s3_bucket = config.bucket.clone();
                draft.s3_region = config.region.clone();
                draft.s3_endpoint = config.endpoint.clone().unwrap_or_default();
                draft.s3_prefix = config.prefix.clone();
                draft.s3_path_style = config.force_path_style;
            }
        }
        draft
    }

    pub fn for_protocol(protocol: ProtocolKind) -> Self {
        let port = protocol
            .default_port()
            .map(|p| p.to_string())
            .unwrap_or_default();
        Self {
            protocol,
            name: String::new(),
            group: String::new(),
            tags: String::new(),
            host: String::new(),
            port,
            username: String::new(),
            key_path: String::new(),
            jump_host: String::new(),
            jump_profile_id: None,
            remote_path: "/".to_string(),
            smb_share: String::new(),
            smb_domain: String::new(),
            s3_bucket: String::new(),
            s3_region: "us-east-1".to_string(),
            s3_endpoint: String::new(),
            s3_prefix: String::new(),
            s3_path_style: false,
            local_shell: String::new(),
            local_working_dir: String::new(),
            terminal_target: None,
            notes: String::new(),
            error: None,
        }
    }

    /// Switches protocol and updates the default port if it still matches the previous default.
    pub fn set_protocol(&mut self, next: ProtocolKind) {
        let prev_default = self
            .protocol
            .default_port()
            .map(|p| p.to_string())
            .unwrap_or_default();
        if self.port.trim().is_empty() || self.port.trim() == prev_default {
            self.port = next
                .default_port()
                .map(|p| p.to_string())
                .unwrap_or_default();
        }
        self.protocol = next;
        self.error = None;
    }

    /// A hint, never a value written over a user-entered name.
    pub(crate) fn ssh_name_hint(&self) -> Option<String> {
        if self.protocol != ProtocolKind::Ssh || self.host.trim().is_empty() {
            return None;
        }
        Some(
            SshConfig {
                username: self.username.clone(),
                host: self.host.clone(),
                port: parse_port_field(&self.port, 22).ok()?,
                ..SshConfig::default()
            }
            .display_address(),
        )
    }

    /// Validates form inputs and constructs a [`ConnectionProfile`].
    pub fn build_profile(&self, store: &ProfileStore) -> Result<ConnectionProfile, CoreError> {
        let config = match self.protocol {
            ProtocolKind::LocalTerminal => ConnectionConfig::LocalTerminal(LocalTerminalConfig {
                shell: non_empty(&self.local_shell),
                args: Vec::new(),
                working_dir: non_empty(&self.local_working_dir).map(PathBuf::from),
                env: Default::default(),
                terminal_target: self.terminal_target.clone(),
            }),
            ProtocolKind::Ssh => {
                let port = parse_port_field(&self.port, 22)?;
                ConnectionConfig::Ssh(SshConfig {
                    host: self.host.trim().to_string(),
                    port,
                    username: self.username.trim().to_string(),
                    auth: build_ssh_auth(&self.key_path),
                    jump_host: non_empty(&self.jump_host),
                    jump_profile_id: self.jump_profile_id.clone(),
                    keepalive_secs: 30,
                    terminal_target: self.terminal_target.clone(),
                })
            }
            ProtocolKind::Sftp => {
                let port = parse_port_field(&self.port, 22)?;
                let remote_path = non_empty(&self.remote_path).unwrap_or_else(|| "/".to_string());
                ConnectionConfig::Sftp(SftpConfig {
                    host: self.host.trim().to_string(),
                    port,
                    username: self.username.trim().to_string(),
                    auth: build_ssh_auth(&self.key_path),
                    remote_path,
                })
            }
            ProtocolKind::Smb => {
                let port = parse_port_field(&self.port, 445)?;
                let remote_path = non_empty(&self.remote_path).unwrap_or_else(|| "/".to_string());
                ConnectionConfig::Smb(SmbConfig {
                    host: self.host.trim().to_string(),
                    port,
                    share: self.smb_share.trim().to_string(),
                    domain: non_empty(&self.smb_domain),
                    username: non_empty(&self.username),
                    remote_path,
                })
            }
            ProtocolKind::S3 => {
                let endpoint = non_empty(&self.s3_endpoint);
                let use_tls = endpoint
                    .as_deref()
                    .map(|ep| !ep.starts_with("http://"))
                    .unwrap_or(true);
                ConnectionConfig::S3(S3Config {
                    endpoint,
                    region: self.s3_region.trim().to_string(),
                    bucket: self.s3_bucket.trim().to_string(),
                    prefix: self.s3_prefix.trim().to_string(),
                    access_key_id: None,
                    force_path_style: self.s3_path_style,
                    use_tls,
                })
            }
        };

        config.validate()?;

        let display_name = non_empty(&self.name).unwrap_or_else(|| match &config {
            ConnectionConfig::LocalTerminal(_) => "本地终端".to_string(),
            ConnectionConfig::Ssh(c) => c.display_address(),
            ConnectionConfig::Sftp(c) => format!("SFTP {}@{}", c.username, c.host),
            ConnectionConfig::Smb(c) => format!("SMB {}/{}", c.host, c.share),
            ConnectionConfig::S3(c) => format!("S3 {}", c.bucket),
        });

        let id = store.next_unique_id(self.protocol, &display_name);
        let mut profile = ConnectionProfile::new(id, display_name, config);
        profile.group = non_empty(&self.group);
        let mut seen = std::collections::HashSet::new();
        profile.tags = self
            .tags
            .split([',', '，'])
            .map(str::trim)
            .filter(|s| !s.is_empty() && seen.insert(s.to_lowercase()))
            .map(str::to_owned)
            .collect();
        profile.notes = self.notes.trim().to_string();
        profile.validate()?;
        Ok(profile)
    }

    /// Duplicate the connection settings (including SSH keepalive and local
    /// launch options), without sharing a saved account or its vault entry.
    pub(crate) fn build_copy(
        &self,
        source: &ConnectionProfile,
        store: &ProfileStore,
    ) -> Result<ConnectionProfile, CoreError> {
        let mut profile = self.build_updated_profile(source, store)?;
        profile.id = store.next_unique_id(profile.kind(), &profile.name);
        match &mut profile.config {
            ConnectionConfig::Ssh(SshConfig { auth, .. })
            | ConnectionConfig::Sftp(SftpConfig { auth, .. })
                if matches!(auth, SshAuth::PasswordRef { .. }) =>
            {
                *auth = SshAuth::Agent
            }
            ConnectionConfig::S3(s3) => s3.access_key_id = None,
            _ => {}
        }
        Ok(profile)
    }

    /// Applies the form to an existing profile while retaining data the form cannot edit.
    pub fn build_updated_profile(
        &self,
        original: &ConnectionProfile,
        store: &ProfileStore,
    ) -> Result<ConnectionProfile, CoreError> {
        let mut profile = self.build_profile(store)?;
        profile.id.clone_from(&original.id);
        if self.tags == original.tags.join(", ") {
            profile.tags.clone_from(&original.tags);
        }
        if self.notes == original.notes {
            profile.notes.clone_from(&original.notes);
        }
        match (&mut profile.config, &original.config) {
            (ConnectionConfig::LocalTerminal(updated), ConnectionConfig::LocalTerminal(old)) => {
                updated.args.clone_from(&old.args);
                updated.env.clone_from(&old.env);
                // Retain exact native paths when the user has not edited their display value.
                if self.local_working_dir
                    == old
                        .working_dir
                        .as_ref()
                        .map(|path| path.to_string_lossy().into_owned())
                        .unwrap_or_default()
                {
                    updated.working_dir.clone_from(&old.working_dir);
                }
            }
            (ConnectionConfig::Ssh(updated), ConnectionConfig::Ssh(old)) => {
                updated.keepalive_secs = old.keepalive_secs;
                if self.key_path == ssh_key_path(&old.auth) {
                    updated.auth.clone_from(&old.auth);
                }
            }
            (ConnectionConfig::Sftp(updated), ConnectionConfig::Sftp(old)) => {
                if self.key_path == ssh_key_path(&old.auth) {
                    updated.auth.clone_from(&old.auth);
                }
            }
            (ConnectionConfig::S3(updated), ConnectionConfig::S3(old)) => {
                updated.access_key_id.clone_from(&old.access_key_id);
                if updated.endpoint == old.endpoint {
                    updated.use_tls = old.use_tls;
                }
            }
            _ => {}
        }
        profile.validate()?;
        Ok(profile)
    }
}

fn ssh_key_path(auth: &SshAuth) -> String {
    match auth {
        SshAuth::PrivateKey { key_path, .. } => key_path.to_string_lossy().into_owned(),
        SshAuth::Agent | SshAuth::PasswordRef { .. } => String::new(),
    }
}

/// Editable form state for defining a custom external terminal emulator (e.g. custom Ghostty binary
/// or wrapper flags).
#[derive(Debug, Clone, Default)]
pub struct CustomTerminalDraft {
    pub id: String,
    pub name: String,
    pub program: String,
    pub base_args: String,
    pub working_dir_args: String,
    pub exec_args: String,
    pub error: Option<String>,
}

impl CustomTerminalDraft {
    pub fn ghostty_example() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            program: String::new(),
            base_args: String::new(),
            working_dir_args: "--working-directory={cwd}".to_string(),
            exec_args: "-e".to_string(),
            error: None,
        }
    }

    /// Builds a validated [`ExternalTerminalProfile`] from the form fields.
    pub fn build_terminal(&self) -> Result<ExternalTerminalProfile, CoreError> {
        let name = self.name.trim().to_string();
        let program = self.program.trim().to_string();
        let id = non_empty(&self.id).unwrap_or_else(|| slugify_terminal_id(&name));

        let profile = ExternalTerminalProfile {
            id,
            name,
            preset: TerminalPreset::Custom,
            program,
            base_args: parse_args(&self.base_args)?,
            working_dir_args: parse_args(&self.working_dir_args)?,
            title_args: Vec::new(),
            exec_args: parse_args(&self.exec_args)?,
            app_bundle: None,
            env: Default::default(),
            builtin: false,
        };
        profile.validate()?;
        Ok(profile)
    }
}

fn slugify_terminal_id(name: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = true;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            slug.push('-');
            last_dash = true;
        }
    }
    let trimmed = slug.trim_end_matches('-');
    if trimmed.is_empty() {
        "custom-terminal".to_string()
    } else {
        trimmed.to_string()
    }
}

fn non_empty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn build_ssh_auth(key_path: &str) -> SshAuth {
    match non_empty(key_path) {
        Some(path) => SshAuth::PrivateKey {
            key_path: PathBuf::from(path),
            has_passphrase: false,
        },
        None => SshAuth::Agent,
    }
}

fn parse_port_field(raw: &str, default_port: u16) -> Result<u16, CoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(default_port);
    }
    let port: u16 = trimmed.parse().map_err(|_| {
        CoreError::Validation(format!("端口“{trimmed}”无效，请输入 1 到 65535 之间的整数"))
    })?;
    if port == 0 {
        return Err(CoreError::Validation("端口必须在 1 到 65535 之间".into()));
    }
    Ok(port)
}

#[cfg(test)]
mod copy_tests {
    use super::*;

    #[test]
    fn ssh_requires_a_login_and_uses_the_displayed_name_unless_overridden() {
        let store = ProfileStore::new_in_memory();
        let mut d = ConnectionDraft::default();
        assert!(d.username.is_empty());
        d.host = "192.0.2.103".into();
        assert!(d.build_profile(&store).is_err());
        d.username = "ifly".into();
        assert_eq!(d.ssh_name_hint().as_deref(), Some("ifly@192.0.2.103"));
        assert_eq!(d.build_profile(&store).unwrap().name, "ifly@192.0.2.103");
        d.host = "::1".into();
        d.port = "2022".into();
        assert_eq!(d.build_profile(&store).unwrap().name, "ifly@[::1]:2022");
        d.name = "我的主机".into();
        assert_eq!(d.build_profile(&store).unwrap().name, "我的主机");
    }

    #[test]
    fn copies_keep_connection_options_without_inheriting_login_references() {
        let mut store = ProfileStore::new_in_memory();
        let mut bucket =
            rift_core::parse_quick_uri("s3://example/prefix?region=eu-west-2&path_style=true")
                .unwrap();
        if let ConnectionConfig::S3(c) = &mut bucket.config {
            c.access_key_id = Some("fixture-only".into());
        }
        store.add(bucket.clone()).unwrap();
        let copied = ConnectionDraft::from_profile(&bucket)
            .build_copy(&bucket, &store)
            .unwrap();
        assert_ne!(copied.id, bucket.id);
        assert!(
            matches!(copied.config, ConnectionConfig::S3(c) if c.access_key_id.is_none() && c.region=="eu-west-2" && c.force_path_style)
        );

        let mut ssh = rift_core::parse_quick_uri("ssh://ops@dev.test").unwrap();
        if let ConnectionConfig::Ssh(s) = &mut ssh.config {
            s.auth = SshAuth::PasswordRef {
                keyring_account: "fixture-only".into(),
            };
        }
        store.add(ssh.clone()).unwrap();
        let copied = ConnectionDraft::from_profile(&ssh)
            .build_copy(&ssh, &store)
            .unwrap();
        assert_ne!(copied.id, ssh.id);
        assert!(matches!(copied.config,ConnectionConfig::Ssh(s) if s.auth==SshAuth::Agent));
    }
}
