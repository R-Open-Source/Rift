//! Stream into a private file and verify the *entire* archive before parsing it.
//! Archive entry names are never used to choose a destination path.
use super::{MAX_BYTES, Progress, Result, Update};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, Read, Seek, Write},
    path::Path,
    sync::atomic::Ordering,
};
use zip::ZipArchive;

#[cfg(target_os = "macos")]
const FILES: &[&str] = &[
    "Rift.app/Contents/MacOS/rift",
    "Rift.app/Contents/Info.plist",
    "Rift.app/Contents/Resources/Licenses/vt100.txt",
    "Rift.app/Contents/Resources/Licenses/JetBrainsMono.txt",
    "Rift.app/Contents/Resources/Licenses/FiraCode.txt",
    "Rift.app/Contents/Resources/rift-icon.png",
    "Rift.app/Contents/_CodeSignature/CodeResources",
];
#[cfg(windows)]
const FILES: &[&str] = &[
    "rift.exe",
    "Licenses/vt100.txt",
    "Licenses/JetBrainsMono.txt",
    "Licenses/FiraCode.txt",
];
#[cfg(not(any(target_os = "macos", windows)))]
const FILES: &[&str] = &[
    "rift",
    "Licenses/vt100.txt",
    "Licenses/JetBrainsMono.txt",
    "Licenses/FiraCode.txt",
];

pub(super) fn prepare(
    mut reader: impl Read,
    update: &Update,
    progress: &Progress,
    stage: &Path,
) -> Result<()> {
    let mut file =
        tempfile::tempfile_in(stage).map_err(|_| "无法创建更新文件，请检查安装目录权限")?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    let mut received = 0;
    loop {
        progress.check()?;
        let n = reader
            .read(&mut buffer)
            .map_err(|_| "更新包读取中断，请重试")?;
        if n == 0 {
            break;
        }
        received += n as u64;
        if received > update.size {
            return Err("更新包超过声明的大小".into());
        }
        hash.update(&buffer[..n]);
        file.write_all(&buffer[..n])
            .map_err(|_| "无法写入更新包，请检查磁盘空间")?;
        progress.received.store(received, Ordering::Relaxed);
    }
    if received != update.size || format!("{:x}", hash.finalize()) != update.sha256 {
        return Err("更新包校验失败，请重新检查更新".into());
    }
    progress.check()?;
    file.rewind().map_err(|_| "无法读取更新包")?;
    extract(file, stage)
}

fn extract(file: File, stage: &Path) -> Result<()> {
    let invalid = "更新包格式异常";
    let mut zip = ZipArchive::new(file).map_err(|_| invalid)?;
    if zip.len() != FILES.len() || zip.has_overlapping_files().map_err(|_| invalid)? {
        return Err(invalid.into());
    }
    let mut remaining = MAX_BYTES;
    for (i, name) in FILES.iter().enumerate() {
        let mut entry = zip.by_name(name).map_err(|_| invalid)?;
        let len = entry.size();
        if !entry.is_file()
            || entry.encrypted()
            || entry.name_raw() != name.as_bytes()
            || !matches!(entry.unix_mode().unwrap_or(0) & 0o170000, 0 | 0o100000)
            || len == 0
            || len > remaining
        {
            return Err(invalid.into());
        }
        remaining -= len;
        let path = stage.join(name);
        let write_error = "解压失败，请检查磁盘空间和目录权限";
        fs::create_dir_all(path.parent().unwrap()).map_err(|_| write_error)?;
        let mut out = File::create_new(path).map_err(|_| write_error)?;
        let written = io::copy(&mut entry.by_ref().take(len + 1), &mut out)
            .map_err(|_| "无法解压更新包，文件可能已损坏")?;
        if written != len {
            return Err(invalid.into());
        }
        if i == 0 {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                out.set_permissions(fs::Permissions::from_mode(0o755))
                    .map_err(|_| write_error)?;
            }
        }
        out.sync_all().map_err(|_| write_error)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::{Source, VERSION, version};
    use std::io::Cursor;
    use zip::{ZipWriter, write::SimpleFileOptions};

    fn fixture(name: &str, symlink: bool) -> Vec<u8> {
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default();
        for (i, regular) in FILES.iter().enumerate() {
            if symlink && i == 0 {
                zip.add_symlink(name, "somewhere", options).unwrap();
            } else {
                zip.start_file(if i == 0 { name } else { regular }, options)
                    .unwrap();
                zip.write_all(b"rift fixture").unwrap();
            }
        }
        zip.finish().unwrap().into_inner()
    }

    fn update(data: &[u8]) -> Update {
        Update::new(
            version(VERSION).unwrap(),
            data.len() as u64,
            &format!("{:x}", Sha256::digest(data)),
            Source::Github {
                id: Some(1),
                prerelease: false,
            },
        )
        .unwrap()
    }

    #[test]
    fn download_validates_before_extraction_and_observes_cancel() {
        let mut data = fixture(FILES[0], false);
        let update = update(&data);
        let stage = tempfile::tempdir().unwrap();
        let progress = Progress::default();
        for n in [0, data.len() - 1] {
            assert!(prepare(&data[..n], &update, &progress, stage.path()).is_err());
        }
        data[0] ^= 1;
        assert!(prepare(&data[..], &update, &progress, stage.path()).is_err());
        data[0] ^= 1;
        let cancel = Progress::default();
        cancel.cancel();
        assert!(prepare(&data[..], &update, &cancel, stage.path()).is_err());
        assert_eq!(stage.path().read_dir().unwrap().count(), 0);
        prepare(&data[..], &update, &progress, stage.path()).unwrap();
        assert_eq!(progress.received(), update.size());
        assert_eq!(
            fs::read(stage.path().join(FILES[0])).unwrap(),
            b"rift fixture"
        );
    }

    #[test]
    fn unexpected_paths_and_symlinks_are_rejected() {
        let root = tempfile::tempdir().unwrap();
        let stage = tempfile::tempdir_in(root.path()).unwrap();
        for data in [
            fixture("../unexpected", false),
            fixture(FILES[0], true),
            b"not zip".to_vec(),
        ] {
            assert!(
                prepare(
                    &data[..],
                    &update(&data),
                    &Progress::default(),
                    stage.path()
                )
                .is_err()
            );
            assert!(!root.path().join("unexpected").exists());
        }
    }
}
