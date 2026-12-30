use super::*;
use rift_core::{ProtocolKind, parse_quick_uri};
use zeroize::Zeroizing;

const KEY: [u8; 32] = [23; 32];
fn sample() -> ProfileStore {
    let mut s = ProfileStore::with_starter_profiles();
    let mut p = parse_quick_uri("ssh://alice@dev.invalid:22").unwrap();
    p.id = "node".into();
    p.notes = "local-only-note".into();
    s.add(p).unwrap();
    s
}
fn password(v: &str) -> Secret {
    Secret {
        username: String::new(),
        password: v.into(),
        token: String::new(),
    }
}
fn data(v: &str) -> Credentials {
    let mut d = Credentials::default();
    d.logins.insert("node".into(), password(v));
    d
}
fn ctx(r: u64) -> String {
    format!("example/primary/{r}")
}
fn run(
    device: &str,
    s: &ProfileStore,
    d: &Credentials,
    include_keys: bool,
    head: (u64, Option<String>),
    choice: Option<(Review, Prefer)>,
) -> (SyncResult, Option<String>) {
    prepare(
        SyncInput::saved(s, d, include_keys),
        device.to_string(),
        &KEY,
        ctx,
        head.0,
        head.1,
        choice,
    )
    .unwrap()
}
fn applied(result: SyncResult) -> (ProfileStore, Credentials) {
    match result {
        SyncResult::Applied {
            library,
            credentials,
            ..
        } => (library, *credentials),
        SyncResult::Review(_) => panic!("unexpected conflict"),
    }
}
fn review(result: SyncResult) -> Review {
    match result {
        SyncResult::Review(r) => r,
        _ => panic!("conflict must be reviewed"),
    }
}

#[test]
fn metadata_only_documents_upgrade_and_indexes_are_device_scoped() {
    let original = sample();
    let (old, doc) = prepare(
        SyncInput::profiles(&original),
        "a".into(),
        &KEY,
        ctx,
        0,
        None,
        None,
    )
    .unwrap();
    let (old, _) = applied(old);
    let doc = doc.unwrap();
    let json: serde_json::Value = open(&KEY, &ctx(1), &doc).unwrap();
    assert!(json.get("credentials").is_none());
    let secret = data("pw-fixture-only");
    let (next, encrypted) = run("a", &old, &secret, false, (1, Some(doc)), None);
    let encrypted = encrypted.unwrap();
    let (next, _) = applied(next);
    assert!(!encrypted.contains("pw-fixture-only"));
    let (arrival, no_write) = run(
        "b",
        &ProfileStore::new_in_memory(),
        &Credentials::default(),
        false,
        (2, Some(encrypted.clone())),
        None,
    );
    let (arrival, received) = applied(arrival);
    assert!(no_write.is_none() && received == secret);
    let a = next.sync_index().unwrap();
    let b = arrival.sync_index().unwrap();
    assert!(!a.credential_tags.is_empty() && a.credential_tags != b.credential_tags);
    let index = serde_json::to_string(&a).unwrap();
    let candidate = Zeroizing::new(serde_json::to_vec(&secret.logins["node"]).unwrap());
    assert!(!index.contains("pw-fixture-only") && !index.contains(&digest(&*candidate)));
    assert!(arrival.get("node").unwrap().notes.is_empty());
    assert!(open::<Library>(&[0; 32], &ctx(2), &encrypted).is_err());
    assert!(open::<Library>(&KEY, &ctx(3), &encrypted).is_err());
    let mut tampered = encrypted;
    tampered.replace_range(1..2, if &tampered[1..2] == "A" { "B" } else { "A" });
    assert!(open::<Library>(&KEY, &ctx(2), &tampered).is_err());
}

