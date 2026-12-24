//! Transport selection and publication live outside the UI. A direct attempt only
//! receives public peer metadata. The relay never spools a copy to the local disk.
use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use rtermx_core::{DirectCopy, FileEntry, FileKind, ProtocolError, ProtocolKind, RemoteFs};
use uuid::Uuid;

type Result<T> = std::result::Result<T, ProtocolError>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Negotiating,
    Direct,
    Relay,
    Upload,
    Download,
    Local,
    Rename,
}

impl Route {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Negotiating => "尝试直连",
            Self::Direct => "服务端直传",
            Self::Relay => "本机中转",
            Self::Upload => "上传",
            Self::Download => "下载",
            Self::Local => "本地复制",
            Self::Rename => "本地移动",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Progress {
    pub route: Route,
    pub bytes: u64,
    /// Cumulative across the selection. Zero means the size is unknown
    /// (e.g. a directory tree, which we intentionally do not pre-walk).
    pub total: u64,
    /// One-based top-level item, independent of recursive file count.
    pub item: usize,
    pub items: usize,
    /// Throughput in bytes per second over the most recent sampling interval.
    pub bytes_per_second: u64,
}

#[derive(Debug, Default, Clone)]
pub struct Summary {
    pub files: usize,
    pub bytes: u64,
    pub direct: usize,
    pub relayed: usize,
    pub last_route: Option<Route>,
}

/// Join one untrusted leaf. A remote listing must never be able to name a local parent,
/// alternate stream or absolute path when copying a directory.
pub fn child_path(kind: ProtocolKind, parent: &str, name: &str) -> Result<String> {
    if matches!(name, "" | "." | "..")
        || name.contains(['/', '\\', '\0'])
        || (cfg!(windows) && name.contains(':'))
    {
        return Err(ProtocolError::InvalidConfig("文件名包含无效路径".into()));
    }
    if kind == ProtocolKind::LocalTerminal {
        Ok(Path::new(parent).join(name).to_string_lossy().into_owned())
    } else if parent.is_empty() {
        Ok(name.into())
    } else {
        Ok(format!("{}/{name}", parent.trim_end_matches('/')))
    }
}

pub fn ensure_missing(fs: &dyn RemoteFs, path: &str) -> Result<()> {
    match fs.stat(path) {
        Err(ProtocolError::NotFound(_)) => Ok(()),
        Err(error) => Err(error),
        Ok(_) => Err(ProtocolError::Other(format!("目标已存在，未覆盖 {path}"))),
    }
}

pub fn copy(
    source: &dyn RemoteFs,
    entry: &FileEntry,
    destination: &dyn RemoteFs,
    directory: &str,
    cancel: &AtomicBool,
    notify: impl FnMut(Progress),
) -> Result<Summary> {
    copy_many(
        source,
        std::slice::from_ref(entry),
        destination,
        directory,
        cancel,
        notify,
    )
}

/// Use one connection and one cancellation token for the entire selection.
/// Check all top-level names before publishing anything, then check each
/// file again at commit time. A mid-transfer failure keeps completed files.
pub fn copy_many(
    source: &dyn RemoteFs,
    entries: &[FileEntry],
    destination: &dyn RemoteFs,
    directory: &str,
    cancel: &AtomicBool,
    notify: impl FnMut(Progress),
) -> Result<Summary> {
    Operation::Copy.run(source, entries, destination, directory, cancel, notify)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Copy,
    Move,
}

impl Operation {
    pub fn run(
        self,
        source: &dyn RemoteFs,
        entries: &[FileEntry],
        destination: &dyn RemoteFs,
        directory: &str,
        cancel: &AtomicBool,
        mut notify: impl FnMut(Progress),
    ) -> Result<Summary> {
        if entries.is_empty() {
            return Err(ProtocolError::InvalidConfig("请选择要传输的文件".into()));
        }
        let total = entries
            .iter()
            .try_fold(0u64, |sum, e| {
                (e.kind == FileKind::File).then(|| sum.saturating_add(e.size))
            })
            .unwrap_or(0);
        let mut job = Job {
            total,
            item: 1,
            items: entries.len(),
            source,
            destination,
            cancel,
            notify: &mut notify,
            summary: Summary::default(),
            rate: Rate::new(),
            published: (self == Operation::Move).then(Vec::new),
        };
        // An exclusive native rename preserves metadata and does not copy the
        // bytes. Multi-item moves still have the all-or-nothing copy preflight.
        if self == Operation::Move
            && let [entry] = entries
            && source.protocol() == ProtocolKind::LocalTerminal
            && destination.protocol() == ProtocolKind::LocalTerminal
        {
            job.check()?;
            let target = job.check_target(entry, directory)?;
            let live = job.check_source(entry)?;
            job.check()?;
            if source.try_move_local(&live.path, &target)? {
                job.summary.files = usize::from(live.kind == FileKind::File);
                job.summary.bytes = live.size;
                job.summary.last_route = Some(Route::Rename);
                job.report(Route::Rename, 0);
                return Ok(job.summary);
            }
        }
        if entries.len() > 1 {
            let mut targets = HashSet::with_capacity(entries.len());
            for entry in entries {
                job.check()?;
                let target = job.check_target(entry, directory)?;
                if !targets.insert(target) {
                    return Err(ProtocolError::Other(format!(
                        "所选项目中有同名文件「{}」，请分开传输",
                        entry.name
                    )));
                }
                job.check_source(entry)?;
            }
        }
        for (i, entry) in entries.iter().enumerate() {
            job.item = i + 1;
            if let Err(e) = job.entry(entry, directory, 0) {
                if entries.len() == 1 {
                    return Err(e);
                }
                return Err(ProtocolError::Other(format!(
                    "已完成 {i}/{} 项，在「{}」处停止。{e}",
                    entries.len(),
                    entry.name
                )));
            }
        }
        if let Some(published) = job.published.take() {
            job.check()?;
            job.finish_move(&published).map_err(|err| {
                ProtocolError::Other(format!("目标已复制，源位置清理未完成。{err}"))
            })?;
        }
        Ok(job.summary)
    }
}

// Only a move needs a journal. Record children before their directories so
// removal never needs a recursive delete or a fresh scan for items to delete.
struct Published {
    source: FileEntry,
    destination: FileEntry,
}

struct Rate {
    since: Instant,
    bytes: u64,
    last: u64,
}

impl Rate {
    fn new() -> Self {
        Self {
            since: Instant::now(),
            bytes: 0,
            last: 0,
        }
    }

