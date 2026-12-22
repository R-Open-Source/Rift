//! End-to-end checks for the linked filesystem clients.
//! All services are ephemeral fixtures bound to 127.0.0.1.
use std::sync::atomic::AtomicBool;

use rtermx_core::{
    ConnectionConfig, ConnectionProfile, ProtocolError, RemoteFs, S3Config, SessionAuth,
    SftpConfig, SmbConfig,
};
use rtermx_desktop::open_saved_storage;
use rtermx_protocols::open_storage;
use rtermx_protocols::{
    LocalFs,
    transfer::{self, Route},
};

#[path = "../../../tools/storage_fixtures.rs"]
mod fixtures;

#[test]
#[ignore = "requires tools/storage_fixtures.py dependencies in target/storage-venv"]
fn storage_loopback() {
    let svc = fixtures::start(false);
    let profile = ConnectionProfile::new(
        "stored",
        "测试",
        ConnectionConfig::S3(S3Config {
            endpoint: Some(svc.endpoint.clone()),
            bucket: "demo-one".into(),
            use_tls: false,
            force_path_style: false,
            ..Default::default()
        }),
    );
    let vault = rtermx_desktop::CredentialVault::in_memory();
    let login = rtermx_desktop::LoginKey::for_profile(&profile).unwrap();
    let auth = SessionAuth {
        username: "fixture".into(),
        password: svc.password.clone(),
        ..Default::default()
    };
    vault.save(&login, &auth).unwrap();
    let mut empty = SessionAuth::default();
    let mut warning = None;
    // A different bookmark must never inherit the saved account, even for
    // exactly the same endpoint.
    let mut other = profile.clone();
    other.id = "other".into();
    assert!(matches!(
        open_saved_storage(&other, &mut empty, &vault, true, &mut warning),
        Err(ProtocolError::AuthRequired(_))
    ));
    assert!(empty.password.is_empty() && empty.username.is_empty());
    let handle = SessionAuth {
        ssh_control: Some(svc.base.join("unavailable.sock")),
        ..Default::default()
    };
    assert!(matches!(
        open_storage(&profile, &handle),
        Err(ProtocolError::PermissionDenied(_))
    ));
    let saved = open_saved_storage(&profile, &mut empty, &vault, true, &mut warning).unwrap();
    assert!(
        empty.username == auth.username && empty.password == auth.password && warning.is_none()
    );
    drop(saved);
    let connect = |cfg: ConnectionConfig| {
        let profile = ConnectionProfile::new("test", "临时服务", cfg);
        let mut auth = SessionAuth {
            username: "fixture".into(),
            password: svc.password.clone(),
            ..Default::default()
        };
        if profile.kind() == rtermx_core::ProtocolKind::Sftp {
            let Err(ProtocolError::UntrustedHost(fingerprint)) = open_storage(&profile, &auth)
            else {
                panic!("an unknown SFTP host was not challenged")
            };
            auth.trusted_fingerprint = fingerprint;
        }
        open_storage(&profile, &auth).unwrap()
    };
    let copy = |src: &dyn RemoteFs, from: &str, dst: &dyn RemoteFs, folder: &str, route: Route| {
        let item = src.stat(from).unwrap();
        let result =
            transfer::copy(src, &item, dst, folder, &AtomicBool::new(false), |_| {}).unwrap();
        assert_eq!(result.last_route, Some(route));
        let path = transfer::child_path(dst.protocol(), folder, &item.name).unwrap();
        assert_eq!(dst.stat(&path).unwrap().size, item.size);
        assert_eq!(
            dst.read_bytes(&path, 100).unwrap(),
            src.read_bytes(from, 100).unwrap()
        );
        assert!(
            transfer::copy(src, &item, dst, folder, &AtomicBool::new(false), |_| {}).is_err(),
            "do not overwrite an existing file"
        );
        assert!(
            !dst.list_dir(folder)
                .unwrap()
                .iter()
                .any(|e| e.name.starts_with(".rtermx-"))
        );
    };
    let [a, b, c] = svc.ports.map(|port| {
        connect(ConnectionConfig::Sftp(SftpConfig {
            host: "127.0.0.1".into(),
            port,
            username: "fixture".into(),
            ..Default::default()
        }))
    });
    eprintln!("SFTP profiles authenticated and pinned");
    check_ssh_edit(&*a, &svc.base.join("a"));
    copy(&*a, "/src/hello 中文.txt", &*b, "/dst", Route::Direct);
    eprintln!("SFTP direct push complete");
    copy(&*b, "/src/hello 中文.txt", &*a, "/dst", Route::Direct);
    eprintln!("SFTP reverse pull after denied push complete");
    copy(&*b, "/src/hello 中文.txt", &*c, "/dst", Route::Relay);
    eprintln!("SFTP relay fallback complete");
    let [s3, t3] = ["demo-one", "demo-two"].map(|bucket| {
        connect(ConnectionConfig::S3(S3Config {
            endpoint: Some(svc.endpoint.clone()),
            bucket: bucket.into(),
            force_path_style: bucket == "demo-two",
            use_tls: false,
            ..Default::default()
        }))
    });
    s3.mkdir("文件").unwrap();
    copy(&*a, "/src/hello 中文.txt", &*s3, "文件", Route::Relay);
    copy(&*s3, "文件/hello 中文.txt", &*t3, "", Route::Direct);
    eprintln!("S3 cross-bucket CopyObject complete");
    let local = LocalFs::new(&svc.base);
    let large = svc.base.join("large.bin").to_string_lossy().into_owned();
    let payload: Vec<u8> = (0..(17 * 1024 * 1024 + 127))
        .map(|i| (i % 251) as u8)
        .collect();
    local.write_bytes(&large, &payload).unwrap();
    let cancel = AtomicBool::new(false);
    let aborted = transfer::copy(
        &local,
        &local.stat(&large).unwrap(),
        &*s3,
        "文件",
        &cancel,
        |p| {
            if p.bytes > 0 {
                cancel.store(true, std::sync::atomic::Ordering::Release);
            }
        },
    );
    assert!(aborted.is_err());
    assert!(matches!(
        s3.stat("文件/large.bin"),
        Err(ProtocolError::NotFound(_))
    ));
    copy(&local, &large, &*s3, "文件", Route::Upload);
    local.mkdir("download").unwrap();
    copy(
        &*s3,
        "文件/large.bin",
        &local,
        svc.base.join("download").to_str().unwrap(),
        Route::Download,
    );
    assert!(
        local
            .read_bytes("download/large.bin", payload.len())
            .unwrap()
            == payload
    );
    eprintln!("S3 multipart upload and ranged download verified");
    let smb_profile = ConnectionConfig::Smb(SmbConfig {
        host: "127.0.0.1".into(),
        port: svc.smb,
        username: Some("fixture".into()),
        share: "demo".into(),
        ..Default::default()
    });
    let smb = connect(smb_profile.clone());
    eprintln!("SMB authenticated");
    smb.mkdir("/incoming").unwrap();
    copy(
        &*s3,
        "文件/hello 中文.txt",
        &*smb,
        "/incoming",
        Route::Relay,
    );
    let test = "/incoming/hello 中文.txt";
    assert!(
        smb.list_dir("/incoming")
            .unwrap()
            .iter()
            .any(|e| e.path == test)
    );
    smb.mkdir("/other").unwrap();
    copy(&*smb, test, &*smb, "/other", Route::Direct);
    std::fs::write(svc.base.join("share/incoming/large.bin"), &payload).unwrap();
    copy(&*smb, "/incoming/large.bin", &*smb, "/other", Route::Direct);
    assert!(std::fs::read(svc.base.join("share/other/large.bin")).unwrap() == payload);
    smb.remove("/incoming/large.bin").unwrap();
    eprintln!("SMB same-share server copy with multiple request windows verified");
    smb.write_bytes("/incoming/relay.txt", b"relay").unwrap();
    copy(&*smb, "/incoming/relay.txt", &*smb, "/other", Route::Relay);
    smb.remove("/incoming/relay.txt").unwrap();
    eprintln!("SMB offload rejection falls back to local streaming");
    let second = connect(smb_profile);
    smb.write_bytes("/incoming/slow.txt", b"timeout").unwrap();
    let begin = std::time::Instant::now();
    copy(
        &*smb,
        "/incoming/slow.txt",
        &*second,
        "/other",
        Route::Relay,
    );
    assert!(
        begin.elapsed() < std::time::Duration::from_secs(20),
        "offload channel stalled the transfer"
    );
    smb.remove("/incoming/slow.txt").unwrap();
    eprintln!("SMB timed-out offload fallback verified");
    smb.rename(test, "/incoming/again.txt").unwrap();
    copy(&*smb, "/incoming/again.txt", &*a, "/dst", Route::Relay);
    smb.remove("/incoming/again.txt").unwrap();
    smb.remove("/incoming").unwrap();
    eprintln!("SMB read, write, list, rename, delete verified");
    for fs in [&*a, &*s3, &*smb] {
        let name = transfer::child_path(fs.protocol(), &fs.root_path(), "empty.txt").unwrap();
        eprintln!("empty file on {}", fs.protocol());
        fs.write_bytes(&name, &[]).unwrap();
        assert!(fs.read_bytes(&name, 128).unwrap().is_empty());
        fs.remove(&name).unwrap();
    }
}

