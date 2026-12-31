//! Actual Reign-generated server and device links, issued for this test vault.
use super::*;
use reign_client::ServerLink;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Default)]
struct Fallible {
    inner: Memory,
    deny: AtomicBool,
}
impl Vault for Fallible {
    fn read(&self, name: &str) -> Result<Option<Zeroizing<String>>> {
        self.inner.read(name)
    }
    fn write(&self, name: &str, value: Option<&str>) -> Result<()> {
        ensure!(!self.deny.load(Ordering::SeqCst), "test write refused");
        self.inner.write(name, value)
    }
}

#[tokio::test]
async fn public_key_is_stable_and_cannot_fall_back_to_a_temporary_secret() -> Result<()> {
    let v = Fallible::default();
    v.deny.store(true, Ordering::SeqCst);
    ensure!(Account::route_public_key(&v).await.is_err());
    ensure!(v.inner.0.lock().unwrap().is_empty());
    v.deny.store(false, Ordering::SeqCst);
    let (a, b) = tokio::join!(Account::route_public_key(&v), Account::route_public_key(&v));
    let a = a?;
    ensure!(a.len() == 43 && a == b?);
    let json = v.read(ROUTE_DEVICE_SLOT)?.unwrap();
    let meta: serde_json::Value = serde_json::from_str(&json)?;
    let secret: Key = serde_json::from_value(meta["secret"].clone())?;
    ensure!(B64.encode(secret) != a);
    ensure!(v.inner.0.lock().unwrap().len() == 1);
    v.write(ROUTE_DEVICE_SLOT, Some("broken"))?;
    ensure!(Account::route_public_key(&v).await.is_err());
    ensure!(v.read(ROUTE_DEVICE_SLOT)?.unwrap().as_str() == "broken");
    Ok(())
}

#[tokio::test]
async fn scanning_and_pasting_preview_the_entire_link_without_dialing() -> Result<()> {
    let v = Arc::new(Memory::default());
    let id = CLIENTS[0];
    let raw = format!("route://TEST.invalid#sha256={}", "ab".repeat(32));
    let Login::Link(action) = Login::start(id, &raw, v.clone(), false, false).await? else {
        bail!("no preview")
    };
    ensure!(!action.is_device() && action.destination() == "route://test.invalid:8788");
    ensure!(action.fingerprint() == "ab".repeat(32));
    let Login::Link(scan) = Login::preview(id, &raw, v.clone(), true)? else {
        bail!("no scan preview")
    };
    ensure!(scan.destination() == action.destination());
    for malformed in [
        "route://host",
        "route://host#other=unknown",
        "route://enc/v1/incomplete",
        "route://test.invalid#sha256=1234",
        "https://example.org",
        "rift2.local",
        &format!("{raw}#more"),
        &format!("{raw}&text=ignored"),
        &format!("{raw}\nroute://example.org"),
    ] {
        ensure!(Login::preview(id, malformed, v.clone(), false).is_err());
        if malformed.contains('#') {
            ensure!(
                Login::start(id, malformed, v.clone(), false, false)
                    .await
                    .is_err()
            );
        }
    }
    ensure!(
        Login::start(id, &raw, v.clone(), false, true)
            .await
            .is_err()
    );
    ensure!(v.0.lock().unwrap().is_empty());
    Ok(())
}

async fn preview(vault: Arc<dyn Vault>, raw: &str, sync: bool) -> Result<LinkPreview> {
    let Login::Link(item) = Login::start(CLIENTS[0], raw, vault, sync, false).await? else {
        bail!("confirmation missing")
    };
    Ok(*item)
}

