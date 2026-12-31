use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

use crate::{
    ConnectionConfig, ConnectionProfile, CoreError, ExternalTerminalProfile, LocalTerminalConfig,
    ProtocolKind, TerminalBackendKind, TerminalTarget, builtin_terminal_presets,
};

// Choose a single data root for profiles, settings, imported fonts and IPC.
// Upgrades use the existing directory in place, even if only settings were saved.
fn config_dir() -> Option<PathBuf> {
    let dir = |name| ProjectDirs::from("io", "AyasukaRan", name).map(|p| p.config_dir().to_owned());
    let previous = dir("rtermx")?;
    Some(select_config_dir(previous, dir("rift")?))
}

fn select_config_dir(previous: PathBuf, current: PathBuf) -> PathBuf {
    // The first Route release could create a lock in an otherwise unused
    // current directory without moving a legacy Mac installation.
    let has_settings =
        |dir: &Path| dir.join("connections.toml").is_file() || dir.join("settings.toml").is_file();
    if previous.is_dir()
        && (!current.exists()
            || (current.join("reign/route.lock").is_file()
                && !has_settings(&current)
                && has_settings(&previous)))
    {
        previous
    } else {
        current
    }
}

const CONFIG_SCHEMA_VERSION: u32 = 1;
static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShortcutBinding {
    #[serde(default = "default_shortcut_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub binding: String,
}

const fn default_shortcut_enabled() -> bool {
    true
}

/// Local three-way sync base. Only fingerprints are stored and it is
/// committed in the same atomic rename as the corresponding connections.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncIndex {
    pub device: String,
    pub revision: u64,
    pub items: BTreeMap<String, String>,
    pub groups: BTreeSet<String>,
    /// Device-scoped keyed tags only. Never store logins or hashes of passwords.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub credential_tags: BTreeMap<String, String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct PersistedConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sync: Option<SyncIndex>,
    #[serde(default = "default_schema_version")]
    version: u32,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    groups: BTreeSet<String>,
    #[serde(default)]
    profiles: Vec<ConnectionProfile>,
}

const fn default_schema_version() -> u32 {
    CONFIG_SCHEMA_VERSION
}

/// Manages saved connection profiles with optional TOML disk persistence.
#[derive(Debug, Clone, Default)]
pub struct ProfileStore {
    sync: Option<SyncIndex>,
    groups: BTreeSet<String>,
    profiles: Vec<ConnectionProfile>,
    path: Option<PathBuf>,
}

impl ProfileStore {
    /// Creates an empty in-memory profile store (useful for tests).
    pub fn new_in_memory() -> Self {
        Self {
            sync: None,
            groups: BTreeSet::new(),
            profiles: Vec::new(),
            path: None,
        }
    }

    /// Creates an in-memory store seeded with a starter Local Terminal profile.
    pub fn with_starter_profiles() -> Self {
        let mut store = Self::new_in_memory();
        let _ = store.add(ConnectionProfile::new(
            "local-default",
            "本机终端",
            ConnectionConfig::LocalTerminal(LocalTerminalConfig::default()),
        ));
        store
    }

    /// Resolves the platform-standard configuration file path for `rift`.
    pub fn default_config_path() -> Option<PathBuf> {
        config_dir().map(|dir| dir.join("connections.toml"))
    }

    /// Loads profiles from `path` if it exists; otherwise initializes a starter store bound to `path`.
    pub fn load_or_default(path: impl Into<PathBuf>) -> Result<Self, CoreError> {
        let path = path.into();
        if path.exists() {
            Self::load_from_path(path)
        } else {
            let mut store = Self::with_starter_profiles();
            store.path = Some(path);
            Ok(store)
        }
    }

