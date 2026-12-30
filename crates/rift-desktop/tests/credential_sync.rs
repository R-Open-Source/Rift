//! Use separate in-memory vaults, synthetic secrets and temporary paths.
//! No test here inspects the caller's credentials or SSH configuration.
#![cfg(feature = "online")]
use rift_core::{
    ConnectionConfig, ConnectionProfile, LoginIdentity, ProfileStore, ProtocolKind, SessionAuth,
    SettingsStore, SshAuth, SshConfig,
};
use rift_desktop::{CapturedCredentials, CredentialVault, LoginKey};
use rift_library::{Credentials, SyncInput, SyncResult, prepare};
use std::{fs, path::Path};

fn ssh(id: &str, user: &str, port: u16, path: Option<&Path>) -> ConnectionProfile {
    let cfg = SshConfig {
        host: "127.0.0.1".into(),
        username: user.into(),
        port,
        auth: path.map_or(SshAuth::Agent, |p| SshAuth::PrivateKey {
            key_path: p.to_owned(),
            has_passphrase: false,
        }),
        ..Default::default()
    };
    ConnectionProfile::new(id, id, ConnectionConfig::Ssh(cfg))
}

fn vault_to_envelope(
    src: &ProfileStore,
    vault: &CredentialVault,
    identities: Vec<LoginIdentity>,
    keys: bool,
) -> String {
    let source = CapturedCredentials::capture(vault.clone(), src, identities, keys).unwrap();
    let (_, blob) = prepare(
        SyncInput::saved(src, &source.data, keys),
        "first".into(),
        &[49; 32],
        |r| format!("test/{r}"),
        0,
        None,
        None,
    )
    .unwrap();
    blob.unwrap()
}
fn receive(blob: String, keys: bool) -> (ProfileStore, Box<Credentials>) {
    let store = ProfileStore::with_starter_profiles();
    let blank = Credentials::default();
    let (result, upload) = prepare(
        SyncInput::saved(&store, &blank, keys),
        "second".into(),
        &[49; 32],
        |r| format!("test/{r}"),
        1,
        Some(blob),
        None,
    )
    .unwrap();
    assert!(upload.is_none());
    let SyncResult::Applied {
        library,
        credentials,
        revision: 1,
        ..
    } = result
    else {
        panic!("unexpected conflict")
    };
    (library, credentials)
}
fn path_of(p: &ConnectionProfile) -> &Path {
    let ConnectionConfig::Ssh(c) = &p.config else {
        unreachable!()
    };
    let SshAuth::PrivateKey { key_path, .. } = &c.auth else {
        panic!("missing key")
    };
    key_path
}

#[test]
fn disabled_keys_never_read_a_file_or_key_passphrase() {
    let src = CredentialVault::in_memory();
    let root = tempfile::tempdir().unwrap();
    let p = ssh(
        "server",
        "alice",
        22,
        Some(&root.path().join("does-not-exist")),
    );
    src.set_password(
        &LoginKey::ssh_password(&p).unwrap(),
        "fixture-login-password",
    )
    .unwrap();
    src.set_password(
        &LoginKey::ssh_passphrase(&p).unwrap(),
        "fixture-key-passphrase",
    )
    .unwrap();
    let mut profiles = ProfileStore::new_in_memory();
    profiles.add(p).unwrap();
    assert!(CapturedCredentials::capture(src.clone(), &profiles, vec![], true).is_err());
    let encrypted = vault_to_envelope(&profiles, &src, vec![], false);
    let (store, data) = receive(encrypted, true);
    assert!(data.logins["server"].password == "fixture-login-password");
    assert!(data.keys.is_empty() && data.profile_keys.is_empty());
    assert!(
        matches!(&store.get("server").unwrap().config,ConnectionConfig::Ssh(c) if matches!(c.auth,SshAuth::Agent))
    );
}

#[test]
fn rollback_restores_saved_password_and_refuses_concurrent_edits() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("not-a-dir");
    let mut dest = ProfileStore::load_or_default(path.join("connections.toml")).unwrap();
    fs::write(path, b"reserved").unwrap();
    let p = ssh("server", "alice", 22, None);
    dest.add(p.clone()).unwrap();
    let vault = CredentialVault::in_memory();
    let slot = LoginKey::ssh_password(&p).unwrap();
    vault.set_password(&slot, "original").unwrap();
    let capture = CapturedCredentials::capture(vault.clone(), &dest, vec![], false).unwrap();
    let mut changed = capture.data.clone();
    changed.logins.get_mut("server").unwrap().password = "updated".into();
    let mut settings = SettingsStore::new_in_memory();
    let staged = capture.stage(&mut dest, &changed, None).unwrap();
    assert!(vault.read_password(&slot).unwrap().unwrap().as_str() == "updated");
    assert!(staged.commit(&mut settings, &dest).is_err());
    assert!(vault.read_password(&slot).unwrap().unwrap().as_str() == "original");
    let capture = CapturedCredentials::capture(vault.clone(), &dest, vec![], false).unwrap();
    vault.set_password(&slot, "concurrent").unwrap();
    assert!(capture.stage(&mut dest, &changed, None).is_err());
    assert!(vault.read_password(&slot).unwrap().unwrap().as_str() == "concurrent");
}

