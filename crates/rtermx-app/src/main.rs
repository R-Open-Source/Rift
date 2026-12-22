use gpui::{
    App, AppContext, Bounds, Focusable, QuitMode, TitlebarOptions, WindowBounds, WindowOptions, px,
    size,
};
use rtermx_app::RtermxApp;

fn main() {
    if let Some(code) = rtermx_desktop::handle_askpass() {
        std::process::exit(code);
    }
    #[cfg(unix)]
    if std::env::args_os().nth(1).is_some_and(|arg| arg == "ctl") {
        std::process::exit(rtermx_desktop::control::run_cli());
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
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(500.), px(360.))),
                    // Our tab strip shares the native caption. Without this, AppKit can
                    // hold clicks on tab controls while waiting for a titlebar drag.
                    app_owns_titlebar_drag: cfg!(target_os = "macos"),
                    titlebar: Some(TitlebarOptions {
                        title: Some("rTermX".into()),
                        appears_transparent: cfg!(target_os = "macos"),
                        traffic_light_position: cfg!(target_os = "macos")
                            .then(|| gpui::point(px(14.), px(16.))),
                    }),
                    ..Default::default()
                };
                if let Err(err) = cx
                    .open_window(options, |window, cx| {
                        let view = cx.new(RtermxApp::load_default);
                        // Accept a saved profile ID only, never credentials on the command line.
                        let mut args=std::env::args_os().skip(1);
                        if args.next().is_some_and(|arg|arg=="--profile")
                            && let Some(id)=args.next().and_then(|s|s.into_string().ok()){
                            view.update(cx,|app,cx|app.open_saved_profile_async(&id,cx));
                        }
                        let focus_handle = view.read(cx).focus_handle(cx);
                        window.focus(&focus_handle, cx);
                        window.on_next_frame(|_, _| rtermx_desktop::update::confirm_launch());
                        view
                    })
                    .await
                {
                    eprintln!("failed to open rTermX GPUI window: {err:#}");
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();
            cx.activate(true);
        });
}
