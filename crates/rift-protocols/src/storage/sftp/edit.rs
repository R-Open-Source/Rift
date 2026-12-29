//! Checked replacement is separate from the normal no-clobber copy path.
//! Only the SFTP protocol is used. Both files live on the same filesystem.
use super::*;
use rift_core::{EditCommit, EditResult};
use sha2::{Digest, Sha256};

pub(super) fn unsupported() -> Error {
    Error::InvalidConfig("服务器不支持原子替换，已保留远端原文件和本地修改".into())
}

fn fingerprint(fs: &dyn RemoteFs, entry: &FileEntry) -> Result<[u8; 32]> {
    if entry.kind != FileKind::File {
        return Err(io("远端路径不再是普通文件，已停止回传"));
    }
    let mut hash = Sha256::new();
    let mut offset = 0;
    while offset < entry.size {
        let len = (entry.size - offset).min(1024 * 1024) as usize;
        let data = fs.read_range(&entry.path, offset, len)?;
        if data.len() != len {
            return Err(io("校验期间文件长度变化，请稍后重试"));
        }
        hash.update(data);
        offset += len as u64;
    }
    if fs.stat(&entry.path)? != *entry {
        return Err(io("校验期间远端文件发生变化，请重试"));
    }
    Ok(hash.finalize().into())
}

/// Never trust a staged pathname from a client to set metadata on a
/// different file. A rename extension is mandatory: deleting the original
/// and renaming in two separate requests can lose it on disconnection.
pub(super) fn checked_replace(
    fs: &dyn RemoteFs,
    change: &EditCommit,
    replace: impl FnOnce(&FileEntry, u32) -> Result<()>,
) -> Result<EditResult> {
    let (Some((dir, leaf)), Some((parent, temp))) = (
        change.target.rsplit_once('/'),
        change.staged.rsplit_once('/'),
    ) else {
        return Err(io("回传路径无效"));
    };
    let nonce = temp
        .strip_prefix(".rift-edit-")
        .and_then(|s| s.strip_suffix(".part"));
    if dir != parent
        || !change.target.starts_with('/')
        || change.target == change.staged
        || matches!(leaf, "" | "." | "..")
        || change.target.contains('\0')
        || dir.split('/').any(|p| p == "..")
        || !nonce.is_some_and(|s| s.len() == 32 && s.bytes().all(|c| c.is_ascii_hexdigit()))
    {
        return Err(io("回传路径无效"));
    }
    let staged = fs.stat(&change.staged)?;
    if staged.size != change.saved_size || fingerprint(fs, &staged)? != change.saved_sha256 {
        return Err(io("远端临时文件校验失败，原文件未变更"));
    }
    let original = fs.stat(&change.target)?;
    let current = fingerprint(fs, &original)?;
    if current == change.saved_sha256 {
        return Ok(EditResult::AlreadyCurrent);
    }
    if current != change.base_sha256 {
        return Ok(EditResult::Conflict(current));
    }
    let mode = original
        .mode
        .ok_or_else(|| io("服务器未提供原文件权限，无法安全回传"))?;
    if original.readonly || mode & 0o7000 != 0 {
        return Err(Error::PermissionDenied("远端文件只读或带有特殊权限".into()));
    }
    replace(&original, mode & 0o777)?;
    Ok(EditResult::Published)
}

pub(super) fn same_owner(
    source: (Option<u32>, Option<u32>),
    stage: (Option<u32>, Option<u32>),
) -> Result<()> {
    if source != stage {
        return Err(Error::PermissionDenied(
            "无法保留远端文件的所有者或用户组".into(),
        ));
    }
    Ok(())
}
