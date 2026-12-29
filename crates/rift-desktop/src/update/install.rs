use super::{Check, Progress, Result, Source, Update, archive, github};
use same_file::Handle;
use std::{
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};
#[cfg(not(target_os = "macos"))]
use std::{
    process::{Command, Stdio},
    sync::mpsc,
    time::Duration,
};
use tempfile::TempDir;

#[cfg(target_os = "macos")]
const TARGET: &str = "Rift.app";
#[cfg(windows)]
const TARGET: &str = "rift.exe";
#[cfg(not(any(target_os = "macos", windows)))]
const TARGET: &str = "rift";

fn executable(target: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    return target.join("Contents/MacOS/rift");
    #[cfg(not(target_os = "macos"))]
    target.to_owned()
}

pub(super) struct Location {
    pub(super) target: PathBuf,
    running: Handle,
    #[cfg(target_os = "macos")]
    pub(super) build: std::sync::OnceLock<Option<u64>>,
}

fn unchanged(target: &Path, expected: &Handle) -> Result<()> {
    if !target.is_symlink() && Handle::from_path(executable(target)).as_ref().ok() == Some(expected)
    {
        Ok(())
    } else {
        Err("安装位置已变动，请重新打开应用".into())
    }
}

impl Location {
    fn from_exe(path: PathBuf) -> Option<Self> {
        let path = path.canonicalize().ok()?;
        #[cfg(target_os = "macos")]
        let target = path.ancestors().nth(3)?.to_owned();
        #[cfg(not(target_os = "macos"))]
        let target = path.clone();
        if target.file_name()? != TARGET || executable(&target) != path {
            return None;
        }
        Some(Self {
            target,
            running: Handle::from_path(path).ok()?,
            #[cfg(target_os = "macos")]
            build: Default::default(),
        })
    }

    pub(super) fn parent(&self) -> &Path {
        self.target.parent().expect("absolute installation path")
    }

    fn lock(&self, expected: &Handle) -> Result<File> {
        let path = self.parent().join(".rift-update.lock");
        if path.is_symlink() {
            return Err("更新锁路径异常".into());
        }
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
            .map_err(|_| "安装目录不可写，请将应用移至可写目录")?;
        lock.try_lock()
            .map_err(|_| "另一个窗口正在更新，请稍后重试")?;
        unchanged(&self.target, expected)?;
        Ok(lock)
    }
}

/// Captures the identity of this executable once, before another instance
/// could replace it. Checking for releases is also available in cargo run.
#[derive(Clone)]
pub struct Updater(Option<Arc<Location>>);

impl Updater {
    pub fn current() -> Self {
        Self(
            std::env::current_exe()
                .ok()
                .and_then(Location::from_exe)
                .map(Arc::new),
        )
    }

    /// The build of this running executable, independent of a staged update.
    /// The first call reads the bundle metadata, so use a background worker.
    pub fn running_local_build(&self) -> Option<u64> {
        #[cfg(target_os = "macos")]
        if let Some(location) = &self.0 {
            return location.local_build();
        }
        None
    }

    pub fn check_local(&self) -> Result<Option<Update>> {
        #[cfg(target_os = "macos")]
        if let Some(location) = &self.0 {
            return location.local_update();
        }
        Ok(None)
    }

    /// Manual, background and CLI checks use the same stored channel.
    /// Local staging is independent and must never mask a GitHub result.
    pub fn check_channel(&self, channel: rift_core::UpdateChannel) -> Result<Check> {
        match channel {
            rift_core::UpdateChannel::Stable => self.check_stable(),
            rift_core::UpdateChannel::Preview => self.check(),
        }
    }

    /// Highest compatible public release, including previews.
    pub fn check(&self) -> Result<Check> {
        github::published()
    }

    pub fn check_stable(&self) -> Result<Check> {
        github::latest()
    }

