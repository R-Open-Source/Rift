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

fn get(url: String, archive: bool) -> Result<Response> {
    let api_metadata = url.starts_with(RELEASES) && !archive;
    // Do not follow repository renames for release metadata. No authorization,
    // profile, terminal or machine identifiers are sent to GitHub.
    let client = Client::builder()
        .user_agent(concat!("rift/", env!("CARGO_PKG_VERSION")))
        .https_only(true)
        .redirect(Policy::custom(move |attempt| {
            if !api_metadata && attempt.previous().len() < 5 && allowed(attempt.url()) {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(if archive { 300 } else { 16 }))
        .build()
        .map_err(|_| "无法初始化安全连接")?;
    client
        .get(url)
        .header(
            ACCEPT,
            if !api_metadata {
                "application/octet-stream"
            } else {
                "application/vnd.github+json"
            },
        )
        .send()
        .map_err(|e| {
            if e.is_timeout() {
                "连接 GitHub 超时，请稍后重试".into()
            } else {
                "无法连接 GitHub，请检查网络或代理".into()
            }
        })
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

fn parse_manifest(bytes: &[u8], current: &str) -> Result<Check> {
    let manifest: Manifest = serde_json::from_slice(bytes).map_err(|_| "无法读取更新清单")?;
    let v = version(&manifest.version)?;
    if manifest.asset != asset_name() || !v.pre.is_empty() || !v.build.is_empty() {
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
            prerelease: false,
        },
    )
    .map(Check::Available)
}

pub(super) fn published() -> Result<Check> {
    published_since(VERSION)
}

fn published_since(current: &str) -> Result<Check> {
    let response = get(format!("{RELEASES}?per_page=20"), false)?;
    parse_published(&metadata(response)?, current)
}

pub(super) fn latest() -> Result<Check> {
    match get(format!("{RELEASES}/latest"), false) {
        Ok(response) if response.status() == StatusCode::NOT_FOUND => Ok(Check::NoRelease),
        Ok(response)
            if !response.status().is_server_error()
                && !matches!(
                    response.status(),
                    StatusCode::TOO_MANY_REQUESTS | StatusCode::FORBIDDEN
                ) =>
        {
            parse(&metadata(response)?, VERSION)
        }
        _ => {
            let name = asset_name().replace(".zip", ".json");
            let response = get(format!("{WEB}/latest/download/{name}"), false)?;
            if response.status() == StatusCode::NOT_FOUND {
                return Ok(Check::NoRelease);
            }
            parse_manifest(&metadata(response)?, VERSION)
        }
    }
}

pub(super) fn download(id: Option<u64>, version: &semver::Version) -> Result<Response> {
    if let Some(id) = id
        && let Ok(response) = get(format!("{RELEASES}/assets/{id}"), true)
        && !response.status().is_server_error()
        && !matches!(
            response.status(),
            StatusCode::TOO_MANY_REQUESTS | StatusCode::FORBIDDEN
        )
    {
        return success(response);
    }
    // Always bind this request to the checked version, even if another
    // release appeared during the download. The original digest still applies.
    success(get(
        format!("{WEB}/download/v{version}/{}", asset_name()),
        true,
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
        let read = |d: &serde_json::Value| parse_manifest(&serde_json::to_vec(d).unwrap(), "1.1.0");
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
        let stream = download(id, &update.version).unwrap();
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