    /// Loads and validates profiles from a TOML file.
    pub fn load_from_path(path: impl Into<PathBuf>) -> Result<Self, CoreError> {
        let path = path.into();
        let raw = fs::read_to_string(&path).map_err(|source| CoreError::Io {
            path: path.clone(),
            source,
        })?;
        let parsed: PersistedConfig = toml::from_str(&raw)?;

        let mut store = Self {
            sync: parsed.sync,
            groups: parsed
                .groups
                .into_iter()
                .filter(|s| !s.trim().is_empty())
                .collect(),
            profiles: Vec::with_capacity(parsed.profiles.len()),
            path: Some(path),
        };
        for profile in parsed.profiles {
            store.add(profile)?;
        }
        Ok(store)
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn profiles(&self) -> &[ConnectionProfile] {
        &self.profiles
    }

    pub fn len(&self) -> usize {
        self.profiles.len()
    }

    pub fn is_empty(&self) -> bool {
        self.profiles.is_empty()
    }

    pub fn get(&self, id: &str) -> Option<&ConnectionProfile> {
        self.profiles.iter().find(|p| p.id == id)
    }

    /// Saved hops in connection order, from the client towards the target.
    /// Never downgrade an unresolved route to a direct connection.
    pub fn ssh_gateways(
        &self,
        target: &ConnectionProfile,
    ) -> Result<Vec<ConnectionProfile>, CoreError> {
        let mut path = Vec::new();
        let mut ids = std::collections::HashSet::new();
        let mut endpoints = std::collections::HashSet::new();
        let mut current = target;
        loop {
            let ConnectionConfig::Ssh(cfg) = &current.config else {
                return Err(CoreError::Validation("跳板机必须是 SSH 主机".into()));
            };
            current.validate()?;
            if !ids.insert(&current.id) || !endpoints.insert(crate::protocol::ssh_endpoint(cfg)) {
                return Err(CoreError::Validation(format!(
                    "跳板机路径存在循环，请检查「{}」",
                    current.name
                )));
            }
            let Some(id) = &cfg.jump_profile_id else {
                if let Some(manual) = &cfg.jump_host {
                    // The literal chain can point back to a saved downstream hop.
                    crate::protocol::validate_jumps(manual, &mut endpoints)?;
                }
                break;
            };
            current = self
                .get(id)
                .ok_or_else(|| CoreError::Validation("找不到指定的跳板机，请重新选择".into()))?;
            path.push(current.clone());
        }
        path.reverse();
        Ok(path)
    }

    fn require_unused_gateway(&self, id: &str) -> Result<(), CoreError> {
        if let Some(child) = self.profiles.iter().find(|p| {
            matches!(&p.config, ConnectionConfig::Ssh(c) if c.jump_profile_id.as_deref() == Some(id))
        }) {
            return Err(CoreError::Validation(format!(
                "「{}」仍在使用这台跳板机，请先更改跳板路径",
                child.name
            )));
        }
        Ok(())
    }

    /// Groups belong to the library. Empty folders survive moving the last
    /// connection, and protocol labels never become groups automatically.
    pub fn groups(&self) -> &BTreeSet<String> {
        &self.groups
    }

    fn group_name(&self, name: &str, original: Option<&str>) -> Result<String, CoreError> {
        let name = name.trim();
        if name.is_empty() || name.chars().any(char::is_control) {
            return Err(CoreError::Validation("请输入分组名称".into()));
        }
        if matches!(name, "全部分组" | "未分组") {
            return Err(CoreError::Validation("请换一个分组名称".into()));
        }
        if Some(name) != original && self.groups.contains(name) {
            return Err(CoreError::Validation("分组已存在".into()));
        }
        Ok(name.to_owned())
    }

    pub fn validate_group_selection(&self, name: &str) -> Result<(), CoreError> {
        let name = name.trim();
        if !name.is_empty() && !self.groups.contains(name) {
            self.group_name(name, None)?;
        }
        Ok(())
    }

    pub fn create_group(&mut self, name: &str) -> Result<(), CoreError> {
        let name = self.group_name(name, None)?;
        self.groups.insert(name);
        Ok(())
    }

    pub fn rename_group(&mut self, old: &str, new: &str) -> Result<(), CoreError> {
        let new = self.group_name(new, Some(old))?;
        self.replace_group(old, Some(new))
    }

    /// Removing a group never removes a connection or changes its login key.
    pub fn remove_group(&mut self, name: &str) -> Result<(), CoreError> {
        self.replace_group(name, None)
    }

    fn replace_group(&mut self, old: &str, new: Option<String>) -> Result<(), CoreError> {
        if !self.groups.remove(old) {
            return Err(CoreError::Validation("找不到此分组".into()));
        }
        self.groups.extend(new.clone());
        for p in &mut self.profiles {
            if p.group.as_deref() == Some(old) {
                p.group.clone_from(&new);
            }
        }
        Ok(())
    }

    fn register_group(&mut self, profile: &mut ConnectionProfile) {
        let Some(name) = profile.group.as_deref() else {
            return;
        };
        let name = name.trim();
        if name.is_empty() {
            profile.group = None;
        } else {
            self.groups.insert(name.to_owned());
            profile.group = Some(name.to_owned());
        }
    }

    pub fn sync_index(&self) -> Option<&SyncIndex> {
        self.sync.as_ref()
    }

    /// Rebuild in isolation so a bad reference or an ID collision never
    /// partially modifies the live library. Preserve local launch profiles.
    pub fn with_synced_profiles(
        &self,
        profiles: Vec<ConnectionProfile>,
        groups: &BTreeSet<String>,
        index: SyncIndex,
    ) -> Result<Self, CoreError> {
        let mut next = Self {
            path: self.path.clone(),
            sync: Some(index),
            ..Self::default()
        };
        for group in groups {
            next.create_group(group)?;
        }
        for profile in &self.profiles {
            if profile.kind() == ProtocolKind::LocalTerminal {
                next.add(profile.clone())?;
            }
        }
        for profile in profiles {
            if profile.kind() == ProtocolKind::LocalTerminal {
                return Err(CoreError::Validation("云端不能配置本机程序".into()));
            }
            next.add(profile)?;
        }
        for profile in next.profiles() {
            if profile.kind() == ProtocolKind::Ssh {
                next.ssh_gateways(profile)?;
            }
        }
        Ok(next)
    }

    /// Adds a validated profile; rejects duplicate IDs.
    pub fn add(&mut self, mut profile: ConnectionProfile) -> Result<(), CoreError> {
        profile.validate()?;
        if self.profiles.iter().any(|p| p.id == profile.id) {
            return Err(CoreError::DuplicateId(profile.id));
        }
        self.register_group(&mut profile);
        self.profiles.push(profile);
        Ok(())
    }

    /// Inserts a new profile or updates an existing one with the same ID.
    pub fn upsert(&mut self, mut profile: ConnectionProfile) -> Result<(), CoreError> {
        profile.validate()?;
        if profile.kind() == ProtocolKind::Ssh {
            self.ssh_gateways(&profile)?;
        } else {
            self.require_unused_gateway(&profile.id)?;
        }
        self.register_group(&mut profile);
        if let Some(existing) = self.profiles.iter_mut().find(|p| p.id == profile.id) {
            *existing = profile;
        } else {
            self.profiles.push(profile);
        }
        Ok(())
    }

    /// Removes a profile by ID.
    pub fn remove(&mut self, id: &str) -> Result<ConnectionProfile, CoreError> {
        self.require_unused_gateway(id)?;
        let idx = self
            .profiles
            .iter()
            .position(|p| p.id == id)
            .ok_or_else(|| CoreError::ProfileNotFound(id.to_string()))?;
        Ok(self.profiles.remove(idx))
    }

    /// Filter by protocol and relevance. Ties keep the original order.
    pub fn filter(&self, protocol: Option<ProtocolKind>, query: &str) -> Vec<&ConnectionProfile> {
        let search = crate::ConnectionSearch::new(query);
        let mut matches: Vec<_> = self
            .profiles
            .iter()
            .filter(|p| protocol.is_none_or(|kind| p.kind() == kind))
            .filter_map(|p| search.profile(p).map(|rank| (rank, p)))
            .collect();
        matches.sort_by_key(|(rank, _)| *rank);
        matches.into_iter().map(|(_, p)| p).collect()
    }

    /// Generates a unique profile ID based on a prefix and human name.
    pub fn next_unique_id(&self, kind: ProtocolKind, name: &str) -> String {
        let mut base = String::from(kind.scheme());
        base.push('-');
        let mut last_dash = true;
        for ch in name.chars() {
            if ch.is_ascii_alphanumeric() {
                base.push(ch.to_ascii_lowercase());
                last_dash = false;
            } else if !last_dash {
                base.push('-');
                last_dash = true;
            }
        }
        let base = base.trim_end_matches('-');
        let base = if base == kind.scheme() {
            format!("{}-conn", kind.scheme())
        } else {
            base.to_string()
        };

        if self.get(&base).is_none() {
            return base;
        }
        for n in 2..=10_000 {
            let candidate = format!("{base}-{n}");
            if self.get(&candidate).is_none() {
                return candidate;
            }
        }
        format!("{base}-overflow")
    }

    /// Persists the store to its configured path (no-op if in-memory).
    pub fn save(&self) -> Result<(), CoreError> {
        if let Some(path) = &self.path {
            self.save_to_path(path)?;
        }
        Ok(())
    }

    /// Atomically writes the store as TOML to `path`.
    pub fn save_to_path(&self, path: impl AsRef<Path>) -> Result<(), CoreError> {
        let mut profiles = self.profiles.clone();
        for profile in &mut profiles {
            // A legacy file may contain an S3 access ID. It remains readable as a
            // login hint, but never emit it to TOML. The vault holds the full login.
            if let crate::ConnectionConfig::S3(config) = &mut profile.config {
                config.access_key_id = None;
            }
        }
        let persisted = PersistedConfig {
            sync: self.sync.clone(),
            version: CONFIG_SCHEMA_VERSION,
            groups: self.groups.clone(),
            profiles,
        };
        write_toml_atomic(path.as_ref(), &persisted, "connections.toml")
    }
}

/// The preview channel includes stable releases, so changing channels never
/// requires downgrading an existing installation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateChannel {
    Stable,
    /// Preserve access to the previews published for existing Rift users.
    #[default]
    Preview,
}

