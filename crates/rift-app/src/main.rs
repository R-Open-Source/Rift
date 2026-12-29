#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use gpui::{
    App, AppContext, Bounds, Focusable, QuitMode, TitlebarOptions, WindowBounds, WindowOptions, px,
    size,
};
use rift_app::RiftApp;

fn main() {
    let arg = std::env::args_os().nth(1);
    if arg.as_ref().is_some_and(|a| a == "--version" || a == "-V") {
        println!("Rift {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if arg.as_ref().is_some_and(|a| a == "--edition") {
        println!("{}", rift_desktop::update::EDITION);
        return;
    }
    if arg.as_ref().is_some_and(|a| a == "--check-update") {
        use rift_desktop::update::{Check, Updater, VERSION};
        let channel = rift_core::SettingsStore::load_default()
            .settings()
            .update_channel;
        match Updater::current().check_channel(channel) {
            Ok(Check::Available(update)) => println!(
                "Rift v{VERSION} · GitHub {} v{}",
                if update.is_prerelease() {
                    "预发布版"
                } else {
                    "正式版"
                },
                update.version()
            ),
            Ok(Check::Current) => println!("Rift v{VERSION} · GitHub 已是最新版本"),
            Ok(Check::NoRelease) => println!("Rift v{VERSION} · GitHub 暂无发布版本"),
            Err(error) => {
                eprintln!("检查 GitHub 更新失败，{error}");
                std::process::exit(1);
            }
        }
        return;
    }
    #[cfg(unix)]
    if arg.is_some_and(|arg| arg == "ctl") {
        std::process::exit(rift_desktop::control::run_cli());
    }
    gpui_platform::application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(|cx: &mut App| {
            if cx.text_system().all_font_names().is_empty() {
                eprintln!(
                    "warning: GPUI text system reported 0 fonts; text may not render \
                     (ensure `gpui_platform` enables `font-kit` on macOS and `wayland`/`x11` on Linux)"
                );
            }
            let bounds = Bounds::centered(None, size(px(1260.0), px(780.0)), cx);
            cx.spawn(async move |cx| {
                let options = WindowOptions {
                    #[cfg(target_os = "linux")]
                    app_id: Some("io.ayasukaran.rtermx.local".into()),
                    #[cfg(target_os = "linux")]
                    icon: Some(std::sync::Arc::new(
                        image::load_from_memory(include_bytes!("../icons/rift.png"))
                            .expect("bundled Rift icon")
                            .into_rgba8(),
                    )),
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(500.), px(360.))),
                    // Our tab strip shares the native caption. Without this, AppKit can
                    // hold clicks on tab controls while waiting for a titlebar drag.
                    app_owns_titlebar_drag: cfg!(target_os = "macos"),
                    titlebar: Some(TitlebarOptions {
                        title: Some("Rift".into()),
                        appears_transparent: cfg!(any(target_os = "macos", windows)),
                        traffic_light_position: cfg!(target_os = "macos")
                            .then(|| gpui::point(px(14.), px(16.))),
                    }),
                    ..Default::default()
                };
                if let Err(err) = cx
                    .open_window(options, |window, cx| {
                        let view = cx.new(RiftApp::load_default);
                        // Accept a saved profile ID only, never credentials on the command line.
                        let mut args=std::env::args_os().skip(1);
                        if args.next().is_some_and(|arg|arg=="--profile")
                            && let Some(id)=args.next().and_then(|s|s.into_string().ok()){
                            view.update(cx,|app,cx|app.open_saved_profile_async(&id,cx));
                        }
                        let focus_handle = view.read(cx).focus_handle(cx);
                        window.focus(&focus_handle, cx);
                        window.on_next_frame(|_, _| rift_desktop::update::confirm_launch());
                        view
                    })
                    .await
                {
                    eprintln!("无法打开 Rift 窗口，{err:#}");
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
            cx.activate(true);
        });
}