    /// Verify in a sibling directory on the same filesystem. No writes to
    /// the running executable or any file inside a running signed bundle.
    pub fn install(&self, update: &Update, progress: &Progress) -> Result<InstalledUpdate> {
        let location = self.0.as_ref().ok_or("请从打包后的 Rift 应用中更新")?;
        progress.check()?;
        let _lock = location.lock(&location.running)?;
        let stage = tempfile::Builder::new()
            .prefix(STAGE_PREFIX)
            .rand_bytes(16)
            .tempdir_in(location.parent())
            .map_err(|_| "无法创建临时更新目录，请检查权限和空间")?;
        let input: Box<dyn Read> = match update.source {
            Source::Github { id, .. } => {
                Box::new(github::download(id, &update.version, update.size())?)
            }
            #[cfg(target_os = "macos")]
            Source::Local { build } => Box::new(
                File::open(location.local_archive(build)?).map_err(|_| "无法读取本地更新包")?,
            ),
        };
        archive::prepare(input, update, progress, stage.path())?;
        let staged = stage.path().join(TARGET);
        #[cfg(target_os = "macos")]
        super::macos::verify(location, &staged, update)?;
        #[cfg(not(target_os = "macos"))]
        verify_binary(&staged)?;
        let new = Handle::from_path(executable(&staged)).map_err(|_| "更新包缺少可执行文件")?;
        progress.check()?;
        unchanged(&location.target, &location.running)?;
        exchange(&location.target, &staged)?;
        Ok(InstalledUpdate {
            location: location.clone(),
            stage,
            new,
        })
    }
}

