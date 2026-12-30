use super::*;
use address::MobileLogin;

type Secrets = Arc<Mutex<std::collections::HashMap<String, Zeroizing<String>>>>;
struct Device(Secrets);
impl AccountStorage for Device {
    fn read_slot(&self, slot: String) -> Option<String> {
        Some(
            self.0
                .lock()
                .ok()?
                .get(&slot)
                .map(|v| v.to_string())
                .unwrap_or_default(),
        )
    }
    fn write_slot(&self, slot: String, value: Option<String>) -> bool {
        let mut secrets = self.0.lock().unwrap();
        if let Some(v) = value {
            secrets.insert(slot, Zeroizing::new(v));
        } else {
            secrets.remove(&slot);
        }
        true
    }
}

fn authorize(a: &MobileAccount, url: String, sync: bool) -> Result<AccountInfo, MobileError> {
    let mut next = a.begin_login(url, sync, false)?;
    if next.verify {
        assert!(next.permissions.is_empty());
        assert!(a.approve_login("admin".into(), "not-sent".into()).is_err());
        next = a.verify_server(std::env::var("RIFT_TEST_PIN").unwrap())?;
    }
    assert!(!next.verify && (1..=120000).contains(&next.expires_ms));
    assert_eq!(next.permissions.len(), if sync { 5 } else { 2 });
    let root = std::path::PathBuf::from(std::env::var("RIFT_TEST_DATA").unwrap());
    a.approve_login(
        "admin".into(),
        std::fs::read_to_string(root.join("admin.secret")).unwrap(),
    )
}

#[test]
#[ignore = "real service, native consent and two isolated stores via tools/test_reign.py"]
fn mobile_sync() -> Result<(), MobileError> {
    let url = std::env::var("RIFT_TEST_REIGN").unwrap();
    let secrets = Secrets::default();
    let a = MobileAccount::new(Box::new(Device(secrets.clone())));
    assert!(a.resume()?.is_none() && a.sync_addresses(vec![], false, false, None).is_err());
    assert!(a.begin_login(url.clone(), false, false)?.verify);
    a.cancel_login();
    assert!(
        a.verify_server(std::env::var("RIFT_TEST_PIN").unwrap())
            .is_err()
    );
    let initial = authorize(&a, url.clone(), false)?;
    assert!(!initial.sync_enabled && !initial.paired);
    assert!(a.join("Not allowed".into(), None).is_err());
    let granted = authorize(&a, url.clone(), true)?;
    assert!(granted.sync_enabled && !granted.paired);
    assert!(a.join("owner-desk".into(), None)?.owner);
    let item = Address {
        label: "synthetic-host".into(),
        host: "server-1.invalid".into(),
        user: "tester".into(),
        port: 2222,
        login: Some(MobileLogin::new(
            "fixture-mobile-login".into(),
            String::new(),
            String::new(),
            String::new(),
        )),
    };
    assert_eq!(
        a.sync_addresses(vec![item.clone()], true, false, None)?
            .uploaded,
        1
    );
    let invite = a.invite()?;
    drop(a);
    let a = MobileAccount::new(Box::new(Device(secrets)));
    assert!(a.resume()?.unwrap().owner);
    let mut b = MobileAccount::new(Box::new(Device(Secrets::default())));
    Arc::get_mut(&mut b).unwrap().client = "rift-ios";
    assert!(authorize(&b, url, true)?.initialized);
    let d = b.join("guest-phone".into(), Some(invite))?;
    assert!(d.paired && !d.owner);
    let book = b.sync_addresses(vec![], false, false, None)?;
    assert_eq!(book.uploaded, 0);
    assert_eq!(book.hosts[0].port, 2222);
    assert_eq!(
        b.sync_addresses(vec![item.clone()], true, false, None)?
            .uploaded,
        0
    );
    assert!(
        book.hosts[0]
            .login
            .as_ref()
            .is_some_and(|v| v.password() == "fixture-mobile-login" && v.private_key().is_empty())
    );
    // Generate only a disposable test key; no system identities or user
    // account storage are available to either simulated phone.
    use ssh_key::{Algorithm, LineEnding, PrivateKey, getrandom::SysRng, rand_core::UnwrapErr};
    let key = PrivateKey::random(&mut UnwrapErr(SysRng), Algorithm::Ed25519)
        .unwrap()
        .encrypt(&mut SysRng, b"fixture-key-passphrase")
        .unwrap()
        .to_openssh(LineEnding::LF)
        .unwrap();
    let mut with_key = item.clone();
    with_key.login = Some(MobileLogin::new(
        "fixture-mobile-login".into(),
        key.to_string(),
        "fixture-key-passphrase".into(),
        String::new(),
    ));
    assert_eq!(
        a.sync_addresses(vec![with_key.clone()], true, false, None)?
            .uploaded,
        0
    );
    assert_eq!(
        a.sync_addresses(vec![with_key], true, true, None)?.uploaded,
        1
    );
    let opted_out = b.sync_addresses(vec![], false, false, None)?;
    assert!(
        opted_out.hosts[0]
            .login
            .as_ref()
            .is_some_and(|v| v.private_key().is_empty() && v.passphrase().is_empty())
    );
    let selected = b.sync_addresses(vec![], false, true, None)?;
    assert!(
        selected.hosts[0]
            .login
            .as_ref()
            .is_some_and(|v| v.private_key() == *key && v.passphrase() == "fixture-key-passphrase")
    );
    let mut changed = item.clone();
    changed.login = Some(MobileLogin::new(
        "fixture-mobile-replaced".into(),
        String::new(),
        String::new(),
        String::new(),
    ));
    let review = b.sync_addresses(vec![changed.clone()], true, false, None)?;
    assert!(review.hosts.is_empty() && review.conflicts == 1 && review.uploaded == 0);
    assert!(
        b.sync_addresses(
            vec![changed.clone()],
            true,
            false,
            Some(CredentialChoice {
                revision: 0,
                prefer_local: true
            })
        )
        .is_err()
    );
    let approved = CredentialChoice {
        revision: review.revision,
        prefer_local: true,
    };
    assert_eq!(
        b.sync_addresses(vec![changed], true, false, Some(approved))?
            .uploaded,
        1
    );
    let next = a.sync_addresses(vec![], false, false, None)?;
    assert!(
        next.hosts[0]
            .login
            .as_ref()
            .is_some_and(|l| l.password() == "fixture-mobile-replaced")
    );
    let preserved = a.sync_addresses(vec![], false, true, None)?;
    assert!(
        preserved.hosts[0]
            .login
            .as_ref()
            .is_some_and(|v| v.private_key() == *key && v.password() == "fixture-mobile-replaced")
    );
    let phone = a
        .resume()?
        .unwrap()
        .peers
        .into_iter()
        .find(|p| !p.local)
        .unwrap();
    assert!(b.remove_device(phone.id.clone()).is_err());
    assert_eq!(a.remove_device(phone.id)?.peers.len(), 1);
    assert!(b.sync_addresses(vec![], false, false, None).is_err());
    b.sign_out()?;
    a.sign_out()?;
    assert!(a.resume()?.is_none());
    Ok(())
}