    fn sample(&mut self, now: Instant, bytes: u64) -> u64 {
        let elapsed = now.saturating_duration_since(self.since);
        if elapsed.as_millis() >= 500 || self.bytes == 0 {
            self.last =
                (bytes.saturating_sub(self.bytes) as f64 / elapsed.as_secs_f64().max(0.001)) as u64;
        }
        if elapsed.as_millis() >= 500 {
            self.since = now;
            self.bytes = bytes;
        }
        self.last
    }
}

struct Job<'a> {
    total: u64,
    item: usize,
    items: usize,
    source: &'a dyn RemoteFs,
    destination: &'a dyn RemoteFs,
    cancel: &'a AtomicBool,
    notify: &'a mut dyn FnMut(Progress),
    summary: Summary,
    rate: Rate,
    published: Option<Vec<Published>>,
}

impl Job<'_> {
    fn check(&self) -> Result<()> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(ProtocolError::Other("传输已取消".into()));
        }
        Ok(())
    }

    fn report(&mut self, route: Route, pending_bytes: u64) {
        (self.notify)(Progress {
            route,
            bytes: self.summary.bytes.saturating_add(pending_bytes),
            total: self.total,
            item: self.item,
            items: self.items,
            bytes_per_second: self.rate.sample(
                Instant::now(),
                self.summary.bytes.saturating_add(pending_bytes),
            ),
        });
    }

    fn check_target(&self, item: &FileEntry, directory: &str) -> Result<String> {
        let src = self.source;
        let dst = self.destination;
        let target = child_path(dst.protocol(), directory, &item.name)?;
        let same_fs =
            src.protocol() == dst.protocol() && src.copy_endpoint() == dst.copy_endpoint();
        if same_fs
            && (target == item.path
                || (item.kind.is_container() && Path::new(&target).starts_with(&item.path)))
        {
            return Err(ProtocolError::Other("不能复制到自身或其子目录".into()));
        }
        ensure_missing(dst, &target)?;
        Ok(target)
    }

    fn check_source(&self, item: &FileEntry) -> Result<FileEntry> {
        let live = self.source.stat(&item.path)?;
        if live.kind != item.kind
            || live.size != item.size && !item.kind.is_container()
            || (self.published.is_some()
                && (!matches!(live.kind, FileKind::Directory | FileKind::File)
                    || live.path != item.path
                    || (item.modified_epoch_secs.is_some()
                        && item.modified_epoch_secs != live.modified_epoch_secs)))
        {
            return Err(ProtocolError::Other(format!(
                "源文件已变化，请刷新后重试 {}",
                item.name
            )));
        }
        if !live.kind.is_container() && live.kind != FileKind::File {
            return Err(ProtocolError::Other(format!(
                "为避免跟随链接，已停止复制 {}",
                item.name
            )));
        }

        Ok(live)
    }

    fn entry(&mut self, item: &FileEntry, directory: &str, depth: usize) -> Result<()> {
        self.check()?;
        if depth > 128 {
            return Err(ProtocolError::Other("目录层级过深，已停止复制".into()));
        }
        let src = self.source;
        let dst = self.destination;
        let target = self.check_target(item, directory)?;
        let live = self.check_source(item)?;
        if live.kind.is_container() {
            let entries = src.list_dir(&item.path)?;
            dst.mkdir(&target)?;
            for mut child in entries {
                child.path = child_path(src.protocol(), &item.path, &child.name)?;
                self.entry(&child, &target, depth + 1)?;
            }
            self.record_publication(&live, &target)?;
            return Ok(());
        }
        let route = match (
            src.protocol().supports_filesystem(),
            dst.protocol().supports_filesystem(),
        ) {
            (true, true) => Route::Relay,
            (true, false) => Route::Download,
            (false, true) => Route::Upload,
            (false, false) => Route::Local,
        };
        let stage = || {
            child_path(
                dst.protocol(),
                directory,
                &format!(".rtermx-{}.part", Uuid::new_v4().simple()),
            )
        };
        if route == Route::Relay {
            self.report(Route::Negotiating, 0);
            // Prefer a push from A. If A cannot reach B, also allow B to pull from A.
            // Always use a distinct staging path for retries, even on ambiguous timeouts.
            for (executor, peer, push) in [(src, dst, true), (dst, src, false)] {
                self.check()?;
                let Some(peer) = peer.copy_endpoint() else {
                    continue;
                };
                if src.protocol() != dst.protocol() {
                    continue;
                }
                let temp = stage()?;
                let attempt = DirectCopy {
                    peer,
                    push,
                    from: live.path.clone(),
                    to: temp.clone(),
                    size: live.size,
                };
                match executor.direct_copy(&attempt) {
                    Ok(true) => {
                        let verified = dst
                            .stat(&temp)
                            .is_ok_and(|f| f.kind == FileKind::File && f.size == live.size);
                        if verified {
                            self.commit(&live, &temp, &target, Route::Direct)?;
                            return Ok(());
                        }
                        cleanup(dst, &temp)?;
                    }
                    Ok(false) => (),
                    Err(_) => cleanup(dst, &temp)?,
                }
            }
        }
        self.check()?;
        let temp = stage()?;
        let mut offset = 0;
        // Smaller blocks for interactive connections. S3 multipart requires >= 5 MiB.
        let block_size = if dst.protocol() == ProtocolKind::S3 {
            8 * 1024 * 1024
        } else {
            1024 * 1024
        };
        self.report(route, 0);
        let relay = (|| -> Result<()> {
            loop {
                self.check()?;
                let count = (live.size - offset).min(block_size as u64) as usize;
                let data = if count == 0 {
                    Vec::new()
                } else {
                    src.read_range(&live.path, offset, count)?
                };
                if data.len() != count {
                    return Err(ProtocolError::Io(
                        "读取长度与源文件大小不符，已停止传输".into(),
                    ));
                }
                self.check()?;
                dst.write_chunk(&temp, &target, offset, &data, live.size)?;
                offset += data.len() as u64;
                self.report(route, offset);
                if offset == live.size {
                    return Ok(());
                }
            }
        })();
        if let Err(error) = relay {
            cleanup(dst, &temp)?;
            return Err(error);
        }
        self.commit(&live, &temp, &target, route)
    }

    fn record_publication(&mut self, source: &FileEntry, target: &str) -> Result<()> {
        if let Some(items) = self.published.as_mut() {
            let destination = self.destination.stat(target)?;
            if destination.kind != source.kind
                || destination.path != target
                || (!source.kind.is_container() && destination.size != source.size)
            {
                return Err(ProtocolError::Io(format!(
                    "目标校验失败，已保留源文件 {}",
                    source.name
                )));
            }
            items.push(Published {
                source: source.clone(),
                destination,
            });
        }
        Ok(())
    }

    fn finish_move(&self, items: &[Published]) -> Result<()> {
        // Check the whole batch before touching the source. No cancellation,
        // conflict or failed publication can trigger a partial cleanup.
        for item in items {
            self.check()?;
            if self.source.stat(&item.source.path)? != item.source
                || self.destination.stat(&item.destination.path)? != item.destination
            {
                return Err(ProtocolError::Io(format!(
                    "源或目标已变化，保留源文件 {}",
                    item.source.name
                )));
            }
        }
        for item in items {
            self.check()?;
            let entry = &item.source;
            // Removing children changes directory mtimes. Re-check files
            // immediately before unlinking and only ever remove empty folders.
            if entry.kind == FileKind::File {
                if self.source.stat(&entry.path)? != *entry
                    || self.destination.stat(&item.destination.path)? != item.destination
                {
                    return Err(ProtocolError::Io(format!(
                        "源或目标已变化，已停止移动 {}",
                        entry.name
                    )));
                }
            } else {
                match self.source.stat(&entry.path) {
                    // S3 prefixes without explicit folder markers disappear
                    // when their last child is moved.
                    Err(ProtocolError::NotFound(_))
                        if self.source.protocol() == ProtocolKind::S3 =>
                    {
                        continue;
                    }
                    Ok(dir) if dir.kind == FileKind::Directory => (),
                    Err(err) => return Err(err),
                    _ => return Err(ProtocolError::Io(format!("源目录已变化 {}", entry.name))),
                }
            }
            self.source.remove_item(&entry.path)?;
        }
        Ok(())
    }

    fn commit(&mut self, live: &FileEntry, temp: &str, target: &str, route: Route) -> Result<()> {
        let dst = self.destination;
        let result = (|| {
            self.check()?;
            let staged = dst.stat(temp)?;
            if staged.kind != FileKind::File || staged.size != live.size {
                return Err(ProtocolError::Io("目标文件大小不符，传输未完成".into()));
            }
            let after = self.source.stat(&live.path)?;
            if (after.kind, after.size, after.modified_epoch_secs)
                != (live.kind, live.size, live.modified_epoch_secs)
            {
                return Err(ProtocolError::Io("传输期间源文件发生变化，请重试".into()));
            }
            ensure_missing(dst, target)?;
            self.check()?;
            dst.rename(temp, target)
        })();
        if let Err(err) = result {
            cleanup(dst, temp)?;
            return Err(err);
        }
        self.record_publication(live, target)?;
        self.summary.files += 1;
        self.summary.bytes = self.summary.bytes.saturating_add(live.size);
        self.summary.direct += usize::from(route == Route::Direct);
        self.summary.relayed += usize::from(route == Route::Relay);
        self.summary.last_route = Some(route);
        self.report(route, 0);
        Ok(())
    }
}

