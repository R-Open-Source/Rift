use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use rtermx_core::{FileEntry, FileKind, ProtocolError, ProtocolKind, RemoteFs};

/// Local filesystem backend implementing [`RemoteFs`].
///
/// Used on either side of the file workspace.
#[derive(Debug, Clone)]
pub struct LocalFs {
    root: PathBuf,
}

impl LocalFs {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Creates a `LocalFs` rooted at the user's home directory, falling back to current dir.
    pub fn user_home() -> Self {
        let root = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .filter(|p| p.is_dir())
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("/"));
        Self { root }
    }

    /// Computes the parent directory of `path`, if any.
    pub fn parent_path(path: &str) -> Option<String> {
        let p = Path::new(path);
        p.parent().map(|parent| {
            let text = parent.display().to_string();
            if text.is_empty() {
                "/".to_string()
            } else {
                text
            }
        })
    }

    fn resolve(&self, path: &str) -> PathBuf {
        let trimmed = path;
        if trimmed.is_empty() {
            return self.root.clone();
        }
        let candidate = Path::new(trimmed);
        if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            self.root.join(candidate)
        }
    }
}

impl RemoteFs for LocalFs {
    fn protocol(&self) -> ProtocolKind {
        ProtocolKind::LocalTerminal
    }

    fn root_path(&self) -> String {
        self.root.display().to_string()
    }

    fn list_dir(&self, path: &str) -> Result<Vec<FileEntry>, ProtocolError> {
        let target = self.resolve(path);
        let read_dir = fs::read_dir(&target).map_err(|err| map_io_error(&target, err))?;
        let mut entries = Vec::new();
        for item in read_dir {
            let item = item.map_err(|err| map_io_error(&target, err))?;
            let entry_path = item.path();
            if let Ok(entry) = entry_from_path(&entry_path) {
                entries.push(entry);
            }
        }
        entries.sort_by(|a, b| {
            b.kind
                .is_container()
                .cmp(&a.kind.is_container())
                .then_with(|| {
                    a.name
                        .to_ascii_lowercase()
                        .cmp(&b.name.to_ascii_lowercase())
                })
        });
        Ok(entries)
    }

    fn stat(&self, path: &str) -> Result<FileEntry, ProtocolError> {
        let target = self.resolve(path);
        entry_from_path(&target)
    }

    fn read_bytes(&self, path: &str, max_bytes: usize) -> Result<Vec<u8>, ProtocolError> {
        let target = self.resolve(path);
        let file = fs::File::open(&target).map_err(|err| map_io_error(&target, err))?;
        let mut buf = Vec::new();
        file.take(max_bytes as u64)
            .read_to_end(&mut buf)
            .map_err(|err| map_io_error(&target, err))?;
        Ok(buf)
    }

    fn write_bytes(&self, path: &str, data: &[u8]) -> Result<(), ProtocolError> {
        let target = self.resolve(path);
        fs::write(&target, data).map_err(|err| map_io_error(&target, err))
    }

    fn read_range(&self, path: &str, offset: u64, len: usize) -> Result<Vec<u8>, ProtocolError> {
        let target = self.resolve(path);
        let mut file = fs::File::open(&target).map_err(|e| map_io_error(&target, e))?;
        let mut buf = Vec::new();
        file.seek(SeekFrom::Start(offset))
            .and_then(|_| file.take(len as u64).read_to_end(&mut buf))
            .map_err(|e| map_io_error(&target, e))?;
        Ok(buf)
    }

