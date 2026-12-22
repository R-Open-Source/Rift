//! A single existing SFTP file opened with the user's desktop editor.
//!
//! Observe the path, not an open inode: editors often save via rename.
//! Only an explicit edit can replace a remote file. No editor sidecars,
//! local deletions, other files or symlinks participate in a save.
use std::{
    fs::{self, File, Metadata},
    io::Read,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::SystemTime,
};

use rtermx_core::{
    EditCommit, EditResult, FileEntry, FileKind, ProtocolError, ProtocolKind, RemoteFs,
};
use rtermx_protocols::{LocalFs, transfer};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use uuid::Uuid;

type Result<T> = std::result::Result<T, ProtocolError>;
const BLOCK: usize = 1024 * 1024;

fn io(err: impl std::fmt::Display) -> ProtocolError {
    ProtocolError::Io(format!("本地编辑文件操作失败，{err}"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    length: u64,
    modified: SystemTime,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
    #[cfg(windows)]
    created: SystemTime,
}

impl Stamp {
    fn new(meta: Metadata) -> Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        if !meta.file_type().is_file() {
            return Err(io("本地副本已不是普通文件"));
        }
        #[cfg(unix)]
        if meta.nlink() != 1 {
            return Err(io("本地副本存在其他硬链接"));
        }
        Ok(Self {
            length: meta.len(),
            modified: meta.modified().map_err(io)?,
            #[cfg(unix)]
            identity: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
            #[cfg(windows)]
            created: meta.created().map_err(io)?,
        })
    }

    fn at(path: &Path) -> Result<Self> {
        Self::new(fs::symlink_metadata(path).map_err(io)?)
    }
}

fn read_local(
    path: &Path,
    stamp: Stamp,
    mut block: impl FnMut(u64, &[u8]) -> Result<()>,
) -> Result<[u8; 32]> {
    #[cfg(unix)]
    let mut file = {
        use rustix::fs::{Mode, OFlags, open};
        File::from(
            open(
                path,
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(io)?,
        )
    };
    #[cfg(not(unix))]
    let mut file = File::open(path).map_err(io)?;
    if Stamp::new(file.metadata().map_err(io)?)? != stamp {
        return Err(io("文件正在更新"));
    }
    let mut buf = vec![0; stamp.length.min(BLOCK as u64) as usize];
    let mut offset = 0;
    let mut hash = Sha256::new();
    loop {
        let n = (stamp.length - offset).min(BLOCK as u64) as usize;
        let buf = &mut buf[..n];
        file.read_exact(buf).map_err(io)?;
        hash.update(&*buf);
        block(offset, buf)?;
        offset += n as u64;
        if offset == stamp.length {
            break;
        }
    }
    if Stamp::at(path)? != stamp {
        return Err(io("读取期间本地文件发生变化"));
    }
    Ok(hash.finalize().into())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Change {
    Clean,
    Settling,
    Ready,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Save {
    Unchanged,
    Synced,
    ChangedAgain,
    Conflict([u8; 32]),
}

pub struct WorkingFile {
    directory: TempDir,
    local: PathBuf,
    remote: String,
    base: [u8; 32],
    saved: Stamp,
    pending: Option<Stamp>,
}

impl WorkingFile {
    pub fn download(fs: &dyn RemoteFs, item: &FileEntry, cancel: &AtomicBool) -> Result<Self> {
        if fs.protocol() != ProtocolKind::Sftp
            || item.kind != FileKind::File
            || !item.path.starts_with('/')
            || item.path.rsplit('/').next() != Some(item.name.as_str())
            || item.path.split('/').any(|p| p == "..")
            || item.name.chars().any(char::is_control)
        {
            return Err(io("只能编辑路径明确的 SSH 普通文件"));
        }
        let mut builder = tempfile::Builder::new();
        builder.prefix("rtermx-edit-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let directory = builder.tempdir().map_err(io)?;
        let destination = LocalFs::new(directory.path());
        transfer::copy(
            fs,
            item,
            &destination,
            &destination.root_path(),
            cancel,
            |_| {},
        )?;
        let local = directory.path().join(&item.name);
        let saved = Stamp::at(&local)?;
        let base = read_local(&local, saved, |_, _| Ok(()))?;
        Ok(Self {
            directory,
            local,
            remote: item.path.clone(),
            base,
            saved,
            pending: None,
        })
    }

    pub fn local_path(&self) -> &Path {
        &self.local
    }
    pub fn remote_path(&self) -> &str {
        &self.remote
    }

    /// Unchanged files require just one local metadata lookup. Require two
    /// matching observations before reading a new file or a truncated one.
    pub fn observe(&mut self) -> Result<Change> {
        let stamp = Stamp::at(&self.local)?;
        if stamp == self.saved {
            self.pending = None;
            return Ok(Change::Clean);
        }
        if self.pending.replace(stamp) != Some(stamp) {
            return Ok(Change::Settling);
        }
        Ok(Change::Ready)
    }

    /// The optional revision is the *specific* conflict the user elected
    /// to replace. A subsequent remote edit must still stop publication.
    pub fn save(
        &mut self,
        fs: &dyn RemoteFs,
        replace: Option<[u8; 32]>,
        cancel: &AtomicBool,
    ) -> Result<Save> {
        if fs.protocol() != ProtocolKind::Sftp {
            return Err(io("请重新连接原 SSH 主机"));
        }
        check_cancel(cancel)?;
        let current = Stamp::at(&self.local)?;
        if self.pending != Some(current) {
            self.pending = Some(current);
            return Ok(Save::ChangedAgain);
        }
        let digest = read_local(&self.local, current, |_, _| check_cancel(cancel))?;
        if digest == self.base && replace.is_none() {
            self.saved = current;
            self.pending = None;
            return Ok(Save::Unchanged);
        }
        let (dir, _) = self
            .remote
            .rsplit_once('/')
            .expect("validated absolute path");
        let change = EditCommit {
            staged: format!("{dir}/.rtermx-edit-{}.part", Uuid::new_v4().simple()),
            target: self.remote.clone(),
            base_sha256: replace.unwrap_or(self.base),
            saved_sha256: digest,
            saved_size: current.length,
        };
        let mut started = false;
        let result = (|| {
            let uploaded = read_local(&self.local, current, |offset, data| {
                check_cancel(cancel)?;
                fs.write_chunk(&change.staged, &change.target, offset, data, current.length)?;
                started = true;
                Ok(())
            })?;
            check_cancel(cancel)?;
            if uploaded != digest {
                return Err(io("上传期间本地文件发生变化"));
            }
            fs.commit_edit(&change)
        })();

        if started && !matches!(result, Ok(EditResult::Published)) {
            fs.abort_write(&change.staged).map_err(|e| {
                let reason = match &result {
                    Err(error) => format!("{error}。"),
                    Ok(EditResult::Conflict(_)) => "远端文件已更改，未覆盖。".into(),
                    _ => String::new(),
                };
                ProtocolError::Io(format!(
                    "{reason}未能清理远端临时文件 {}，{e}",
                    change.staged
                ))
            })?;
        }
        match result {
            Ok(EditResult::Published | EditResult::AlreadyCurrent) => {
                self.base = digest;
                self.saved = current;
                self.pending = None;
                if Stamp::at(&self.local).ok() == Some(current) {
                    Ok(Save::Synced)
                } else {
                    Ok(Save::ChangedAgain)
                }
            }
            Ok(EditResult::Conflict(other)) => Ok(Save::Conflict(other)),
            Err(_) if Stamp::at(&self.local).ok() != Some(current) => Ok(Save::ChangedAgain),
            Err(error) => Err(error),
        }
    }

    /// Detach without erasing a copy that is still open in another app.
    pub fn keep(&mut self) {
        self.directory.disable_cleanup(true);
    }
}

impl Drop for WorkingFile {
    fn drop(&mut self) {
        // Covers a last-second save before the next poll, app close during
        // upload, local conflicts and inaccessible files. Never recurse into
        // extra files created by an external editor in this directory.
        if Stamp::at(&self.local).ok() != Some(self.saved)
            || fs::read_dir(self.directory.path()).map_or(true, |dir| dir.count() != 1)
        {
            self.keep();
        }
    }
}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Acquire) {
        Err(ProtocolError::Other("已暂停自动回传".into()))
    } else {
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests;
