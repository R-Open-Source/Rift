//! Built-in SSH against a disposable loopback-only server. This never uses
//! the user's keychain, agent, keys, ssh config or known_hosts.
#![cfg(unix)]
use rift_core::{
    ConnectionConfig, ConnectionProfile, ForwardKind, ForwardRule, SftpConfig, ShellSession,
    SshConfig, TerminalSize,
};
use rift_desktop::{CredentialVault, SshLink, SshOptions, change_forward};
use rift_protocols::open_sftp;
use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, atomic::AtomicBool},
    thread,
    time::{Duration, Instant},
};

#[path = "../../../tools/storage_fixtures.rs"]
mod fixtures;

fn next_port() -> u16 {
    TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn test_echo(port: u16, socks: Option<u16>) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    if let Some(dest) = socks {
        stream.write_all(&[5, 1, 0]).unwrap();
        let mut reply = [0; 2];
        stream.read_exact(&mut reply).unwrap();
        assert_eq!(reply, [5, 0]);
        let [hi, lo] = dest.to_be_bytes();
        stream
            .write_all(&[5, 1, 0, 1, 127, 0, 0, 1, hi, lo])
            .unwrap();
        let mut reply = [0; 10];
        stream.read_exact(&mut reply).unwrap();
        assert_eq!(reply[..2], [5, 0]);
    }
    const PAYLOAD: &[u8] = b"rift";
    stream.write_all(PAYLOAD).unwrap();
    let mut reply = [0; PAYLOAD.len()];
    stream.read_exact(&mut reply).unwrap();
    assert_eq!(&reply, PAYLOAD);
}
fn wait_closed(port: u16) {
    for _ in 0..60 {
        if TcpStream::connect(("127.0.0.1", port)).is_err() {
            return;
        }
        thread::sleep(Duration::from_millis(30));
    }
    panic!("forwarded port remained open after cancellation")
}

fn check_forwards(
    base: &std::path::Path,
    socket: &rift_desktop::SshSessionRef,
    profile: &ConnectionProfile,
) -> ForwardRule {
    let ports = fs::read_to_string(base.join("test-ports"))
        .unwrap()
        .split_whitespace()
        .map(|s| s.parse::<u16>().unwrap())
        .collect::<Vec<_>>();
    let mut rule = ForwardRule {
        id: 1,
        name: "回显".into(),
        profile_id: profile.id.clone(),
        ssh_endpoint: profile.endpoint_summary(),
        kind: ForwardKind::Local,
        bind_host: "127.0.0.1".into(),
        bind_port: next_port(),
        target_host: "127.0.0.1".into(),
        target_port: ports[0],
    };
    for kind in [
        ForwardKind::Local,
        ForwardKind::Remote,
        ForwardKind::Dynamic,
    ] {
        rule.kind = kind;
        rule.bind_port = if kind == ForwardKind::Remote {
            ports[1]
        } else {
            next_port()
        };
        if kind == ForwardKind::Dynamic {
            rule.target_host.clear();
            rule.target_port = 0;
        }
        change_forward(socket, &rule, true).unwrap();
        test_echo(
            rule.bind_port,
            (kind == ForwardKind::Dynamic).then_some(ports[0]),
        );
        change_forward(socket, &rule, false).unwrap();
        wait_closed(rule.bind_port);
    }
    rule
}

#[test]
#[ignore = "requires local storage fixtures"]
fn imported_key_and_user_certificate_authenticate_without_a_password() {
    let svc = fixtures::start(false);
    let mut form = rift_desktop::SshKeyImport::default();
    *form.private = fs::read_to_string(svc.base.join("identity")).unwrap();
    form.public = fs::read_to_string(svc.base.join("user.pub")).unwrap();
    form.certificate = fs::read_to_string(svc.base.join("user-cert.pub")).unwrap();
    let key_path = form
        .save(&svc.base.join("imported"), "id_work", "")
        .unwrap();
    assert!(rift_desktop::certificate_companion(&key_path).is_file());
    let config = SshConfig {
        host: "127.0.0.1".into(),
        username: "certuser".into(),
        port: svc.ports[0],
        auth: rift_core::SshAuth::PrivateKey {
            key_path,
            has_passphrase: false,
        },
        ..Default::default()
    };
    let profile =
        ConnectionProfile::new("certificate", "certificate", ConnectionConfig::Ssh(config));
    let link = SshLink::new(
        profile,
        CredentialVault::in_memory(),
        SshOptions {
            isolated_hosts: Some(svc.base.join("known_hosts")),
        },
        Arc::new(|| {}),
    )
    .unwrap();
    let session = link.terminal(TerminalSize::DEFAULT).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !session.ready() {
        if let Some(p) = link.take_prompt() {
            assert!(
                p.confirm && p.message.contains("SHA256:"),
                "certificate was not accepted"
            );
            p.submit(String::new(), false);
        }
        assert!(
            session.is_alive() && Instant::now() < deadline,
            "{:?}",
            session.snapshot().lines
        );
        thread::sleep(Duration::from_millis(20));
    }
    assert!(link.session().is_some());
}