#[cfg(not(target_os = "macos"))]
fn verify_binary(staged: &Path) -> Result<()> {
    let mut header = [0; 20];
    let invalid = "更新包的可执行文件格式不正确";
    File::open(staged)
        .and_then(|mut f| f.read_exact(&mut header))
        .map_err(|_| invalid)?;
    #[cfg(windows)]
    let valid = header.starts_with(b"MZ");
    #[cfg(not(windows))]
    let valid = header.starts_with(b"\x7fELF");
    if valid { Ok(()) } else { Err(invalid.into()) }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn exchange(target: &Path, staged: &Path) -> Result<()> {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, target, CWD, staged, RenameFlags::EXCHANGE)
        .map_err(|_| "无法原位替换应用，请检查目录权限和文件系统".into())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn exchange(target: &Path, staged: &Path) -> Result<()> {
    use std::fs;
    // Windows allows renaming a running image, but not overwriting it.
    // Keep the recovery path outside the disposable staging directory.
    let old = target.with_file_name(format!(".rift-{}.old", uuid::Uuid::new_v4()));
    fs::rename(target, &old).map_err(|_| "无法移动当前程序，请检查权限和文件占用")?;
    if fs::rename(staged, target).is_err() {
        fs::rename(&old, target)
            .map_err(|_| format!("无法恢复程序，原文件保存在 {}", old.display()))?;
        return Err("替换失败，已恢复原版本".into());
    }
    fs::rename(&old, staged).map_err(|_| format!("程序已替换，原文件保存在 {}", old.display()))
}

/// The old program stays available for rollback for the lifetime of the
/// current application. Running PTYs and SSH connections remain untouched.
pub struct InstalledUpdate {
    location: Arc<Location>,
    stage: TempDir,
    new: Handle,
}

pub(super) const STAGE_PREFIX: &str = ".rift-update-";
pub(super) const RESTART_FLAG: &str = "--rift-updated";
const READY: &[u8] = b"rift-ready\n";

/// Called by the new process only after GPUI created its main window.
pub fn confirm_launch() {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == RESTART_FLAG)
    {
        #[cfg(target_os = "macos")]
        if let Some(dir) = std::env::args().nth(2) {
            if dir
                .strip_prefix(STAGE_PREFIX)
                .is_some_and(|s| s.len() == 16 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
                && let Some(location) = Updater::current().0
            {
                let stage = location.parent().join(dir);
                if !stage.is_symlink() && stage.join(TARGET).is_dir() {
                    let _ = File::create_new(stage.join("ready"));
                }
            }
            return;
        }
        let _ = std::io::stdout().lock().write_all(READY);
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Launch {
    Ready,
    Restored,
}

impl InstalledUpdate {
    pub fn rollback(&self) -> Result<()> {
        let _lock = self.location.lock(&self.new)?;
        self.restore_locked()
    }

    fn restore_locked(&self) -> Result<()> {
        unchanged(&self.location.target, &self.new)?;
        let previous = self.stage.path().join(TARGET);
        unchanged(&previous, &self.location.running)?;
        exchange(&self.location.target, &previous)
    }

    /// Do not quit the original application until the replacement has
    /// successfully opened its own window. Never replay profile arguments.
    pub fn relaunch(&self) -> Result<Launch> {
        let _lock = self.location.lock(&self.new)?;
        #[cfg(target_os = "macos")]
        let ready = super::macos::launch(&self.location.target, self.stage.path())?;
        #[cfg(not(target_os = "macos"))]
        let ready = self.launch_portable()?;
        if ready {
            Ok(Launch::Ready)
        } else {
            self.restore_locked()?;
            Ok(Launch::Restored)
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn launch_portable(&self) -> Result<bool> {
        let Ok(mut child) = Command::new(executable(&self.location.target))
            .arg(RESTART_FLAG)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            return Ok(false);
        };
        let mut pipe = child.stdout.take().ok_or("无法确认新版启动状态")?;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut data = [0; READY.len()];
            let _ = tx.send(pipe.read_exact(&mut data).is_ok() && data == READY);
        });
        if rx.recv_timeout(Duration::from_secs(20)) == Ok(true) {
            return Ok(true);
        }
        if child.try_wait().ok().flatten().is_some() {
            return Ok(false);
        }
        Err("未收到新版启动确认，当前窗口已保留".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn can_exchange_back_without_overwriting_external_changes() {
        let root = tempfile::tempdir().unwrap();
        let a = root.path().join(TARGET);
        let b = root.path().join("new");
        for (path, bytes) in [(&a, "old"), (&b, "new")] {
            let file = executable(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, bytes).unwrap();
        }
        let current = Location::from_exe(executable(&a)).unwrap();
        let lock = current.lock(&current.running).unwrap();
        assert!(current.lock(&current.running).is_err());
        drop(lock);
        exchange(&a, &b).unwrap();
        assert!(unchanged(&current.target, &current.running).is_err());
        assert_eq!(fs::read(executable(&a)).unwrap(), b"new");
        exchange(&a, &b).unwrap();
        unchanged(&a, &current.running).unwrap();
        assert_eq!(fs::read(executable(&a)).unwrap(), b"old");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn live_signed_app_update_and_rollback() {
        use std::{os::unix::fs::PermissionsExt, process::Command};
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let exe = executable(&dir.join(TARGET));
        let package = |source: &str, stage: bool| {
            fs::copy(source, dir.join("rift")).unwrap();
            let mut command = Command::new("python3");
            command.current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
                .args(["-B", "-c", "import sys; from tools.bundle import package_mac, Path; package_mac(Path(sys.argv[1]),edition=sys.argv[2],stage_update=len(sys.argv)>3)"])
                .arg(&dir).arg(crate::update::EDITION);
            if stage {
                command.arg("stage");
            }
            let result = command.output().unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
        };
        package("/bin/sleep", false);
        let location = Arc::new(Location::from_exe(exe.clone()).unwrap());
        let client = Updater(Some(location.clone()));
        let original = client.running_local_build().expect("local build");
        assert!(client.check_local().unwrap().is_none());
        package("/usr/bin/true", true);
        let update = client.check_local().unwrap().unwrap();
        assert!(update.is_local());
        assert!(update.local_build().unwrap() > original);
        let mut tampered = update.clone();
        tampered.sha256 = "00".repeat(32);
        assert!(client.install(&tampered, &Progress::default()).is_err());
        unchanged(&location.target, &location.running).unwrap();

        let mut active = Command::new(&exe).arg("10").spawn().unwrap();
        let applied = client.install(&update, &Progress::default()).unwrap();
        assert!(
            active.try_wait().unwrap().is_none(),
            "old process must stay alive"
        );
        active.kill().unwrap();
        active.wait().unwrap();
        assert!(
            client.install(&update, &Progress::default()).is_err(),
            "stale instance"
        );
        let fresh = Updater(Some(Arc::new(Location::from_exe(exe.clone()).unwrap())));
        assert_eq!(client.running_local_build(), Some(original));
        assert_eq!(fresh.running_local_build(), update.local_build());
        assert!(fresh.check_local().unwrap().is_none());
        assert!(
            Command::new("/usr/bin/codesign")
                .args(["--verify", "--deep", "--strict"])
                .arg(&location.target)
                .status()
                .unwrap()
                .success()
        );
        applied.rollback().unwrap();
        assert!(
            applied.rollback().is_err(),
            "rollback must not toggle unexpectedly"
        );
        unchanged(&location.target, &location.running).unwrap();

        let again = client.install(&update, &Progress::default()).unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(again.relaunch().unwrap(), Launch::Restored);
        unchanged(&location.target, &location.running).unwrap();
    }
}
