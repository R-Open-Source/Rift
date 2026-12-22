//! Built-in S3 object storage. Keys are always relative to the configured bucket.
//! Prefixes become directories, empty directories are zero-byte keys ending in '/'.
use std::{collections::HashMap, sync::Mutex, time::Duration};

use ::s3::{Bucket, Region, creds::Credentials, error::S3Error, serde_types::Part};
use chrono::DateTime;
use rtermx_core::{
    CopyEndpoint, DirectCopy, FileEntry, FileKind, ProtocolError as Error, ProtocolKind, RemoteFs,
    S3Config, SessionAuth,
};
use tokio::runtime::Runtime;

const CONTENT_TYPE: &str = "application/octet-stream";
type Result<T> = std::result::Result<T, Error>;

pub(super) fn open(cfg: S3Config, auth: &SessionAuth) -> Result<Box<dyn RemoteFs>> {
    Ok(Box::new(Storage::connect(cfg, auth)?))
}

fn service_code(body: &str) -> &str {
    body.split_once("<Code>")
        .and_then(|(_, s)| s.split_once("</Code>"))
        .map(|(code, _)| code.trim())
        .unwrap_or_default()
}

fn listing_error(e: S3Error) -> Error {
    let denied = matches!(&e,S3Error::HttpFailWithBody(403,body) if matches!(service_code(body),""|"AccessDenied"));
    match remote(e) {
        Error::PermissionDenied(msg) if denied => {
            Error::AuthRequired(format!("{msg}。浏览目录需要 s3:ListBucket 权限。"))
        }
        Error::PermissionDenied(msg) => Error::AuthRequired(msg),
        error => error,
    }
}

fn http_error(status: u16, body: &str) -> Error {
    // Some S3 gateways echo signed headers, keys, or canonical requests.
    // Only use known service codes, never forward arbitrary response text.
    let code = service_code(body);
    let context = |message: &str| format!("S3 {message}（HTTP {status}）");
    match code {
        "InvalidAccessKeyId" => Error::PermissionDenied(context("访问密钥 ID 无效，请核对账户")),
        "SignatureDoesNotMatch" | "InvalidSignatureException" => {
            Error::PermissionDenied(context("签名不匹配，请核对访问密钥和区域"))
        }
        "ExpiredToken" | "ExpiredTokenException" => {
            Error::PermissionDenied(context("会话令牌已过期，请更新临时凭据"))
        }
        "InvalidToken" | "InvalidSecurity" | "TokenRefreshRequired" => {
            Error::PermissionDenied(context("会话令牌无效，请检查临时凭据"))
        }
        "AccessDenied" => Error::PermissionDenied(context("拒绝访问，请检查凭据和存储桶权限")),
        "RequestTimeTooSkewed" | "RequestExpired" => {
            Error::Other(context("请求时间与服务器不一致，请检查系统时钟"))
        }
        "AuthorizationHeaderMalformed" | "IllegalLocationConstraintException" | "InvalidRegion" => {
            Error::InvalidConfig(context("签名区域不匹配，请核对存储桶所在区域"))
        }
        "PermanentRedirect" | "IncorrectEndpoint" => {
            Error::InvalidConfig(context("存储桶与服务地址不匹配，请检查区域和服务地址"))
        }
        "NoSuchBucket" => Error::NotFound(context("存储桶不存在，请检查桶名和服务地址")),
        "NoSuchKey" => Error::NotFound(context("对象不存在")),
        _ => match status {
            401 | 403 => Error::PermissionDenied(context("拒绝访问，请检查密钥及存储桶权限")),
            404 => Error::NotFound(context("对象或存储桶不存在")),
            412 => Error::Other("目标已存在，未覆盖".into()),
            301 | 302 | 307 | 308 => {
                Error::InvalidConfig(context("服务地址重定向，请确认区域和 API 地址"))
            }
            429 | 503 => Error::Io(context("服务繁忙，请稍后重试")),
            _ => Error::Io(context("请求失败")),
        },
    }
}

