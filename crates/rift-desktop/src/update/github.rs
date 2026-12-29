use super::{Check, Result, Source, Update, VERSION, asset_name, version};
use reqwest::{
    StatusCode, Url,
    blocking::{Client, Response},
    header::ACCEPT,
    redirect::Policy,
};
use serde::Deserialize;
use std::{io::Read, time::Duration};

const RELEASES: &str = "https://api.github.com/repos/R-Open-Source/Rift/releases";
const WEB: &str = "https://github.com/R-Open-Source/Rift/releases";
const MAX_METADATA: u64 = 1024 * 1024;

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    id: u64,
    name: String,
    size: u64,
    state: String,
    digest: Option<String>,
}

fn parse(bytes: &[u8], current: &str) -> Result<Check> {
    let release: Release = serde_json::from_slice(bytes).map_err(|_| "无法读取发布信息")?;
    let tag = &release.tag_name;
    let latest = version(tag.strip_prefix('v').unwrap_or(tag))?;
    if release.draft || release.prerelease || !latest.pre.is_empty() {
        return Ok(Check::NoRelease);
    }
    check_asset(release, latest, &version(current)?)
}

// GitHub's /latest excludes previews, even for a plain vX.Y.Z tag. Manual
// checks use the published list and compare semantic versions, not tag dates.
fn parse_published(bytes: &[u8], current: &str) -> Result<Check> {
    let releases: Vec<Release> =
        serde_json::from_slice(bytes).map_err(|_| "无法读取 GitHub 发布列表")?;
    let current = version(current)?;
    let mut candidates = releases
        .into_iter()
        .filter(|release| !release.draft)
        .filter_map(|release| {
            let tag = &release.tag_name;
            let v = version(tag.strip_prefix('v').unwrap_or(tag)).ok()?;
            Some((v, release))
        })
        .collect::<Vec<_>>();
    candidates.sort_by(|(a, ra), (b, rb)| {
        b.cmp_precedence(a)
            .then_with(|| ra.prerelease.cmp(&rb.prerelease))
    });
    let mut missing = None;
    let name = asset_name();
    for (v, release) in candidates {
        if !v.cmp_precedence(&current).is_gt() {
            return missing.map_or(Ok(Check::Current), Err);
        }
        // A preview limited to another architecture shouldn't hide a newer
        // compatible version. A bad digest on a matching package is an error.
        if !release
            .assets
            .iter()
            .any(|a| a.name == name && a.state == "uploaded")
        {
            missing.get_or_insert_with(|| format!("GitHub v{v} 暂未提供适用于本机的更新包"));
            continue;
        }
        return check_asset(release, v, &current);
    }
    missing.map_or(Ok(Check::NoRelease), Err)
}

fn check_asset(
    release: Release,
    latest: semver::Version,
    current: &semver::Version,
) -> Result<Check> {
    if !latest.cmp_precedence(current).is_gt() {
        return Ok(Check::Current);
    }
    let prerelease = release.prerelease || !latest.pre.is_empty();
    let name = asset_name();
    let mut assets = release
        .assets
        .into_iter()
        .filter(|a| a.name == name && a.state == "uploaded");
    let asset = assets
        .next()
        .ok_or_else(|| format!("v{latest} 暂未提供适用于本机的更新包"))?;
    if asset.id == 0 || assets.next().is_some() {
        return Err("更新包标识异常".into());
    }
    let digest = asset
        .digest
        .as_deref()
        .and_then(|s| s.strip_prefix("sha256:"))
        .unwrap_or("");
    Update::new(
        latest,
        asset.size,
        digest,
        Source::Github {
            id: Some(asset.id),
            prerelease,
        },
    )
    .map(Check::Available)
}

