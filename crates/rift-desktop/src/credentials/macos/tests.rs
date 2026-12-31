use super::*;

pub(super) struct Fixture {
    pub(super) tmp: tempfile::TempDir,
    pub(super) root: LoginKey,
    pub(super) reads: AtomicU64,
}
impl Fixture {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            tmp: tempfile::tempdir().unwrap(),
            root: LoginKey(format!("rift-test-{}", uuid::Uuid::new_v4().simple())),
            reads: AtomicU64::new(0),
        })
    }
    fn access(self: &Arc<Self>) -> Access {
        Access {
            fixture: Some(self.clone()),
            ..Access::default()
        }
        .batch(false)
    }
}

// No production directory or Keychain item is used by the normal test suite.
#[test]
fn sealed_records_are_slot_specific_and_corruption_never_overwrites_them() {
    let fixture = Fixture::new();
    let access = fixture.access();
    let login = StoredLogin::new("test-user", "test-secret", "test-token").unwrap();
    let bytes = Zeroizing::new(serde_json::to_vec(&login.0).unwrap());
    let a = LoginKey("slot-a".into());
    let b = LoginKey("slot-b".into());
    let key = Zeroizing::new(crypto::random_key().unwrap());
    let batch = access.key.as_ref().unwrap();
    *batch.lock().unwrap() = Some(key.clone());
    let local = access.storage().unwrap();
    local.save(&a, &bytes).unwrap();
    let file = local.path(&a);
    assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    let data = fs::read_to_string(&file).unwrap();
    assert!(!data.contains("test-secret"));
    assert!(local.load(&a).unwrap() == bytes);
    fs::copy(&file, local.path(&b)).unwrap();
    assert!(local.load(&b).is_err());
    assert!(local.save(&b, &bytes).is_err());
    *batch.lock().unwrap() = Some(Zeroizing::new(crypto::random_key().unwrap()));
    assert!(local.load(&a).is_err());
    assert!(local.save(&a, &bytes).is_err());
    assert!(fs::read_to_string(&file).unwrap() == data);
    *batch.lock().unwrap() = Some(key);
    fs::write(&file, "corrupt").unwrap();
    assert!(local.save(&a, &bytes).is_err());
    assert_eq!(fs::read_to_string(file).unwrap(), "corrupt");
    assert_eq!(fixture.reads.load(Ordering::Relaxed), 0);
}

#[test]
fn background_guard_does_not_leak_ui_state_on_failure() {
    let before = SecKeychain::user_interaction_allowed().unwrap();
    let result: Result<(), String> = keychain(false, || {
        assert!(!SecKeychain::user_interaction_allowed().unwrap());
        Err("denied".into())
    });
    assert_eq!(result, Err(KEYCHAIN.into()));
    assert!(!KEYCHAIN.contains("账号与同步"));
    assert_eq!(SecKeychain::user_interaction_allowed().unwrap(), before);
}

// This opt-in test uses unique random Keychain accounts and a temporary
// directory. It never unlocks, locks or changes the user's real Keychain.
#[test]
#[ignore = "enable RIFT_TEST_KEYCHAIN for disposable Keychain records"]
fn disposable_system_vault_roundtrip() {
    if std::env::var("RIFT_TEST_KEYCHAIN").as_deref() != Ok("1") {
        return;
    }
    struct Cleanup(Vec<LoginKey>);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            for k in &self.0 {
                let _ = keychain(false, || os::delete(k));
            }
        }
    }
    let fixture = Fixture::new();
    let mut p = rift_core::parse_quick_uri("s3://rift-vault-test?endpoint=https://storage.invalid")
        .unwrap();
    p.id = fixture.root.0.clone();
    let mut keys = vec![LoginKey::for_profile(&p).unwrap()];
    keys.extend((1..12).map(|n| LoginKey(format!("{}-{n}", fixture.root.0))));
    let mut cleanup = Cleanup(vec![fixture.root.clone()]);
    assert!(!keychain(false, || os::contains(&fixture.root)).unwrap());
    let first = CredentialVault {
        access: fixture.access(),
        ..CredentialVault::system()
    };
    assert!(!first.contains_profile(&p).unwrap());
    for (i, key) in keys.iter().enumerate() {
        assert!(first.load(key).unwrap().is_none());
        let value =
            StoredLogin::new("fixture-id", &format!("test-secret-{i}"), "test-token").unwrap();
        let bytes = Zeroizing::new(serde_json::to_vec(&value.0).unwrap());
        keychain(false, || os::write(key, &bytes)).unwrap();
        cleanup.0.push(key.clone());
        let auth = first.load(key).unwrap().unwrap();
        assert!(
            auth.username == "fixture-id"
                && auth.password == value.0.password
                && auth.token == "test-token"
        );
    }
    assert!(first.contains_profile(&p).unwrap());
    assert_eq!(fixture.reads.load(Ordering::Relaxed), 1);
    drop(first);
    // A fresh pass reads one wrapping key, even without the old records.
    for key in keys.iter().skip(1) {
        keychain(false, || os::delete(key)).unwrap();
    }
    let other = CredentialVault {
        access: fixture.access(),
        ..CredentialVault::system()
    };
    for (i, key) in keys.iter().enumerate() {
        let auth = other.load(key).unwrap().unwrap();
        assert!(auth.password == format!("test-secret-{i}"));
    }
    other.forget_profile(&p).unwrap();
    assert!(!other.contains_profile(&p).unwrap());
    assert!(other.load(&keys[0]).unwrap().is_none());
    assert_eq!(fixture.reads.load(Ordering::Relaxed), 2);
    drop(other);
    keychain(false, || os::delete(&fixture.root)).unwrap();
    let fresh = fixture.access();
    assert!(fresh.read(&keys[1]).is_err());
    let blob =
        Zeroizing::new(serde_json::to_vec(&StoredLogin::new("a", "b", "c").unwrap().0).unwrap());
    assert!(fresh.write(&keys[0], Some(&blob)).is_err());
    assert!(!keychain(false, || os::contains(&fixture.root)).unwrap());
    drop(cleanup);
    assert!(
        keys.iter()
            .all(|k| !keychain(false, || os::contains(k)).unwrap())
    );
    println!(
        "12 legacy credentials, 1 wrapping key lookup per batch, silent second pass and cleanup OK"
    );
}