#[test]
#[ignore = "requires local storage fixtures"]
fn one_login_per_server_sftp_and_three_forward_types() {
    let svc = fixtures::start(false);
    let vault = CredentialVault::in_memory();
    const DEMO_PASSPHRASE: &str = "local-fixture-key-test";
    let protected =
        rift_desktop::generate_key(&svc.base, "identity-protected", DEMO_PASSPHRASE).unwrap();
    let login = |index: usize, expect_prompt: bool| {
        let config = SshConfig {
            host: "127.0.0.1".into(),
            username: "fixture".into(),
            port: svc.ports[index],
            auth: if index == 2 {
                rift_core::SshAuth::PrivateKey {
                    key_path: protected.clone(),
                    has_passphrase: true,
                }
            } else {
                Default::default()
            },
            ..Default::default()
        };
        let profile = ConnectionProfile::new(
            format!("fixture-{index}"),
            "测试主机",
            ConnectionConfig::Ssh(config.clone()),
        );
        let link = SshLink::new(
            profile.clone(),
            vault.clone(),
            SshOptions {
                isolated_hosts: Some(svc.base.join("known_hosts")),
            },
            Arc::new(|| {}),
        )
        .unwrap();
        let session = link.terminal(TerminalSize::DEFAULT).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut prompts = 0;
        while !session.ready() {
            if let Some(p) = link.take_prompt() {
                assert!(expect_prompt, "unexpected prompt after saving");
                if p.confirm {
                    assert!(p.message.contains("SHA256:"));
                    p.submit(String::new(), false);
                } else {
                    assert!(
                        p.can_save,
                        "unrecognized authentication challenge {:?}",
                        p.message
                    );
                    if index == 2 {
                        assert!(p.message.contains("私钥口令"));
                        p.submit(DEMO_PASSPHRASE.into(), true);
                    } else {
                        p.submit(svc.password.clone(), true);
                    }
                }
                prompts += 1;
            }
            assert!(
                session.is_alive() && Instant::now() < deadline,
                "SSH channel did not start: {:?}",
                session.snapshot().lines
            );
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(prompts, if expect_prompt { 2 } else { 0 });
        let storage = ConnectionProfile::new(
            profile.id.clone(),
            profile.name.clone(),
            ConnectionConfig::Sftp(SftpConfig {
                host: config.host,
                username: config.username,
                port: config.port,
                remote_path: ".".into(),
                ..Default::default()
            }),
        );
        let fs = open_sftp(&storage, link.session().unwrap()).unwrap();
        assert!(
            fs.list_dir("/")
                .unwrap()
                .iter()
                .any(|e| e.name == "src" && e.kind.is_container())
        );
        assert_eq!(fs.read_range("/src/hello 中文.txt", 7, 4).unwrap(), b"file");
        assert!(!session.snapshot().lines.join("\n").contains(&svc.password));
        (session, link, fs, profile)
    };
    let (session, link, a, profile) = login(0, true);
    let socket = link.session().unwrap();
    let output = session.subscribe_output().unwrap();
    session.write_bytes(b"rift-capture\r").unwrap();
    let mut captured = Vec::new();
    let marker = b"\x1b[32mSSH_IO_OK\x1b[0m";
    while !captured.windows(marker.len()).any(|w| w == marker) {
        let event = output.recv_timeout(Duration::from_secs(3)).unwrap();
        if let rift_core::TerminalChange::Output(bytes) = &event.change {
            captured.extend_from_slice(bytes);
        }
    }
    assert!(session.read_text(None).unwrap().contains("SSH_IO_OK"));
    a.mkdir("/folder").unwrap();
    a.write_chunk("/folder/a", "", 0, b"abc", 6).unwrap();
    assert!(a.write_chunk("/folder/a", "", 0, b"overwrite", 6).is_err());
    a.write_chunk("/folder/a", "", 3, b"xyz", 6).unwrap();
    a.rename("/folder/a", "/folder/b").unwrap();
    assert_eq!(a.read_bytes("/folder/b", 10).unwrap(), b"abcxyz");
    a.remove("/folder/b").unwrap();
    a.remove("/folder").unwrap();
    let mut rule = check_forwards(&svc.base, socket, &profile);
    assert_eq!(
        fs::read_to_string(svc.base.join("a.logins")).unwrap(),
        "login\n"
    );
    let (_other, _other_link, b, _) = login(1, true);
    let entry = a.stat("/src/hello 中文.txt").unwrap();
    let result =
        rift_protocols::transfer::copy(&*a, &entry, &*b, "/dst", &AtomicBool::new(false), |_| {})
            .unwrap();
    assert_eq!(
        result.last_route,
        Some(rift_protocols::transfer::Route::Direct)
    );
    assert_eq!(
        b.read_bytes("/dst/hello 中文.txt", 64).unwrap(),
        b"direct file\n"
    );
    let reserved = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    rule.bind_port = reserved.local_addr().unwrap().port();
    assert!(change_forward(socket, &rule, true).is_err());
    drop(reserved);
    change_forward(socket, &rule, true).unwrap();
    change_forward(socket, &rule, false).unwrap();
    session.close().unwrap();
    wait_closed(rule.bind_port);
    // Closing the shell must leave the authenticated SFTP channel usable.
    assert_eq!(
        a.read_bytes("/src/hello 中文.txt", 64).unwrap(),
        b"direct file\n"
    );
    assert_eq!(
        fs::read_to_string(svc.base.join("a.logins")).unwrap(),
        "login\n"
    );
    drop(a);
    let _second = login(0, false);
    let (key_session, _, _, key_profile) = login(2, true);
    assert!(vault.contains_profile(&key_profile).unwrap());
    key_session.close().unwrap();
    assert!(vault.contains_profile(&key_profile).unwrap());
    let _second_key = login(2, false);
    assert_eq!(
        fs::read_to_string(svc.base.join("a.logins")).unwrap(),
        "login\nlogin\n"
    );
}

#[test]
#[ignore = "requires local storage fixtures"]
fn saved_ssh_gateways_keep_auth_separate_and_reuse_the_target_for_sftp() {
    use rift_core::{ProfileStore, SshAuth};
    let svc = fixtures::start(false);
    let passphrase = "temporary fixture passphrase";
    let path = rift_desktop::generate_key(&svc.base, "fixture key", passphrase).unwrap();
    let mut store = ProfileStore::new_in_memory();
    for (i, id) in ["a", "b", "c"].into_iter().enumerate() {
        let config = SshConfig {
            host: "127.0.0.1".into(),
            username: "fixture".into(),
            port: svc.ports[i],
            jump_profile_id: [None, Some("a".into()), Some("b".into())][i].clone(),
            auth: if i == 1 {
                SshAuth::PrivateKey {
                    key_path: path.clone(),
                    has_passphrase: true,
                }
            } else {
                Default::default()
            },
            ..Default::default()
        };
        store
            .add(ConnectionProfile::new(
                id,
                id,
                ConnectionConfig::Ssh(config),
            ))
            .unwrap();
    }
    let vault = CredentialVault::in_memory();
    let destination = store.get("c").unwrap();
    let ConnectionConfig::Ssh(c) = &destination.config else {
        unreachable!()
    };
    let options = SshOptions {
        isolated_hosts: Some(svc.base.join("known_hosts")),
    };
    assert!(
        SshLink::new(
            destination.clone(),
            vault.clone(),
            options.clone(),
            Arc::new(|| {})
        )
        .is_err()
    );
    for attempt in 0..2 {
        let link = SshLink::from_store(
            destination.clone(),
            &store,
            vault.clone(),
            options.clone(),
            Arc::new(|| {}),
        )
        .unwrap();
        let session = link.terminal(TerminalSize::DEFAULT).unwrap();
        let until = Instant::now() + Duration::from_secs(12);
        let mut events = Vec::new();
        while !session.ready() {
            if let Some(prompt) = link.take_prompt() {
                let server = prompt.gateway.as_ref().map_or("c", |p| p.id.as_str());
                events.push((server.to_owned(), prompt.confirm));
                if prompt.confirm {
                    assert!(prompt.message.contains("SHA256:"));
                    prompt.submit(String::new(), false);
                } else {
                    assert!(prompt.can_save);
                    if server == "b" {
                        assert!(prompt.message.contains("私钥口令"));
                        prompt.submit(passphrase.to_owned(), true);
                    } else {
                        prompt.submit(svc.password.clone(), true);
                    }
                }
            }
            assert!(
                session.is_alive() && Instant::now() < until,
                "jump failed {events:?} {:?}",
                session.snapshot().lines
            );
            thread::sleep(Duration::from_millis(20));
        }
        if attempt == 0 {
            assert_eq!(
                events,
                [
                    ("a", true),
                    ("a", false),
                    ("b", true),
                    ("b", false),
                    ("c", true),
                    ("c", false)
                ]
                .map(|(s, c)| (s.to_owned(), c))
            );
        } else {
            assert!(events.is_empty(), "saved prompt recurred: {events:?}");
        }
        assert!(vault.contains_profile(store.get("a").unwrap()).unwrap());
        assert!(vault.contains_profile(store.get("b").unwrap()).unwrap());
        assert!(vault.contains_profile(destination).unwrap());
        for (from, port) in [("a", svc.ports[1]), ("b", svc.ports[2])] {
            assert_eq!(
                fs::read_to_string(svc.base.join(format!("{from}.jumped"))).unwrap(),
                port.to_string()
            );
        }
        let dest = ConnectionProfile::new(
            "c",
            "c",
            ConnectionConfig::Sftp(SftpConfig {
                host: c.host.clone(),
                username: c.username.clone(),
                port: c.port,
                ..Default::default()
            }),
        );
        let fs = open_sftp(&dest, link.session().unwrap()).unwrap();
        assert_eq!(fs.read_range("/src/hello 中文.txt", 7, 4).unwrap(), b"file");
        assert!(!session.snapshot().lines.join("\n").contains(&svc.password));
        assert!(!session.snapshot().lines.join("\n").contains(passphrase));
        if attempt == 0 {
            check_forwards(&svc.base, link.session().unwrap(), destination);
            session.write_bytes(b"exit\r").unwrap();
            let deadline = Instant::now() + Duration::from_secs(6);
            while session.is_alive() {
                assert!(Instant::now() < deadline, "remote shell did not exit");
                thread::sleep(Duration::from_millis(20));
            }
        } else {
            session.close().unwrap();
        }
        // The two jump hosts must stay up for the original SFTP subsystem,
        // regardless of how the user ends the shell.
        thread::sleep(Duration::from_millis(300));
        assert_eq!(
            fs.read_range("/src/hello 中文.txt", 7, 4)
                .unwrap_or_else(|err| panic!(
                    "after SSH close, attempt {attempt}, connection online = {}: {err}",
                    link.session().is_some()
                )),
            b"file"
        );
        drop(fs);
        let deadline = Instant::now() + Duration::from_secs(6);
        while link.session().is_some() {
            assert!(
                Instant::now() < deadline,
                "unused transport did not shut down"
            );
            thread::sleep(Duration::from_millis(40));
        }
    }
    for id in ["a", "b", "c"] {
        assert_eq!(
            fs::read_to_string(svc.base.join(format!("{id}.logins")))
                .unwrap()
                .lines()
                .count(),
            2
        );
    }
}

#[test]
#[ignore = "requires local storage fixtures"]
fn manual_jumps_keep_sftp_alive_after_closing_the_terminal() {
    let svc = fixtures::start(false);
    let config = SshConfig {
        host: "127.0.0.1".into(),
        username: "fixture".into(),
        port: svc.ports[2],
        jump_host: Some(format!(
            "fixture@127.0.0.1:{},fixture@127.0.0.1:{}",
            svc.ports[0], svc.ports[1]
        )),
        ..Default::default()
    };
    let link = SshLink::new(
        ConnectionProfile::new("dest", "target", ConnectionConfig::Ssh(config.clone())),
        CredentialVault::in_memory(),
        SshOptions {
            isolated_hosts: Some(svc.base.join("pretrusted")),
        },
        Arc::new(|| {}),
    )
    .unwrap();
    let session = link.terminal(TerminalSize::DEFAULT).unwrap();
    let until = Instant::now() + Duration::from_secs(12);
    let mut prompts = 0;
    while !session.ready() {
        if let Some(prompt) = link.take_prompt() {
            assert!(!prompt.confirm, "unexpected new host");
            assert_eq!(prompt.can_save, prompt.gateway.is_none());
            prompt.submit(svc.password.clone(), false);
            prompts += 1;
        }
        assert!(
            session.is_alive() && Instant::now() < until,
            "manual jump failed {:?}",
            session.snapshot().lines
        );
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(prompts, 3);
    let files = open_sftp(
        &ConnectionProfile::new(
            "c",
            "target",
            ConnectionConfig::Sftp(SftpConfig {
                host: config.host,
                port: config.port,
                username: config.username,
                ..Default::default()
            }),
        ),
        link.session().unwrap(),
    )
    .unwrap();
    session.close().unwrap();
    thread::sleep(Duration::from_millis(1400));
    assert_eq!(
        files.read_range("/src/hello 中文.txt", 7, 4).unwrap(),
        b"file"
    );
    for id in ["a", "b", "c"] {
        assert_eq!(
            fs::read_to_string(svc.base.join(format!("{id}.logins"))).unwrap(),
            "login\n"
        );
    }
    drop(files);
    let deadline = Instant::now() + Duration::from_secs(6);
    while link.session().is_some() {
        assert!(
            Instant::now() < deadline,
            "manual jump transport is still running"
        );
        thread::sleep(Duration::from_millis(40));
    }
}