fn check_ssh_edit(fs: &dyn RemoteFs, root: &std::path::Path) {
    use rtermx_desktop::remote_edit::{Change, Save, WorkingFile};
    use std::fs as local;
    let remote = "/src/回传 test.txt";
    let path = root.join(&remote[1..]);
    local::write(&path, b"start").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        local::set_permissions(&path, local::Permissions::from_mode(0o750)).unwrap();
    }
    let cancel = AtomicBool::new(false);
    let mut file = WorkingFile::download(fs, &fs.stat(remote).unwrap(), &cancel).unwrap();
    let edit = file.local_path().to_owned();
    assert_eq!(file.observe().unwrap(), Change::Clean);
    let settle = |f: &mut WorkingFile| {
        assert_eq!(f.observe().unwrap(), Change::Settling);
        assert_eq!(f.observe().unwrap(), Change::Ready);
    };
    let save = |f: &mut WorkingFile| f.save(fs, None, &cancel).unwrap();
    local::write(&edit, b"edits").unwrap();
    settle(&mut file);
    assert_eq!(save(&mut file), Save::Synced);
    assert_eq!(local::read(&path).unwrap(), b"edits");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            local::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o750
        );
    }
    // Matching size and mtime must not hide a concurrent writer.
    let time = local::metadata(&path).unwrap().modified().unwrap();
    local::write(&path, b"other").unwrap();
    local::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(time)
        .unwrap();
    local::write(&edit, b"local").unwrap();
    settle(&mut file);
    let Save::Conflict(first) = save(&mut file) else {
        panic!("remote change overwritten")
    };
    assert_eq!(local::read(&path).unwrap(), b"other");
    local::write(&path, b"newer").unwrap();
    let Save::Conflict(next) = file.save(fs, Some(first), &cancel).unwrap() else {
        panic!("conflict approval allowed a different revision")
    };
    assert_eq!(local::read(&path).unwrap(), b"newer");
    assert_eq!(file.save(fs, Some(next), &cancel).unwrap(), Save::Synced);
    assert_eq!(local::read(&path).unwrap(), b"local");
    let bytes = vec![b'a'; 1024 * 1024 + 37];
    local::write(&edit, &bytes).unwrap();
    settle(&mut file);
    assert_eq!(save(&mut file), Save::Synced);
    assert_eq!(local::read(&path).unwrap(), bytes);
    local::write(&edit, b"").unwrap();
    settle(&mut file);
    assert_eq!(save(&mut file), Save::Synced);
    assert!(local::read(&path).unwrap().is_empty());
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
        // Losing the acknowledgement of a completed publish is safe.
        // An identical remote version must not be replaced a second time.
        local::write(&edit, "already there").unwrap();
        settle(&mut file);
        local::write(&path, "already there").unwrap();
        let inode = local::metadata(&path).unwrap().ino();
        assert_eq!(save(&mut file), Save::Synced);
        assert_eq!(local::metadata(&path).unwrap().ino(), inode);

        // No automatic recreation of deleted files, chmod of a read-only
        // original, or following a link swapped in since the initial open.
        local::write(&edit, "retry this edit").unwrap();
        settle(&mut file);
        local::set_permissions(&path, local::Permissions::from_mode(0o444)).unwrap();
        assert!(matches!(
            file.save(fs, None, &cancel),
            Err(ProtocolError::PermissionDenied(_))
        ));
        assert_eq!(local::read(&path).unwrap(), b"already there");
        let moved = path.with_extension("moved");
        local::rename(&path, &moved).unwrap();
        assert!(file.save(fs, None, &cancel).is_err());
        assert!(!path.exists());
        symlink(moved.file_name().unwrap(), &path).unwrap();
        assert!(file.save(fs, None, &cancel).is_err());
        assert!(path.is_symlink());
        assert_eq!(local::read(&moved).unwrap(), b"already there");
        local::remove_file(&path).unwrap();
        local::rename(moved, &path).unwrap();
        local::set_permissions(&path, local::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(save(&mut file), Save::Synced);
        assert_eq!(local::read(&path).unwrap(), b"retry this edit");
    }
    assert!(
        !fs.list_dir("/src")
            .unwrap()
            .iter()
            .any(|e| e.name.starts_with(".rtermx-edit-"))
    );
    drop(file);
    assert!(!edit.exists());
}