#[test]
fn reusable_credentials_private_material_and_token_stay_out_of_toml() {
    let dir = tempfile::tempdir().unwrap();
    let path = rift_desktop::generate_key(dir.path(), "fixture", "").unwrap();
    let mut profiles = ProfileStore::new_in_memory();
    let src = CredentialVault::in_memory();
    let p = ssh("server", "alice", 22, Some(&path));
    src.set_password(
        &LoginKey::ssh_password(&p).unwrap(),
        "fixture-login-password",
    )
    .unwrap();
    profiles.add(p).unwrap();
    let bucket =
        rift_core::parse_quick_uri("s3://test-bucket?endpoint=https://files.invalid").unwrap();
    let auth = SessionAuth {
        username: "fixture-access-id".into(),
        password: "fixture-storage-secret".into(),
        token: "fixture-session-token".into(),
        ..Default::default()
    };
    src.save(&LoginKey::for_profile(&bucket).unwrap(), &auth)
        .unwrap();
    profiles.add(bucket.clone()).unwrap();
    let smb = rift_core::parse_quick_uri("smb://alice@files.invalid/shared").unwrap();
    src.set_password(
        &LoginKey::for_profile(&smb).unwrap(),
        "fixture-smb-password",
    )
    .unwrap();
    profiles.add(smb.clone()).unwrap();
    let reusable = LoginIdentity {
        id: "vault".into(),
        name: "dev".into(),
        protocol: ProtocolKind::Ssh,
        username: "alice".into(),
        key_path: Some(path.clone()),
        has_password: true,
    };
    src.set_password(&LoginKey::for_identity(&reusable), "fixture-shared-login")
        .unwrap();
    let mut s3 = reusable.clone();
    s3.id = "cloud".into();
    s3.protocol = ProtocolKind::S3;
    s3.username.clear();
    s3.key_path = None;
    src.save(&LoginKey::for_identity(&s3), &auth).unwrap();
    let encrypted = vault_to_envelope(&profiles, &src, vec![s3.clone(), reusable.clone()], true);
    let (_, data) = receive(encrypted.clone(), true);
    assert_eq!(data.keys.len(), 1);
    assert!(data.profile_keys["server"].id == data.identity_keys["vault"].id);
    let dest = CredentialVault::in_memory();
    let file = dir.path().join("connections.toml");
    let prefs = dir.path().join("settings.toml");
    let mut settings = SettingsStore::load_or_default(&prefs).unwrap();
    let store = ProfileStore::load_or_default(&file).unwrap();
    let capture = CapturedCredentials::capture(dest.clone(), &store, vec![], true).unwrap();
    let (sync, _) = prepare(
        SyncInput::saved(&store, &capture.data, true),
        "second".into(),
        &[49; 32],
        |r| format!("test/{r}"),
        1,
        Some(encrypted),
        None,
    )
    .unwrap();
    let SyncResult::Applied {
        mut library,
        credentials,
        ..
    } = sync
    else {
        panic!("unexpected review")
    };
    let keys = dir.path().join("received");
    let staged = capture
        .stage(&mut library, &credentials, Some(&keys))
        .unwrap();
    staged.commit(&mut settings, &library).unwrap();
    let fresh = ProfileStore::load_from_path(&file).unwrap();
    let identities = SettingsStore::load_from_path(&prefs)
        .unwrap()
        .settings()
        .login_identities
        .clone();
    let received = fresh.get("server").unwrap();
    let local = path_of(received);
    assert!(local.starts_with(&keys) && local != path);
    assert!(
        identities
            .iter()
            .any(|i| i.key_path.as_deref() == Some(local))
    );
    let body = fs::read_to_string(local).unwrap();
    assert!(body.starts_with("RIFT LOCAL SSH KEY") && !body.contains("PRIVATE KEY-----"));
    let raw = fs::read_to_string(&file).unwrap() + &fs::read_to_string(&prefs).unwrap();
    for value in [
        "fixture-login-password",
        "fixture-access-id",
        "fixture-storage-secret",
        "fixture-session-token",
        "fixture-smb-password",
        "fixture-shared-login",
        "PRIVATE KEY-----",
    ] {
        assert!(!raw.contains(value));
    }
    assert_eq!(identities.len(), 2);
    for key in [
        LoginKey::for_identity(&s3),
        LoginKey::for_profile(&bucket).unwrap(),
    ] {
        let saved = dest.load(&key).unwrap().unwrap();
        assert!(
            saved.username == auth.username
                && saved.password == auth.password
                && saved.token == auth.token
        );
    }
    let recovered =
        CapturedCredentials::capture(dest.clone(), &fresh, identities.clone(), true).unwrap();
    assert!(recovered.data == *data);
    assert!(
        CapturedCredentials::capture(CredentialVault::in_memory(), &fresh, vec![], true).is_err()
    );
    let mut modified = body.into_bytes();
    let end = modified.len() - 4;
    modified[end] ^= 2;
    fs::write(local, modified).unwrap();
    assert!(CapturedCredentials::capture(dest, &fresh, identities, true).is_err());
}

