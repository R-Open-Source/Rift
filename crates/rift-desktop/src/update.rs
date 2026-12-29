//! Native self-update. Only release metadata from this repository and, for
//! local macOS builds, the matching build directory can name an update.
mod archive;
mod github;
mod install;
#[cfg(target_os = "macos")]
mod macos;

use semver::Version;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub use install::{InstalledUpdate, Launch, Updater, confirm_launch};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const MAX_BYTES: u64 = 256 * 1024 * 1024;
type Result<T> = std::result::Result<T, String>;

pub const EDITION: &str = if cfg!(feature = "online") {
    "online"
} else {
    "offline"
};

fn asset_name() -> String {
    // Keep the pre-edition name for the optional online product, so older
    // installations still find an update. Offline never offers that archive.
    let product = if cfg!(feature = "online") {
        "rift"
    } else {
        "rift-offline"
    };
    format!(
        "{product}-{}-{}.zip",
        std::env::consts::OS,
        std::env::consts::ARCH
    )
}

fn version(s: &str) -> Result<Version> {
    Version::parse(s).map_err(|_| "无法识别版本号".into())
}

#[derive(Debug)]
pub enum Check {
    NoRelease,
    Current,
    Available(Update),
}

#[derive(Debug, Clone, Copy)]
enum Source {
    Github {
        id: Option<u64>,
        prerelease: bool,
    },
    #[cfg(target_os = "macos")]
    Local {
        build: u64,
    },
}

/// Created only after checking the release and its platform-specific asset.
#[derive(Debug, Clone)]
pub struct Update {
    version: Version,
    size: u64,
    sha256: String,
    source: Source,
}

impl Update {
    fn new(version: Version, size: u64, sha256: &str, source: Source) -> Result<Self> {
        if !(1..=MAX_BYTES).contains(&size) {
            return Err("更新包大小异常".into());
        }
        if sha256.len() != 64 || !sha256.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err("更新包缺少有效的 SHA-256 校验值".into());
        }
        Ok(Self {
            version,
            size,
            sha256: sha256.to_ascii_lowercase(),
            source,
        })
    }

    pub fn version(&self) -> String {
        self.version.to_string()
    }
    pub fn size(&self) -> u64 {
        self.size
    }
    pub fn local_build(&self) -> Option<u64> {
        match self.source {
            Source::Github { .. } => None,
            #[cfg(target_os = "macos")]
            Source::Local { build } => Some(build),
        }
    }

    pub fn is_prerelease(&self) -> bool {
        matches!(
            self.source,
            Source::Github {
                prerelease: true,
                ..
            }
        )
    }

    pub fn is_local(&self) -> bool {
        self.local_build().is_some()
    }
}

#[derive(Default)]
pub struct Progress {
    received: AtomicU64,
    cancelled: AtomicBool,
}

impl Progress {
    pub fn received(&self) -> u64 {
        self.received.load(Ordering::Relaxed)
    }
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }
    pub fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
    fn check(&self) -> Result<()> {
        if self.cancelled() {
            Err("已取消更新".into())
        } else {
            Ok(())
        }
    }
}