pub(super) async fn roundtrip(root: &Path) -> Result<()> {
    let id = CLIENTS[0];
    let v = Arc::new(Fallible::default());
    let public = Account::route_public_key(&*v).await?;
    fs::write(root.join("recipient"), &public)?;
    signal(root, "issue-fixture").await?;
    let raw = fs::read_to_string(root.join("universal"))?;
    let first = fs::read_to_string(root.join("device-a"))?;
    let second = fs::read_to_string(root.join("device-b"))?;
    let address = std::env::var("RIFT_TEST_REIGN")?;
    let direct = preview(v.clone(), &raw, false).await?;
    ensure!(!direct.is_device() && direct.destination() == address && !direct.switching());
    ensure!(Account::last_address(&*v)?.is_none());
    let Login::Consent(consent) = direct.confirm().await? else {
        bail!("no server consent")
    };
    ensure!(consent.address() == address && consent.permissions().count() == 2);
    ensure!(Account::last_address(&*v)?.as_deref() == Some(address.as_str()));
    Login::Consent(consent).cancel().await;
    let wrong = ServerLink::new(&address, &"0".repeat(64))?.to_string();
    ensure!(
        preview(v.clone(), &wrong, false)
            .await?
            .confirm()
            .await
            .is_err()
    );
    let Login::Consent(known) = preview(v.clone(), &raw, false).await?.confirm().await? else {
        bail!("known server")
    };
    Login::Consent(known).cancel().await;

    let other = Arc::new(Memory::default());
    Account::route_public_key(&*other).await?;
    let untouched = other.read(ROUTE_DEVICE_SLOT)?.unwrap();
    ensure!(
        preview(other.clone(), &first, false)
            .await?
            .confirm()
            .await
            .is_err()
    );
    ensure!(
        other.read(ROUTE_DEVICE_SLOT)?.unwrap() == untouched
            && Account::last_address(&*other)?.is_none()
    );
    let before = v.read(ROUTE_DEVICE_SLOT)?.unwrap();
    let device = preview(v.clone(), &first, true).await?;
    ensure!(device.is_device() && device.switching() && !device.destination().contains(&address));
    let stable = format!("route://id/{}", device.destination());
    v.deny.store(true, Ordering::SeqCst);
    ensure!(device.confirm().await.is_err());
    v.deny.store(false, Ordering::SeqCst);
    ensure!(v.read(ROUTE_DEVICE_SLOT)?.unwrap() == before);
    ensure!(v.read(LOGIN)?.is_none());
    let Login::Consent(consent) = preview(v.clone(), &first, false).await?.confirm().await? else {
        bail!("missing consent")
    };
    ensure!(consent.permissions().count() == 2 && consent.address() == stable);
    let user = consent.approve("admin", password("admin")?).await?;
    ensure!(!user.sync_enabled() && !user.paired()?);
    drop(user);
    let user = Account::restore(id, v.clone())
        .await?
        .context("missing session")?;
    ensure!(user.address() == stable && !user.sync_enabled());
    user.logout().await?;
    ensure!(Account::last_address(&*v)?.as_deref() == Some(stable.as_str()));
    let step = Login::start(id, &stable, v.clone(), false, false).await?;
    ensure!(matches!(step, Login::Consent(_)));
    step.cancel().await;
    // Reopen with a newer signed configuration, then reject a valid but older one.
    let Login::Consent(auth) = preview(v.clone(), &second, true).await?.confirm().await? else {
        bail!("no updated consent")
    };
    ensure!(auth.permissions().count() == 5 && auth.address() == stable);
    let user = auth.approve("admin", password("admin")?).await?;
    ensure!(user.sync_enabled() && !user.paired()?);
    user.logout().await?;
    let committed = v.read(ROUTE_DEVICE_SLOT)?.unwrap();
    ensure!(!committed.contains(&address) && !committed.contains(&first));
    ensure!(
        preview(v.clone(), &first, false)
            .await?
            .confirm()
            .await
            .is_err()
    );
    ensure!(v.read(ROUTE_DEVICE_SLOT)?.unwrap() == committed);
    ensure!(Account::route_public_key(&*v).await? == public);
    // Switching back to a direct target does not erase either trust record.
    preview(v.clone(), &raw, false)
        .await?
        .confirm()
        .await?
        .cancel()
        .await;
    ensure!(
        preview(v.clone(), &wrong, false)
            .await?
            .confirm()
            .await
            .is_err()
    );
    ensure!(
        preview(v.clone(), &first, false)
            .await?
            .confirm()
            .await
            .is_err()
    );
    let mut record: serde_json::Value = serde_json::from_str(&committed)?;
    record["pairing"]["directory"] = serde_json::Value::Bool(true);
    v.write(ROUTE_DEVICE_SLOT, Some(&serde_json::to_string(&record)?))?;
    ensure!(
        preview(v.clone(), &second, false)
            .await?
            .confirm()
            .await
            .is_err()
    );
    Ok(())
}