fn transport_error(error: &(dyn std::error::Error + 'static)) -> Error {
    let mut source = Some(error);
    while let Some(cause) = source {
        let detail = cause.to_string().to_ascii_lowercase();
        if detail.contains("certificate") || detail.contains("tls handshake") {
            return Error::Io("S3 TLS 验证失败，请检查服务证书和主机名".into());
        }
        if detail.contains("dns error")
            || detail.contains("failed to lookup address")
            || detail.contains("name or service not known")
        {
            return Error::Io("无法解析 S3 主机名，请核对域名和 DNS，或启用路径样式访问".into());
        }
        if let Some(io) = cause.downcast_ref::<std::io::Error>() {
            match io.kind() {
                std::io::ErrorKind::ConnectionRefused => {
                    return Error::Io("S3 服务拒绝连接，请检查服务地址和端口".into());
                }
                std::io::ErrorKind::TimedOut => {
                    return Error::Timeout("S3 服务没有及时响应".into());
                }
                _ => (),
            }
        }
        source = cause.source();
    }
    Error::Io("无法连接 S3 服务，请检查主机、端口和网络".into())
}

fn remote(err: S3Error) -> Error {
    match err {
        S3Error::HttpFailWithBody(status, body) => http_error(status, &body),
        S3Error::UrlParse(_) => {
            Error::InvalidConfig("无法构造 S3 请求地址，请检查服务地址和存储桶名称".into())
        }
        S3Error::Reqwest(e) if e.is_timeout() => Error::Timeout("S3 服务没有及时响应".into()),
        S3Error::Reqwest(e) if e.is_connect() => transport_error(&e),
        S3Error::Reqwest(e) if e.is_redirect() => {
            Error::InvalidConfig("S3 服务重定向失败，请使用存储桶所属区域的 API 地址".into())
        }
        S3Error::Reqwest(e) if e.is_builder() => {
            Error::InvalidConfig("无法创建 S3 请求，请检查地址、密钥格式和会话令牌".into())
        }
        S3Error::Reqwest(e) => match e.status() {
            Some(s) => http_error(s.as_u16(), ""),
            None => Error::Io("S3 连接中断或响应不完整".into()),
        },
        S3Error::SerdeXml(_) | S3Error::Utf8(_) | S3Error::FromUtf8(_) => {
            Error::Io("无法解析 S3 返回的 XML，请确认服务地址指向 S3 API 而非管理控制台".into())
        }
        S3Error::Credentials(_) | S3Error::InvalidHeaderValue(_) => {
            Error::PermissionDenied("S3 认证信息格式无效，请检查密钥与令牌是否包含换行".into())
        }
        S3Error::Io(e) => transport_error(&e),
        _ => Error::Io("S3 客户端未能完成请求，请检查服务的 S3 兼容性".into()),
    }
}

fn key(path: &str) -> Result<&str> {
    let name = path.trim_matches('/');
    if name.split('/').any(|piece| matches!(piece, "." | "..")) || name.contains('\0') {
        return Err(Error::InvalidConfig("无效的 S3 对象路径".into()));
    }
    Ok(name)
}

fn prefix(name: &str) -> String {
    if name.is_empty() {
        String::new()
    } else {
        format!("{name}/")
    }
}

fn entry(path: &str, kind: FileKind, size: u64, date: Option<&str>) -> FileEntry {
    let modified_epoch_secs = date
        .and_then(|date| {
            DateTime::parse_from_rfc3339(date)
                .or_else(|_| DateTime::parse_from_rfc2822(date))
                .ok()
        })
        .and_then(|d| d.timestamp().try_into().ok());
    FileEntry {
        name: path.rsplit('/').next().unwrap_or(path).into(),
        path: path.into(),
        kind,
        size,
        readonly: false,
        modified_epoch_secs,
        mode: None,
    }
}

struct Upload {
    target: String,
    size: u64,
    body: Body,
}

enum Body {
    Single(Vec<u8>),
    Multipart { id: String, parts: Vec<Part> },
}

struct Storage {
    bucket: Box<Bucket>,
    root: String,
    endpoint: CopyEndpoint,
    // Keep an upload uncommitted until the host has verified the complete source.
    // S3 multipart completion publishes directly to the final key, even over 5 GiB.
    pending: Mutex<HashMap<String, Upload>>,
    rt: &'static Runtime,
}

impl Storage {
    fn connect(cfg: S3Config, auth: &SessionAuth) -> Result<Self> {
        let root = key(&cfg.prefix)?.to_owned();
        let access = if auth.username.is_empty() {
            cfg.access_key_id.as_deref().unwrap_or("")
        } else {
            auth.username.trim()
        };
        if access.is_empty() || auth.password.is_empty() {
            return Err(Error::AuthRequired(
                "输入此存储桶的访问密钥 ID 和访问密钥".into(),
            ));
        }
        let creds = Credentials::new(
            Some(access),
            Some(&auth.password),
            None,
            (!auth.token.is_empty()).then_some(auth.token.as_str()),
            None,
        )
        .map_err(|_| Error::AuthRequired("请检查访问密钥".into()))?;
        if !cfg
            .region
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || !cfg
                .bucket
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
        {
            return Err(Error::InvalidConfig("S3 存储桶或区域格式无效".into()));
        }
        let path_style = cfg.uses_path_style();
        let custom = cfg
            .endpoint
            .map(|url| url.trim().trim_end_matches('/').to_owned());
        let endpoint = custom.clone().unwrap_or_else(|| {
            let suffix = if cfg.region.starts_with("cn-") {
                "amazonaws.com.cn"
            } else {
                "amazonaws.com"
            };
            format!(
                "{}://s3.{}.{suffix}",
                if cfg.use_tls { "https" } else { "http" },
                cfg.region
            )
        });
        let region = Region::Custom {
            region: cfg.region,
            endpoint,
        };
        let rt = super::runtime()?;
        let mut bucket = {
            let _runtime = rt.enter();
            Bucket::new(&cfg.bucket, region, creds)
                .map_err(remote)?
                .with_request_timeout(Duration::from_secs(45))
                .map_err(remote)?
        };
        if path_style {
            bucket = bucket.with_path_style();
        }
        rt.block_on(bucket.list_page(prefix(&root), Some("/".into()), None, None, Some(1)))
            .map_err(listing_error)?;
        Ok(Self {
            rt,
            bucket,
            root,
            endpoint: CopyEndpoint::S3 {
                endpoint: custom,
                bucket: cfg.bucket,
            },
            pending: Mutex::new(HashMap::new()),
        })
    }

    fn exclusive(&self) -> Bucket {
        let mut b = (*self.bucket).clone();
        b.add_header("If-None-Match", "*");
        b
    }

    fn metadata(&self, name: &str) -> Result<FileEntry> {
        let (info, _) = self
            .rt
            .block_on(self.bucket.head_object(name))
            .map_err(remote)?;
        Ok(entry(
            name,
            FileKind::File,
            info.content_length
                .and_then(|s| s.try_into().ok())
                .unwrap_or(0),
            info.last_modified.as_deref(),
        ))
    }

    fn uploads(&self) -> Result<std::sync::MutexGuard<'_, HashMap<String, Upload>>> {
        self.pending
            .lock()
            .map_err(|_| Error::Io("S3 上传会话不可用".into()))
    }

    fn publish(&self, path: &str, target: &str) -> Result<bool> {
        let mut pending = self.uploads()?;
        let Some(upload) = pending.get(path) else {
            return Ok(false);
        };
        if upload.target != target {
            return Err(Error::InvalidConfig("上传目标与传输任务不一致".into()));
        }
        let dest = self.exclusive();
        match &upload.body {
            Body::Single(bytes) => self
                .rt
                .block_on(dest.put_object(target, bytes))
                .map_err(remote)?,
            Body::Multipart { id, parts } => self
                .rt
                .block_on(dest.complete_multipart_upload(target, id, parts.clone()))
                .map_err(remote)?,
        };
        pending.remove(path);
        Ok(true)
    }
}

