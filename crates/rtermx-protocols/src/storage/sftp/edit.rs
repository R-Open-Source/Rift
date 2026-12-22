//! Checked replacement is separate from the normal no-clobber copy path.
//! Only the SFTP protocol is used. Both files live on the same filesystem.
use super::*;
use bytes::Bytes;
use rtermx_core::{EditCommit, EditResult};
use russh_sftp::{
    extensions::{POSIX_RENAME, PosixRenameExtension},
    protocol::{Extended, Init, Packet, StatusCode},
};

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
        .strip_prefix(".rtermx-edit-")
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

// ssh2's safe Sftp::rename wrapper uses v3 RENAME, which cannot replace
// an existing file. Negotiate OpenSSH's atomic extension on a subsystem
// channel of the same authenticated session, using the SFTP packet codec.
fn exchange(channel: &mut ssh2::Channel, packet: Packet) -> Result<Packet> {
    let data: Bytes = packet.try_into().map_err(io)?;
    channel.write_all(&data).map_err(io)?;
    channel.flush().map_err(io)?;
    let mut length = [0u8; 4];
    channel.read_exact(&mut length).map_err(io)?;
    let size = u32::from_be_bytes(length);
    if !(1..=256 * 1024).contains(&size) {
        return Err(io("SFTP 回传响应长度无效"));
    }
    let mut data = vec![0; size as usize];
    channel.read_exact(&mut data).map_err(io)?;
    Packet::try_from(&mut Bytes::from(data)).map_err(io)
}

pub(super) fn commit(storage: &Storage, change: &EditCommit) -> Result<EditResult> {
    let mut channel = storage.session.channel_session().map_err(remote)?;
    channel.subsystem("sftp").map_err(remote)?;
    let Packet::Version(v) = exchange(&mut channel, Init::new().into())? else {
        return Err(io("无效的 SFTP 版本响应"));
    };
    if !v.extensions.get(POSIX_RENAME).is_some_and(|v| v == "1") {
        return Err(unsupported());
    }
    checked_replace(storage, change, |original, mode| {
        let path = Path::new(&change.staged);
        let before = storage
            .sftp
            .lstat(Path::new(&change.target))
            .map_err(remote)?;
        let stage = storage.sftp.lstat(path).map_err(remote)?;
        if !stage.is_file() || !before.is_file() {
            return Err(io("只能回传普通文件"));
        }
        same_owner((before.uid, before.gid), (stage.uid, stage.gid))?;
        storage
            .sftp
            .setstat(
                path,
                FileStat {
                    perm: Some(mode),
                    size: None,
                    uid: None,
                    gid: None,
                    atime: None,
                    mtime: None,
                },
            )
            .map_err(remote)?;
        if storage.stat(&change.target)? != *original {
            return Err(io("回传期间远端文件已改变"));
        }
        let data = PosixRenameExtension {
            oldpath: change.staged.as_str().into(),
            newpath: change.target.as_str().into(),
        }
        .try_into()
        .map_err(io)?;
        let request = Extended {
            id: 1,
            request: POSIX_RENAME.into(),
            data,
        };
        match exchange(&mut channel, request.into())? {
            Packet::Status(status) if status.id == 1 && status.status_code == StatusCode::Ok => {
                Ok(())
            }
            Packet::Status(status) if status.status_code == StatusCode::PermissionDenied => {
                Err(Error::PermissionDenied("无法替换远端文件".into()))
            }
            _ => Err(io("SFTP 原子替换失败，请核对远端文件")),
        }
    })
}
