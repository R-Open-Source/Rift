//! Independent SMB2/3 client. No mounts, Finder sessions or external command lines.
use std::{
    str::FromStr,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use ::smb::{
    Client, ClientConfig, CreateOptions, DirAccessMask, Directory, File, FileAccessMask,
    FileAttributes, FileCreateArgs, FileDirectoryInformation, FileDispositionInformation,
    FileRenameInformation, GetLen, ReadAt, Resource, ResourceHandle, SrvCopychunkCopy,
    SrvCopychunkItem, SrvRequestResumeKeyRequest, UncPath, WriteAt,
};
use futures_util::StreamExt;
use rift_core::{
    CopyEndpoint, DirectCopy, FileEntry, FileKind, ProtocolError as Error, ProtocolKind, RemoteFs,
    SessionAuth, SmbConfig,
};
use tokio::runtime::Handle;

type Result<T> = std::result::Result<T, Error>;

pub(super) fn open(cfg: SmbConfig, auth: &SessionAuth) -> Result<Box<dyn RemoteFs>> {
    Ok(Box::new(Storage::connect(cfg, auth)?))
}

fn io(e: impl std::fmt::Display) -> Error {
    Error::Io(e.to_string())
}

fn remote(e: smb::Error) -> Error {
    match &e {
        smb::Error::UnexpectedMessageStatus(s) | smb::Error::ReceivedErrorMessage(s, _) => match *s
        {
            0xc0000034 | 0xc000003a | 0xc000000f => Error::NotFound(e.to_string()),
            0xc000006d | 0xc000006a | 0xc0000064 => {
                Error::AuthRequired("SMB 登录失败，请检查用户名、域和密码".into())
            }
            0xc0000022 => Error::PermissionDenied("SMB 访问被拒绝".into()),
            _ => io(e),
        },
        _ => io(e),
    }
}

fn share_path(path: &str) -> Result<String> {
    let relative = path.trim_matches('/');
    if relative.contains(['\\', ':', '\0']) || relative.split('/').any(|p| matches!(p, "." | ".."))
    {
        return Err(Error::InvalidConfig("无效的 SMB 共享路径".into()));
    }
    Ok(relative.replace('/', "\\"))
}

fn handle(r: &Resource) -> Result<&ResourceHandle> {
    match r {
        Resource::File(f) => Ok(f),
        Resource::Directory(d) => Ok(d),
        _ => Err(Error::InvalidConfig("仅支持文件和目录".into())),
    }
}

struct Mount {
    client: Option<Client>,
    runtime: Handle,
    share: UncPath,
}

// The SMB SDK schedules disconnects in its destructors. A GPUI background
// worker can release the last reference from outside the Tokio runtime.
impl Drop for Mount {
    fn drop(&mut self) {
        let _guard = self.runtime.enter();
        drop(self.client.take());
    }
}

// A NAS that mishandles an optional FSCTL must not take down the data channel
// needed to clean staging and relay the same file. One lazy channel per session.
#[derive(Default)]
enum Offload {
    #[default]
    New,
    Ready(Box<Mount>),
    Unavailable,
}

struct Storage {
    main: Mount,
    offload: Mutex<Offload>,
    mount: Box<dyn Fn() -> Result<Mount> + Send + Sync>,
    root: String,
    endpoint: CopyEndpoint,
    rt: Handle,
}

async fn bounded<T>(secs: u64, operation: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(Duration::from_secs(secs), operation)
        .await
        .map_err(|_| Error::Timeout("SMB 服务未在限定时间内响应".into()))?
}

impl Storage {
    fn connect(cfg: SmbConfig, auth: &SessionAuth) -> Result<Self> {
        let user = cfg.username.as_deref().unwrap_or("guest");
        let principal = cfg
            .domain
            .as_ref()
            .map(|d| format!("{d}\\{user}"))
            .unwrap_or_else(|| user.into());
        if cfg.username.is_some() && auth.password.is_empty() {
            return Err(Error::AuthRequired(format!("输入 {principal} 的 SMB 密码")));
        }
        let rt = super::runtime()?.handle().clone();
        use smb::connection::SigningMode;
        let mode = if cfg.username.is_none() {
            SigningMode::RequiredUnlessGuest
        } else {
            SigningMode::Required
        };
        let connection = smb::ConnectionConfig::default()
            .with_port(Some(cfg.port))
            .with_timeout(Some(Duration::from_secs(15)))
            .with_compression(false)
            .with_smb2_only_negotiate(true)
            .with_signing_mode(mode);
        let config = ClientConfig::default()
            .with_dfs(false)
            .with_connection(connection);
        let share = UncPath::from_str(&format!(r"\\{}\{}", cfg.host, cfg.share)).map_err(io)?;
        let account = principal.clone();
        let runtime = rt.clone();
        let password = zeroize::Zeroizing::new(auth.password.clone());
        let mount = move || {
            // Also cover errors before a Mount is available to own the client.
            let _guard = runtime.enter();
            let client = Client::new(config.clone());
            runtime.block_on(bounded(15, async {
                client
                    .share_connect(&share, &account, password.to_string())
                    .await
                    .map_err(remote)
            }))?;
            Ok(Mount {
                client: Some(client),
                runtime: runtime.clone(),
                share: share.clone(),
            })
        };
        let main = mount()?;
        let root = format!("/{}", share_path(&cfg.remote_path)?.replace('\\', "/"));
        Ok(Self {
            main,
            offload: Mutex::default(),
            mount: Box::new(mount),
            root,
            rt,
            endpoint: CopyEndpoint::Smb {
                host: cfg.host.to_lowercase(),
                port: cfg.port,
                share: cfg.share.to_lowercase(),
                principal,
            },
        })
    }

    fn run<T>(&self, future: impl Future<Output = Result<T>>) -> Result<T> {
        self.rt.block_on(bounded(60, future))
    }
}

impl Mount {
    async fn open(&self, path: &str, args: FileCreateArgs) -> Result<Resource> {
        let rel = share_path(path)?;
        let unc = if rel.is_empty() {
            self.share.clone()
        } else {
            self.share.clone().with_path(&rel)
        };
        self.client
            .as_ref()
            .expect("live share")
            .create_file(&unc, &args)
            .await
            .map_err(remote)
    }

    async fn file(&self, path: &str, args: FileCreateArgs) -> Result<File> {
        match self.open(path, args).await? {
            Resource::File(f) => Ok(f),
            _ => Err(Error::Io("SMB 路径不是普通文件".into())),
        }
    }

    async fn source(&self, path: &str) -> Result<File> {
        self.file(
            path,
            FileCreateArgs::make_open_existing(
                FileAccessMask::new()
                    .with_file_read_data(true)
                    .with_file_read_attributes(true),
            ),
        )
        .await
    }

    async fn copy_on_share(&self, source: &File, path: &str, size: u64) -> Result<()> {
        // FSCTL_SRV_COPYCHUNK requires read *and* write access on the destination.
        // Regular uploads continue to request only write-data and read-attributes.
        let key = bounded(5, async {
            source
                .fsctl(SrvRequestResumeKeyRequest(()))
                .await
                .map_err(remote)
        })
        .await?
        .resume_key;
        let mut create = FileCreateArgs::make_create_new(Default::default(), Default::default());
        create.set_desired_access(
            FileAccessMask::new()
                .with_file_read_data(true)
                .with_file_write_data(true)
                .with_file_read_attributes(true),
        );
        let target = bounded(15, self.file(path, create)).await?;
        let result = async {
            // Bound both the request and the reply counters. Never allocate a vector
            // proportional to the whole file or narrow a large remaining size to u32.
            let mut offset = 0u64;
            while offset < size {
                let start = offset;
                let mut chunks = Vec::with_capacity(16);
                while offset < size && chunks.len() < 16 {
                    let length = (size - offset).min(1024 * 1024);
                    chunks.push(SrvCopychunkItem {
                        source_offset: offset,
                        target_offset: offset,
                        length: length as u32,
                    });
                    offset += length;
                }
                let expected = chunks.len() as u32;
                let written = bounded(25, async {
                    target
                        .fsctl(SrvCopychunkCopy {
                            source_key: key,
                            chunks,
                        })
                        .await
                        .map_err(remote)
                })
                .await?;
                if written.chunks_written != expected
                    || written.total_bytes_written as u64 != offset - start
                {
                    return Err(Error::Io("SMB 服务器未完整复制请求的数据块".into()));
                }
            }
            Ok(())
        }
        .await;
        let close = bounded(3, async { target.close().await.map_err(remote) }).await;
        result.and(close)
    }

    async fn target(&self, path: &str, offset: u64, overwrite: bool) -> Result<File> {
        let access = FileAccessMask::new()
            .with_file_write_data(true)
            .with_file_read_attributes(true);
        let mut args = if overwrite {
            FileCreateArgs::make_overwrite(Default::default(), Default::default())
        } else if offset == 0 {
            FileCreateArgs::make_create_new(Default::default(), Default::default())
        } else {
            FileCreateArgs::make_open_existing(access)
        };
        args.set_desired_access(access);
        self.file(path, args).await
    }
}
impl Storage {
    fn write(&self, path: &str, offset: u64, bytes: &[u8], overwrite: bool) -> Result<()> {
        self.run(async {
            let file = self.main.target(path, offset, overwrite).await?;
            let result = async {
                if offset != file.get_len().await.map_err(remote)? {
                    return Err(Error::Io("SMB 写入位置无效".into()));
                }
                let mut done = 0;
                while done < bytes.len() {
                    let n = file
                        .write_at(
                            &bytes[done..bytes.len().min(done + 65536)],
                            offset + done as u64,
                        )
                        .await
                        .map_err(io)?;
                    if n == 0 {
                        return Err(Error::Io("SMB 服务器未写入数据".into()));
                    }
                    done += n;
                }
                Ok(())
            }
            .await;
            let close = file.close().await.map_err(remote);
            result.and(close)
        })
    }

    fn change(&self, path: &str, new_name: Option<String>) -> Result<()> {
        if share_path(path)?.is_empty() {
            return Err(Error::InvalidConfig("不能修改共享根目录".into()));
        }
        self.run(async {
            let object = self
                .main
                .open(
                    path,
                    FileCreateArgs::make_open_existing(FileAccessMask::new().with_delete(true)),
                )
                .await?;
            let h = handle(&object)?;
            let result = if let Some(name) = new_name {
                h.set_info(FileRenameInformation {
                    replace_if_exists: false.into(),
                    root_directory: 0,
                    file_name: name.into(),
                })
                .await
            } else {
                h.set_info(FileDispositionInformation {
                    delete_pending: true.into(),
                })
                .await
            };
            let close = h.close().await;
            result.and(close).map_err(remote)
        })
    }
}

impl RemoteFs for Storage {
    fn protocol(&self) -> ProtocolKind {
        ProtocolKind::Smb
    }
    fn root_path(&self) -> String {
        self.root.clone()
    }
    fn copy_endpoint(&self) -> Option<CopyEndpoint> {
        Some(self.endpoint.clone())
    }
    fn list_dir(&self, path: &str) -> Result<Vec<FileEntry>> {
        self.run(async {
            let obj = self
                .main
                .open(
                    path,
                    FileCreateArgs::make_open_existing(
                        DirAccessMask::new().with_list_directory(true).into(),
                    ),
                )
                .await?;
            let Resource::Directory(dir) = obj else {
                return Err(Error::Io("请选择 SMB 目录".into()));
            };
            let dir = Arc::new(dir);
            let result = async {
                let mut stream = Directory::query::<FileDirectoryInformation>(&dir, "*")
                    .await
                    .map_err(remote)?;
                let mut entries = Vec::new();
                while let Some(item) = stream.next().await {
                    let info = item.map_err(remote)?;
                    let name = info.file_name.to_string();
                    if name == "." || name == ".." || name.contains(['/', '\\']) {
                        continue;
                    }
                    let attr = info.file_attributes;
                    let kind = if attr.reparse_point() {
                        FileKind::Symlink
                    } else if attr.directory() {
                        FileKind::Directory
                    } else {
                        FileKind::File
                    };
                    entries.push(FileEntry {
                        path: format!("{}/{}", path.trim_end_matches('/'), name),
                        name,
                        kind,
                        size: info.end_of_file,
                        readonly: attr.readonly(),
                        mode: None,
                        modified_epoch_secs: SystemTime::from(info.last_write_time)
                            .duration_since(UNIX_EPOCH)
                            .ok()
                            .map(|d| d.as_secs()),
                    });
                }
                Ok(entries)
            }
            .await;
            dir.close().await.map_err(remote)?;
            result
        })
    }

    fn stat(&self, path: &str) -> Result<FileEntry> {
        self.run(async {
            let obj = self
                .main
                .open(
                    path,
                    FileCreateArgs::make_open_existing(
                        FileAccessMask::new().with_file_read_attributes(true),
                    ),
                )
                .await?;
            let h = handle(&obj)?;
            let size = if let Some(f) = obj.as_file() {
                f.get_len().await.map_err(remote)?
            } else {
                0
            };
            let modified_epoch_secs = h.modified().assume_utc().unix_timestamp().try_into().ok();
            h.close().await.map_err(remote)?;
            Ok(FileEntry {
                name: path.rsplit('/').next().unwrap_or(path).into(),
                path: path.into(),
                size,
                kind: if obj.is_dir() {
                    FileKind::Directory
                } else {
                    FileKind::File
                },
                modified_epoch_secs,
                readonly: false,
                mode: None,
            })
        })
    }
    fn read_bytes(&self, path: &str, len: usize) -> Result<Vec<u8>> {
        self.read_range(path, 0, len)
    }
    fn read_range(&self, path: &str, offset: u64, len: usize) -> Result<Vec<u8>> {
        self.run(async {
            let file = self.main.source(path).await?;
            let result = async {
                // Bound reads by the open file size. A short final block is
                // complete without an additional request beyond end of file.
                let remaining = file.get_len().await.map_err(remote)?.saturating_sub(offset);
                let len = remaining.min(len as u64) as usize;
                let mut data = vec![0; len];
                let mut pos = 0;
                while pos < len {
                    let n = file
                        .read_at(&mut data[pos..len.min(pos + 65536)], offset + pos as u64)
                        .await
                        .map_err(io)?;
                    if n == 0 {
                        break;
                    }
                    pos += n;
                }
                data.truncate(pos);
                Ok(data)
            }
            .await;
            file.close().await.map_err(remote)?;
            result
        })
    }
    fn write_bytes(&self, path: &str, data: &[u8]) -> Result<()> {
        self.write(
            path,
            0,
            data,
            !matches!(self.stat(path), Err(Error::NotFound(_))),
        )
    }
    fn write_chunk(
        &self,
        path: &str,
        _target: &str,
        offset: u64,
        data: &[u8],
        _: u64,
    ) -> Result<()> {
        self.write(path, offset, data, false)
    }
    fn mkdir(&self, path: &str) -> Result<()> {
        self.run(async {
            let mut args = FileCreateArgs::make_create_new(
                FileAttributes::new().with_directory(true),
                CreateOptions::new().with_directory_file(true),
            );
            args.set_desired_access(DirAccessMask::new().with_list_directory(true).into());
            let dir = self.main.open(path, args).await?;
            handle(&dir)?.close().await.map_err(remote)
        })
    }
    fn remove(&self, path: &str) -> Result<()> {
        self.change(path, None)
    }
    fn rename(&self, from: &str, to: &str) -> Result<()> {
        self.change(from, Some(share_path(to)?))
    }
    fn direct_copy(&self, r: &DirectCopy) -> Result<bool> {
        // FSCTL_SRV_COPYCHUNK works on handles within the same SMB tree.
        if r.push || r.peer != self.endpoint || r.size == 0 {
            return Ok(false);
        }
        let mut channel = self
            .offload
            .lock()
            .map_err(|_| Error::Io("SMB 复制连接状态异常".into()))?;
        let mount = match std::mem::replace(&mut *channel, Offload::Unavailable) {
            Offload::Unavailable => return Ok(false),
            Offload::New => Box::new((self.mount)()?),
            Offload::Ready(connection) => connection,
        };
        let result = self.rt.block_on(async {
            let source = bounded(15, mount.source(&r.from)).await?;
            let result = mount.copy_on_share(&source, &r.to, r.size).await;
            let close = bounded(3, async { source.close().await.map_err(remote) }).await;
            result.and(close)
        });
        if result.is_ok() {
            *channel = Offload::Ready(mount);
        }
        result.map(|()| true)
    }
}

#[test]
fn confines_paths_to_the_share() {
    assert_eq!(share_path("/中文/hello.txt").unwrap(), r"中文\hello.txt");
    for path in ["../other", "/a/../b", r"\\other\share", "path:stream"] {
        assert!(share_path(path).is_err());
    }
}