fn allowed(url: &Url) -> bool {
    url.scheme() == "https"
        && url.port_or_known_default() == Some(443)
        && url.username().is_empty()
        && url.password().is_none()
        && match url.host_str() {
            Some("github.com") => url.path().starts_with("/R-Open-Source/Rift/releases/"),
            Some("api.github.com") => {
                url.path() == "/repos/R-Open-Source/Rift/releases"
                    || url
                        .path()
                        .starts_with("/repos/R-Open-Source/Rift/releases/")
            }
            Some("release-assets.githubusercontent.com" | "objects.githubusercontent.com") => true,
            _ => false,
        }
}

// Finder doesn't inherit a shell's proxy variables. Consult only the static
// HTTPS route for updates. Do not change the environment of a PTY, Route,
// OAuth callback, S3 client, or local Reign portal.
#[cfg(any(target_os = "macos", test))]
fn static_proxy(text: &str) -> Option<(String, Vec<String>)> {
    let mut rules = vec![];
    let mut exceptions = false;
    let mut active = false;
    let mut host = None;
    let mut port = None;
    for line in text.lines() {
        if line.trim() == "}" {
            exceptions = false;
            continue;
        }
        let Some((k, v)) = line.split_once(" : ") else {
            continue;
        };
        let v = v.trim();
        match k.trim() {
            "HTTPSEnable" => active = v == "1",
            "HTTPSProxy" => host = Some(v),
            "HTTPSPort" => port = v.parse::<u16>().ok().filter(|p| *p != 0),
            "ExceptionsList" => exceptions = true,
            i if exceptions && i.parse::<usize>().is_ok() => {
                rules.push(v.strip_prefix("*.").unwrap_or(v).to_owned())
            }
            _ => {}
        }
    }
    let h =
        host.filter(|v| active && !v.is_empty() && !v.contains(['@', '/', '#', '?', '\\', ' ']))?;
    let host = if h.parse::<std::net::Ipv6Addr>().is_ok() {
        format!("[{h}]")
    } else {
        h.to_string()
    };
    let url = Url::parse(&format!("http://{host}:{}/", port?)).ok()?;
    Some((url.to_string(), rules))
}

#[cfg(target_os = "macos")]
fn system_proxy() -> Option<reqwest::Proxy> {
    // Explicit proxy and NO_PROXY settings keep their normal precedence.
    if ["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"]
        .iter()
        .any(|key| std::env::var_os(key).is_some_and(|v| !v.is_empty()))
    {
        return None;
    }
    let raw = std::process::Command::new("/usr/sbin/scutil")
        .arg("--proxy")
        .output()
        .ok()?;
    if !raw.status.success() {
        return None;
    }
    let (url, mut rules) = static_proxy(std::str::from_utf8(&raw.stdout).ok()?)?;
    rules.extend(
        ["NO_PROXY", "no_proxy"]
            .into_iter()
            .filter_map(|k| std::env::var(k).ok()),
    );
    Some(
        reqwest::Proxy::https(url)
            .ok()?
            .no_proxy(reqwest::NoProxy::from_string(&rules.join(","))),
    )
}

fn get(url: String, archive: bool) -> Result<Response> {
    request(&url, archive, 0)
}

