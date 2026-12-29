//! Driven by tools/test_reign.py, against a disposable, real Reign process.
use super::*;
use rift_core::{ConnectionConfig, ConnectionProfile, SshAuth, SshConfig};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

#[derive(Default)]
struct Memory(std::sync::Mutex<HashMap<String, Zeroizing<String>>>);
impl Vault for Memory {
    fn read(&self, k: &str) -> Result<Option<Zeroizing<String>>> {
        Ok(self.0.lock().unwrap().get(k).cloned())
    }
    fn write(&self, k: &str, value: Option<&str>) -> Result<()> {
        let mut map = self.0.lock().unwrap();
        if let Some(v) = value {
            map.insert(k.to_owned(), Zeroizing::new(v.to_owned()));
        } else {
            map.remove(k);
        }
        Ok(())
    }
}

async fn login(id: &'static str, vault: Arc<Memory>, person: &str, code: bool) -> Result<Account> {
    let origin = std::env::var("RIFT_TEST_REIGN")?;
    let path = PathBuf::from(std::env::var("RIFT_TEST_DATA")?);
    Account::login(id, &origin, vault, code, |url, user_code| {
        fs::write(
            path.join("new"),
            serde_json::to_vec(&(person, url, user_code))?,
        )?;
        fs::rename(path.join("new"), path.join("request"))?;
        Ok(())
    })
    .await
}

async fn apply(app: &Account, store: &mut ProfileStore) -> Result<u64> {
    let SyncResult::Applied {
        library, revision, ..
    } = app.sync(store, None).await?
    else {
        bail!("unexpected conflict")
    };
    *store = library;
    Ok(revision)
}
fn profile(i: usize) -> ConnectionProfile {
    let mut p = ConnectionProfile::new(
        format!("ssh-{i}"),
        format!("synthetic-host-{i}"),
        ConnectionConfig::Ssh(SshConfig {
            host: format!("server-{i}.invalid"),
            port: 22,
            username: "example".into(),
            auth: SshAuth::PrivateKey {
                key_path: PathBuf::from("/private-key/never-upload"),
                has_passphrase: true,
            },
            ..Default::default()
        }),
    );
    p.notes = "only-on-source".into();
    p
}

