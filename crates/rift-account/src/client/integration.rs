//! Driven by tools/test_reign.py, against a disposable, real Reign process.
mod link_tests;
use super::*;
use rift_core::{ConnectionConfig, ConnectionProfile, SshAuth, SshConfig};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

#[derive(Default)]
struct Memory(
    std::sync::Mutex<HashMap<String, Zeroizing<String>>>,
    std::sync::Mutex<Option<String>>,
);
impl Vault for Memory {
    fn read(&self, k: &str) -> Result<Option<Zeroizing<String>>> {
        ensure!(
            self.1.lock().unwrap().as_deref() != Some(k),
            "fixture vault locked"
        );
        Ok(self.0.lock().unwrap().get(k).cloned())
    }
    fn write(&self, k: &str, value: Option<&str>) -> Result<()> {
        ensure!(
            self.1.lock().unwrap().as_deref() != Some(&format!("write:{k}")),
            "fixture vault locked"
        );
        let mut map = self.0.lock().unwrap();
        if let Some(v) = value {
            map.insert(k.to_owned(), Zeroizing::new(v.to_owned()));
        } else {
            map.remove(k);
        }
        Ok(())
    }
}

fn password(user: &str) -> Result<Zeroizing<String>> {
    let path = PathBuf::from(std::env::var("RIFT_TEST_DATA")?);
    Ok(Zeroizing::new(fs::read_to_string(
        path.join(format!("{user}.secret")),
    )?))
}