/// Which workspace surfaces can show the system-provided window backdrop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowMaterial {
    Solid,
    FrostedChrome,
    FrostedWindow,
}

impl Default for WindowMaterial {
    fn default() -> Self {
        if cfg!(target_os = "macos") {
            Self::FrostedChrome
        } else {
            Self::Solid
        }
    }
}

/// Shape of the live cursor in both local and SSH terminals.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalCursorStyle {
    #[default]
    Block,
    Bar,
}

/// Optional logical-pixel widths. Name fills the space left by visible columns.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileColumnWidths {
    pub modified: Option<u16>,
    pub size: Option<u16>,
    pub kind: Option<u16>,
}

fn default_identity_protocol() -> ProtocolKind {
    ProtocolKind::Ssh
}

/// A named login explicitly created for reuse. Only public metadata is serialized.
/// The password, if present, is held by the operating system credential vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginIdentity {
    pub id: String,
    pub name: String,
    #[serde(default = "default_identity_protocol")]
    pub protocol: ProtocolKind,
    // S3 access IDs live alongside their secret and token in the OS vault.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub username: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_path: Option<PathBuf>,
    #[serde(default)]
    pub has_password: bool,
}

impl LoginIdentity {
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.id.trim().is_empty() || self.name.trim().is_empty() {
            return Err(CoreError::Validation("请输入凭据名称".into()));
        }
        match self.protocol {
            ProtocolKind::Ssh => crate::protocol::validate_ssh_username(&self.username, "SSH"),
            ProtocolKind::Smb
                if self.has_password
                    && self.key_path.is_none()
                    && !self.username.trim().is_empty()
                    && !self.username.contains(':')
                    && !self.username.chars().any(char::is_control) =>
            {
                Ok(())
            }
            ProtocolKind::S3
                if self.has_password && self.key_path.is_none() && self.username.is_empty() =>
            {
                Ok(())
            }
            ProtocolKind::Smb => Err(CoreError::Validation("请填写 SMB 用户名和密码".into())),
            ProtocolKind::S3 => Err(CoreError::Validation("请填写访问密钥 ID 和访问密钥".into())),
            _ => Err(CoreError::Validation("不支持该通用凭据类型".into())),
        }
    }
}

/// A whole device visible to the OS. Paths and serial numbers stay on the host.
#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriveKind {
    Ssd,
    Hdd,
    Virtual,
    Logical,
    Unknown,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct HostDrive {
    pub kind: DriveKind,
    pub bytes: u64,
    pub system: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    /// Per-volume RAID geometry, only when the driver identifies this exact device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub array: Option<HostArray>,
}

/// Array membership is descriptive. Counting members and logical volumes
/// together would inflate the total shown in the connection list.
#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct HostArray {
    pub level: String,
    pub members: u16,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RaidQuery {
    Missing,
    Denied,
    Incomplete,
}

/// Physical members are counted separately from the logical arrays they form.
#[derive(Debug, Clone, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HostDrives {
    pub ssd: u16,
    pub hdd: u16,
    pub unknown: u16,
    pub ssd_bytes: u64,
    pub hdd_bytes: u64,
    pub unknown_bytes: u64,
    /// Usable capacity exposed by a hardware controller with hidden members.
    pub logical_bytes: u64,
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    pub raid: BTreeSet<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub devices: Vec<HostDrive>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub arrays: Vec<HostArray>,
    pub raid_controller: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raid_query: Option<RaidQuery>,
}

impl HostDrives {
    pub fn count(&self) -> u32 {
        u32::from(self.ssd) + u32::from(self.hdd) + u32::from(self.unknown)
    }
    pub fn is_empty(&self) -> bool {
        self.count() == 0
            && self.raid.is_empty()
            && self.devices.is_empty()
            && self.logical_bytes == 0
            && !self.raid_controller
    }

