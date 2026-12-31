use super::*;
use gpui::{Modifiers, TestAppContext, VisualTestContext};

fn tick(cx: &mut VisualTestContext) {
    cx.executor().advance_clock(Duration::from_millis(45));
    cx.run_until_parked()
}
fn click(cx: &mut VisualTestContext, id: &'static str) {
    tick(cx);
    let rect = cx
        .debug_bounds(id)
        .unwrap_or_else(|| panic!("missing {id}"));
    assert!(rect.size.width > px(5.) && rect.size.height > px(5.));
    cx.simulate_click(rect.center(), Modifiers::none());
    tick(cx)
}
#[gpui::test]
fn optional_sign_in_does_not_replace_the_local_workspace(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|w, cx| {
        let app = RiftApp::new(ProfileStore::with_starter_profiles(), cx);
        w.focus(&app.focus_handle, cx);
        app
    });
    for width in [1240., 810., 550., 500.] {
        cx.simulate_resize(gpui::size(px(width), px(520.)));
        tick(cx);
        assert!(cx.debug_bounds("connection-search").is_some());
        assert!(cx.opened_url().is_none());
        click(cx, "library-reign");
        assert!(cx.opened_url().is_none());
        assert!(cx.debug_bounds("connection-search").is_none());
        assert!(cx.debug_bounds("reign-login").is_some());
        assert!(cx.debug_bounds("reign-origin").is_some());
        for retired in [
            "library-devices",
            "devices-page",
            "device-pair",
            "reign-device-login",
            "reign-password",
            "terminal-sharing",
        ] {
            assert!(
                cx.debug_bounds(retired).is_none(),
                "unexpected entry {retired}"
            );
        }
        assert!(!view.read_with(cx, |app, _| app.reign.wants_sync));
        click(cx, "reign-sync-opt-in");
        assert!(view.read_with(cx, |app, _| app.reign.wants_sync));
        click(cx, "reign-sync-opt-in");
        assert!(!view.read_with(cx, |app, _| app.reign.busy()));
        click(cx, "library-connections");
    }
}

#[gpui::test]
fn paste_previews_locally_and_only_copies_the_device_public_key(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|w, cx| {
        let app = RiftApp::new(ProfileStore::with_starter_profiles(), cx);
        w.focus(&app.focus_handle, cx);
        app
    });
    cx.simulate_resize(gpui::size(px(810.), px(700.)));
    let wait = |cx: &mut VisualTestContext| {
        let deadline = std::time::Instant::now() + Duration::from_secs(12);
        while view.read_with(cx, |app, _| app.reign.busy()) {
            tick(cx);
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        tick(cx);
    };
    click(cx, "library-reign");
    wait(cx);
    let paste = |cx: &mut VisualTestContext, raw: String| {
        cx.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string(raw)));
        click(cx, "reign-paste");
        wait(cx);
        assert!(cx.opened_url().is_none());
        assert!(cx.debug_bounds("reign-password").is_none());
        assert!(cx.debug_bounds("reign-pin").is_none());
    };
    paste(cx, "route://fixture.invalid#unsupported=1".into());
    assert!(view.read_with(cx, |app, _| app.reign.failed && app.reign.request.is_none()));
    let pin = "ab".repeat(32);
    paste(cx, format!("route://fixture.invalid#sha256={pin}"));
    view.read_with(cx, |app, _| {
        let Some(Login::Link(link)) = &app.reign.request else {
            panic!("expected a preview");
        };
        assert_eq!(link.destination(), "route://fixture.invalid:8788");
        assert_eq!(link.fingerprint(), pin);
        assert!(!link.is_device() && !app.reign.wants_sync);
        assert!(app.reign.origin.is_empty());
    });
    assert!(cx.debug_bounds("reign-confirm-link").is_some());
    click(cx, "reign-cancel");
    let mut last = None;
    for _ in 0..2 {
        click(cx, "reign-public-key");
        wait(cx);
        click(cx, "reign-copy-public");
        let public = cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap());
        assert_eq!(public.len(), 43);
        assert!(
            public
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        );
        if let Some(old) = last {
            assert_eq!(old, public);
        }
        last = Some(public);
        click(cx, "reign-public-key");
        assert!(cx.debug_bounds("reign-copy-public").is_none());
    }
    click(cx, "library-connections");
    assert!(cx.debug_bounds("connection-search").is_some());
}