async fn request(id: &'static str, vault: Arc<Memory>, sync: bool) -> Result<Authorization> {
    let origin = std::env::var("RIFT_TEST_REIGN")?;
    let pin = std::env::var("RIFT_TEST_PIN")?;
    let consent = match Login::start(id, &origin, vault, sync, false).await? {
        Login::Verify(candidate) => {
            ensure!(candidate.fingerprint() == pin);
            candidate.verify(&pin).await?
        }
        existing => existing,
    };
    let Login::Consent(auth) = consent else {
        bail!("missing native consent")
    };
    ensure!(auth.address() == origin && !auth.app_name().is_empty());
    let scopes: Vec<_> = auth.permissions().map(|(scope, _)| scope).collect();
    ensure!(
        scopes.contains(&"profile")
            && scopes.contains(&"offline_access")
            && scopes.len() == if sync { 5 } else { 2 }
    );
    Ok(*auth)
}
async fn login(id: &'static str, vault: Arc<Memory>, person: &str) -> Result<Account> {
    request(id, vault, true)
        .await?
        .approve(person, password(person)?)
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "uses tools/test_reign.py with the admin Portal stopped"]
async fn native_without_portal() -> Result<()> {
    let vault = Arc::new(Memory::default());
    let origin = std::env::var("RIFT_TEST_REIGN")?;
    let id = CLIENTS[0];
    for invalid in [
        "http://localhost:8780",
        "route://user@host:8788",
        "route://host/path",
        "route://host?q",
        "route://host#f",
    ] {
        ensure!(
            Login::start(id, invalid, vault.clone(), false, false)
                .await
                .is_err()
        );
    }
    let Login::Verify(candidate) = Login::start(id, &origin, vault.clone(), false, false).await?
    else {
        bail!("pin required")
    };
    ensure!(candidate.verify(&"0".repeat(64)).await.is_err());
    ensure!(vault.0.lock().unwrap().is_empty());
    let auth = request(id, vault.clone(), false).await?;
    ensure!(
        links::stored(id, &*vault, &origin)
            .await?
            .context("no saved direct record")?
            .begin(&["profile", "rift:terminal"])
            .await
            .is_err()
    );
    Login::Consent(Box::new(auth)).cancel().await;
    ensure!(vault.read(LOGIN)?.is_none());
    let who = Arc::new(
        request(id, vault.clone(), false)
            .await?
            .approve("admin", password("admin")?)
            .await?,
    );
    ensure!(!who.sync_enabled() && !who.paired()? && who.directory().await.is_err());
    ensure!(Account::restore(CLIENTS[2], vault.clone()).await.is_err());
    let Login::Consent(consent) = Login::enable_sync(who.clone()).await? else {
        bail!("sync consent required")
    };
    ensure!(consent.permissions().count() == 5);
    let mut a = consent.approve("admin", password("admin")?).await?;
    ensure!(a.sync_enabled() && !a.paired()?);
    let auth = a.auth.lock().await;
    let stored = vault.read(LOGIN)?.unwrap();
    let grant = auth.as_ref().unwrap();
    let live = a.client.connect(&grant.tokens).await?;
    drop(auth);
    a.auth.lock().await.as_mut().unwrap().renew = Instant::now();
    // No listener is ever opened at this address. A refused connection
    // before login.refresh is safe to retry with the same saved token.
    let offline = std::net::UdpSocket::bind(("127.0.0.1", 0))?;
    let pinned = a
        .client
        .server()
        .with_address(&format!("route://{}", offline.local_addr()?))?;
    let previous = std::mem::replace(&mut a.client, NativeClient::new(pinned, id)?.tcp_only(true));
    let mut stub: serde_json::Value = serde_json::from_str(&stored)?;
    stub["address"] = serde_json::json!(a.client.server().address());
    vault.write(LOGIN, Some(&stub.to_string()))?;
    let err = a.session().await.err().context("expected offline")?;
    ensure!(
        channel_unavailable(&err),
        "expected pre-channel failure, got {err}"
    );
    ensure!(
        a.auth.lock().await.is_some()
            && stub == serde_json::from_str::<serde_json::Value>(&vault.read(LOGIN)?.unwrap())?
    );
    ensure!(!channel_unavailable(&anyhow::Error::new(
        reign_client::route::Code::Unavailable
    )));
    a.client = previous;
    vault.write(LOGIN, Some(&stored))?;
    let open = || async { a.session().await.map(drop) };
    // A refusal before a refresh goes on the wire must be retryable without
    // making the user sign in or generating a second login grant.
    for denied in [LOGIN.into(), format!("write:{LOGIN}")] {
        *vault.1.lock().unwrap() = Some(denied);
        ensure!(open().await.is_err());
        *vault.1.lock().unwrap() = None;
        ensure!(a.auth.lock().await.is_some() && *stored == *vault.read(LOGIN)?.unwrap());
    }
    let (first, second) = tokio::join!(open(), open());
    first?;
    second?;
    ensure!(*stored != *vault.read(LOGIN)?.unwrap());
    a.client
        .reauthenticate(&live, &a.auth.lock().await.as_ref().unwrap().tokens)
        .await?;
    live.close();
    let fresh = vault.read(LOGIN)?.unwrap();
    *vault.1.lock().unwrap() = Some(a.slot());
    ensure!(Account::restore(id, vault.clone()).await.is_err());
    *vault.1.lock().unwrap() = None;
    ensure!(*fresh == *vault.read(LOGIN)?.unwrap());
    drop(a);
    let restored = Account::restore(id, vault.clone())
        .await?
        .context("no restored grant")?;
    ensure!(restored.sync_enabled() && restored.issuer() != origin);
    restored.logout().await?;
    ensure!(vault.read(LOGIN)?.is_none());
    ensure!(restored.directory().await.is_err());
    Ok(())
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
    link_tests::roundtrip(&root).await?;
    let cache = Arc::new(Memory::default());
    let empty = ProfileStore::new_in_memory();
    let a = login(CLIENTS[0], cache.clone(), "admin").await?;
    ensure!(!a.paired()? && !a.initialized() && a.sync(&empty, None).await.is_err());
    let initial = a.pair("owner-desk", None).await?;
    ensure!(a.initialized() && a.pair("again", None).await.is_err());
    ensure!(initial.devices.len() == 1 && initial.devices[0].owner && initial.revision == 0);
    let mut local = ProfileStore::with_starter_profiles();
    for i in 0..420 {
        local.add(profile(i))?;
    }
    local.create_group("dev-group")?;
    let mut credentials = Credentials::default();
    credentials.logins.insert(
        "ssh-1".into(),
        Secret {
            password: "fixture-login-password".into(),
            username: String::new(),
            token: String::new(),
        },
    );
    credentials.identities.insert(
        "test-bucket".into(),
        SharedLogin {
            name: "shared-credentials".into(),
            username: String::new(),
            protocol: rift_core::ProtocolKind::S3,
            secret: Some(Secret {
                username: "fixture-access-id".into(),
                password: "fixture-storage-secret".into(),
                token: "fixture-session-token".into(),
            }),
        },
    );
    let SyncResult::Applied {
        library,
        revision: 1,
        ..
    } = a
        .sync_saved(SyncInput::saved(&local, &credentials, false), None)
        .await?
    else {
        bail!("initial credential sync was not acknowledged")
    };
    local = library;
    let code = a.invite().await?;
    let other = login(CLIENTS[2], Arc::default(), "member").await?;
    ensure!(other.fingerprint() != a.fingerprint());
    ensure!(other.pair("wrong-user", Some(&code)).await.is_err());
    other.pair("separate", None).await?;
    let mut separate = ProfileStore::new_in_memory();
    ensure!(apply(&other, &mut separate).await? == 0 && separate.profiles().is_empty());
    let mut p = profile(1);
    p.name = "not the same machine".into();
    separate.add(p)?;
    ensure!(apply(&other, &mut separate).await? == 1);
    let b = login(CLIENTS[1], Arc::default(), "admin").await?;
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
    let c = login(CLIENTS[2], Arc::default(), "admin").await?;
    ensure!(c.pair("replay", Some(&code)).await.is_err());
    let mut peer = ProfileStore::new_in_memory();
    ensure!(apply(&b, &mut peer).await? == 1 && peer.profiles().len() == 420);
    let (_, saved, rev) = b.pull_saved(false).await?;
    ensure!(*saved == credentials && rev == 1);
    let (_, isolated, _) = other.pull_saved(true).await?;
    ensure!(isolated.is_empty());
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
    // Simulate a v2 keychain with an unchanged Reign service identity.
    let previous_slot = format!("device-{}-{}", a.namespace, a.fingerprint());
    let scoped = a.slot();
    let member = cache.read(&scoped)?.unwrap();
    cache.write(&previous_slot, Some(&member))?;
    cache.write(&scoped, None)?;
    drop(a);
    let a = Account::restore(CLIENTS[0], cache.clone()).await?.unwrap();
    ensure!(a.paired()? && cache.read(&previous_slot)?.is_some() && cache.read(&scoped)?.is_some());
    ensure!(a.directory().await?.revision == 2);
    ensure!(a.remove(guest).await?.devices.len() == 1 && b.sync(&peer, None).await.is_err());
    let err = b
        .directory()
        .await
        .err()
        .context("revoked device retained access")?;
    ensure!(device_rejected(&err), "unexpected device failure: {err}");
    ensure!(b.pull_saved(true).await.is_err());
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
    let a = login(CLIENTS[0], cache.clone(), "admin").await?;
    ensure!(a.directory().await?.revision == 2 && apply(&a, &mut local).await? == 2);
    ensure!(
        a.sync(&later, None).await.is_err(),
        "client must detect a rolled back revision"
    );
    let (_, restored, rev) = a.pull_saved(true).await?;
    ensure!(
        *restored == credentials && rev == 2,
        "restored encrypted credentials changed"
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
    let a = login(CLIENTS[0], cache.clone(), "admin").await?;
    ensure!(a.directory().await?.revision == 2 && apply(&a, &mut local).await? == 2);
    a.logout().await?;
    ensure!(cache.read(LOGIN)?.is_none() && Account::restore(CLIENTS[0], cache).await?.is_none());
    Ok(())
}