    pub fn total_bytes(&self) -> u64 {
        self.ssd_bytes
            .saturating_add(self.hdd_bytes)
            .saturating_add(self.unknown_bytes)
            .saturating_add(self.logical_bytes)
    }
}

/// Last successful identification of a saved destination, for local display only.
/// Versions up to 0.2.2 cached the root drive name in `disk`. That field is
/// intentionally ignored, since a volume label cannot determine a drive count.
#[derive(Debug, Clone, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HostHardware {
    pub cpu: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_cores: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_threads: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_sockets: Option<u32>,
    pub gpu: String,
    pub memory: String,
    #[serde(skip_serializing_if = "HostDrives::is_empty")]
    pub drives: HostDrives,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_rtt_ms: Option<u32>,
}

/// Application-wide user settings persisted alongside connection profiles (`settings.toml`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppSettings {
    #[serde(default = "default_schema_version")]
    pub version: u32,
    /// Global default terminal target (`Embedded` or an external/custom terminal such as `ghostty`).
    #[serde(default)]
    pub default_terminal: TerminalTarget,
    /// Preferred embedded terminal emulator engine.
    #[serde(default)]
    pub embedded_backend: TerminalBackendKind,
    /// Dark theme preference.
    #[serde(default = "default_dark_mode")]
    pub dark_mode: bool,
    /// Use the full-width top tab strip until the user chooses a sidebar.
    #[serde(default = "default_sidebar_collapsed")]
    pub sidebar_collapsed: bool,
    /// The two file panes and the terminal's compact file list are independent.
    #[serde(default)]
    pub file_columns: [FileColumnWidths; 2],
    #[serde(default)]
    pub terminal_file_columns: FileColumnWidths,
    /// The library keeps presentation preferences separate from session state.
    #[serde(default)]
    pub connection_list_view: bool,
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub pinned_profiles: std::collections::BTreeSet<String>,
    /// Last used saved connections, newest first. Never store free-form addresses.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent_profiles: Vec<String>,
    /// Local display hints for authenticated SSH destinations, keyed by a route digest.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub ssh_systems: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub ssh_hardware: BTreeMap<String, HostHardware>,
    #[serde(default)]
    pub window_material: WindowMaterial,
    #[serde(default)]
    pub terminal_control: crate::ControlAccess,
    /// Legacy RiftServer preferences round-trip for older installations only.
    /// They no longer start a client or authorize Reign access.
    #[serde(default)]
    pub device_paired: bool,
    #[serde(default)]
    pub device_paused: bool,
    #[serde(default)]
    pub sync_connections: bool,
    /// A login was explicitly authorized. No token, issuer or user id is stored here.
    #[serde(default)]
    pub reign_authorized: bool,
    /// A device preference, never a grant. A paired Reign account must
    /// separately authorize sync and match the existing library.
    #[serde(default = "default_reign_auto_sync")]
    pub reign_auto_sync: bool,
    /// Background checks only fetch public release metadata. Installation is manual.
    #[serde(default = "default_auto_check_updates")]
    pub auto_check_updates: bool,
    #[serde(default)]
    pub update_channel: UpdateChannel,
    /// Finite cursor, selection and history-scroll transitions.
    #[serde(default = "default_terminal_animations")]
    pub terminal_animations: bool,
    #[serde(default)]
    pub terminal_cursor_style: TerminalCursorStyle,
    /// Pause all workspace bindings without losing per-action preferences.
    #[serde(default = "default_shortcut_enabled")]
    pub shortcuts_enabled: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub shortcuts: BTreeMap<String, ShortcutBinding>,
    /// Embedded terminal font family.
    #[serde(default = "default_font_family")]
    pub embedded_font_family: String,
    /// Embedded terminal font size in logical pixels.
    #[serde(default = "default_font_size")]
    pub embedded_font_size: f32,
    /// User-defined custom terminals or customized overrides of built-in terminal presets.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub custom_terminals: Vec<ExternalTerminalProfile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub port_forwards: Vec<crate::ForwardRule>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub ssh_keys: std::collections::BTreeSet<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[serde(alias = "ssh_identities")]
    pub login_identities: Vec<LoginIdentity>,
}

const fn default_sidebar_collapsed() -> bool {
    true
}

const fn default_reign_auto_sync() -> bool {
    true
}

const fn default_auto_check_updates() -> bool {
    true
}

const fn default_terminal_animations() -> bool {
    true
}

const fn default_dark_mode() -> bool {
    true
}

fn default_font_family() -> String {
    if cfg!(target_os = "macos") {
        "Menlo".to_string()
    } else if cfg!(target_os = "windows") {
        "Consolas".to_string()
    } else {
        // Use a concrete monospace family rather than CSS generic "monospace" because GPUI's
        // Linux CosmicTextSystem matches literal fontdb family names and otherwise falls back
        // to proportional UI sans-serif fonts.
        "DejaVu Sans Mono".to_string()
    }
}

const fn default_font_size() -> f32 {
    13.0
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            version: CONFIG_SCHEMA_VERSION,
            default_terminal: TerminalTarget::Embedded,
            embedded_backend: TerminalBackendKind::Vt100,
            dark_mode: true,
            sidebar_collapsed: default_sidebar_collapsed(),
            file_columns: Default::default(),
            terminal_file_columns: Default::default(),
            connection_list_view: false,
            pinned_profiles: Default::default(),
            recent_profiles: Vec::new(),
            ssh_systems: BTreeMap::new(),
            ssh_hardware: BTreeMap::new(),
            window_material: WindowMaterial::default(),
            terminal_control: crate::ControlAccess::Disabled,
            device_paired: false,
            device_paused: false,
            sync_connections: false,
            reign_authorized: false,
            reign_auto_sync: default_reign_auto_sync(),
            auto_check_updates: default_auto_check_updates(),
            update_channel: UpdateChannel::default(),
            terminal_animations: default_terminal_animations(),
            terminal_cursor_style: TerminalCursorStyle::default(),
            shortcuts_enabled: true,
            shortcuts: BTreeMap::new(),
            embedded_font_family: default_font_family(),
            embedded_font_size: default_font_size(),
            custom_terminals: Vec::new(),
            port_forwards: Vec::new(),
            ssh_keys: Default::default(),
            login_identities: Vec::new(),
        }
    }
}

