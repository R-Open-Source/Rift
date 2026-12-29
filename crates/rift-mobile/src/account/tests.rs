use super::*;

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
    fn authorization(&self, url: String, code: String) {
        let root = std::path::PathBuf::from(std::env::var("RIFT_TEST_DATA").unwrap());
        std::fs::write(
            root.join("posting"),
            serde_json::to_vec(&("admin", url, code)).unwrap(),
        )
        .unwrap();
        std::fs::rename(root.join("posting"), root.join("request")).unwrap();
    }
}

#[test]
#[ignore = "real service, device codes and two isolated stores via tools/test_reign.py"]
fn mobile_sync() -> Result<(), MobileError> {
    let url = std::env::var("RIFT_TEST_REIGN").unwrap();
    let secrets = Secrets::default();
    let a = MobileAccount::new(Box::new(Device(secrets.clone())));
    assert!(a.resume()?.is_none() && a.sync_addresses(vec![]).is_err());
    assert!(!a.sign_in(url.clone())?.paired);
    assert!(a.join("owner-desk".into(), None)?.owner);
    let item = Address {
        label: "synthetic-host".into(),
        host: "server-1.invalid".into(),
        user: "tester".into(),
        port: 2222,
    };
    assert_eq!(a.sync_addresses(vec![item.clone()])?.uploaded, 1);
    let invite = a.invite()?;
    drop(a);
    let a = MobileAccount::new(Box::new(Device(secrets)));
    assert!(a.resume()?.unwrap().owner);
    let mut b = MobileAccount::new(Box::new(Device(Secrets::default())));
    Arc::get_mut(&mut b).unwrap().client = "rift-ios";
    assert!(b.sign_in(url)?.initialized);
    let d = b.join("guest-phone".into(), Some(invite))?;
    assert!(d.paired && !d.owner);
    let book = b.sync_addresses(vec![])?;
    assert_eq!(book.uploaded, 0);
    assert_eq!(book.hosts[0].port, 2222);
    assert_eq!(b.sync_addresses(vec![item])?.uploaded, 0);
    let phone = a
        .resume()?
        .unwrap()
        .peers
        .into_iter()
        .find(|p| !p.local)
        .unwrap();
    assert!(b.remove_device(phone.id.clone()).is_err());
    assert_eq!(a.remove_device(phone.id)?.peers.len(), 1);
    assert!(b.sync_addresses(vec![]).is_err());
    b.sign_out()?;
    a.sign_out()?;
    assert!(a.resume()?.is_none());
    Ok(())
}

#[test]
fn ssh_additions_never_change_existing_entries_or_bypass_jump_rules() {
    let mut s = ProfileStore::with_starter_profiles();
    let host = Address {
        label: "demo".into(),
        host: "host.example".into(),
        port: 22,
        user: "tester".into(),
    };
    let jump = ConnectionProfile::new(
        "jump",
        "jump",
        ConnectionConfig::Ssh(SshConfig {
            username: "tester".into(),
            host: "host.example".into(),
            jump_host: Some("example.org".into()),
            ..Default::default()
        }),
    );
    s.add(jump.clone()).unwrap();
    assert!(address(&jump).is_none());
    assert_eq!(
        add_bookmarks(&mut s, vec![host.clone(), host.clone()]).unwrap(),
        1
    );
    assert_eq!(
        add_bookmarks(
            &mut s,
            vec![Address {
                label: "new".into(),
                ..host
            }]
        )
        .unwrap(),
        0
    );
    assert_eq!(s.len(), 3);
    assert_eq!(s.get("jump"), Some(&jump));
    assert_eq!(
        s.profiles()
            .iter()
            .filter_map(address)
            .next()
            .unwrap()
            .label,
        "demo"
    );
}
