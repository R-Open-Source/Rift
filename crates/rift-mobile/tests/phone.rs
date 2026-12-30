//! The Android and Swift entry points exercised against a disposable SSH server.
#![cfg(unix)]
use rift_mobile::{MobileTerminal, Phase, SshTarget, TerminalFrame};
use std::{
    fs,
    time::{Duration, Instant},
};

#[path = "../../../tools/storage_fixtures.rs"]
mod fixtures;

fn wait(session: &MobileTerminal, ready: impl Fn(&TerminalFrame) -> bool) -> TerminalFrame {
    let deadline = Instant::now() + Duration::from_secs(12);
    let mut revision = 0;
    loop {
        assert!(
            Instant::now() < deadline,
            "timed out at revision {revision}"
        );
        if let Some(frame) = session.next_frame(revision, 500) {
            revision = frame.revision;
            if ready(&frame) {
                return frame;
            }
            assert_ne!(frame.phase, Phase::Disconnected, "{}", frame.message);
        }
    }
}
#[test]
#[ignore = "requires the loopback-only SSH fixture"]
fn direct_login_host_pin_key_reconnect_and_terminal_io() {
    let service = fixtures::start(false);
    let path = service.base.join("app");
    let open = |password: &str, private_key: String| {
        MobileTerminal::new(
            SshTarget {
                host: "127.0.0.1".into(),
                port: service.ports[0],
                user: "fixture".into(),
                password: password.into(),
                private_key,
                passphrase: String::new(),
                certificate: String::new(),
            },
            path.to_str().unwrap().into(),
            46,
            21,
        )
        .unwrap()
    };
    let terminal = open("", String::new());
    let prompt = wait(&terminal, |f| f.phase == Phase::ConfirmHost);
    assert!(prompt.fingerprint.starts_with("SHA256:"));
    assert!(!service.base.join("a.logins").exists());
    assert!(!terminal.answer(prompt.prompt_id, false, "wrong kind".into()));
    assert!(terminal.answer(prompt.prompt_id, true, String::new()));
    let password = wait(&terminal, |f| f.phase == Phase::Password);
    assert!(!terminal.answer(prompt.prompt_id, true, String::new()));
    assert!(terminal.answer(password.prompt_id, false, service.password.clone()));
    let live = wait(&terminal, |f| {
        f.phase == Phase::Connected && !f.spans.is_empty()
    });
    assert_eq!((live.cols, live.rows), (46, 21));
    assert!(terminal.copy_screen().contains("SSH 测试会话已就绪"));
    assert!(live.spans.iter().any(|s| s.width == 2 && s.text == "测"));
    terminal.resize(62, 18);
    terminal.write("rift-capture".into()).unwrap();
    terminal.key("enter".into()).unwrap();
    let frame = wait(&terminal, |f| {
        f.spans.iter().any(|s| s.text.contains("SSH_IO_OK"))
    });
    assert_eq!((frame.cols, frame.rows), (62, 18));
    assert!(
        frame
            .spans
            .iter()
            .any(|s| s.text.contains("SSH_IO_OK") && s.ink == 0x82c7a5)
    );
    assert!(!terminal.copy_screen().contains(&service.password));
    terminal.disconnect();
    assert!(terminal.write("ignored".into()).is_err());
    let fresh = open(
        "",
        fs::read_to_string(service.base.join("identity")).unwrap(),
    );
    wait(&fresh, |f| f.phase == Phase::Connected);
    assert_eq!(
        fs::read_to_string(service.base.join("a.logins"))
            .unwrap()
            .lines()
            .count(),
        2
    );
    fresh.disconnect();
    let known = path.join("known_hosts");
    let data = fs::read_to_string(&known).unwrap();
    assert!(!data.contains(&service.password));
    // Same address, different valid server key. No dialog or secret is permitted.
    let public = fs::read_to_string(service.base.join("pretrusted")).unwrap();
    let other = public
        .lines()
        .find(|line| line.contains(&service.ports[1].to_string()))
        .unwrap()
        .replacen(
            &service.ports[1].to_string(),
            &service.ports[0].to_string(),
            1,
        );
    fs::write(&known, format!("{other}\n")).unwrap();
    let changed = open(&service.password, String::new());
    let error = wait(&changed, |f| f.phase != Phase::Connecting);
    assert_eq!(error.phase, Phase::Disconnected, "{}", error.message);
    assert!(error.message.contains("主机密钥"));
    assert!(
        error.spans.is_empty(),
        "SSH diagnostics must not impersonate remote output"
    );
    assert!(changed.copy_screen().is_empty());
    assert_eq!(
        fs::read_to_string(service.base.join("a.logins"))
            .unwrap()
            .lines()
            .count(),
        2
    );
    assert_eq!(fs::read_to_string(known).unwrap(), format!("{other}\n"));
}

#[test]
#[ignore = "requires the loopback-only SSH fixture"]
fn imported_ssh_certificate_is_used_with_the_in_memory_key() {
    let svc = fixtures::start(false);
    fs::write(svc.base.join("a.key-only"), "").unwrap();
    let app = svc.base.join("app");
    let login = MobileTerminal::new(
        SshTarget {
            host: "127.0.0.1".into(),
            port: svc.ports[0],
            user: "certuser".into(),
            password: String::new(),
            private_key: fs::read_to_string(svc.base.join("identity")).unwrap(),
            passphrase: String::new(),
            certificate: fs::read_to_string(svc.base.join("user-cert.pub")).unwrap(),
        },
        app.to_str().unwrap().into(),
        46,
        21,
    )
    .unwrap();
    let prompt = wait(&login, |f| f.phase == Phase::ConfirmHost);
    assert!(login.answer(prompt.prompt_id, true, String::new()));
    wait(&login, |f| f.phase == Phase::Connected);
    login.disconnect();
}