impl RemoteFs for Storage {
    fn protocol(&self) -> ProtocolKind {
        ProtocolKind::S3
    }
    fn root_path(&self) -> String {
        self.root.clone()
    }
    fn copy_endpoint(&self) -> Option<CopyEndpoint> {
        Some(self.endpoint.clone())
    }
    fn list_dir(&self, path: &str) -> Result<Vec<FileEntry>> {
        let start = prefix(key(path)?);
        let mut token = None;
        let mut result = Vec::new();
        loop {
            let (page, _) = self
                .rt
                .block_on(self.bucket.list_page(
                    start.clone(),
                    Some("/".into()),
                    token.clone(),
                    None,
                    None,
                ))
                .map_err(remote)?;
            for dir in page.common_prefixes.unwrap_or_default() {
                let path = dir.prefix.trim_end_matches('/');
                if !path.is_empty() && dir.prefix != start {
                    result.push(entry(path, FileKind::Directory, 0, None));
                }
            }
            for obj in page.contents {
                if obj.key != start && !obj.key.ends_with('/') {
                    result.push(entry(
                        &obj.key,
                        FileKind::File,
                        obj.size,
                        Some(&obj.last_modified),
                    ));
                }
            }
            if !page.is_truncated {
                break;
            }
            if page.next_continuation_token.is_none() || page.next_continuation_token == token {
                return Err(Error::Io("S3 返回了无效的分页标记".into()));
            }
            token = page.next_continuation_token;
        }
        Ok(result)
    }
    fn stat(&self, path: &str) -> Result<FileEntry> {
        let name = key(path)?;
        if let Some(upload) = self.uploads()?.get(name) {
            return Ok(entry(name, FileKind::File, upload.size, None));
        }
        if name.is_empty() {
            return Ok(entry(name, FileKind::Directory, 0, None));
        }
        match self.metadata(name) {
            Err(Error::NotFound(_)) => {
                let (page, _) = self
                    .rt
                    .block_on(
                        self.bucket
                            .list_page(prefix(name), None, None, None, Some(1)),
                    )
                    .map_err(remote)?;
                if !page.contents.is_empty() {
                    Ok(entry(name, FileKind::Directory, 0, None))
                } else {
                    Err(Error::NotFound(name.into()))
                }
            }
            other => other,
        }
    }
    fn read_bytes(&self, path: &str, len: usize) -> Result<Vec<u8>> {
        if len == 0 || self.metadata(key(path)?)?.size == 0 {
            return Ok(vec![]);
        }
        self.read_range(path, 0, len)
    }
    fn read_range(&self, path: &str, offset: u64, len: usize) -> Result<Vec<u8>> {
        if len == 0 {
            return Ok(vec![]);
        }
        let response = self
            .rt
            .block_on(self.bucket.get_object_range(
                key(path)?,
                offset,
                Some(offset.saturating_add(len as u64 - 1)),
            ))
            .map_err(remote)?;
        if (offset != 0 && response.status_code() != 206) || response.as_slice().len() > len {
            return Err(Error::Io("S3 服务未按请求返回指定字节范围".into()));
        }
        Ok(response.to_vec())
    }
    fn write_bytes(&self, path: &str, data: &[u8]) -> Result<()> {
        self.rt
            .block_on(self.bucket.put_object(key(path)?, data))
            .map_err(remote)?;
        Ok(())
    }
    fn write_chunk(
        &self,
        path: &str,
        target: &str,
        offset: u64,
        data: &[u8],
        total: u64,
    ) -> Result<()> {
        let path = key(path)?;
        let target = key(target)?;
        let mut uploads = self.uploads()?;
        if offset == 0 {
            if uploads.contains_key(path) {
                return Err(Error::InvalidConfig("重复的上传任务".into()));
            }
            if total == data.len() as u64 {
                uploads.insert(
                    path.into(),
                    Upload {
                        target: target.into(),
                        size: total,
                        body: Body::Single(data.to_vec()),
                    },
                );
                return Ok(());
            }
            let init = self
                .rt
                .block_on(self.bucket.initiate_multipart_upload(target, CONTENT_TYPE))
                .map_err(remote)?;
            uploads.insert(
                path.into(),
                Upload {
                    target: target.into(),
                    size: 0,
                    body: Body::Multipart {
                        id: init.upload_id,
                        parts: vec![],
                    },
                },
            );
        }
        let upload = uploads
            .get_mut(path)
            .ok_or_else(|| Error::Io("S3 上传任务不存在".into()))?;
        if upload.size != offset || upload.target != target {
            return Err(Error::InvalidConfig("S3 上传顺序不正确".into()));
        }
        let Body::Multipart { id, parts } = &mut upload.body else {
            return Err(Error::InvalidConfig("无效的上传任务".into()));
        };
        let part = self
            .rt
            .block_on(self.bucket.put_multipart_chunk(
                data.to_vec(),
                target,
                parts.len() as u32 + 1,
                id,
                CONTENT_TYPE,
            ))
            .map_err(remote)?;
        parts.push(part);
        upload.size += data.len() as u64;
        Ok(())
    }
    fn abort_write(&self, path: &str) -> Result<()> {
        if let Some(upload) = self.uploads()?.remove(path) {
            if let Body::Multipart { id, .. } = upload.body {
                match self
                    .rt
                    .block_on(self.bucket.abort_upload(&upload.target, &id))
                    .map_err(remote)
                {
                    Err(Error::NotFound(_)) => (),
                    other => other?,
                }
            }
        } else if self.metadata(path).is_ok() {
            self.rt
                .block_on(self.bucket.delete_object(path))
                .map_err(remote)?;
        }
        Ok(())
    }
    fn mkdir(&self, path: &str) -> Result<()> {
        self.rt
            .block_on(self.exclusive().put_object(prefix(key(path)?), &[]))
            .map_err(remote)?;
        Ok(())
    }
    fn remove(&self, path: &str) -> Result<()> {
        let name = key(path)?;
        let object = if self.stat(name)?.kind.is_container() {
            if name.is_empty() || !self.list_dir(name)?.is_empty() {
                return Err(Error::Other("只能删除空目录".into()));
            }
            prefix(name)
        } else {
            name.into()
        };
        self.rt
            .block_on(self.bucket.delete_object(object))
            .map_err(remote)?;
        Ok(())
    }
    fn rename(&self, from: &str, to: &str) -> Result<()> {
        let (from, to) = (key(from)?, key(to)?);
        if self.publish(from, to)? {
            return Ok(());
        }
        let info = self.stat(from)?;
        if info.kind.is_container() {
            if !self.list_dir(from)?.is_empty() {
                return Err(Error::Other(
                    "S3 非空目录不支持原地重命名，可复制到新目录".into(),
                ));
            }
            self.mkdir(to)?;
        } else {
            self.rt
                .block_on(
                    self.exclusive()
                        .copy_object_from(&self.bucket.name(), from, to),
                )
                .map_err(remote)?;
            if self.metadata(to)?.size != info.size {
                return Err(Error::Io("复制结果大小不符，保留源对象".into()));
            }
        }
        self.remove(from)
    }
    fn direct_copy(&self, r: &DirectCopy) -> Result<bool> {
        let (CopyEndpoint::S3 { endpoint, bucket }, CopyEndpoint::S3 { endpoint: ours, .. }) =
            (&r.peer, &self.endpoint)
        else {
            return Ok(false);
        };
        if r.push || endpoint != ours || r.size > 5 * 1024 * 1024 * 1024 {
            return Ok(false);
        }
        self.rt
            .block_on(
                self.exclusive()
                    .copy_object_from(bucket, key(&r.from)?, key(&r.to)?),
            )
            .map_err(remote)?;
        Ok(true)
    }
}