#[test]
fn credentials_only_updates_conflicts_and_deletion_require_current_review() {
    let d = data("initial-fixture");
    let (r1, c1) = run("primary", &sample(), &d, false, (0, None), None);
    let (first, _) = applied(r1);
    let (r2, c2) = run(
        "primary",
        &first,
        &data("rotated-remote"),
        false,
        (1, c1),
        None,
    );
    let (second, _) = applied(r2);
    assert_eq!(second.sync_index().unwrap().revision, 2);
    let (result, upload) = run("primary", &first, &d, false, (2, c2.clone()), None);
    assert!(upload.is_none() && applied(result).1 == data("rotated-remote"));
    let mine = data("rotated-local");
    let (r, none) = run("primary", &first, &mine, false, (2, c2.clone()), None);
    let pending = review(r);
    assert!(none.is_none() && pending.names.len() == 1);
    assert!(!pending.names[0].contains("rotated"));
    let (stale, no) = run(
        "primary",
        &first,
        &data("local-again"),
        false,
        (2, c2.clone()),
        Some((pending.clone(), Prefer::Cloud)),
    );
    assert!(matches!(stale, SyncResult::Review(_)) && no.is_none());
    let (resolved, write) = run(
        "primary",
        &first,
        &mine,
        false,
        (2, c2.clone()),
        Some((pending, Prefer::Local)),
    );
    assert!(write.is_some() && applied(resolved).1 == mine);
    let missing = Credentials::default();
    let (deleted, no) = run("primary", &second, &missing, false, (2, c2.clone()), None);
    let prompt = review(deleted);
    assert_eq!(prompt.deletions, 1);
    assert!(no.is_none());
    let (_, clean) = run(
        "primary",
        &second,
        &missing,
        false,
        (2, c2),
        Some((prompt, Prefer::Local)),
    );
    let removed: Library = open(&KEY, &ctx(3), &clean.unwrap()).unwrap();
    assert!(removed.credentials.is_empty());
}

#[test]
fn key_opt_out_is_not_a_delete_and_never_returns_a_key_or_passphrase() {
    let mut d = data("first");
    let file = KeyMaterial {
        private:
            "-----BEGIN OPENSSH PRIVATE KEY-----\nfixture\n-----END OPENSSH PRIVATE KEY-----\n"
                .into(),
        public: String::new(),
        certificate: String::new(),
    };
    let id = d.register(file.clone()).unwrap();
    let binding = KeyBinding {
        id: id.clone(),
        passphrase: "fixture-key-passphrase".into(),
    };
    d.profile_keys.insert("node".into(), binding.clone());
    d.identities.insert(
        "shared".into(),
        SharedLogin {
            name: "Dev".into(),
            username: "alice".into(),
            protocol: ProtocolKind::Ssh,
            secret: None,
        },
    );
    let second = d.register(file).unwrap();
    d.identity_keys.insert(
        "shared".into(),
        KeyBinding {
            id: second,
            passphrase: String::new(),
        },
    );
    let (_, opt_out) = run("a", &sample(), &d, false, (0, None), None);
    let without: Library = open(&KEY, &ctx(1), &opt_out.unwrap()).unwrap();
    assert!(without.credentials.keys.is_empty());
    let (_, uploaded) = run("a", &sample(), &d, true, (0, None), None);
    let (r, n) = run(
        "b",
        &ProfileStore::new_in_memory(),
        &Credentials::default(),
        false,
        (1, uploaded.clone()),
        None,
    );
    let (b, mut secrets) = applied(r);
    assert!(
        secrets.keys.is_empty()
            && secrets.profile_keys.is_empty()
            && secrets.identity_keys.is_empty()
            && n.is_none()
    );
    secrets.logins.insert("node".into(), password("rotated"));
    let (r, updated) = run("b", &b, &secrets, false, (1, uploaded), None);
    let (new_b, new_secrets) = applied(r);
    assert!(new_secrets.keys.is_empty());
    let (r, no_write) = run("b", &new_b, &new_secrets, true, (2, updated), None);
    let (_, all) = applied(r);
    assert!(
        no_write.is_none()
            && all.keys.len() == 1
            && all.profile_keys["node"] == binding
            && all.identity_keys.contains_key("shared")
    );
    assert!(all.logins["node"].password == "rotated");
}

#[test]
fn a_repointed_host_cannot_inherit_another_destinations_login() {
    let mut b = sample();
    let (first, blob) = run("a", &b, &data("private"), false, (0, None), None);
    let (a, _) = applied(first);
    let mut p = b.get("node").unwrap().clone();
    if let ConnectionConfig::Ssh(s) = &mut p.config {
        s.host = "changed.invalid".into();
    }
    b.upsert(p).unwrap();
    let empty = Credentials::default();
    let (r, no) = run("b", &b, &empty, false, (1, blob.clone()), None);
    let pending = review(r);
    assert!(no.is_none());
    let (r, doc) = run(
        "b",
        &b,
        &empty,
        false,
        (1, blob),
        Some((pending, Prefer::Local)),
    );
    let (_, secrets) = applied(r);
    assert!(secrets.is_empty());
    let (r, no) = run("a", &a, &data("private"), false, (2, doc.clone()), None);
    assert!(no.is_none());
    let (r, no) = run(
        "a",
        &a,
        &data("private"),
        false,
        (2, doc),
        Some((review(r), Prefer::Cloud)),
    );
    let (result, import) = applied(r);
    assert!(
        no.is_none()
            && import.is_empty()
            && result
                .get("node")
                .unwrap()
                .endpoint_summary()
                .contains("changed.invalid")
    );
}