impl AppSettings {
    pub fn validate(&self) -> Result<(), CoreError> {
        self.default_terminal.validate()?;
        let mut identity_ids = std::collections::HashSet::new();
        for identity in &self.login_identities {
            identity.validate()?;
            if !identity_ids.insert(&identity.id) {
                return Err(CoreError::Validation("凭据编号重复".into()));
            }
        }
        let mut ids = std::collections::BTreeSet::new();
        for rule in &self.port_forwards {
            rule.validate()?;
            if !ids.insert(rule.id) {
                return Err(CoreError::Validation("端口转发规则编号重复".into()));
            }
        }
        if self.embedded_font_family.trim().is_empty() {
            return Err(CoreError::Validation("内置终端字体不能为空".into()));
        }
        if !(8.0..=36.0).contains(&self.embedded_font_size) {
            return Err(CoreError::Validation(
                "内置终端字号必须在 8 到 36 之间".into(),
            ));
        }
        let mut seen_ids = std::collections::BTreeSet::new();
        for terminal in &self.custom_terminals {
            terminal.validate()?;
            if !seen_ids.insert(terminal.id.as_str()) {
                return Err(CoreError::Validation(format!(
                    "自定义终端标识“{}”重复",
                    terminal.id
                )));
            }
        }
        Ok(())
    }

    /// Returns all available external terminals: built-in OS presets merged with user custom
    /// terminals (user definitions with a matching ID override the built-in preset).
    pub fn all_terminals(&self) -> Vec<ExternalTerminalProfile> {
        let mut merged = builtin_terminal_presets();
        for custom in &self.custom_terminals {
            if let Some(slot) = merged.iter_mut().find(|t| t.id == custom.id) {
                *slot = custom.clone();
            } else {
                merged.push(custom.clone());
            }
        }
        merged
    }

    /// Finds an external terminal profile by ID across custom definitions and built-in presets.
    pub fn find_terminal(&self, id: &str) -> Option<ExternalTerminalProfile> {
        if let Some(custom) = self.custom_terminals.iter().find(|t| t.id == id) {
            return Some(custom.clone());
        }
        builtin_terminal_presets().into_iter().find(|t| t.id == id)
    }

    /// Resolves the effective terminal target given an optional per-profile override.
    pub fn resolve_effective_terminal(
        &self,
        override_target: Option<&TerminalTarget>,
    ) -> TerminalTarget {
        override_target
            .cloned()
            .unwrap_or_else(|| self.default_terminal.clone())
    }
}

/// Manages [`AppSettings`] with optional atomic TOML disk persistence.
#[derive(Debug, Clone, Default)]
pub struct SettingsStore {
    settings: AppSettings,
    path: Option<PathBuf>,
}

impl SettingsStore {
    pub fn new_in_memory() -> Self {
        Self {
            settings: AppSettings::default(),
            path: None,
        }
    }

    /// Shared by the desktop UI and the read-only CLI update check.
    pub fn load_default() -> Self {
        Self::default_settings_path()
            .and_then(|path| Self::load_or_default(path).ok())
            .unwrap_or_else(Self::new_in_memory)
    }

    /// Resolves the platform-standard `settings.toml` path for `rift`.
    pub fn default_settings_path() -> Option<PathBuf> {
        config_dir().map(|dir| dir.join("settings.toml"))
    }

    /// Loads settings from `path` if it exists; otherwise returns defaults bound to `path`.
    pub fn load_or_default(path: impl Into<PathBuf>) -> Result<Self, CoreError> {
        let path = path.into();
        if path.exists() {
            Self::load_from_path(path)
        } else {
            Ok(Self {
                settings: AppSettings::default(),
                path: Some(path),
            })
        }
    }

    pub fn load_from_path(path: impl Into<PathBuf>) -> Result<Self, CoreError> {
        let path = path.into();
        let raw = fs::read_to_string(&path).map_err(|source| CoreError::Io {
            path: path.clone(),
            source,
        })?;
        let settings: AppSettings = toml::from_str(&raw)?;
        settings.validate()?;
        Ok(Self {
            settings,
            path: Some(path),
        })
    }

    /// Location of the settings file, absent for in-memory workspaces.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn settings(&self) -> &AppSettings {
        &self.settings
    }

    pub fn settings_mut(&mut self) -> &mut AppSettings {
        &mut self.settings
    }

    pub fn set_default_terminal(&mut self, target: TerminalTarget) -> Result<(), CoreError> {
        target.validate()?;
        self.settings.default_terminal = target;
        Ok(())
    }

    pub fn upsert_custom_terminal(
        &mut self,
        mut terminal: ExternalTerminalProfile,
    ) -> Result<(), CoreError> {
        terminal.builtin = false;
        terminal.validate()?;
        if let Some(existing) = self
            .settings
            .custom_terminals
            .iter_mut()
            .find(|t| t.id == terminal.id)
        {
            *existing = terminal;
        } else {
            self.settings.custom_terminals.push(terminal);
        }
        Ok(())
    }

    pub fn remove_custom_terminal(
        &mut self,
        id: &str,
    ) -> Result<ExternalTerminalProfile, CoreError> {
        let idx = self
            .settings
            .custom_terminals
            .iter()
            .position(|t| t.id == id)
            .ok_or_else(|| CoreError::TerminalNotFound(id.to_string()))?;
        let removed = self.settings.custom_terminals.remove(idx);
        if self.settings.default_terminal.external_id() == Some(id)
            && self.settings.find_terminal(id).is_none()
        {
            self.settings.default_terminal = TerminalTarget::Embedded;
        }
        Ok(removed)
    }

    pub fn save(&self) -> Result<(), CoreError> {
        if let Some(path) = &self.path {
            self.save_to_path(path)?;
        }
        Ok(())
    }

    pub fn save_to_path(&self, path: impl AsRef<Path>) -> Result<(), CoreError> {
        self.settings.validate()?;
        write_toml_atomic(path.as_ref(), &self.settings, "settings.toml")
    }
}

