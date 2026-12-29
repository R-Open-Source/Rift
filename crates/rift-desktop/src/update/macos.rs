use super::{Result, Source, Update, VERSION, asset_name, install::Location, version};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
    process::Command,
};

const BUNDLE_ID: &str = "io.ayasukaran.rtermx.local";

#[derive(Deserialize)]
struct Info {
    #[serde(rename = "CFBundleIdentifier")]
    id: String,
    #[serde(rename = "CFBundleExecutable")]
    executable: String,
    #[serde(rename = "CFBundleShortVersionString")]
    version: String,
    #[serde(rename = "RiftEdition")]
    edition: String,
    #[serde(rename = "RiftBuildRoot")]
    local_root: Option<String>,
    #[serde(rename = "RiftBuild")]
    build: Option<u64>,
}

fn read_info(bundle: &Path) -> Result<Info> {
    let output = Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-"])
        .arg(bundle.join("Contents/Info.plist"))
        .output()
        .map_err(|_| "无法读取应用信息")?;
    let info: Info = serde_json::from_slice(&output.stdout).map_err(|_| "应用信息无效")?;
    if !output.status.success() || info.id != BUNDLE_ID || info.executable != "rift" {
        return Err("更新包与当前应用不匹配".into());
    }
    if info.edition != super::EDITION {
        return Err("更新包的 Online / Offline 版本与当前应用不符".into());
    }
    Ok(info)
}

fn root_id(directory: &Path) -> String {
    format!(
        "{:x}",
        Sha256::digest(directory.as_os_str().as_encoded_bytes())
    )
}

#[derive(Deserialize)]
struct LocalBuild {
    version: String,
    build: u64,
    asset: String,
    size: u64,
    sha256: String,
}

impl Location {
    // Only the exact local build directory marked at packaging time may host
    // a local update. Distributed packages never opt in to this channel.
    pub(super) fn local_build(&self) -> Option<u64> {
        *self.build.get_or_init(|| {
            let info = read_info(&self.target).ok()?;
            if info.version == VERSION && info.local_root? == root_id(self.parent()) {
                info.build
            } else {
                None
            }
        })
    }

    pub(super) fn local_update(&self) -> Result<Option<Update>> {
        let Some(current) = self.local_build() else {
            return Ok(None);
        };
        let dir = self.parent().join(".rift-updates");
        let path = dir.join(if cfg!(feature = "online") {
            "latest.json"
        } else {
            "latest-offline.json"
        });
        if dir.is_symlink() || path.is_symlink() {
            return Err("本地更新目录不能是符号链接".into());
        }
        let file = match File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err("无法读取本地更新信息".into()),
        };
        if !file
            .metadata()
            .is_ok_and(|m| m.is_file() && m.len() <= 4096)
        {
            return Err("本地更新信息异常".into());
        }
        let manifest: LocalBuild =
            serde_json::from_reader(file.take(4097)).map_err(|_| "本地更新信息不完整")?;
        let candidate = version(&manifest.version)?;
        if manifest.build <= current || candidate.cmp_precedence(&version(VERSION)?).is_lt() {
            return Ok(None);
        }
        if manifest.asset != asset_name() {
            return Err("本地更新包与本机架构不匹配".into());
        }
        Update::new(
            candidate,
            manifest.size,
            &manifest.sha256,
            Source::Local {
                build: manifest.build,
            },
        )
        .map(Some)
    }

    pub(super) fn local_archive(&self, build: u64) -> Result<PathBuf> {
        if !self.local_build().is_some_and(|current| build > current) {
            return Err("已跳过过期的本地更新".into());
        }
        let dir = self.parent().join(".rift-updates");
        let path = dir.join(asset_name());
        if dir.is_symlink() || path.is_symlink() || !path.is_file() {
            return Err("找不到本地更新包，请重新检查更新".into());
        }
        Ok(path)
    }
}