fn cleanup(dst: &dyn RemoteFs, temp: &str) -> Result<()> {
    match dst.abort_write(temp) {
        Ok(()) | Err(ProtocolError::NotFound(_)) => Ok(()),
        Err(err) => Err(ProtocolError::Io(format!(
            "未能清理临时文件 {temp}，请检查目标目录。{err}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LocalFs;
    use rtermx_core::CopyEndpoint;
    use std::{
        fs,
        path::PathBuf,
        sync::{Arc, Mutex},
    };

    struct Folder(PathBuf);
    impl Folder {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("rtermx-copy-{}", Uuid::new_v4()));
            fs::create_dir_all(root.join("from")).unwrap();
            fs::create_dir_all(root.join("to")).unwrap();
            Self(root)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    struct Peer {
        storage: LocalFs,
        name: String,
        accepts_pull: bool,
        events: Arc<Mutex<Vec<&'static str>>>,
    }
    impl RemoteFs for Peer {
        fn protocol(&self) -> ProtocolKind {
            ProtocolKind::Sftp
        }
        fn root_path(&self) -> String {
            self.storage.root_path()
        }
        fn stat(&self, path: &str) -> Result<FileEntry> {
            self.storage.stat(path)
        }
        fn list_dir(&self, path: &str) -> Result<Vec<FileEntry>> {
            self.storage.list_dir(path)
        }
        fn mkdir(&self, path: &str) -> Result<()> {
            self.storage.mkdir(path)
        }
        fn read_bytes(&self, path: &str, n: usize) -> Result<Vec<u8>> {
            self.storage.read_bytes(path, n)
        }
        fn write_bytes(&self, path: &str, data: &[u8]) -> Result<()> {
            self.storage.write_bytes(path, data)
        }
        fn remove(&self, path: &str) -> Result<()> {
            self.storage.remove(path)
        }
        fn rename(&self, a: &str, b: &str) -> Result<()> {
            self.storage.rename(a, b)
        }
        fn copy_endpoint(&self) -> Option<CopyEndpoint> {
            Some(CopyEndpoint::Sftp {
                host: self.name.clone(),
                port: 22,
                username: "test".into(),
                host_key: "fixture".into(),
            })
        }
        fn direct_copy(&self, r: &DirectCopy) -> Result<bool> {
            self.events
                .lock()
                .unwrap()
                .push(if r.push { "push" } else { "pull" });
            if r.push {
                // Deliberately interrupt a transfer after a partial write.
                self.storage.write_bytes(&r.to, b"partial")?;
                Err(ProtocolError::Timeout("interrupted".into()))
            } else if self.accepts_pull {
                fs::copy(&r.from, &r.to).unwrap();
                Ok(true)
            } else {
                // Even an incorrectly acknowledged short write must not be published.
                self.storage.write_bytes(&r.to, b"incomplete")?;
                Ok(true)
            }
        }
        fn read_range(&self, path: &str, offset: u64, n: usize) -> Result<Vec<u8>> {
            self.events.lock().unwrap().push("relay");
            self.storage.read_range(path, offset, n)
        }
        fn write_chunk(
            &self,
            path: &str,
            target: &str,
            offset: u64,
            data: &[u8],
            total: u64,
        ) -> Result<()> {
            self.storage.write_chunk(path, target, offset, data, total)
        }
    }

    #[test]
    fn interrupted_push_tries_a_pull_then_relays_only_when_both_fail() {
        for accepts_pull in [false, true] {
            let root = Folder::new();
            let events = Arc::new(Mutex::new(vec![]));
            let peer = |name: &str| Peer {
                storage: LocalFs::new(root.0.join(name)),
                name: name.into(),
                accepts_pull,
                events: events.clone(),
            };
            let (a, b) = (peer("from"), peer("to"));
            let data = vec![0x7a; 2 * 1024 * 1024 + 3];
            a.write_bytes("文件.bin", &data).unwrap();
            let file = a.stat("文件.bin").unwrap();
            let result = copy(
                &a,
                &file,
                &b,
                &b.root_path(),
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap();
            let expected = if accepts_pull {
                vec!["push", "pull"]
            } else {
                vec!["push", "pull", "relay", "relay", "relay"]
            };
            assert_eq!(*events.lock().unwrap(), expected);
            assert_eq!(result.direct, usize::from(accepts_pull));
            assert_eq!(result.relayed, usize::from(!accepts_pull));
            assert_eq!(b.list_dir("").unwrap().len(), 1);
            assert!(b.read_bytes(&file.name, data.len()).unwrap() == data);
        }
    }

    #[test]
    fn batch_preflight_checks_every_name_and_progress_counts_the_entire_set() {
        let root = Folder::new();
        let a = LocalFs::new(root.0.join("from"));
        let b = LocalFs::new(root.0.join("to"));
        a.write_bytes("a", b"first").unwrap();
        a.write_bytes("b", b"second").unwrap();
        let entries = [a.stat("a").unwrap(), a.stat("b").unwrap()];
        let cancel = AtomicBool::new(false);
        let run = |items: &[FileEntry]| {
            let mut updates = Vec::new();
            let result = copy_many(&a, items, &b, &b.root_path(), &cancel, |p| updates.push(p));
            (result, updates)
        };
        assert!(run(&[]).0.is_err());
        assert!(run(&[entries[0].clone(), entries[0].clone()]).0.is_err());
        assert!(b.list_dir("").unwrap().is_empty());
        b.write_bytes("b", b"existing").unwrap();
        assert!(run(&entries).0.is_err());
        assert_eq!(b.read_bytes("b", 16).unwrap(), b"existing");
        assert!(
            b.stat("a").is_err(),
            "a conflict in the final item must be found before writing the first"
        );
        b.remove_item("b").unwrap();
        let (summary, updates) = run(&entries);
        let summary = summary.unwrap();
        assert_eq!((summary.files, summary.bytes), (2, 11));
        assert!(updates.windows(2).all(|p| p[0].bytes <= p[1].bytes));
        assert!(updates.iter().all(|p| p.total == 11 && p.items == 2));
        assert_eq!(updates.last().map(|p| (p.item, p.bytes)), Some((2, 11)));
    }

    #[test]
    fn cancellation_removes_staging_and_preserves_source() {
        let root = Folder::new();
        let a = LocalFs::new(root.0.join("from"));
        let b = LocalFs::new(root.0.join("to"));
        let payload = vec![42; 1024 * 1024 + 1];
        a.write_bytes("large", &payload).unwrap();
        let cancel = AtomicBool::new(false);
        let outcome = copy(
            &a,
            &a.stat("large").unwrap(),
            &b,
            &b.root_path(),
            &cancel,
            |p| {
                if p.bytes > 0 {
                    cancel.store(true, Ordering::Release);
                }
            },
        );
        assert!(outcome.is_err());
        assert!(b.list_dir("").unwrap().is_empty());
        assert!(a.read_bytes("large", payload.len()).unwrap() == payload);
    }

    #[test]
    fn move_only_removes_the_published_tree_and_rechecks_both_ends() {
        let root = Folder::new();
        let a = LocalFs::new(root.0.join("from"));
        let b = LocalFs::new(root.0.join("to"));
        a.mkdir("nested").unwrap();
        a.mkdir("nested/empty").unwrap();
        a.write_bytes("nested/file", b"original").unwrap();
        let entry = a.stat("nested").unwrap();
        let cancel = AtomicBool::new(false);
        Operation::Move
            .run(&a, &[entry], &b, &b.root_path(), &cancel, |_| {})
            .unwrap();
        assert!(a.stat("nested").is_err());
        assert!(b.stat("nested/empty").unwrap().kind.is_container());
        assert_eq!(b.read_bytes("nested/file", 32).unwrap(), b"original");

        for name in ["new-source", "new-target", "cancelled", "collision"] {
            let second = format!("{name}-second");
            a.write_bytes(&second, b"second").unwrap();
            a.write_bytes(name, b"initial").unwrap();
            if name == "collision" {
                b.write_bytes(name, b"existing").unwrap();
            }
            let cancel = AtomicBool::new(false);
            let moved = Operation::Move.run(
                &a,
                &[a.stat(name).unwrap(), a.stat(&second).unwrap()],
                &b,
                &b.root_path(),
                &cancel,
                |p| {
                    if p.bytes > 0 && b.stat(name).is_ok() {
                        match name {
                            "new-source" => a.write_bytes(name, b"source changed").unwrap(),
                            "new-target" => b.write_bytes(name, b"target changed").unwrap(),
                            "cancelled" => cancel.store(true, Ordering::Release),
                            _ => unreachable!(),
                        }
                    }
                },
            );
            assert!(moved.is_err(), "{name}");
            assert!(a.stat(name).is_ok());
        }
        assert_eq!(a.read_bytes("new-source", 32).unwrap(), b"source changed");
        assert_eq!(b.read_bytes("collision", 32).unwrap(), b"existing");
    }

    #[test]
    fn moving_a_batch_never_deletes_uncopied_or_late_arrivals() {
        let root = Folder::new();
        let a = LocalFs::new(root.0.join("from"));
        let b = LocalFs::new(root.0.join("to"));
        a.mkdir("tree").unwrap();
        a.write_bytes("tree/item", b"item").unwrap();
        a.write_bytes("another", b"other").unwrap();
        let entries = [a.stat("tree").unwrap(), a.stat("another").unwrap()];
        let moved = Operation::Move.run(
            &a,
            &entries,
            &b,
            &b.root_path(),
            &AtomicBool::new(false),
            |p| {
                if p.item == 2 {
                    a.write_bytes("tree/late", b"late").unwrap();
                    a.write_bytes("another", b"content has changed").unwrap();
                }
            },
        );
        assert!(moved.is_err());
        assert_eq!(a.read_bytes("tree/late", 32).unwrap(), b"late");
        assert_eq!(a.read_bytes("tree/item", 32).unwrap(), b"item");
        assert_eq!(a.read_bytes("another", 32).unwrap(), b"content has changed");
    }

    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn same_volume_move_keeps_executable_mode_and_never_replaces_a_racing_target() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let root = Folder::new();
        let fs = LocalFs::new(&root.0);
        let name = root.0.join("from/launch");
        fs.write_bytes("from/launch", b"script").unwrap();
        fs::set_permissions(&name, fs::Permissions::from_mode(0o751)).unwrap();
        let before = fs::metadata(&name).unwrap();
        let source = fs.stat("from/launch").unwrap();
        let target = root.0.join("to/launch");
        fs.write_bytes("to/launch", b"existing").unwrap();
        assert!(
            fs.try_move_local(&source.path, target.to_str().unwrap())
                .is_err()
        );
        assert_eq!(fs::read(&target).unwrap(), b"existing");
        fs::remove_file(&target).unwrap();
        let done = Operation::Move
            .run(
                &fs,
                &[source],
                &fs,
                root.0.join("to").to_str().unwrap(),
                &AtomicBool::new(false),
                |_| {},
            )
            .unwrap();
        assert_eq!(done.last_route, Some(Route::Rename));
        let after = fs::metadata(&target).unwrap();
        assert_eq!(after.ino(), before.ino());
        assert_eq!(after.mode(), before.mode());
        assert!(!name.exists());
    }

    #[test]
    fn speed_tracks_the_recent_interval_and_never_divides_by_zero() {
        let mut rate = Rate::new();
        let t = rate.since;
        assert_eq!(rate.sample(t, 0), 0);
        assert_eq!(
            rate.sample(t + std::time::Duration::from_millis(500), 1000),
            2000
        );
        assert_eq!(
            rate.sample(t + std::time::Duration::from_millis(1000), 1500),
            1000
        );
        assert_eq!(
            rate.sample(t + std::time::Duration::from_millis(2000), 1500),
            0
        );
    }

    #[test]
    fn recursive_copy_rejects_cycles_and_untrusted_leaf_names() {
        let root = Folder::new();
        let fs = LocalFs::new(&root.0);
        fs.mkdir("from/nested").unwrap();
        fs.write_bytes("from/nested/ a file ", b"contents").unwrap();
        let dir = fs.stat("from").unwrap();
        let run = |to: &str| {
            copy(
                &fs,
                &dir,
                &fs,
                &fs.stat(to).unwrap().path,
                &AtomicBool::new(false),
                |_| {},
            )
        };
        assert!(run("from/nested").is_err());
        assert_eq!(run("to").unwrap().files, 1);
        assert_eq!(
            fs.read_bytes("to/from/nested/ a file ", 20).unwrap(),
            b"contents"
        );
        assert!(run("to").is_err());
        for name in [".", "..", "/tmp/evil", r"..\outside", "\0bad", "../x"] {
            assert!(child_path(ProtocolKind::LocalTerminal, &fs.root_path(), name).is_err());
        }
    }
}