impl Drop for Storage {
    fn drop(&mut self) {
        if let Ok(map) = self.pending.get_mut() {
            for (_, upload) in map.drain() {
                if let Body::Multipart { id, .. } = upload.body {
                    let _ = self
                        .rt
                        .block_on(self.bucket.abort_upload(&upload.target, &id));
                }
            }
        }
    }
}

#[test]
fn normalizes_prefixes_without_losing_spaces() {
    assert_eq!(prefix(key("/hello world/").unwrap()), "hello world/");
    assert_eq!(prefix(key("/").unwrap()), "");
    assert!(key("root/../other").is_err());
}

#[test]
fn distinguishes_listing_failures_without_exposing_service_responses() {
    for (status, code, label, challenge) in [
        (403, "AccessDenied", "s3:ListBucket", true),
        (403, "InvalidAccessKeyId", "密钥 ID 无效", true),
        (403, "SignatureDoesNotMatch", "签名不匹配", true),
        (400, "ExpiredToken", "令牌已过期", true),
        (400, "AuthorizationHeaderMalformed", "签名区域", false),
        (404, "NoSuchBucket", "存储桶不存在", false),
        (503, "UnknownServiceResponse", "服务繁忙", false),
    ] {
        let body =
            format!("<Error><Code>{code}</Code><Message>private-test-signature</Message></Error>");
        let error = listing_error(S3Error::HttpFailWithBody(status, body));
        let message = error.to_string();
        assert!(
            message.contains(label) && message.contains(&format!("HTTP {status}")),
            "{message}"
        );
        assert!(!message.contains("private-test-signature"));
        assert_eq!(matches!(error, Error::AuthRequired(_)), challenge);
    }
}