fn signing_team(bundle: &Path) -> Result<String> {
    let output = Command::new("/usr/bin/codesign")
        .args(["-dv", "--verbose=4"])
        .arg(bundle)
        .output()
        .map_err(|_| "无法读取应用签名")?;
    if !output.status.success() {
        return Err("应用缺少有效签名".into());
    }
    String::from_utf8_lossy(&output.stderr)
        .lines()
        .find_map(|s| s.strip_prefix("TeamIdentifier="))
        .map(str::to_owned)
        .ok_or_else(|| "无法确认应用的签名团队".into())
}

pub(super) fn verify(current: &Location, staged: &Path, update: &Update) -> Result<()> {
    let info = read_info(staged)?;
    if info.version != update.version()
        || match update.source {
            Source::Local { build } => {
                info.build != Some(build)
                    || info.local_root.as_deref() != Some(&root_id(current.parent()))
            }
            Source::Github { .. } => info.local_root.is_some(),
        }
    {
        return Err("更新包的版本或来源不匹配".into());
    }
    if !Command::new("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(staged)
        .output()
        .is_ok_and(|out| out.status.success())
    {
        return Err("更新包未通过 macOS 签名校验".into());
    }
    let previous = signing_team(&current.target)?;
    if previous != "not set" && previous != signing_team(staged)? {
        return Err("更新包的签名团队与当前版本不一致".into());
    }
    Ok(())
}

/// Ask Launch Services for exactly the installed bundle, even with multiple
/// development copies sharing the same identifier. A successful launch alone
/// isn't sufficient to retire the original window.
pub(super) fn launch(bundle: &Path, stage: &Path) -> Result<bool> {
    use block2::RcBlock;
    use objc2_app_kit::{NSRunningApplication, NSWorkspace, NSWorkspaceOpenConfiguration};
    use objc2_foundation::{NSArray, NSDictionary, NSError, NSString, NSURL};
    use std::{
        os::unix::fs::PermissionsExt,
        sync::mpsc,
        time::{Duration, Instant},
    };

    if !bundle
        .join("Contents/MacOS/rift")
        .metadata()
        .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
    {
        return Ok(false);
    }
    let name = stage
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or("无法确认更新目录")?;
    let (tx, rx) = mpsc::channel();
    objc2::rc::autoreleasepool(|_| -> Result<()> {
        let url = NSURL::from_path(bundle, true, None).ok_or("应用路径无效")?;
        let options = NSWorkspaceOpenConfiguration::configuration();
        options.setCreatesNewApplicationInstance(true);
        options.setAllowsRunningApplicationSubstitution(false);
        options.setActivates(true);
        options.setArguments(&NSArray::from_retained_slice(&[
            NSString::from_str(super::install::RESTART_FLAG),
            NSString::from_str(name),
        ]));
        // Keep a sandboxed instance in its own home, without copying the
        // parent process's environment (which could contain credentials).
        if let Ok(home) = std::env::var("CFFIXED_USER_HOME")
            && std::env::var("HOME").as_ref() == Ok(&home)
        {
            let value = NSString::from_str(&home);
            options.setEnvironment(&NSDictionary::from_slices(
                &[
                    &*NSString::from_str("HOME"),
                    &*NSString::from_str("CFFIXED_USER_HOME"),
                ],
                &[&*value, &*value],
            ));
        }
        let handler = RcBlock::new(move |app: *mut NSRunningApplication, error: *mut NSError| {
            let _ = tx.send(!app.is_null() && error.is_null());
        });
        NSWorkspace::sharedWorkspace().openApplicationAtURL_configuration_completionHandler(
            &url,
            &options,
            Some(&handler),
        );
        Ok(())
    })?;
    let ready = stage.join("ready");
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(20) {
        if ready.is_file() && !ready.is_symlink() {
            return Ok(true);
        }
        if let Ok(false) = rx.try_recv() {
            return Ok(false);
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    Err("未收到新版启动确认，当前窗口已保留".into())
}