    fn write_chunk(
        &self,
        path: &str,
        _target: &str,
        offset: u64,
        bytes: &[u8],
        total: u64,
    ) -> Result<(), ProtocolError> {
        let target = self.resolve(path);
        let mut opts = fs::OpenOptions::new();
        opts.write(true).create_new(offset == 0);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
        }
        let mut file = opts.open(&target).map_err(|e| map_io_error(&target, e))?;
        let written = file
            .seek(SeekFrom::End(0))
            .map_err(|e| map_io_error(&target, e))?;
        if written != offset {
            return Err(ProtocolError::Io("临时文件大小发生变化".into()));
        }
        file.write_all(bytes)
            .map_err(|e| map_io_error(&target, e))?;
        if offset + bytes.len() as u64 == total {
            file.sync_all().map_err(|e| map_io_error(&target, e))?;
        }
        Ok(())
    }

    fn mkdir(&self, path: &str) -> Result<(), ProtocolError> {
        let target = self.resolve(path);
        fs::create_dir(&target).map_err(|err| map_io_error(&target, err))
    }

    // Keep the original recursive SDK operation for callers explicitly using it.
    fn remove(&self, path: &str) -> Result<(), ProtocolError> {
        let target = self.resolve(path);
        if fs::symlink_metadata(&target)
            .map_err(|e| map_io_error(&target, e))?
            .is_dir()
        {
            fs::remove_dir_all(&target).map_err(|e| map_io_error(&target, e))
        } else {
            self.remove_item(path)
        }
    }

    fn remove_item(&self, path: &str) -> Result<(), ProtocolError> {
        let target = self.resolve(path);
        let meta = fs::symlink_metadata(&target).map_err(|err| map_io_error(&target, err))?;
        if meta.is_dir() {
            fs::remove_dir(&target).map_err(|err| map_io_error(&target, err))
        } else {
            fs::remove_file(&target).map_err(|err| map_io_error(&target, err))
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn try_move_local(&self, from: &str, to: &str) -> Result<bool, ProtocolError> {
        use rustix::fs::{CWD, RenameFlags, renameat_with};
        use rustix::io::Errno;
        if !Path::new(from).is_absolute() || !Path::new(to).is_absolute() {
            return Ok(false);
        }
        match renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE) {
            Ok(()) => Ok(true),
            Err(Errno::XDEV | Errno::NOSYS | Errno::NOTSUP) => Ok(false),
            Err(Errno::EXIST) => Err(ProtocolError::Other(format!("目标已存在，未覆盖 {to}"))),
            Err(error) => Err(map_io_error(Path::new(to), error.into())),
        }
    }

    fn rename(&self, from: &str, to: &str) -> Result<(), ProtocolError> {
        let src = self.resolve(from);
        let dst = self.resolve(to);
        if fs::symlink_metadata(&src)
            .map_err(|e| map_io_error(&src, e))?
            .is_file()
        {
            // Link + unlink publishes the completed file without replacing a racing writer.
            fs::hard_link(&src, &dst).map_err(|err| map_io_error(&dst, err))?;
            fs::remove_file(&src).map_err(|err| map_io_error(&src, err))
        } else {
            if dst.symlink_metadata().is_ok() {
                return Err(ProtocolError::Io("目标已存在".into()));
            }
            fs::rename(&src, &dst).map_err(|err| map_io_error(&src, err))
        }
    }
}

fn entry_from_path(path: &Path) -> Result<FileEntry, ProtocolError> {
    if path.to_str().is_none() {
        // FileEntry paths are UTF-8. A lossy path could address a different file.
        return Err(ProtocolError::InvalidConfig(
            "路径无法无损表示为 UTF-8".into(),
        ));
    }
    let sym_meta = fs::symlink_metadata(path).map_err(|err| map_io_error(path, err))?;
    let file_type = sym_meta.file_type();
    let (kind, size, modified, readonly) = if file_type.is_symlink() {
        let kind = FileKind::Symlink;
        let meta = &sym_meta;
        (
            kind,
            meta.len(),
            modified_epoch_secs(meta),
            meta.permissions().readonly(),
        )
    } else if file_type.is_dir() {
        (
            FileKind::Directory,
            0,
            modified_epoch_secs(&sym_meta),
            sym_meta.permissions().readonly(),
        )
    } else if file_type.is_file() {
        (
            FileKind::File,
            sym_meta.len(),
            modified_epoch_secs(&sym_meta),
            sym_meta.permissions().readonly(),
        )
    } else {
        return Err(ProtocolError::Other("跳过特殊设备或管道".into()));
    };

    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());

    Ok(FileEntry {
        name,
        path: path.display().to_string(),
        kind,
        size,
        modified_epoch_secs: modified,
        readonly,
        #[cfg(unix)]
        mode: Some(std::os::unix::fs::PermissionsExt::mode(
            &sym_meta.permissions(),
        )),
        #[cfg(not(unix))]
        mode: None,
    })
}

fn modified_epoch_secs(meta: &fs::Metadata) -> Option<u64> {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
}

fn map_io_error(path: &Path, err: std::io::Error) -> ProtocolError {
    match err.kind() {
        std::io::ErrorKind::NotFound => {
            ProtocolError::NotFound(format!("{}: {err}", path.display()))
        }
        std::io::ErrorKind::PermissionDenied => {
            ProtocolError::PermissionDenied(format!("{}: {err}", path.display()))
        }
        _ => ProtocolError::Io(format!("{}: {err}", path.display())),
    }
}