#[test]
fn signed_list_on_numeric_endpoint_keeps_the_ip_in_host_and_the_bucket_in_path() {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        thread,
    };
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let authority = listener.local_addr().unwrap().to_string();
    let expected_host = authority.clone();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut request = String::new();
        let mut buf = [0; 1024];
        while !request.contains("\r\n\r\n") {
            let n = stream.read(&mut buf).unwrap();
            assert!(n > 0 && request.len() < 16384);
            request.push_str(std::str::from_utf8(&buf[..n]).unwrap());
        }
        let lower = request.to_ascii_lowercase();
        let valid = request.starts_with("GET /test-bucket/?")
            && request.contains("list-type=2")
            && lower.contains(&format!("\r\nhost: {expected_host}\r\n"))
            && lower.contains("\r\nauthorization: aws4-hmac-sha256 ");
        let body = "<ListBucketResult><Name>test-bucket</Name><Prefix></Prefix><KeyCount>0</KeyCount><MaxKeys>1</MaxKeys><IsTruncated>false</IsTruncated></ListBucketResult>";
        write!(stream,"HTTP/1.1 200 OK\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        valid
    });
    let config = S3Config {
        endpoint: Some(format!("http://{authority}")),
        bucket: "test-bucket".into(),
        use_tls: false,
        ..Default::default()
    };
    assert!(!config.force_path_style);
    let storage = Storage::connect(
        config,
        &SessionAuth {
            username: "test-identity".into(),
            password: "temporary-fixture-only".into(),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(server.join().unwrap());
    assert!(storage.bucket.is_path_style());
}