fn write_toml_atomic<T: Serialize>(
    path: &Path,
    value: &T,
    fallback_name: &str,
) -> Result<(), CoreError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|source| CoreError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }

    let encoded = toml::to_string_pretty(value)?;
    let seq = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!(
        ".{}.tmp-{}-{seq}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(fallback_name),
        std::process::id()
    );
    let tmp_path = path.with_file_name(tmp_name);
    fs::write(&tmp_path, encoded).map_err(|source| CoreError::Io {
        path: tmp_path.clone(),
        source,
    })?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600));
    }

    fs::rename(&tmp_path, path).map_err(|source| {
        let _ = fs::remove_file(&tmp_path);
        CoreError::Io {
            path: path.to_path_buf(),
            source,
        }
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{S3Config, SftpConfig, SmbConfig, SshConfig};

    fn unique_temp_file(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "rift-test-{name}-{}-{nanos}.toml",
            std::process::id()
        ))
    }

    #[test]
    fn product_rename_does_not_split_profiles_and_settings() {
        let root = unique_temp_file("config-root");
        let old = root.join("rtermx");
        let new = root.join("rift");
        let select = || select_config_dir(old.clone(), new.clone());
        assert_eq!(select(), new);
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("settings.toml"), "").unwrap();
        assert_eq!(select(), old);
        assert!(!new.exists());
        fs::create_dir(&new).unwrap();
        assert_eq!(select(), new);
        fs::create_dir(new.join("reign")).unwrap();
        fs::write(new.join("reign/route.lock"), "").unwrap();
        assert_eq!(select(), old);
        fs::write(new.join("connections.toml"), "").unwrap();
        assert_eq!(select(), new);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn roundtrip_toml_persistence_all_protocols() {
        let path = unique_temp_file("roundtrip");
        let mut store = ProfileStore::new_in_memory();
        store
            .add(ConnectionProfile::new(
                "local-1",
                "Dev Shell",
                ConnectionConfig::LocalTerminal(LocalTerminalConfig::default()),
            ))
            .unwrap();
        store
            .add(ConnectionProfile::new(
                "ssh-1",
                "Prod Bastion",
                ConnectionConfig::Ssh(SshConfig {
                    host: "10.0.1.10".into(),
                    port: 2222,
                    username: "ops".into(),
                    ..SshConfig::default()
                }),
            ))
            .unwrap();
        store
            .add(ConnectionProfile::new(
                "sftp-1",
                "Assets SFTP",
                ConnectionConfig::Sftp(SftpConfig {
                    host: "files.internal".into(),
                    port: 22,
                    username: "deploy".into(),
                    remote_path: "/srv/www".into(),
                    ..SftpConfig::default()
                }),
            ))
            .unwrap();
        store
            .add(ConnectionProfile::new(
                "smb-1",
                "Office NAS",
                ConnectionConfig::Smb(SmbConfig {
                    host: "nas.local".into(),
                    port: 445,
                    share: "shared".into(),
                    ..SmbConfig::default()
                }),
            ))
            .unwrap();
        store
            .add(ConnectionProfile::new(
                "s3-1",
                "Archive Bucket",
                ConnectionConfig::S3(S3Config {
                    endpoint: Some("https://minio.local:9000".into()),
                    region: "us-east-1".into(),
                    bucket: "archives".into(),
                    prefix: "logs/".into(),
                    force_path_style: true,
                    ..S3Config::default()
                }),
            ))
            .unwrap();

        store.save_to_path(&path).unwrap();
        let reloaded = ProfileStore::load_from_path(&path).unwrap();
        assert_eq!(reloaded.profiles(), store.profiles());

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn groups_survive_empty_membership_and_are_shared_across_protocols() {
        let mut store = ProfileStore::with_starter_profiles();
        store.create_group(" 待分配 ").unwrap();
        assert!(store.create_group("待分配").is_err());
        assert!(store.create_group("  ").is_err());
        for uri in [
            "ssh://dev@node.example",
            "s3://releases",
            "smb://nas.example/team",
        ] {
            let mut p = crate::parse_quick_uri(uri).unwrap();
            p.group = Some("研发".into());
            store.add(p).unwrap();
        }
        let path = unique_temp_file("shared-groups");
        store.save_to_path(&path).unwrap();
        let mut store = ProfileStore::load_from_path(&path).unwrap();
        assert_eq!(store.groups().len(), 2);
        assert!(store.groups().contains("待分配"));
        assert!(store.rename_group("研发", "待分配").is_err());
        store.rename_group("研发", "测试").unwrap();
        assert_eq!(store.filter(None, "测试").len(), 3);
        let before: Vec<_> = store
            .profiles()
            .iter()
            .map(|p| (&p.id, &p.config, &p.tags))
            .collect();
        let mut next = store.clone();
        next.remove_group("测试").unwrap();
        assert!(next.profiles().iter().all(|p| p.group.is_none()));
        assert_eq!(
            before,
            next.profiles()
                .iter()
                .map(|p| (&p.id, &p.config, &p.tags))
                .collect::<Vec<_>>()
        );
        // A connections.toml written before the catalog was added only has per-profile names.
        let mut old: toml::Table = toml::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        old.remove("groups");
        fs::write(&path, toml::to_string_pretty(&old).unwrap()).unwrap();
        let legacy = ProfileStore::load_from_path(&path).unwrap();
        assert_eq!(legacy.groups(), &BTreeSet::from(["研发".into()]));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn ssh_routes_follow_stable_ids_reject_cycles_and_never_fall_back() {
        let profile = |id: &str, via: Option<&str>| {
            ConnectionProfile::new(
                id,
                id,
                ConnectionConfig::Ssh(SshConfig {
                    host: format!("{id}.example"),
                    username: "ops".into(),
                    jump_profile_id: via.map(str::to_owned),
                    ..Default::default()
                }),
            )
        };
        let mut store = ProfileStore::with_starter_profiles();
        let destination = profile("target", Some("middle"));
        assert!(store.ssh_gateways(&destination).is_err());
        store.add(destination.clone()).unwrap();
        store.add(profile("middle", Some("entry"))).unwrap();
        store.add(profile("entry", None)).unwrap();
        let mut renamed = profile("entry", None);
        renamed.name = "跳板入口".into();
        store.upsert(renamed).unwrap();
        let path = unique_temp_file("ssh-gateways");
        store.save_to_path(&path).unwrap();
        let mut store = ProfileStore::load_from_path(&path).unwrap();
        let hops = store.ssh_gateways(store.get("target").unwrap()).unwrap();
        assert_eq!(
            hops.iter().map(|h| h.name.as_str()).collect::<Vec<_>>(),
            ["跳板入口", "middle"]
        );
        assert!(store.upsert(profile("entry", Some("target"))).is_err());
        assert!(store.upsert(profile("entry", Some("entry"))).is_err());
        assert!(
            store
                .ssh_gateways(&profile("unknown", Some("local-default")))
                .is_err()
        );
        let mut hybrid = profile("hybrid", None);
        let ConnectionConfig::Ssh(c) = &mut hybrid.config else {
            unreachable!()
        };
        c.jump_host = Some("ops@target.example".into());
        store.add(hybrid).unwrap();
        assert!(
            store
                .ssh_gateways(&profile("target", Some("hybrid")))
                .is_err()
        );
        assert!(store.remove("middle").is_err());
        assert!(store.remove("entry").is_err());
        store.remove("target").unwrap();
        store.remove("middle").unwrap();
        store.remove("entry").unwrap();
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn store_crud_and_filtering() {
        let mut store = ProfileStore::with_starter_profiles();
        assert_eq!(store.len(), 1);

        let ssh = ConnectionProfile {
            id: "ssh-prod".into(),
            name: "Production API".into(),
            group: Some("Cloud".into()),
            tags: vec!["linux".into(), "bastion".into()],
            notes: String::new(),
            config: ConnectionConfig::Ssh(SshConfig {
                host: "api.prod.local".into(),
                port: 22,
                username: "ubuntu".into(),
                ..SshConfig::default()
            }),
        };
        store.add(ssh.clone()).unwrap();
        assert!(matches!(store.add(ssh), Err(CoreError::DuplicateId(_))));

        assert_eq!(store.filter(Some(ProtocolKind::Ssh), "").len(), 1);
        assert_eq!(store.filter(Some(ProtocolKind::S3), "").len(), 0);
        for term in ["本机", "本机终端", "本地终端", "Local Shell"] {
            assert_eq!(store.filter(None, term)[0].id, "local-default");
            assert!(store.filter(Some(ProtocolKind::Ssh), term).is_empty());
        }
        let shell = crate::resolve_default_shell(&LocalTerminalConfig::default());
        let shell_name = Path::new(&shell).file_name().unwrap().to_string_lossy();
        assert!(
            store
                .filter(None, &shell_name)
                .iter()
                .any(|p| p.id == "local-default")
        );
        let mut local = store.get("local-default").unwrap().clone();
        local.name = "本地终端".into();
        store.upsert(local).unwrap();
        assert_eq!(store.filter(None, "本机")[0].display_name(), "本机终端");
        let mut renamed = store.get("local-default").unwrap().clone();
        renamed.name = "自己的终端".into();
        assert_eq!(renamed.display_name(), "自己的终端");
        assert_eq!(store.filter(None, "BASTION").len(), 1);
        assert_eq!(store.filter(None, "cloud").len(), 1);
        assert_eq!(store.filter(None, "api.prod").len(), 1);

        let dup_id = store.next_unique_id(ProtocolKind::Ssh, "Prod");
        assert_eq!(dup_id, "ssh-prod-2");

        let removed = store.remove("ssh-prod").unwrap();
        assert_eq!(removed.id, "ssh-prod");
        assert!(matches!(
            store.remove("ssh-prod"),
            Err(CoreError::ProfileNotFound(_))
        ));
    }

    #[test]
    fn load_rejects_corrupt_and_duplicate_toml() {
        let bad_path = unique_temp_file("corrupt");
        fs::write(&bad_path, "not valid toml === [").unwrap();
        assert!(matches!(
            ProfileStore::load_from_path(&bad_path),
            Err(CoreError::TomlDeserialize(_))
        ));
        let _ = fs::remove_file(&bad_path);

        let dup_path = unique_temp_file("duplicate");
        fs::write(
            &dup_path,
            r#"
version = 1

[[profiles]]
id = "dup-1"
name = "First"
[profiles.config]
protocol = "local_terminal"

[[profiles]]
id = "dup-1"
name = "Second"
[profiles.config]
protocol = "local_terminal"
"#,
        )
        .unwrap();
        assert!(matches!(
            ProfileStore::load_from_path(&dup_path),
            Err(CoreError::DuplicateId(_))
        ));
        let _ = fs::remove_file(&dup_path);
    }

    #[test]
    fn forwards_and_control_access_roundtrip_without_runtime_state() {
        let path = unique_temp_file("ssh-tools");
        let mut settings = SettingsStore::load_or_default(&path).unwrap();
        assert_eq!(
            settings.settings().terminal_control,
            crate::ControlAccess::Disabled
        );
        settings.settings_mut().terminal_control = crate::ControlAccess::ReadOnly;
        let rule = crate::ForwardRule {
            id: 1,
            name: "开发代理".into(),
            profile_id: "dev".into(),
            ssh_endpoint: "ssh://lin@dev:22".into(),
            kind: crate::ForwardKind::Dynamic,
            bind_host: "127.0.0.1".into(),
            bind_port: 1080,
            target_host: String::new(),
            target_port: 0,
        };
        settings.settings_mut().port_forwards.push(rule.clone());
        settings.save().unwrap();
        let read = SettingsStore::load_from_path(&path).unwrap();
        assert_eq!(read.settings(), settings.settings());
        settings.settings_mut().port_forwards.push(rule);
        assert!(settings.save().is_err());
        let raw = fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("socket") && !raw.contains("running") && !raw.contains("password"));
        assert_eq!(
            SettingsStore::load_from_path(&path).unwrap().settings(),
            read.settings()
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn legacy_s3_access_id_is_never_written_to_profile_toml() {
        let path = unique_temp_file("s3-private");
        let mut store = ProfileStore::new_in_memory();
        let mut profile =
            crate::parse_quick_uri("s3://bucket?endpoint=https://storage.invalid").unwrap();
        let ConnectionConfig::S3(cfg) = &mut profile.config else {
            unreachable!()
        };
        cfg.access_key_id = Some("test-only-id".into());
        store.add(profile).unwrap();
        store.save_to_path(&path).unwrap();
        let raw = fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("test-only-id") && !raw.contains("access_key_id"));
        assert_eq!(
            ProfileStore::load_from_path(&path)
                .unwrap()
                .profiles()
                .len(),
            1
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn existing_ssh_identities_keep_their_id_and_protocol() {
        let original = r#"
[[ssh_identities]]
id = "previous-key"
name = "Existing"
username = "ops"
has_password = true
        "#;
        let settings: AppSettings = toml::from_str(original).unwrap();
        settings.validate().unwrap();
        assert_eq!(settings.login_identities[0].protocol, ProtocolKind::Ssh);
        assert_eq!(settings.login_identities[0].id, "previous-key");
        let next = toml::to_string(&settings).unwrap();
        assert_eq!(toml::from_str::<AppSettings>(&next).unwrap(), settings);
    }

    #[test]
    fn settings_store_roundtrip_and_custom_terminal_override() {
        let path = unique_temp_file("settings");
        let mut store = SettingsStore::new_in_memory();
        assert_eq!(store.settings().default_terminal, TerminalTarget::Embedded);

        let mut custom_term = ExternalTerminalProfile::custom(
            "my-ghostty",
            "My Custom Ghostty",
            "/opt/ghostty/bin/ghostty",
        );
        custom_term.working_dir_args = vec!["--working-directory={cwd}".into()];
        custom_term.exec_args = vec!["-e".into()];

        store.upsert_custom_terminal(custom_term.clone()).unwrap();
        store
            .set_default_terminal(TerminalTarget::external("my-ghostty"))
            .unwrap();
        store.save_to_path(&path).unwrap();

        let mut reloaded = SettingsStore::load_from_path(&path).unwrap();
        assert_eq!(
            reloaded.settings().default_terminal,
            TerminalTarget::external("my-ghostty")
        );
        assert_eq!(
            reloaded.settings().find_terminal("my-ghostty"),
            Some(custom_term)
        );
        assert_eq!(
            reloaded.settings().resolve_effective_terminal(None),
            TerminalTarget::external("my-ghostty")
        );
        assert_eq!(
            reloaded
                .settings()
                .resolve_effective_terminal(Some(&TerminalTarget::Embedded)),
            TerminalTarget::Embedded
        );

        // Removing the custom terminal resets default back to Embedded if no preset shares that ID.
        reloaded.remove_custom_terminal("my-ghostty").unwrap();
        assert_eq!(
            reloaded.settings().default_terminal,
            TerminalTarget::Embedded
        );
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn settings_without_a_window_material_keep_their_existing_preferences() {
        let mut settings: AppSettings =
            toml::from_str("version = 1\ndark_mode = false\nembedded_font_size = 15.0\n").unwrap();
        assert_eq!(settings.window_material, WindowMaterial::default());
        assert!(!settings.dark_mode);
        assert!(settings.reign_auto_sync);
        assert!(!settings.reign_authorized);
        settings.reign_auto_sync = false;
        assert!(settings.sidebar_collapsed);
        assert!(settings.auto_check_updates);
        assert_eq!(settings.update_channel, UpdateChannel::Preview);
        settings.update_channel = UpdateChannel::Stable;
        settings.auto_check_updates = false;
        assert!(settings.shortcuts_enabled);
        settings.shortcuts_enabled = false;
        assert!(settings.terminal_animations);
        settings.terminal_animations = false;
        assert_eq!(settings.terminal_cursor_style, TerminalCursorStyle::Block);
        settings.terminal_cursor_style = TerminalCursorStyle::Bar;
        settings.sidebar_collapsed = false;
        assert_eq!(settings.file_columns, [FileColumnWidths::default(); 2]);
        settings.file_columns[1].modified = Some(108);
        settings.file_columns[0].kind = Some(92);
        settings.terminal_file_columns.size = Some(120);
        assert!(!settings.connection_list_view && settings.pinned_profiles.is_empty());
        settings.connection_list_view = true;
        settings.pinned_profiles.insert("ops".into());
        assert!(settings.recent_profiles.is_empty());
        settings.recent_profiles.push("ops".into());
        settings.window_material = WindowMaterial::FrostedWindow;
        let restored: AppSettings = toml::from_str(&toml::to_string(&settings).unwrap()).unwrap();
        assert_eq!(restored, settings);
    }

    #[test]
    fn settings_validation_rejects_duplicate_custom_terminals_and_blank_font() {
        let mut settings = AppSettings {
            embedded_font_family: "   ".into(),
            ..AppSettings::default()
        };
        assert!(settings.validate().is_err());

        settings.embedded_font_family = default_font_family();
        let t1 = ExternalTerminalProfile::custom("dup-term", "One", "/usr/bin/a");
        let t2 = ExternalTerminalProfile::custom("dup-term", "Two", "/usr/bin/b");
        settings.custom_terminals = vec![t1, t2];
        assert!(settings.validate().is_err());
    }
}
