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
        assert!(cx.debug_bounds("reign-origin").is_none());
        click(cx, "reign-endpoint");
        assert!(cx.debug_bounds("reign-origin").is_some());
        click(cx, "reign-endpoint");
        assert!(!view.read_with(cx, |app, _| app.reign.busy()));
        click(cx, "library-connections");
    }
}

#[gpui::test]
#[ignore = "uses tools/test_reign.py with RIFT_TEST_DESKTOP"]
fn desktop_login_pair_and_sign_out(cx: &mut TestAppContext) {
    let (view, cx) = cx.add_window_view(|w, cx| {
        let mut store = ProfileStore::with_starter_profiles();
        let profile = parse_quick_uri("ssh://demo@demo.invalid").unwrap();
        store.add(profile).unwrap();
        let app = RiftApp::new(store, cx);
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
    click(cx, "reign-endpoint");
    cx.simulate_input(&std::env::var("RIFT_TEST_REIGN").unwrap());
    click(cx, "reign-login");
    let start = std::time::Instant::now();
    while cx.opened_url().is_none() {
        tick(cx);
        assert!(start.elapsed() < Duration::from_secs(15));
        std::thread::sleep(Duration::from_millis(18));
    }
    let dir = PathBuf::from(std::env::var("RIFT_TEST_DATA").unwrap());
    std::fs::write(
        dir.join("new"),
        serde_json::to_vec(&("admin", cx.opened_url().unwrap(), None::<String>)).unwrap(),
    )
    .unwrap();
    std::fs::rename(dir.join("new"), dir.join("request")).unwrap();
    wait(cx);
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