fn request(url: &str, archive: bool, offset: u64) -> Result<Response> {
    let api_metadata = url.starts_with(RELEASES) && !archive;
    let atom = url == format!("{WEB}.atom");
    let client = Client::builder()
        .user_agent(concat!("rift/", env!("CARGO_PKG_VERSION")))
        .https_only(true)
        .redirect(Policy::custom(move |attempt| {
            if !api_metadata && !atom && attempt.previous().len() < 5 && allowed(attempt.url()) {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(if archive { 480 } else { 24 }));
    #[cfg(target_os = "macos")]
    let client = if let Some(proxy) = system_proxy() {
        client.proxy(proxy)
    } else {
        client
    };
    let client = client.build().map_err(|_| "无法初始化安全连接")?;
    for attempt in 0..=1 {
        let mut query = client.get(url).header(
            ACCEPT,
            if api_metadata {
                "application/vnd.github+json"
            } else if atom {
                "application/atom+xml"
            } else {
                "application/octet-stream"
            },
        );
        if archive {
            query = query.header(reqwest::header::ACCEPT_ENCODING, "identity");
            if offset > 0 {
                query = query.header(reqwest::header::RANGE, format!("bytes={offset}-"));
            }
        }
        match query.send() {
            Ok(response) if attempt == 0 && !archive && response.status().is_server_error() => {}
            Ok(response) => return Ok(response),
            Err(e) if attempt == 0 && !archive && (e.is_timeout() || e.is_connect()) => {}
            Err(e) if e.is_timeout() => return Err("连接 GitHub 超时，请重试或手动下载".into()),
            Err(_) => return Err("无法连接 GitHub，请检查网络或代理".into()),
        }
        std::thread::sleep(Duration::from_millis(320));
    }
    unreachable!()
}

fn success(response: Response) -> Result<Response> {
    match response.status() {
        StatusCode::OK => Ok(response),
        StatusCode::TOO_MANY_REQUESTS | StatusCode::FORBIDDEN => {
            Err("GitHub 请求受限，请稍后重试".into())
        }
        _ => Err(format!(
            "GitHub 请求失败（HTTP {}）",
            response.status().as_u16()
        )),
    }
}

fn metadata(response: Response) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    success(response)?
        .take(MAX_METADATA + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "无法读取发布信息")?;
    if bytes.len() as u64 > MAX_METADATA {
        return Err("发布信息过大".into());
    }
    Ok(bytes)
}

// A release-side manifest is available over the normal GitHub download
// endpoint even when the anonymous API quota for a shared network runs out.
#[derive(Deserialize)]
struct Manifest {
    asset: String,
    version: String,
    size: u64,
    sha256: String,
}

fn parse_manifest(bytes: &[u8], current: &str, tag: Option<&semver::Version>) -> Result<Check> {
    let manifest: Manifest = serde_json::from_slice(bytes).map_err(|_| "无法读取更新清单")?;
    let v = version(&manifest.version)?;
    if manifest.asset != asset_name()
        || !v.build.is_empty()
        || match tag {
            Some(expected) => *expected != v,
            None => !v.pre.is_empty(),
        }
    {
        return Err("更新清单与当前平台或发布渠道不匹配".into());
    }
    if !v.cmp_precedence(&version(current)?).is_gt() {
        return Ok(Check::Current);
    }
    Update::new(
        v,
        manifest.size,
        &manifest.sha256,
        Source::Github {
            id: None,
            // The feed does not distinguish stable and preview releases.
            // Treat these as previews and keep the stable channel on /latest.
            prerelease: tag.is_some(),
        },
    )
    .map(Check::Available)
}

pub(super) fn published() -> Result<Check> {
    published_since(VERSION)
}

fn published_since(current: &str) -> Result<Check> {
    let api = get(format!("{RELEASES}?per_page=20"), false);
    preview_or_feed(api, current, || feed_since(current))
}

fn preview_or_feed(
    response: Result<Response>,
    current: &str,
    fallback: impl FnOnce() -> Result<Check>,
) -> Result<Check> {
    match response {
        Ok(r) if !unavailable(r.status()) => parse_published(&metadata(r)?, current),
        _ => fallback(),
    }
}

fn unavailable(status: StatusCode) -> bool {
    status.is_server_error()
        || matches!(
            status,
            StatusCode::TOO_MANY_REQUESTS | StatusCode::FORBIDDEN
        )
}

// The public release feed remains available to clients on a shared API quota.
// Only accept plain version tags in top-level entries. Downloads are constructed
// from the fixed origin and our own edition, never from a link in the feed.
fn feed_since(current: &str) -> Result<Check> {
    let feed = metadata(get(format!("{WEB}.atom"), false)?)?;
    let name = asset_name().replace(".zip", ".json");
    feed_candidates(&feed, current, |tag| {
        let response = get(format!("{WEB}/download/v{tag}/{name}"), false)?;
        if response.status() == StatusCode::NOT_FOUND {
            Ok(None)
        } else {
            metadata(response).map(Some)
        }
    })
}

fn feed_candidates(
    bytes: &[u8],
    current: &str,
    mut fetch: impl FnMut(&semver::Version) -> Result<Option<Vec<u8>>>,
) -> Result<Check> {
    const ATOM: &str = "http://www.w3.org/2005/Atom";
    const INVALID: &str = "无法确认 GitHub 发布订阅源";
    let doc = roxmltree::Document::parse_with_options(
        std::str::from_utf8(bytes).map_err(|_| INVALID)?,
        roxmltree::ParsingOptions {
            nodes_limit: 8192,
            ..Default::default()
        },
    )
    .map_err(|_| INVALID)?;
    let feed = doc.root_element();
    if !feed.has_tag_name((ATOM, "feed"))
        || !feed.children().any(|node| {
            node.has_tag_name((ATOM, "link"))
                && node.attribute("rel") == Some("alternate")
                && node.attribute("href") == Some(WEB)
        })
    {
        return Err(INVALID.into());
    }
    let prefix = format!("{WEB}/tag/v");
    let mut versions: Vec<_> = feed
        .children()
        .filter(|e| e.has_tag_name((ATOM, "entry")))
        .filter_map(|e| {
            let link = e.children().find(|n| {
                n.has_tag_name((ATOM, "link")) && n.attribute("rel") == Some("alternate")
            })?;
            let raw = link.attribute("href")?.strip_prefix(&prefix)?;
            let tag = version(raw).ok()?;
            (tag.build.is_empty() && raw.len() <= 96 && tag.to_string() == raw).then_some(tag)
        })
        .collect();
    if versions.is_empty() {
        return Err(INVALID.into());
    }
    versions.sort_unstable_by(|a, b| b.cmp(a));
    versions.dedup();
    let installed = version(current)?;
    let mut missing = None;
    // Bound extra lookups when a new platform has no historical assets.
    for tag in versions
        .iter()
        .take(4)
        .take_while(|v| v.cmp_precedence(&installed).is_gt())
    {
        if let Some(bytes) = fetch(tag)? {
            return parse_manifest(&bytes, current, Some(tag));
        }
        missing.get_or_insert_with(|| format!("GitHub v{tag} 暂未提供适用于本机的更新包"));
    }
    missing.map_or(Ok(Check::Current), Err)
}

pub(super) fn latest() -> Result<Check> {
    match get(format!("{RELEASES}/latest"), false) {
        Ok(response) if response.status() == StatusCode::NOT_FOUND => Ok(Check::NoRelease),
        Ok(response) if !unavailable(response.status()) => parse(&metadata(response)?, VERSION),
        _ => {
            let name = asset_name().replace(".zip", ".json");
            let response = get(format!("{WEB}/latest/download/{name}"), false)?;
            if response.status() == StatusCode::NOT_FOUND {
                return Ok(Check::NoRelease);
            }
            parse_manifest(&metadata(response)?, VERSION, None)
        }
    }
}

pub(super) struct Download {
    response: Response,
    url: String,
    expected: u64,
    read: u64,
    retries: u8,
}

fn matching_range(value: &str, offset: u64, total: u64) -> bool {
    offset < total && value == format!("bytes {offset}-{}/{total}", total - 1)
}

impl Read for Download {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        self.read_with(out, |url, offset| request(url, true, offset))
    }
}

impl Download {
    fn read_with(
        &mut self,
        out: &mut [u8],
        resume: impl Fn(&str, u64) -> Result<Response>,
    ) -> std::io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        loop {
            match self.response.read(out) {
                Ok(n) if n != 0 || self.read == self.expected => {
                    self.read += n as u64;
                    return Ok(n);
                }
                _ if self.retries >= 2 => return Err(std::io::ErrorKind::UnexpectedEof.into()),
                _ => {}
            }
            self.retries += 1;
            // Always target the original release. Never append a 200 response
            // after a partial read. archive::prepare checks length and digest.
            let response = resume(&self.url, self.read).map_err(std::io::Error::other)?;
            let valid = if self.read == 0 {
                response.status() == StatusCode::OK
            } else {
                response.status() == StatusCode::PARTIAL_CONTENT
                    && response
                        .headers()
                        .get(reqwest::header::CONTENT_RANGE)
                        .and_then(|v| v.to_str().ok())
                        .is_some_and(|v| matching_range(v, self.read, self.expected))
            };
            if !valid {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            self.response = response;
        }
    }
}

pub(super) fn download(id: Option<u64>, version: &semver::Version, size: u64) -> Result<Download> {
    let url = format!("{WEB}/download/v{version}/{}", asset_name());
    let response = match id {
        Some(id) => get(format!("{RELEASES}/assets/{id}"), true)
            .ok()
            .filter(|r| r.status() == StatusCode::OK),
        None => None,
    };
    let response = match response {
        Some(r) => r,
        None => success(get(url.clone(), true)?)?,
    };
    Ok(Download {
        response,
        url,
        expected: size,
        read: 0,
        retries: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn resume_binds_the_first_and_last_byte_and_checks_system_proxy_exclusions() {
        assert!(matching_range("bytes 17-199/200", 17, 200));
        for bad in [
            "bytes 0-199/200",
            "bytes 17-199/201",
            "bytes 17-198/200",
            "bytes 17-199/*",
        ] {
            assert!(!matching_range(bad, 17, 200));
        }
        let sample = "  ExceptionsList : <array> {\n    0 : *.example.com\n    1 : localhost\n  }\n  HTTPSEnable : 1\n  HTTPSProxy : 127.0.0.1\n  HTTPSPort : 8888\n";
        let (proxy, exceptions) = static_proxy(sample).unwrap();
        assert_eq!(proxy, "http://127.0.0.1:8888/");
        assert_eq!(exceptions, ["example.com", "localhost"]);
        assert!(static_proxy(&sample.replace("Enable : 1", "Enable : 0")).is_none());
        assert!(static_proxy(&sample.replace("127.0.0.1", "evil.invalid/extra")).is_none());
        assert!(static_proxy(&sample.replace("8888", "0")).is_none());
    }
    fn mock_response(status: &str, extra: &str, bytes: &str) -> Response {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}/asset", listener.local_addr().unwrap());
        let raw = format!("HTTP/1.1 {status}\r\nConnection: close\r\n{extra}\r\n{bytes}");
        let sending = std::thread::spawn(move || {
            let (mut peer, _) = listener.accept().unwrap();
            let mut line = String::new();
            let mut read = BufReader::new(&mut peer);
            loop {
                line.clear();
                if read.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
            }
            peer.write_all(raw.as_bytes()).unwrap();
        });
        let data = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(4))
            .build()
            .unwrap()
            .get(endpoint)
            .send()
            .unwrap();
        sending.join().unwrap();
        data
    }

    #[test]
    fn truncated_download_resumes_only_with_the_exact_remaining_range() {
        use std::io::ErrorKind;
        let fragment = || Download {
            response: mock_response("200 OK", "Content-Length: 8\r\n", "abcd"),
            url: "https://github.com/R-Open-Source/Rift/releases/download/v1.2.3/test.zip".into(),
            expected: 8,
            read: 0,
            retries: 0,
        };
        let mut out = [0; 16];
        let mut valid = fragment();
        assert_eq!(valid.read(&mut out).unwrap(), 4);
        assert_eq!(&out[..4], b"abcd");
        let received = valid
            .read_with(&mut out[4..], |url, offset| {
                assert!(url.ends_with("/v1.2.3/test.zip"));
                assert_eq!(offset, 4);
                Ok(mock_response(
                    "206 Partial Content",
                    "Content-Length: 4\r\nContent-Range: bytes 4-7/8\r\n",
                    "efgh",
                ))
            })
            .unwrap();
        assert_eq!(received, 4);
        assert_eq!(valid.read(&mut out[8..]).unwrap(), 0);
        assert_eq!(&out[..8], b"abcdefgh");
        assert_eq!(valid.retries, 1);
        for (status, headers) in [
            ("200 OK", "Content-Length: 8\r\n"),
            ("206 Partial Content", "Content-Range: bytes 2-7/8\r\n"),
        ] {
            let mut invalid = fragment();
            assert_eq!(invalid.read(&mut out).unwrap(), 4);
            let result = invalid.read_with(&mut out[4..], |_, _| {
                Ok(mock_response(status, headers, "abcdefgh"))
            });
            assert_eq!(result.unwrap_err().kind(), ErrorKind::InvalidData);
            assert_eq!(invalid.read, 4);
        }
    }

    fn fixture() -> serde_json::Value {
        json!({"tag_name":"v1.10.0","draft":false,"prerelease":false,"assets":[
            {"name":"other-os.zip","state":"uploaded","id":50,"size":4096},
            {"name":asset_name(),"state":"uploaded","id":51,"size":100,
             "digest":format!("sha256:{}", "ae".repeat(32)),
             "browser_download_url":"https://example.invalid/untrusted"}
        ]})
    }
    fn read(data: &serde_json::Value, current: &str) -> Result<Check> {
        parse(&serde_json::to_vec(data).unwrap(), current)
    }

    #[test]
    fn checks_stable_versions_and_exact_platform_asset() {
        let mut release = fixture();
        let Check::Available(update) = read(&release, "1.9.0").unwrap() else {
            panic!()
        };
        assert_eq!(update.size(), 100);
        assert!(matches!(
            update.source,
            Source::Github {
                id: Some(51),
                prerelease: false
            }
        ));
        for current in ["1.10.0", "1.10.0+local", "2.0.0"] {
            assert!(matches!(read(&release, current), Ok(Check::Current)));
        }
        for flag in ["draft", "prerelease"] {
            let mut hidden = fixture();
            hidden[flag] = json!(true);
            assert!(matches!(read(&hidden, "0.1.0"), Ok(Check::NoRelease)));
        }
        release["tag_name"] = json!("v2.0.0-rc.1");
        assert!(matches!(read(&release, "0.1.0"), Ok(Check::NoRelease)));
        release["tag_name"] = json!("invalid");
        assert!(read(&release, "0.1.0").is_err());
    }

    #[test]
    fn manual_checks_choose_the_newest_compatible_published_version() {
        let mut preview = fixture();
        preview["prerelease"] = json!(true);
        let mut stable = fixture();
        stable["tag_name"] = json!("v1.9.0");
        let mut other = fixture();
        other["tag_name"] = json!("v2.0.0");
        other["assets"][1]["name"] = json!("foreign.zip");
        let mut draft = fixture();
        draft["tag_name"] = json!("v3.0.0");
        draft["draft"] = json!(true);
        let read = |items: serde_json::Value| {
            parse_published(&serde_json::to_vec(&items).unwrap(), "1.8.0")
        };
        let Check::Available(update) = read(json!([stable, draft, other, preview])).unwrap() else {
            panic!()
        };
        assert!(update.is_prerelease());
        assert_eq!(update.version(), "1.10.0");
        assert!(!update.is_local());
        assert!(matches!(read(json!([draft])), Ok(Check::NoRelease)));
        assert!(read(json!([other])).is_err());
        preview["tag_name"] = json!("v1.8.0");
        assert!(matches!(read(json!([preview])), Ok(Check::Current)));
        preview["tag_name"] = json!("v1.10.0-rc.1");
        preview["prerelease"] = json!(false);
        let Check::Available(rc) = read(json!([preview])).unwrap() else {
            panic!()
        };
        assert!(rc.is_prerelease());
        preview["assets"][1]["digest"] = json!(null);
        assert!(read(json!([preview, stable])).is_err());
        preview["tag_name"] = json!("some-other-product");
        let Check::Available(update) = read(json!([preview, stable])).unwrap() else {
            panic!()
        };
        assert!(!update.is_prerelease());
        assert_eq!(update.version(), "1.9.0");
        assert!(allowed(
            &Url::parse(&format!("{RELEASES}?per_page=20")).unwrap()
        ));
    }

    #[test]
    fn missing_ambiguous_or_unverified_assets_are_never_offered() {
        for (key, value) in [
            ("digest", json!(null)),
            ("digest", json!("sha256:wrong")),
            ("name", json!("unknown.zip")),
            ("size", json!(0)),
            ("size", json!(268435457)),
            ("state", json!("uploading")),
            ("id", json!(0)),
        ] {
            let mut data = fixture();
            data["assets"][1][key] = value;
            assert!(read(&data, "0.1.0").is_err(), "{key}");
        }
        let mut data = fixture();
        data["assets"][0] = data["assets"][1].clone();
        assert!(read(&data, "0.1.0").is_err());
    }

    #[test]
    fn release_manifest_only_accepts_stable_assets_for_this_platform() {
        let mut data =
            json!({"asset":asset_name(),"version":"1.2.0","size":112,"sha256":"a3".repeat(32)});
        let read =
            |d: &serde_json::Value| parse_manifest(&serde_json::to_vec(d).unwrap(), "1.1.0", None);
        assert!(matches!(
            read(&data),
            Ok(Check::Available(Update {
                source: Source::Github {
                    id: None,
                    prerelease: false
                },
                ..
            }))
        ));
        data["version"] = json!("1.0.0");
        assert!(matches!(read(&data), Ok(Check::Current)));
        data["version"] = json!("2.0.0-rc.1");
        assert!(read(&data).is_err());
        data["version"] = json!("2.0.0");
        data["asset"] = json!("other.zip");
        assert!(read(&data).is_err());
    }

    #[test]
    fn preview_feed_checks_each_tag_edition_and_digest_without_following_embedded_links() {
        let feed = format!(
            r#"<feed xmlns="http://www.w3.org/2005/Atom">
          <link rel="alternate" href="{WEB}"/>
          <entry><link rel="alternate" href="{WEB}/tag/v1.9.9"/>
            <content><link rel="alternate" href="{WEB}/tag/v100.0.0"/></content>
          </entry>
          <entry><link rel="alternate" href="{WEB}/tag/v1.10.0"/></entry>
          <entry><link rel="alternate" href="{WEB}/tag/v1.11.0"/></entry>
          <entry><link rel="alternate" href="{WEB}/tag/v1.11.0"/></entry>
          <entry><link rel="alternate" href="{WEB}/tag/v5.0.0/other"/></entry>
          <entry><link rel="alternate" href="https://example.invalid/tag/v5.0.0"/></entry>
        </feed>"#
        );
        let mut requested = Vec::new();
        let manifest =
            json!({"asset":asset_name(),"version":"1.10.0","size":112,"sha256":"b7".repeat(32)});
        let result = feed_candidates(feed.as_bytes(), "1.9.8", |v| {
            requested.push(v.to_string());
            Ok((v.minor == 10).then(|| manifest.to_string().into_bytes()))
        });
        assert_eq!(requested, ["1.11.0", "1.10.0"]);
        let Check::Available(update) = result.unwrap() else {
            panic!("missing feed update")
        };
        assert_eq!(update.version(), "1.10.0");
        assert!(matches!(
            update.source,
            Source::Github {
                id: None,
                prerelease: true
            }
        ));
        for (key, value) in [
            ("version", json!("1.10.0")),
            ("asset", json!("another-edition.zip")),
            ("sha256", json!("")),
            ("size", json!(0)),
        ] {
            let mut bad = manifest.clone();
            bad["version"] = json!("1.11.0");
            bad[key] = value;
            let result = feed_candidates(feed.as_bytes(), "1.9.8", |v| {
                assert_eq!(v.minor, 11);
                Ok(Some(bad.to_string().into_bytes()))
            });
            assert!(result.is_err(), "accepted changed {key}");
        }
        assert!(matches!(
            feed_candidates(feed.as_bytes(), "1.11.0", |_| unreachable!()),
            Ok(Check::Current)
        ));
        assert!(feed_candidates(feed.as_bytes(), "1.9.8", |_| Ok(None)).is_err());
        let wrong = feed.replacen(WEB, "https://github.com/other/repo/releases", 1);
        assert!(feed_candidates(wrong.as_bytes(), "1.0.0", |_| unreachable!()).is_err());
        let dtd = format!("<!DOCTYPE foo>{feed}");
        assert!(feed_candidates(dtd.as_bytes(), "1.0.0", |_| unreachable!()).is_err());
    }

    #[test]
    fn preview_falls_back_on_quota_and_outages_but_rejects_bad_api_metadata() {
        for status in ["403 Forbidden", "429 Too Many Requests", "502 Bad Gateway"] {
            let response = mock_response(status, "", "unavailable");
            assert!(matches!(
                preview_or_feed(Ok(response), "1.0.0", || Ok(Check::Current)),
                Ok(Check::Current)
            ));
        }
        assert!(matches!(
            preview_or_feed(Err("timeout".into()), "1.0.0", || Ok(Check::Current)),
            Ok(Check::Current)
        ));
        for status in ["200 OK", "401 Unauthorized", "404 Not Found"] {
            let response = mock_response(status, "", "invalid");
            assert!(preview_or_feed(Ok(response), "1.0.0", || unreachable!()).is_err());
        }
    }

    #[test]
    #[ignore = "requires a public preview with a matching edition manifest"]
    fn public_release_feed_resolves_the_published_manifest() {
        let Check::Available(update) = feed_since("0.0.0").unwrap() else {
            panic!("missing preview manifest")
        };
        let expected =
            std::env::var("RIFT_TEST_PREVIEW_VERSION").unwrap_or_else(|_| VERSION.into());
        assert_eq!(update.version(), expected);
        assert!(matches!(
            update.source,
            Source::Github {
                id: None,
                prerelease: true
            }
        ));
    }

    /// Post-publish smoke test. Fetch and verify the package in a disposable
    /// directory without ever installing or launching the downloaded program.
    #[test]
    #[ignore = "requires the current release to be public on GitHub"]
    fn published_package_passes_the_native_update_path() {
        use crate::update::{Progress, archive};
        let Check::Available(update) = published_since("0.0.0").unwrap() else {
            panic!("missing public release");
        };
        assert_eq!(update.version(), VERSION);
        let id = match update.source {
            Source::Github { id, .. } => id,
            #[cfg(target_os = "macos")]
            Source::Local { .. } => panic!("expected a GitHub asset"),
        };
        let dir = tempfile::tempdir().unwrap();
        let progress = Progress::default();
        let stream = download(id, &update.version, update.size()).unwrap();
        archive::prepare(stream, &update, &progress, dir.path()).unwrap();
        assert_eq!(progress.received(), update.size());
    }

    #[test]
    fn redirects_stay_on_github_https() {
        assert_eq!(WEB, format!("{}/releases", env!("CARGO_PKG_REPOSITORY")));
        for base in [WEB, RELEASES] {
            assert!(allowed(&Url::parse(&format!("{base}/latest")).unwrap()));
        }
        assert!(allowed(
            &Url::parse("https://release-assets.githubusercontent.com/a").unwrap()
        ));
        for url in [
            "https://github.com.example.com",
            "https://github.com/example/other/releases/latest",
            "https://user@github.com",
            "http://api.github.com",
            "https://localhost",
            "https://github.com:456",
        ] {
            assert!(!allowed(&Url::parse(url).unwrap()));
        }
    }
}