#[path = "../../../tools/storage_fixtures.rs"]
mod fixtures;

#[test]
#[ignore = "requires only the local SSH/SMB/S3 test fixture"]
fn second_device_logs_in_with_restored_credentials() {
    use rift_core::{S3Config, SmbConfig};
    use rift_desktop::{SshLink, SshOptions, generate_key, open_saved_storage};
    use std::{
        sync::Arc,
        thread,
        time::{Duration, Instant},
    };
    let svc = fixtures::start(false);
    let source = CredentialVault::in_memory();
    let mut src = ProfileStore::new_in_memory();
    let plain = ssh("password", "fixture", svc.ports[0], None);
    fs::write(svc.base.join("a.password-only"), b"").unwrap();
    source
        .set_password(&LoginKey::ssh_password(&plain).unwrap(), &svc.password)
        .unwrap();
    src.add(plain).unwrap();

    // Host B accepts the fixture CA's certificate for certuser, not the raw key.
    let identity = svc.base.join("user");
    fs::copy(svc.base.join("identity"), &identity).unwrap();
    fs::write(svc.base.join("b.key-only"), b"").unwrap();
    src.add(ssh("cert", "certuser", svc.ports[1], Some(&identity)))
        .unwrap();
    let pass = "fixture-key-passphrase";
    let protected = generate_key(&svc.base, "identity-protected", pass).unwrap();
    let key = ssh("protected", "fixture", svc.ports[2], Some(&protected));
    fs::write(svc.base.join("c.key-only"), b"").unwrap();
    source
        .set_password(&LoginKey::ssh_passphrase(&key).unwrap(), pass)
        .unwrap();
    src.add(key).unwrap();

    let smb = ConnectionProfile::new(
        "smb",
        "SMB",
        ConnectionConfig::Smb(SmbConfig {
            host: "127.0.0.1".into(),
            port: svc.smb,
            username: Some("fixture".into()),
            share: "demo".into(),
            ..Default::default()
        }),
    );
    let s3 = ConnectionProfile::new(
        "s3",
        "S3",
        ConnectionConfig::S3(S3Config {
            endpoint: Some(svc.endpoint.clone()),
            bucket: "demo-one".into(),
            use_tls: false,
            ..Default::default()
        }),
    );
    for p in [smb, s3] {
        source
            .save(
                &LoginKey::for_profile(&p).unwrap(),
                &SessionAuth {
                    username: "fixture".into(),
                    password: svc.password.clone(),
                    ..Default::default()
                },
            )
            .unwrap();
        src.add(p).unwrap();
    }
    let blob = vault_to_envelope(&src, &source, vec![], true);
    let (mut library, credentials) = receive(blob, true);
    let vault = CredentialVault::in_memory();
    let capture =
        CapturedCredentials::capture(vault.clone(), &ProfileStore::new_in_memory(), vec![], true)
            .unwrap();
    let dir = svc.base.join("imported-keys");
    capture
        .stage(&mut library, &credentials, Some(&dir))
        .unwrap()
        .commit(&mut SettingsStore::new_in_memory(), &library)
        .unwrap();
    // Prove we can log in without relying on the sender's paths.
    fs::remove_file(identity).unwrap();
    fs::remove_file(protected).unwrap();
    for id in ["password", "cert", "protected"] {
        let p = library.get(id).unwrap();
        let link = SshLink::new(
            p.clone(),
            vault.clone(),
            SshOptions {
                isolated_hosts: Some(svc.base.join("receiver-known-hosts")),
            },
            Arc::new(|| {}),
        )
        .unwrap();
        let request = link.start_files().unwrap();
        let end = Instant::now() + Duration::from_secs(30);
        let mut verified = false;
        while link.session().is_none() {
            if let Some(prompt) = link.take_prompt() {
                assert!(
                    prompt.confirm && !verified,
                    "{id}: unexpected authentication prompt"
                );
                verified = true;
                prompt.submit(String::new(), false);
            }
            assert!(
                request.error().is_none() && Instant::now() < end,
                "{id} login failed"
            );
            thread::sleep(Duration::from_millis(18));
        }
        assert!(verified && link.take_warning().is_none());
        eprintln!("Receiver verified SSH {id} without re-entering secrets");
    }
    for id in ["smb", "s3"] {
        let p = library.get(id).unwrap();
        let mut empty = SessionAuth::default();
        let mut warning = None;
        let client = open_saved_storage(p, &mut empty, &vault, true, &mut warning).unwrap();
        assert!(warning.is_none());
        client.list_dir("/").unwrap();
        eprintln!("Receiver can list {id}");
    }
}
