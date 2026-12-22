//! Interactive local removal only. Transfer cleanup and remote deletion use
//! RemoteFs::remove_item. Failure to recycle must never fall back to unlink.
use rtermx_core::{FileEntry, FileKind, ProtocolError};
use std::path::Path;

pub const TRASH_LABEL: &str = if cfg!(target_os = "macos") {
    "移到废纸篓"
} else {
    "移到回收站"
};

pub fn move_to_trash(item: &FileEntry) -> Result<(), ProtocolError> {
    let path = Path::new(&item.path);
    if !path.is_absolute()
        || path.file_name().and_then(|name| name.to_str()) != Some(&item.name)
        || !matches!(
            item.kind,
            FileKind::File | FileKind::Directory | FileKind::Symlink
        )
    {
        return Err(ProtocolError::InvalidConfig(
            "请选择本地文件或文件夹".into(),
        ));
    }
    if item.kind == FileKind::Directory
        && path
            .read_dir()
            .map_err(|err| ProtocolError::Io(err.to_string()))?
            .next()
            .is_some()
    {
        return Err(ProtocolError::Other("只允许移除文件或空目录".into()));
    }
    recycle(path, item.kind == FileKind::Directory)
}

#[cfg(target_os = "macos")]
fn recycle(path: &Path, directory: bool) -> Result<(), ProtocolError> {
    use objc2_foundation::{NSFileManager, NSURL};
    objc2::rc::autoreleasepool(|_| {
        let url = NSURL::from_path(path, directory, None)
            .ok_or_else(|| ProtocolError::InvalidConfig("本地路径无效".into()))?;
        NSFileManager::defaultManager()
            .trashItemAtURL_resultingItemURL_error(&url, None)
            .map_err(|e| ProtocolError::Io(format!("无法移到废纸篓，{}", e.localizedDescription())))
    })
}

#[cfg(any(target_os = "windows", target_os = "linux"))]
fn recycle(path: &Path, _: bool) -> Result<(), ProtocolError> {
    trash::delete(path).map_err(|err| ProtocolError::Io(format!("无法移到回收站，{err}")))
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
fn recycle(_: &Path, _: bool) -> Result<(), ProtocolError> {
    Err(ProtocolError::Other(
        "当前平台不支持回收站，已取消操作".into(),
    ))
}