async fn signal(root: &Path, name: &str) -> Result<()> {
    fs::write(root.join(name), [])?;
    tokio::time::timeout(Duration::from_secs(90), async {
        while root.join(name).exists() {
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
    })
    .await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires tools/test_reign.py and a disposable Reign instance"]
async fn cross_device() -> Result<()> {
    let root = PathBuf::from(std::env::var("RIFT_TEST_DATA")?);
    let cache = Arc::new(Memory::default());
    let empty = ProfileStore::new_in_memory();
    let a = login(CLIENTS[0], cache.clone(), "admin", false).await?;
    ensure!(!a.paired()? && !a.initialized() && a.sync(&empty, None).await.is_err());
    let initial = a.pair("owner-desk", None).await?;
    ensure!(a.initialized() && a.pair("again", None).await.is_err());
    ensure!(initial.devices.len() == 1 && initial.devices[0].owner && initial.revision == 0);
    let mut local = ProfileStore::with_starter_profiles();
    for i in 0..420 {
        local.add(profile(i))?;
    }
    local.create_group("dev-group")?;
    ensure!(apply(&a, &mut local).await? == 1);
    let code = a.invite().await?;
    let other = login(CLIENTS[2], Arc::default(), "member", false).await?;
    ensure!(other.fingerprint() != a.fingerprint());
    ensure!(other.pair("wrong-user", Some(&code)).await.is_err());
    other.pair("separate", None).await?;
    let mut separate = ProfileStore::new_in_memory();
    ensure!(apply(&other, &mut separate).await? == 0 && separate.profiles().is_empty());
    let mut p = profile(1);
    p.name = "not the same machine".into();
    separate.add(p)?;
    ensure!(apply(&other, &mut separate).await? == 1);
    let b = login(CLIENTS[1], Arc::default(), "admin", true).await?;
    ensure!(b.initialized() && b.pair("unauthorised", None).await.is_err());
    let devices = b.pair("guest-phone", Some(&code)).await?;
    ensure!(devices.devices.len() == 2 && devices.revision == 1);
    let guest = devices
        .devices
        .iter()
        .find(|p| p.this_device && !p.owner)
        .unwrap()
        .id;
    ensure!(b.invite().await.is_err());
    let c = login(CLIENTS[2], Arc::default(), "admin", false).await?;
    ensure!(c.pair("replay", Some(&code)).await.is_err());
    let mut peer = ProfileStore::new_in_memory();
    ensure!(apply(&b, &mut peer).await? == 1 && peer.profiles().len() == 420);
    let p = peer.get("ssh-1").unwrap();
    ensure!(p.notes.is_empty() && p.name == "synthetic-host-1");
    ensure!(matches!(&p.config,ConnectionConfig::Ssh(cfg) if matches!(cfg.auth,SshAuth::Agent)));
    ensure!(peer.groups().contains("dev-group"));
    peer.remove("ssh-2")?;
    let SyncResult::Review(review) = b.sync(&peer, None).await? else {
        bail!("deletion not confirmed")
    };
    ensure!(review.deletions == 1);
    let SyncResult::Applied { revision: 2, .. } =
        b.sync(&peer, Some((review, Prefer::Local))).await?
    else {
        bail!("deletion not accepted")
    };
    let SyncResult::Review(review) = a.sync(&local, None).await? else {
        bail!("unexpected overwrite")
    };
    let SyncResult::Applied { library, .. } = a.sync(&local, Some((review, Prefer::Cloud))).await?
    else {
        bail!("merge not confirmed")
    };
    local = library;
    ensure!(local.get("ssh-2").is_none() && local.get("ssh-1").unwrap().notes == "only-on-source");
    drop(a);
    let a = Account::restore(CLIENTS[0], cache.clone()).await?.unwrap();
    ensure!(a.directory().await?.revision == 2);
    ensure!(a.remove(guest).await?.devices.len() == 1 && b.sync(&peer, None).await.is_err());
    let err = b
        .directory()
        .await
        .err()
        .context("revoked device retained access")?;
    ensure!(device_rejected(&err), "unexpected device failure: {err}");
    let new_code = a.invite().await?;
    ensure!(b.pair("guest-phone", Some(&new_code)).await?.devices.len() == 2);
    b.leave().await?;
    ensure!(!b.paired()?);
    if std::env::var("RIFT_TEST_LIFECYCLE").as_deref() == Ok("1") {
        for op in ["upgrade", "rollback", "failed"] {
            signal(&root, op).await?;
            ensure!(a.directory().await?.revision == 2 && apply(&a, &mut local).await? == 2);
        }
    }
    signal(&root, "readonly").await?;
    ensure!(a.directory().await?.revision == 2);
    let mut later = local.clone();
    later.add(profile(500))?;
    ensure!(a.sync(&later, None).await.is_err());
    signal(&root, "writable").await?;
    signal(&root, "backup").await?;
    ensure!(apply(&a, &mut later).await? == 3);
    signal(&root, "restore").await?;
    ensure!(
        a.directory().await.is_err(),
        "restoring the backup must revoke authorization"
    );
    drop(a);
    let a = login(CLIENTS[0], cache.clone(), "admin", false).await?;
    ensure!(a.directory().await?.revision == 2 && apply(&a, &mut local).await? == 2);
    ensure!(
        a.sync(&later, None).await.is_err(),
        "client must detect a rolled back revision"
    );
    other.logout().await?;
    ensure!(other.directory().await.is_err());
    c.logout().await?;
    b.logout().await?;
    signal(&root, "restart").await?;
    ensure!(
        a.directory().await.is_err(),
        "old grant survived explicit revocation"
    );
    drop(a);
    let a = login(CLIENTS[0], cache.clone(), "admin", false).await?;
    ensure!(a.directory().await?.revision == 2 && apply(&a, &mut local).await? == 2);
    a.logout().await?;
    ensure!(cache.read(LOGIN)?.is_none() && Account::restore(CLIENTS[0], cache).await?.is_none());
    Ok(())
}
