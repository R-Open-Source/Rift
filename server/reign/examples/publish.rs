//! Maintainer tool. The private key never enters a file, an argument, or CI.
//! Install the binary once at a fixed path before invoking "init".
#[cfg(target_os = "macos")]
mod signer {
    use anyhow::{Context, Result, bail, ensure};
    use reign_package::{Catalog, Entry, hash, pack, public, unpack};
    use ring::{rand::SystemRandom, signature::Ed25519KeyPair};
    use security_framework::os::macos::keychain::SecKeychain;
    use std::{
        fs,
        io::Write,
        path::Path,
        time::{SystemTime, UNIX_EPOCH},
    };

    const SERVICE: &str = "org.ropensource.rift.reign.publisher";
    const ACCOUNT: &str = "rift-service-v1";
    const PLATFORMS: [&str; 2] = ["linux-amd64", "linux-arm64"];

    fn key(chain: &SecKeychain) -> Result<Ed25519KeyPair> {
        let (bytes, _) = chain.find_generic_password(SERVICE, ACCOUNT)?;
        Ed25519KeyPair::from_pkcs8(bytes.as_ref()).map_err(|_| anyhow::anyhow!("密钥不可用"))
    }

    fn write(path: &Path, bytes: &[u8]) -> Result<()> {
        let mut out = fs::File::create_new(path)?;
        out.write_all(bytes)?;
        out.sync_all()?;
        println!("{}  {}", hash(bytes), path.display());
        Ok(())
    }

    fn publish(key: &Ed25519KeyPair, src: &Path, builds: &Path, out: &Path) -> Result<()> {
        let signer = public(key);
        ensure!(
            fs::read_to_string(src.join("publisher.pub"))?.trim() == signer,
            "签名身份不符"
        );
        let manifest = fs::read(src.join("service.toml"))?;
        let clients = fs::read(src.join("clients.toml"))?;
        let mut releases = Vec::new();
        let mut pending = Vec::new();
        for platform in PLATFORMS {
            let input = builds.join(platform).join("rift-reign-server");
            ensure!(
                input.symlink_metadata()?.is_file(),
                "服务程序必须是常规文件"
            );
            let binary = fs::read(input)?;
            let data = pack(key, platform, &manifest, &clients, &binary)?;
            let package = unpack(&data, std::slice::from_ref(&signer))?;
            let info = package.info;
            ensure!(
                info.manifest.manifest_version == 3
                    && info.manifest.data_version == 2
                    && info.clients.iter().all(|c| c.native_login)
                    && info.manifest.app_id == "rift"
                    && info.id() == "rift"
                    && info.manifest.isolation == "personal"
                    && info.platform == platform
                    && !info.requires_loader
                    && package.executable == binary
                    && info.clients.len() == 3
                    && info.clients.iter().all(|c| matches!(
                        c.id.as_str(),
                        "rift-desktop" | "rift-ios" | "rift-android"
                    )),
                "服务身份、平台或可执行文件不符"
            );
            let m = info.manifest;
            let file = format!("rift-{}-{platform}.reign", m.release);
            pending.push((out.join(&file), data));
            releases.push(Entry {
                id: m.service_id,
                name: m.name,
                release: m.release,
                platform: info.platform,
                file,
                sha256: info.digest,
                length: info.package_bytes,
            });
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let catalog = Catalog {
            sequence: now,
            expires_at: i64::try_from(now)? + 90 * 86400,
            releases,
        };
        let bytes = catalog.encode(key)?;
        let checked = Catalog::decode(&bytes, &[signer])?;
        ensure!(checked.releases.len() == PLATFORMS.len(), "目录校验失败");
        pending.push((out.join("catalog.rgi"), bytes));
        for (path, _) in &pending {
            ensure!(!path.try_exists()?, "不覆盖已发布的文件");
        }
        for (path, data) in pending {
            write(&path, &data)?;
        }
        Ok(())
    }

    pub(super) fn run() -> Result<()> {
        let args: Vec<_> = std::env::args_os().skip(1).collect();
        let chain = SecKeychain::default()?;
        match args.as_slice() {
            [cmd] if cmd == "init" => {
                let data = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new())
                    .map_err(|_| anyhow::anyhow!("无法创建发布密钥"))?;
                // The legacy macOS keychain is local. Add fails on duplicate,
                // unlike a set/update operation which could silently rotate it.
                chain
                    .add_generic_password(SERVICE, ACCOUNT, data.as_ref())
                    .context("无法创建密钥，不会覆盖已有密钥")?;
                println!("{}", public(&key(&chain)?));
            }
            [cmd] if cmd == "public" => println!("{}", public(&key(&chain)?)),
            [cmd, src, builds, out] if cmd == "publish" => publish(
                &key(&chain)?,
                Path::new(src),
                Path::new(builds),
                Path::new(out),
            )?,
            _ => bail!("用法为 init、public 或 publish server/reign 构建目录 输出目录"),
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
fn main() -> anyhow::Result<()> {
    signer::run()
}

#[cfg(not(target_os = "macos"))]
fn main() -> anyhow::Result<()> {
    anyhow::bail!("仅在发布 Mac 上运行")
}
