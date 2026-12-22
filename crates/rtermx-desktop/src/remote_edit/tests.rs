//! Deterministic interruption points that are hard to arrange over live SSH.
use super::*;
use std::os::unix::fs::{PermissionsExt, symlink};

struct Server<'a> {
    root: TempDir,
    chunk: &'a (dyn Fn(u64) -> Result<()> + Sync),
    commit: &'a (dyn Fn() + Sync),
}

impl<'a> Server<'a> {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("file.txt"), "start").unwrap();
        Self {
            root,
            chunk: &|_| Ok(()),
            commit: &|| (),
        }
    }
    fn item(&self) -> FileEntry {
        self.stat("file.txt").unwrap()
    }
    fn open(&self) -> WorkingFile {
        WorkingFile::download(self, &self.item(), &AtomicBool::new(false)).unwrap()
    }
    fn check(&self, content: &[u8]) {
        assert_eq!(fs::read(self.item().path).unwrap(), content);
        assert_eq!(fs::read_dir(self.root.path()).unwrap().count(), 1);
    }
}

// Use real files for partial uploads and replacement. The SFTP protocol
// and conflict detection are exercised separately by storage_loopback.
impl RemoteFs for Server<'_> {
    fn protocol(&self) -> ProtocolKind {
        ProtocolKind::Sftp
    }
    fn root_path(&self) -> String {
        self.root.path().display().to_string()
    }
    fn stat(&self, path: &str) -> Result<FileEntry> {
        LocalFs::new(self.root.path()).stat(path)
    }
    fn read_bytes(&self, path: &str, len: usize) -> Result<Vec<u8>> {
        LocalFs::new(self.root.path()).read_bytes(path, len)
    }
    fn write_chunk(
        &self,
        path: &str,
        target: &str,
        offset: u64,
        data: &[u8],
        total: u64,
    ) -> Result<()> {
        (self.chunk)(offset)?;
        LocalFs::new(self.root.path()).write_chunk(path, target, offset, data, total)
    }
    fn commit_edit(&self, change: &EditCommit) -> Result<EditResult> {
        let original: [u8; 32] = Sha256::digest(fs::read(&change.target).unwrap()).into();
        assert_eq!(change.base_sha256, original);
        fs::rename(&change.staged, &change.target).unwrap();
        (self.commit)();
        Ok(EditResult::Published)
    }
    fn remove(&self, path: &str) -> Result<()> {
        fs::remove_file(path).map_err(io)
    }
    fn list_dir(&self, _: &str) -> Result<Vec<FileEntry>> {
        unreachable!()
    }
    fn write_bytes(&self, _: &str, _: &[u8]) -> Result<()> {
        unreachable!()
    }
    fn mkdir(&self, _: &str) -> Result<()> {
        unreachable!()
    }
    fn rename(&self, _: &str, _: &str) -> Result<()> {
        unreachable!()
    }
}

fn ready(file: &mut WorkingFile) {
    assert_eq!(file.observe().unwrap(), Change::Settling);
    assert_eq!(file.observe().unwrap(), Change::Ready);
}

#[test]
fn follow_save_during_publication_against_the_new_revision() {
    let mut server = Server::new();
    let mut file = server.open();
    let path = file.local_path().to_owned();
    let cancel = AtomicBool::new(false);
    fs::write(&path, "first edit").unwrap();
    ready(&mut file);
    let second = || fs::write(&path, "second edit").unwrap();
    server.commit = &second;
    assert_eq!(
        file.save(&server, None, &cancel).unwrap(),
        Save::ChangedAgain
    );
    server.check(b"first edit");
    server.commit = &|| ();
    ready(&mut file);
    assert_eq!(file.save(&server, None, &cancel).unwrap(), Save::Synced);
    server.check(b"second edit");
    assert_eq!(file.observe().unwrap(), Change::Clean);
    drop(file);
    assert!(!path.exists());
}

#[test]
fn cancellation_and_write_failure_leave_original_and_local_draft_intact() {
    let mut server = Server::new();
    let mut file = server.open();
    let path = file.local_path().to_owned();
    let data = vec![b'x'; BLOCK + 7];
    let cancel = AtomicBool::new(false);
    fs::write(&path, &data).unwrap();
    ready(&mut file);
    let interrupt = |offset| {
        assert_eq!(offset, 0);
        cancel.store(true, Ordering::Release);
        Ok(())
    };
    server.chunk = &interrupt;
    assert!(file.save(&server, None, &cancel).is_err());
    server.check(b"start");
    cancel.store(false, Ordering::Release);
    server.chunk = &|offset| {
        if offset == 0 {
            Ok(())
        } else {
            Err(io("disk full"))
        }
    };
    assert!(file.save(&server, None, &cancel).is_err());
    server.check(b"start");
    drop(file);
    assert_eq!(fs::read(&path).unwrap(), data);
    fs::remove_file(&path).unwrap();
    fs::remove_dir(path.parent().unwrap()).unwrap();
}

#[test]
fn unchanged_replacements_links_and_deletions_are_never_sent() {
    let mut server = Server::new();
    let mut file = server.open();
    let path = file.local_path().to_owned();
    let dir = path.parent().unwrap();
    assert_eq!(
        fs::metadata(dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    server.chunk = &|_| panic!("unexpected upload");
    let sidecar = dir.join("backup");
    fs::write(&sidecar, "start").unwrap();
    assert_eq!(file.observe().unwrap(), Change::Clean);
    fs::rename(&sidecar, &path).unwrap();
    ready(&mut file);
    assert_eq!(
        file.save(&server, None, &AtomicBool::new(false)).unwrap(),
        Save::Unchanged
    );
    fs::remove_file(&path).unwrap();
    assert!(file.observe().is_err());
    fs::write(&sidecar, "private").unwrap();
    symlink(&sidecar, &path).unwrap();
    assert!(file.observe().is_err());
    fs::remove_file(&path).unwrap();
    fs::hard_link(&sidecar, &path).unwrap();
    assert!(file.observe().is_err());
    server.check(b"start");
    drop(file);
    assert_eq!(fs::read(&sidecar).unwrap(), b"private");
    fs::remove_file(&path).unwrap();
    fs::remove_file(&sidecar).unwrap();
    fs::remove_dir(dir).unwrap();
}
