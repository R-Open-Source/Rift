use rift_link::{DeviceKey, Link};
use rift_server::{Database, RiftServer};
use std::{sync::Arc, time::Duration};

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn personal_server_pairing() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = Arc::new(Database::open(tmp.path())?);
    let server = RiftServer::start(db.clone(), "127.0.0.1:0".parse()?, None).await?;
    let url = format!("http://{}", server.address());
    let invite = db.bootstrap(&url, None)?;
    let code = invite.encode()?;
    let a = DeviceKey::pair(&code, "家里的电脑").await?;
    assert!(a.owner);
    assert!(!db.admitted(invite.id())?);
    assert!(db.bootstrap(&url, None).is_err());
    let owner = Link::start(a, true, Arc::new(|| {})).await?;
    let second_code = owner.invite().await?;
    let b = DeviceKey::pair(&second_code, "笔记本").await?;
    assert!(!b.owner);
    let viewer = Link::start(b.clone(), true, Arc::new(|| {})).await?;
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if owner
                .directory()
                .peers
                .iter()
                .any(|p| p.name == "笔记本" && p.online)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            owner.refresh();
        }
    })
    .await?;
    assert!(viewer.invite().await.is_err());
    assert!(viewer.revoke(owner.device().id()).await.is_err());
    owner.revoke(b.id()).await?;
    assert!(!db.admitted(b.id())?);
    assert_eq!(db.devices()?.len(), 1);
    owner.close();
    viewer.close();
    server.shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 3)]
async fn server_reflects_only_authenticated_datagram_paths() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = Arc::new(Database::open(tmp.path())?);
    let local = "127.0.0.1:0".parse()?;
    let server = RiftServer::start(db.clone(), local, Some(local)).await?;
    let invite = db.bootstrap(
        &format!("http://{}", server.address()),
        Some(server.udp_address().unwrap().port()),
    )?;
    let a = DeviceKey::pair(&invite.encode()?, "映射测试").await?;
    let link = Link::start(a, false, Arc::new(|| {})).await?;
    tokio::time::timeout(Duration::from_secs(12), async {
        while !link.directory().udp_observed {
            tokio::time::sleep(Duration::from_millis(150)).await;
            link.refresh();
        }
    })
    .await?;
    let b = DeviceKey::pair(&link.invite().await?, "仅中继").await?;
    let viewer = Link::start(b, true, Arc::new(|| {})).await?;
    tokio::time::timeout(Duration::from_secs(12), async {
        while !viewer.directory().connected {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await?;
    assert!(!viewer.directory().udp_observed);
    viewer.close();
    link.close();
    server.shutdown().await?;
    Ok(())
}
