use anyhow::{Result, bail};
use rift_core::{ConnectionConfig, ConnectionProfile, ProfileStore, SshConfig};
use rift_link::{
    DeviceKey, Link,
    sync::{Prefer, SyncResult},
};
use rift_server::{Database, RiftServer};
use std::sync::Arc;

fn profile(id: &str) -> ConnectionProfile {
    ConnectionProfile::new(
        id,
        format!("主机 {id}"),
        ConnectionConfig::Ssh(SshConfig {
            host: format!("{id}.private.example"),
            username: "tester".into(),
            ..Default::default()
        }),
    )
}
fn apply(result: SyncResult) -> Result<ProfileStore> {
    match result {
        SyncResult::Applied { library, .. } => Ok(library),
        SyncResult::Review(_) => bail!("unexpected conflict"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn sealed_sync_merges_conflicts_and_survives_restart() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let data = tmp.path().join("server");
    let db = Arc::new(Database::open(&data)?);
    let server = RiftServer::start(db.clone(), "127.0.0.1:0".parse()?, None).await?;
    let addr = server.address();
    let invite = db.bootstrap(&format!("http://{addr}"), None)?;
    let first = DeviceKey::pair(&invite.encode()?, "电脑 A").await?;
    let a = Link::start(first.clone(), true, Arc::new(|| {})).await?;
    let peer = DeviceKey::pair(&a.invite().await?, "电脑 B").await?;
    let b = Link::start(peer.clone(), true, Arc::new(|| {})).await?;

    let path = tmp.path().join("client.toml");
    let mut local = ProfileStore::load_or_default(&path)?;
    local.add(profile("alpha"))?;
    local.create_group("内部项目")?;
    local = apply(a.sync(&local, None).await?)?;
    local.save()?;
    local = ProfileStore::load_from_path(path)?;
    let mut right = ProfileStore::with_starter_profiles();
    right.add(profile("bravo"))?;
    right = apply(b.sync(&right, None).await?)?;
    assert!(right.get("alpha").is_some() && right.groups().contains("内部项目"));
    local = apply(a.sync(&local, None).await?)?;
    assert!(local.get("bravo").is_some());
    assert_eq!(local.sync_index().unwrap().revision, 2);
    let mut primary = profile("alpha");
    primary.name = "在 A 改的".into();
    local.upsert(primary)?;
    let mut secondary = profile("alpha");
    secondary.name = "在 B 改的".into();
    right.upsert(secondary)?;
    local = apply(a.sync(&local, None).await?)?;
    let SyncResult::Review(review) = b.sync(&right, None).await? else {
        bail!("lost a concurrent change")
    };
    assert_eq!(review.names, ["在 B 改的"]);
    right = apply(b.sync(&right, Some((review, Prefer::Cloud))).await?)?;
    assert_eq!(right.get("alpha").unwrap().name, "在 A 改的");
    local.remove("bravo")?;
    let SyncResult::Review(review) = a.sync(&local, None).await? else {
        bail!("silent deletion")
    };
    assert_eq!(review.deletions, 1);
    apply(a.sync(&local, Some((review, Prefer::Local))).await?)?;
    let SyncResult::Review(review) = b.sync(&right, None).await? else {
        bail!("silent device deletion")
    };
    let synced = apply(b.sync(&right, Some((review, Prefer::Cloud))).await?)?;
    assert!(synced.get("bravo").is_none());
    assert!(synced.get("local-default").is_some());

    a.close();
    b.close();
    server.shutdown().await?;
    drop(db);
    for file in std::fs::read_dir(&data)? {
        let bytes = std::fs::read(file?.path())?;
        for text in ["alpha.private.example", "在 A 改的", "内部项目", "电脑 A"] {
            assert!(
                !bytes.windows(text.len()).any(|w| w == text.as_bytes()),
                "leaked {text}"
            );
        }
    }
    let db = Arc::new(Database::open(&data)?);
    assert_eq!(db.id(), first.server.id);
    let restarted = RiftServer::start(db, addr, None).await?;
    let b = Link::start(DeviceKey::load(&peer.store()?)?, true, Arc::new(|| {})).await?;
    let restored = apply(b.sync(&ProfileStore::new_in_memory(), None).await?)?;
    assert_eq!(restored.get("alpha").unwrap().name, "在 A 改的");
    b.close();
    restarted.shutdown().await?;
    Ok(())
}