#[gpui::test]
#[ignore = "uses tools/test_reign.py with RIFT_TEST_DESKTOP"]
fn desktop_login_pair_and_sign_out(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|w, cx| {
        let mut store = ProfileStore::with_starter_profiles();
        let dir = PathBuf::from(std::env::var("RIFT_TEST_DATA").unwrap());
        let mut profile = parse_quick_uri("ssh://demo@demo.invalid").unwrap();
        if let rift_core::ConnectionConfig::Ssh(c) = &mut profile.config {
            c.auth = rift_core::SshAuth::PrivateKey {
                key_path: rift_desktop::generate_key(&dir, "demo_key", "fixture-key-passphrase")
                    .unwrap(),
                has_passphrase: true,
            };
        }
        store.add(profile.clone()).unwrap();
        let app = RiftApp::new(store, cx);
        app.vault
            .set_password(
                &LoginKey::ssh_password(&profile).unwrap(),
                "fixture-desktop-password",
            )
            .unwrap();
        app.vault
            .set_password(
                &LoginKey::ssh_passphrase(&profile).unwrap(),
                "fixture-key-passphrase",
            )
            .unwrap();
        w.focus(&app.focus_handle, cx);
        app
    });
    cx.simulate_resize(gpui::size(px(1200.), px(756.)));
    let wait = |cx: &mut VisualTestContext| {
        let deadline = std::time::Instant::now() + Duration::from_secs(32);
        while view.read_with(cx, |app, _| app.reign.busy()) {
            tick(cx);
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(15));
        }
        tick(cx);
        view.read_with(cx, |app, _| {
            assert!(!app.reign.failed, "{}", app.reign.note)
        });
    };
    click(cx, "library-reign");
    let dir = PathBuf::from(std::env::var("RIFT_TEST_DATA").unwrap());
    let password = Zeroizing::new(std::fs::read_to_string(dir.join("admin.secret")).unwrap());
    click(cx, "reign-origin");
    cx.simulate_input(&std::env::var("RIFT_TEST_REIGN").unwrap());
    click(cx, "reign-login");
    wait(cx);
    assert!(cx.opened_url().is_none());
    assert!(cx.debug_bounds("reign-password").is_none());
    click(cx, "reign-pin");
    cx.simulate_input(&std::env::var("RIFT_TEST_PIN").unwrap());
    click(cx, "reign-verify");
    wait(cx);
    click(cx, "reign-user");
    cx.simulate_input("admin");
    click(cx, "reign-password");
    cx.simulate_input("temporary-input");
    click(cx, "library-credentials");
    assert!(view.read_with(cx, |app, _| app.reign.password.is_empty()
        && app.reign.request.is_none()));
    click(cx, "library-reign");
    click(cx, "reign-login");
    wait(cx);
    assert!(cx.debug_bounds("reign-pin").is_none());
    click(cx, "reign-password");
    cx.simulate_input("should-disappear");
    cx.executor().advance_clock(Duration::from_secs(121));
    tick(cx);
    assert!(cx.debug_bounds("reign-password").is_none());
    assert!(view.read_with(cx, |app, _| app.reign.password.is_empty()
        && app.reign.failed));
    click(cx, "reign-login");
    wait(cx);
    click(cx, "reign-user");
    cx.simulate_input("admin");
    click(cx, "reign-password");
    cx.simulate_input(&password);
    click(cx, "reign-approve");
    wait(cx);
    assert!(cx.debug_bounds("reign-create").is_none());
    assert!(cx.debug_bounds("reign-pair").is_none());
    assert!(view.read_with(cx, |app, _| {
        app.reign.login.as_ref().is_some_and(|a| !a.sync_enabled())
    }));
    click(cx, "reign-enable-sync");
    wait(cx);
    click(cx, "reign-user");
    cx.simulate_input("admin");
    click(cx, "reign-password");
    cx.simulate_input(&password);
    click(cx, "reign-approve");
    wait(cx);
    assert!(cx.opened_url().is_none());
    assert!(view.read_with(cx, |app, _| app.reign.password.is_empty()));
    assert!(view.read_with(cx, |app, _| app.reign.directory.is_none()
        && app.store.sync_index().is_none()));
    click(cx, "reign-create");
    wait(cx);
    click(cx, "reign-sync");
    click(cx, "reign-confirm");
    wait(cx);
    assert_eq!(
        view.read_with(cx, |app, _| app.store.sync_index().unwrap().revision),
        1
    );
    let account = view.read_with(cx, |app, _| app.reign.login.clone().unwrap());
    let (_, first, rev) = network()
        .unwrap()
        .block_on(account.pull_saved(true))
        .unwrap();
    assert!(
        first.keys.is_empty()
            && first
                .logins
                .values()
                .any(|v| v.password == "fixture-desktop-password")
            && rev == 1
    );
    click(cx, "reign-include-keys");
    click(cx, "reign-sync");
    click(cx, "reign-confirm-cancel");
    assert!(!view.read_with(cx, |app, _| app.reign.include_keys));
    assert_eq!(
        network()
            .unwrap()
            .block_on(account.directory())
            .unwrap()
            .revision,
        1
    );
    click(cx, "reign-include-keys");
    click(cx, "reign-sync");
    click(cx, "reign-confirm");
    wait(cx);
    assert!(!view.read_with(cx, |app, _| app.reign.include_keys));
    let (_, second, rev) = network()
        .unwrap()
        .block_on(account.pull_saved(true))
        .unwrap();
    assert!(
        second.keys.len() == 1
            && second
                .profile_keys
                .values()
                .any(|v| v.passphrase == "fixture-key-passphrase")
            && rev == 2
    );
    click(cx, "reign-sync");
    wait(cx);
    let (_, kept, rev) = network()
        .unwrap()
        .block_on(account.pull_saved(true))
        .unwrap();
    assert!(kept == second && rev == 2);
    click(cx, "reign-invite");
    wait(cx);
    let invited = cx.update(|_, cx| cx.read_from_clipboard().unwrap().text().unwrap());
    assert!(invited.starts_with("rift2."));
    click(cx, "reign-logout");
    wait(cx);
    assert!(view.read_with(cx, |app, _| app.reign.login.is_none()
        && !app.settings.settings().reign_authorized
        && app.store.profiles().len() == 2));
    click(cx, "library-connections");
    assert!(cx.debug_bounds("connection-search").is_some());
}
