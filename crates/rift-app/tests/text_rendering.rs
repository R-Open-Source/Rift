//! Main-thread regression tests proving that the real platform GPUI text system
//! (CoreText/`font-kit` on macOS, `CosmicTextSystem` via `wayland`/`x11` on Linux,
//! DirectWrite on Windows) is wired up and actually rasterizes glyphs and paints text.
//!
//! This test uses `harness = false` so it runs on the OS main thread (required by
//! macOS `MacPlatform::new`), preventing silent regression back to `gpui::NoopTextSystem`.

#[path = "../../../tools/storage_fixtures.rs"]
mod fixtures;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use gpui::{
    AppContext, Focusable, FontRun, HeadlessAppContext, PlatformTextSystem, RenderGlyphParams,
    TextSystem, font, point, px, size,
};
use rift_app::{RiftApp, TabKind, resolve_terminal_font_family};
use rift_core::{
    AppSettings, ConnectionConfig, ConnectionProfile, LocalTerminalConfig, ProfileStore,
    ShellSession,
};

// The pinned transfer target stays put regardless of tab order.
#[cfg(unix)]
const TAB_Y: f32 = 25.;
#[cfg(unix)]
const TRANSFER_X: f32 = 136.;

fn assert_glyph_rasterizes(
    platform_ts: &Arc<dyn PlatformTextSystem>,
    text_system: &TextSystem,
    family: &str,
    sample_char: char,
    font_size: f32,
) {
    let font_id = text_system.resolve_font(&font(family.to_string()));
    let glyph_id = platform_ts
        .glyph_for_char(font_id, sample_char)
        .unwrap_or_else(|| {
            panic!(
                "font family '{family}' (resolved {font_id:?}) returned no glyph for '{sample_char}'"
            )
        });

    let params = RenderGlyphParams {
        font_id,
        glyph_id,
        font_size: px(font_size),
        subpixel_variant: point(0, 0),
        scale_factor: 2.0,
        is_emoji: false,
        subpixel_rendering: false,
        dilation: 0,
    };

    let bounds = platform_ts
        .glyph_raster_bounds(&params)
        .unwrap_or_else(|err| {
            panic!("glyph_raster_bounds failed for '{family}'/'{sample_char}': {err:#}")
        });
    assert!(
        bounds.size.width.0 > 0 && bounds.size.height.0 > 0,
        "expected non-empty raster bounds for '{family}'/'{sample_char}', got {:?} \
         (is gpui_platform missing `font-kit` / `wayland` / `x11`?)",
        bounds.size
    );

    let (bitmap_size, bytes) = platform_ts
        .rasterize_glyph(&params, bounds)
        .unwrap_or_else(|err| {
            panic!("rasterize_glyph failed for '{family}'/'{sample_char}': {err:#}")
        });
    assert!(
        bitmap_size.width.0 > 0 && bitmap_size.height.0 > 0,
        "expected non-zero bitmap size for '{family}'/'{sample_char}', got {bitmap_size:?}"
    );
    assert!(
        bytes.iter().any(|&b| b > 0),
        "expected non-blank glyph alpha pixels for '{family}'/'{sample_char}' (got {} zero bytes)",
        bytes.len()
    );
}

fn assert_line_shapes_and_rasterizes(
    platform_ts: &Arc<dyn PlatformTextSystem>,
    text_system: &TextSystem,
    family: &str,
    sample_text: &str,
    font_size: f32,
) {
    let font_id = text_system.resolve_font(&font(family.to_string()));
    let layout = platform_ts.layout_line(
        sample_text,
        px(font_size),
        &[FontRun {
            len: sample_text.len(),
            font_id,
        }],
    );
    assert!(
        f32::from(layout.width) > 0.0 && !layout.runs.is_empty(),
        "expected non-empty line layout for '{sample_text}' in '{family}'"
    );

    let mut rasterized_any = false;
    for run in &layout.runs {
        for glyph in &run.glyphs {
            let params = RenderGlyphParams {
                font_id: run.font_id,
                glyph_id: glyph.id,
                font_size: px(font_size),
                subpixel_variant: point(0, 0),
                scale_factor: 2.0,
                is_emoji: glyph.is_emoji,
                subpixel_rendering: false,
                dilation: 0,
            };
            if let Ok(bounds) = platform_ts.glyph_raster_bounds(&params)
                && bounds.size.width.0 > 0
                && bounds.size.height.0 > 0
                && let Ok((_, bytes)) = platform_ts.rasterize_glyph(&params, bounds)
                && bytes.iter().any(|&b| b > 0)
            {
                rasterized_any = true;
                break;
            }
        }
        if rasterized_any {
            break;
        }
    }
    assert!(
        rasterized_any,
        "expected at least one shaped glyph in '{sample_text}' to rasterize non-blank pixels"
    );
}

#[derive(Clone, Copy)]
struct LogicalRect {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

fn count_matching_pixels_in_rect(
    raw_rgba: &[u8],
    img_size: (u32, u32),
    win_size: (f32, f32),
    rect: LogicalRect,
    predicate: impl Fn(u8, u8, u8) -> bool,
) -> usize {
    let (img_w, img_h) = img_size;
    let scale_x = img_w as f32 / win_size.0;
    let scale_y = img_h as f32 / win_size.1;
    let px0 = ((rect.x0 * scale_x).floor().max(0.0) as u32).min(img_w);
    let py0 = ((rect.y0 * scale_y).floor().max(0.0) as u32).min(img_h);
    let px1 = ((rect.x1 * scale_x).ceil().max(0.0) as u32).min(img_w);
    let py1 = ((rect.y1 * scale_y).ceil().max(0.0) as u32).min(img_h);

    let mut count = 0usize;
    for y in py0..py1 {
        for x in px0..px1 {
            let idx = ((y * img_w + x) * 4) as usize;
            if predicate(raw_rgba[idx], raw_rgba[idx + 1], raw_rgba[idx + 2]) {
                count += 1;
            }
        }
    }
    count
}

macro_rules! save_review_image {
    ($name:expr, $image:expr) => {
        if let Some(dir) = std::env::var_os("RIFT_SCREENSHOT_DIR") {
            let dir = std::path::PathBuf::from(dir);
            std::fs::create_dir_all(&dir).expect("create screenshot directory");
            $image
                .save(dir.join($name))
                .expect("save review screenshot");
        }
    };
}

fn main() {
    if std::env::args().any(|arg| arg == "--list") {
        println!("text_rendering: test");
        return;
    }

    let start = Instant::now();
    // Use `current_platform(false)` — matching `gpui_platform::application()` in `main.rs` —
    // because `WindowsPlatform::new(true)` intentionally instantiates `NoopTextSystem`, whereas
    // `current_platform(false)` initializes `AppleTextSystem` (macOS), `CosmicTextSystem` (Linux,
    // without touching X11/Wayland until `run()`), and `DirectWriteTextSystem` (Windows).
    let platform = gpui_platform::current_platform(false);
    let platform_ts = platform.text_system();

    // 1. Verify the compiled platform text system is real (never gpui::NoopTextSystem).
    let font_names = platform_ts.all_font_names();
    assert!(
        !font_names.is_empty(),
        "platform text system reported 0 font families — gpui_platform is likely missing `font-kit` (macOS) or `wayland`/`x11` (Linux)"
    );

    let text_system = TextSystem::new(platform_ts.clone());
    assert_glyph_rasterizes(&platform_ts, &text_system, ".SystemUIFont", 'A', 14.0);
    assert_glyph_rasterizes(&platform_ts, &text_system, ".SystemUIFont", 'r', 16.0);

    let default_term_font = AppSettings::default().embedded_font_family;
    let resolved_term_font = resolve_terminal_font_family(&default_term_font, &font_names);
    let resolved_generic_mono = resolve_terminal_font_family("monospace", &font_names);
    assert_ne!(
        resolved_generic_mono.to_ascii_lowercase(),
        "monospace",
        "generic 'monospace' alias should resolve to a concrete installed monospace font family"
    );
    assert_glyph_rasterizes(&platform_ts, &text_system, &resolved_term_font, 'M', 13.0);
    assert_glyph_rasterizes(&platform_ts, &text_system, &resolved_term_font, '0', 13.0);
    assert_glyph_rasterizes(
        &platform_ts,
        &text_system,
        &resolved_generic_mono,
        'M',
        13.0,
    );

    assert_line_shapes_and_rasterizes(
        &platform_ts,
        &text_system,
        ".SystemUIFont",
        "rift GPUI",
        14.0,
    );
    assert_line_shapes_and_rasterizes(
        &platform_ts,
        &text_system,
        &resolved_term_font,
        "echo hello_rift",
        13.0,
    );
    #[cfg(target_os = "macos")]
    assert_line_shapes_and_rasterizes(
        &platform_ts,
        &text_system,
        ".SystemUIFont",
        "中文终端测试",
        14.0,
    );

    // 2. Render full RiftApp in a real HeadlessAppContext using the platform text system
    //    and (when available, e.g. Metal on macOS) capture GPU screenshots to verify actual text pixels.
    let renderer_available = Arc::new(AtomicBool::new(false));
    let renderer_init_error = Arc::new(Mutex::new(None::<String>));
    let renderer_available_cb = Arc::clone(&renderer_available);
    let renderer_init_error_cb = Arc::clone(&renderer_init_error);
    let mut cx = HeadlessAppContext::with_platform(platform_ts.clone(), Arc::new(()), move || {
        match gpui_platform::current_headless_renderer() {
            Ok(Some(renderer)) => {
                renderer_available_cb.store(true, Ordering::Release);
                Ok(Some(renderer))
            }
            Ok(None) => Ok(None),
            Err(err) => {
                if let Ok(mut guard) = renderer_init_error_cb.lock() {
                    *guard = Some(format!("{err:#}"));
                }
                Ok(None)
            }
        }
    });

    let mut store = ProfileStore::with_starter_profiles();
    store
        .add(ConnectionProfile::new(
            "local-render-test",
            "项目终端",
            ConnectionConfig::LocalTerminal(LocalTerminalConfig {
                shell: Some(if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }.into()),
                env: [("PS1".into(), "rift $ ".into())].into(),
                working_dir: Some(
                    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("../..")
                        .canonicalize()
                        .unwrap(),
                ),
                ..LocalTerminalConfig::default()
            }),
        ))
        .unwrap();

    // Only display these fixtures. The rendering test never connects to a remote host.
    for (id, label, host) in [
        ("dev", "开发服务器", "dev.example.com"),
        ("staging", "预发布环境", "staging.example.com"),
    ] {
        let mut profile = rift_core::parse_quick_uri(&format!("ssh://ops@{host}")).unwrap();
        profile.id = id.to_owned();
        profile.name = label.to_owned();
        profile.group = Some("服务器".into());
        store.add(profile).unwrap();
    }
    let narrow_store = store.clone();
    let win_w = 1260.0f32;
    let win_h = 780.0f32;
    let window = cx
        .open_window(size(px(win_w), px(win_h)), |window, cx| {
            let view = cx.new(|cx| RiftApp::new(store, cx));
            window.focus(&view.read(cx).focus_handle(cx), cx);
            view
        })
        .expect("failed to open headless RiftApp window");
    cx.run_until_parked();

    let has_renderer = renderer_available.load(Ordering::Acquire);
    for family in ["JetBrains Mono", "Fira Code"] {
        assert!(
            platform_ts.all_font_names().iter().any(|f| f == family),
            "{family} is missing"
        );
        assert_glyph_rasterizes(&platform_ts, &text_system, family, 'M', 14.);
    }
    #[cfg(target_os = "macos")]
    check_font_library(&mut cx, has_renderer);

    let init_err = renderer_init_error
        .lock()
        .ok()
        .and_then(|guard| guard.clone());
    #[cfg(target_os = "macos")]
    assert!(
        has_renderer,
        "expected Metal headless renderer on macOS, got error: {init_err:?}"
    );

    #[cfg(unix)]
    if has_renderer && std::env::var_os("RIFT_CAPTURE_PANES").is_some() {
        capture_terminal_panes(&mut cx, &fixtures::start(true));
        return;
    }
    if has_renderer
        && (std::env::var_os("RIFT_CAPTURE_CREDENTIALS").is_some()
            || std::env::var_os("RIFT_CAPTURE_EDITIONS").is_some())
    {
        capture_host_library(&mut cx);
        return;
    }
    #[cfg(unix)]
    if has_renderer && std::env::var_os("RIFT_CAPTURE_DEVICES").is_some() {
        capture_devices(&mut cx);
        return;
    }

    #[cfg(unix)]
    if has_renderer && std::env::var_os("RIFT_CAPTURE_TABS").is_some() {
        capture_live_ssh(&mut cx, &fixtures::start(true));
        return;
    }

    if let Some(dir) = std::env::var_os("RIFT_CAPTURE_SWITCHES").filter(|_| has_renderer) {
        capture_workspace_switches(&mut cx, &std::path::PathBuf::from(dir));
    }
    let title_rect = LogicalRect {
        x0: 12.0,
        y0: 6.0,
        x1: 84.0,
        y1: 38.0,
    };
    // Sample the actual label and plus, excluding the edges of the CTA.
    let create_rect = LogicalRect {
        x0: 1142.,
        y0: 60.,
        x1: 1226.,
        y1: 83.,
    };

    // 2a. The only page title is the pinned navigation item. Check the toolbar separately.
    cx.update_window(window.into(), |_, window, cx| {
        let _ = window.draw(cx);
    })
    .expect("welcome dark draw failed");

    if has_renderer {
        let welcome_dark = cx
            .capture_screenshot(window.into())
            .expect("welcome dark screenshot capture failed");
        save_review_image!("welcome-dark.png", &welcome_dark);
        let img_size = welcome_dark.dimensions();
        assert!(img_size.0 > 0 && img_size.1 > 0, "empty screenshot");

        let title_bright = count_matching_pixels_in_rect(
            welcome_dark.as_raw(),
            img_size,
            (win_w, win_h),
            title_rect,
            |r, g, b| r >= 120 && g >= 120 && b >= 180,
        );
        assert!(
            title_bright > 15,
            "expected rendered library navigation pixels in dark top bar, found only {title_bright}"
        );

        // GPUI SVG sprites need their own tint: an inherited colour leaves an empty hitbox.
        let library_ink = count_matching_pixels_in_rect(
            welcome_dark.as_raw(),
            img_size,
            (win_w, win_h),
            LogicalRect {
                x0: 10.,
                y0: 10.,
                x1: 35.,
                y1: 36.,
            },
            |r, g, b| r > 110 && g > 110 && b > 110,
        );
        assert!(library_ink > 12, "library icon is blank");
        let create_ink_dark_mode = count_matching_pixels_in_rect(
            welcome_dark.as_raw(),
            img_size,
            (win_w, win_h),
            create_rect,
            |r, g, b| r < 80 && g < 80 && b < 120,
        );
        assert!(
            create_ink_dark_mode > 40,
            "expected 新建连接 text in the dark mode toolbar, found only {create_ink_dark_mode}"
        );
    }

    // 2b. The same content must remain legible in light mode.
    let view = window.entity(&cx).expect("window entity");
    cx.update_entity(&view, |app, cx| {
        app.toggle_theme();
        cx.notify();
    });
    cx.run_until_parked();
    cx.advance_clock(Duration::from_millis(240));
    cx.update_window(window.into(), |_, window, cx| {
        let _ = window.draw(cx);
    })
    .expect("welcome light draw failed");

    if has_renderer {
        let welcome_light = cx
            .capture_screenshot(window.into())
            .expect("welcome light screenshot capture failed");
        save_review_image!("welcome-light.png", &welcome_light);
        let img_size = welcome_light.dimensions();

        let title_dark = count_matching_pixels_in_rect(
            welcome_light.as_raw(),
            img_size,
            (win_w, win_h),
            title_rect,
            |r, g, b| r <= 140 && g <= 145 && b > 135,
        );
        assert!(
            title_dark > 15,
            "expected dark library navigation pixels in light top bar, found only {title_dark}"
        );

        let create_ink_light_mode = count_matching_pixels_in_rect(
            welcome_light.as_raw(),
            img_size,
            (win_w, win_h),
            create_rect,
            |r, g, b| r > 190 && g > 190 && b > 215,
        );
        assert!(
            create_ink_light_mode > 40,
            "expected 新建连接 text in the light mode toolbar, found only {create_ink_light_mode}"
        );
    }

    // Switch back to dark mode and verify live PTY terminal output renders text glyphs.
    cx.update_entity(&view, |app, cx| {
        app.toggle_theme();
        let profile = app.store().get("local-render-test").unwrap().clone();
        app.open_profile(profile);
        cx.notify();
    });
    cx.run_until_parked();

    // Wait for the interactive shell. Sending before its line editor starts echoes the
    // command twice on macOS and can mask misplaced input in rendered snapshots.
    #[cfg(unix)]
    {
        let ready_deadline = Instant::now() + Duration::from_secs(5);
        while !cx.read_entity(&view, |app, _| {
            matches!(&app.active_tab().unwrap().kind, TabKind::LocalTerminal {session,..}
                if session.snapshot().lines.iter().any(|line| line.contains("rift $")))
        }) {
            assert!(
                Instant::now() < ready_deadline,
                "shell prompt did not appear"
            );
            thread::sleep(Duration::from_millis(15));
        }
    }
    cx.update_entity(&view, |app, cx| {
        app.send_active_terminal_command(Some(if cfg!(windows) {
            "echo RIFT_RENDERED_TEXT_OK".into()
        } else {
            "ls -1 crates".into()
        }));
        cx.notify();
    });
    cx.run_until_parked();

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut pty_ready = false;
    while Instant::now() < deadline {
        pty_ready = cx.read_entity(&view, |app, _| {
            if let Some(tab) = app.active_tab()
                && let TabKind::LocalTerminal { session, .. } = &tab.kind
            {
                return session.snapshot().lines.iter().any(|line| {
                    line.trim()
                        == if cfg!(windows) {
                            "RIFT_RENDERED_TEXT_OK"
                        } else {
                            "rift-terminal"
                        }
                });
            }
            false
        });
        if pty_ready {
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }
    assert!(
        pty_ready,
        "expected PTY command output in LocalTerminal tab"
    );

    cx.update_window(window.into(), |_, window, cx| {
        let _ = window.draw(cx);
    })
    .expect("terminal draw failed");

    if has_renderer {
        let term_img = cx
            .capture_screenshot(window.into())
            .expect("terminal screenshot capture failed");
        save_review_image!("terminal.png", &term_img);
        let img_size = term_img.dimensions();
        if std::env::var_os("RIFT_SCREENSHOT_DIR").is_some() {
            cx.update_entity(&view, |app, cx| {
                app.toggle_theme();
                cx.notify();
            });
            cx.run_until_parked();
            cx.advance_clock(Duration::from_millis(240));
            cx.update_window(window.into(), |_, window, cx| {
                let _ = window.draw(cx);
            })
            .unwrap();
            save_review_image!(
                "terminal-light.png",
                &cx.capture_screenshot(window.into()).unwrap()
            );
            cx.update_entity(&view, |app, cx| {
                app.toggle_theme();
                cx.notify();
            });
            cx.run_until_parked();
            cx.advance_clock(Duration::from_millis(240));
            cx.update_entity(&view, |app, cx| app.toggle_files_panel(cx));
            cx.run_until_parked();
            cx.advance_clock(Duration::from_millis(350));
            cx.update_window(window.into(), |_, window, cx| {
                let _ = window.draw(cx);
            })
            .unwrap();
            save_review_image!(
                "terminal-panel.png",
                &cx.capture_screenshot(window.into()).unwrap()
            );
            cx.update_entity(&view, |app, cx| app.toggle_files_panel(cx));
            cx.run_until_parked();
        }

        // Inspect only the upper terminal rows, outside the tabs and sidebar.
        let term_bright = count_matching_pixels_in_rect(
            term_img.as_raw(),
            img_size,
            (win_w, win_h),
            LogicalRect {
                x0: 16.0,
                y0: 59.0,
                x1: 900.0,
                y1: 150.0,
            },
            |r, g, b| r >= 160 && g >= 160 && b >= 160,
        );
        assert!(
            term_bright > 60,
            "expected rendered terminal output glyph pixels in terminal viewport, found only {term_bright}"
        );
    } else if let Some(err) = init_err {
        eprintln!("note: GPU screenshot assertions skipped (headless renderer unavailable: {err})");
    }

    // Verify cell colors survive parsing and GPU painting, including blank background cells.
    #[cfg(unix)]
    if has_renderer {
        cx.update_entity(&view, |app, cx| {
            app.send_active_terminal_command(Some(
                "printf '\\033[48;2;255;0;0m    \\033[0m\\n\\033[38;2;0;255;0mANSI_GREEN\\033[0m\\n中文输入与宽字符\\n'".into()
            ));
            cx.notify();
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cx.run_until_parked();
            let ready = cx.read_entity(&view, |app, _| {
                app.active_tab().is_some_and(|tab| match &tab.kind {
                    TabKind::LocalTerminal { session, .. } => session
                        .snapshot()
                        .cells
                        .iter()
                        .flatten()
                        .any(|cell| cell.background == rift_core::TerminalColor::Rgb(255, 0, 0)),
                    _ => false,
                })
            });
            if ready {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "PTY did not process RGB background sequence"
            );
            thread::sleep(Duration::from_millis(20));
        }
        cx.update_window(window.into(), |_, window, cx| {
            let _ = window.draw(cx);
        })
        .unwrap();
        let image = cx.capture_screenshot(window.into()).unwrap();
        save_review_image!("terminal-colors.png", &image);
        let red = image
            .pixels()
            .filter(|p| p[0] > 240 && p[1] < 12 && p[2] < 12)
            .count();
        let green = image
            .pixels()
            .filter(|p| p[0] < 12 && p[1] > 240 && p[2] < 12)
            .count();
        assert!(
            red > 200,
            "blank cells lost their ANSI RGB background: {red}"
        );
        assert!(
            green > 20,
            "terminal glyphs lost their ANSI RGB foreground: {green}"
        );
    }

    #[cfg(unix)]
    if has_renderer {
        verify_terminal_surface(&mut cx);
    }

    if has_renderer && std::env::var_os("RIFT_SCREENSHOT_DIR").is_some() {
        let capture =
            |cx: &mut HeadlessAppContext, handle: gpui::WindowHandle<RiftApp>, name: &str| {
                cx.run_until_parked();
                cx.update_window(handle.into(), |_, window, cx| {
                    let _ = window.draw(cx);
                })
                .unwrap();
                if !name.starts_with("frames/") {
                    cx.advance_clock(Duration::from_millis(360));
                    cx.update_window(handle.into(), |_, window, cx| {
                        let _ = window.draw(cx);
                    })
                    .unwrap();
                }
                save_review_image!(name, &cx.capture_screenshot(handle.into()).unwrap());
            };
        #[cfg(target_os = "macos")]
        capture_reflowed_listing(&mut cx);
        capture_library_demo(&mut cx);
        capture_host_library(&mut cx);
        cx.update_entity(&view, |app, cx| {
            app.open_edit_profile("dev");
            cx.notify();
        });
        capture(&mut cx, window, "connection-form.png");
        cx.update_entity(&view, |app, cx| {
            app.close_new_profile_modal();
            cx.notify();
        });
        cx.update_entity(&view, |app, cx| {
            app.open_terminals_manager_tab();
            cx.notify();
        });
        capture(&mut cx, window, "terminal-settings.png");
        cx.update_entity(&view, |app, cx| app.open_keychain(cx));
        capture(&mut cx, window, "credentials.png");
        cx.update_entity(&view, |app, cx| app.open_port_forwards(cx));
        capture(&mut cx, window, "forward-empty.png");
        click_at(&mut cx, window, 64., 74.);
        capture(&mut cx, window, "forward-create.png");

        let project = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .unwrap();
        let browse = |app: &mut RiftApp| {
            app.open_local_files_tab(rift_protocols::LocalFs::new(&project));
            let tab = app.active_tab_mut().unwrap();
            if let TabKind::FileBrowser { browser } = &mut tab.kind {
                let entries = &browser.current().entries;
                let file = entries
                    .iter()
                    .find(|entry| entry.name == "Cargo.toml")
                    .unwrap()
                    .clone();
                browser.current_mut().select_only(file.path.clone());
                let mut peer = rift_app::file_browser::FilePane::local(
                    rift_protocols::LocalFs::new(project.join("crates")),
                );
                peer.load();
                browser.panes[1] = peer;
            }
        };
        cx.update_entity(&view, |app, cx| {
            browse(app);
            cx.notify();
        });
        capture(&mut cx, window, "files.png");
        // Render a success and a name conflict using disposable local folders.
        let demo = tempfile::tempdir().unwrap();
        let outgoing = demo.path().join("outgoing");
        let incoming = demo.path().join("incoming");
        std::fs::create_dir_all(&outgoing).unwrap();
        std::fs::create_dir_all(&incoming).unwrap();
        let note = outgoing.join("项目说明.md");
        std::fs::write(&note, vec![b'a'; 64 * 1024]).unwrap();
        cx.update_entity(&view, |app, cx| {
            let b = app.active_tab_mut().unwrap().files_mut().unwrap();
            for (pane, dir) in b.panes.iter_mut().zip([outgoing, incoming]) {
                *pane = rift_app::file_browser::FilePane::local(rift_protocols::LocalFs::new(dir));
                pane.load();
            }
            b.panes[0].select_only(note.display().to_string());
            cx.notify();
        });
        cx.run_until_parked();
        click_at(&mut cx, window, 581., 67.);
        capture(&mut cx, window, "file-menu.png");
        click_at(&mut cx, window, 853., 490.);
        cx.update_entity(&view, |app, cx| app.copy_selected(0, cx));
        cx.run_until_parked();
        cx.update_entity(&view, |app, cx| app.copy_selected(0, cx));
        capture(&mut cx, window, "transfer-result.png");
        click_at(&mut cx, window, 1235., 22.);
        capture(&mut cx, window, "transfer-list.png");
        click_at(&mut cx, window, 432., 490.);
        cx.update_entity(&view, |app, cx| {
            app.close_tab_async(app.tabs().len() - 1, cx);
            browse(app);
            cx.notify();
        });
        cx.update_entity(&view, |app, cx| {
            app.toggle_theme();
            cx.notify();
        });
        capture(&mut cx, window, "files-light.png");
        cx.update_entity(&view, |app, cx| {
            let active = app.active_tab().unwrap().id;
            let index = app.tabs().iter().position(|t| t.id == active).unwrap();
            app.close_tab_async(index, cx);
        });
        cx.run_until_parked();
        click_at(&mut cx, window, 136., 22.);
        cx.update_entity(&view, |app, cx| {
            app.toggle_theme();
            let browser = app.active_tab_mut().unwrap().files_mut().unwrap();
            assert!(browser.panes[1].choose_server);
            assert!(browser.panes[0].choose_server && browser.panes[0].current_path.is_empty());
            cx.notify();
        });
        capture(&mut cx, window, "files-choose.png");
        if std::env::var_os("RIFT_CAPTURE_STORAGE").is_some() {
            use rift_app::file_browser::FilePane;
            use rift_core::{ProtocolError, SessionAuth, SftpConfig};
            let fixture = fixtures::start(true);
            let mut s3_store = ProfileStore::new_in_memory();
            let mut profile =
                rift_core::parse_quick_uri(&format!("s3://demo-one?endpoint={}", fixture.endpoint))
                    .unwrap();
            profile.id = "test-s3".into();
            profile.name = "项目构建存储".into();
            s3_store.add(profile).unwrap();
            s3_store
                .add(ConnectionProfile::new(
                    "project",
                    "项目终端",
                    ConnectionConfig::LocalTerminal(LocalTerminalConfig {
                        shell: Some(if cfg!(windows) { "cmd.exe" } else { "/bin/sh" }.into()),
                        working_dir: Some(project.clone()),
                        env: [
                            ("PS1".into(), "rift $ ".into()),
                            ("CLICOLOR".into(), "1".into()),
                            ("CLICOLOR_FORCE".into(), "1".into()),
                            ("COLUMNS".into(), "126".into()),
                        ]
                        .into(),
                        ..Default::default()
                    }),
                ))
                .unwrap();
            let s3_window = cx
                .open_window(size(px(1260.), px(780.)), |w, cx| {
                    let app = cx.new(|cx| RiftApp::new(s3_store, cx));
                    w.focus(&app.read(cx).focus_handle(cx), cx);
                    app
                })
                .unwrap();
            let s3_view = s3_window.entity(&cx).unwrap();
            cx.update_entity(&s3_view, |app, cx| {
                app.open_saved_profile_async("project", cx);
                app.open_saved_profile_async("test-s3", cx);
            });
            cx.run_until_parked();
            #[cfg(unix)]
            {
                let end = Instant::now() + Duration::from_secs(6);
                while !cx.read_entity(&s3_view, |app, _| matches!(&app.tabs()[0].kind, TabKind::LocalTerminal{session, ..} if session.read_text(None).unwrap_or_default().contains("rift $"))) {
                    assert!(Instant::now() < end, "test shell did not start");
                    thread::sleep(Duration::from_millis(12));
                }
                cx.read_entity(&s3_view, |app, _| {
                    app.tabs()[0]
                        .write_terminal_bytes(b"ls -lh crates\r")
                        .unwrap()
                });
            }
            capture(&mut cx, s3_window, "s3-auth.png");
            assert_eq!(
                cx.read_entity(&s3_view, |app, _| app.focused_target()),
                rift_app::FocusedTarget::AuthId
            );
            cx.update_window(s3_window.into(), |_, w, cx| {
                use gpui::EntityInputHandler;
                s3_view.update(cx, |app, cx| {
                    app.replace_text_in_range(None, "fixture", w, cx);
                    app.set_focused_target(rift_app::FocusedTarget::AuthSecret);
                    app.replace_text_in_range(None, &fixture.password, w, cx);
                });
                w.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx);
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_entity(&s3_view, |app, cx| {
                app.open_saved_profile_async("test-s3", cx);
                assert_eq!(app.tabs().len(), 2);
                let tab = app.active_tab_mut().unwrap();
                assert_eq!(tab.id, 2);
                let TabKind::FileBrowser { browser } = &mut tab.kind else {
                    panic!("S3 login did not complete")
                };
                assert!(browser.panes[0].choose_server && browser.panes[0].current_path.is_empty());
                let remote = &mut browser.panes[1];
                assert_eq!(remote.entries.len(), 10);
                let path = remote
                    .entries
                    .iter()
                    .find(|e| e.name == "build-1.13.tar.gz")
                    .unwrap()
                    .path
                    .clone();
                remote.select_only(path);
                cx.notify();
            });
            capture(&mut cx, s3_window, "s3-full.png");
            click_at(&mut cx, s3_window, 1231.5, 751.5);
            if std::env::var_os("RIFT_CAPTURE_PANE").is_some() {
                for n in 0..=21 {
                    if n > 0 {
                        cx.advance_clock(Duration::from_millis(17));
                    }
                    capture(&mut cx, s3_window, &format!("frames/pane-{n:02}.png"));
                }
            }
            cx.advance_clock(Duration::from_millis(400));
            capture(&mut cx, s3_window, "s3-adding.png");
            // Use a deterministic preview directory after the user requests
            // a second location. Never capture the real home directory.
            cx.update_entity(&s3_view, |app, cx| {
                let browser = app.active_tab_mut().unwrap().files_mut().unwrap();
                assert_eq!(browser.active, 0);
                let mut local = FilePane::local(rift_protocols::LocalFs::new(&project));
                local.load();
                browser.panes[0] = local;
                browser.active = 1;
                cx.notify();
            });
            capture(&mut cx, s3_window, "s3-connected.png");

            // In this 1260px fixture the detail columns and tools take 354px.
            // Widen the object name while leaving the local list untouched.
            {
                use gpui::{
                    Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
                    PlatformInput,
                };
                let button = MouseButton::Left;
                let modifiers = Modifiers::none();
                let grip = point(px(906.), px(140.));
                let end = grip + point(px(45.), px(0.));
                cx.update_window(s3_window.into(), |_, w, cx| {
                    w.dispatch_event(
                        PlatformInput::MouseDown(MouseDownEvent {
                            button,
                            modifiers,
                            position: grip,
                            click_count: 1,
                            first_mouse: false,
                        }),
                        cx,
                    );
                    let _ = w.draw(cx);
                    w.dispatch_event(
                        PlatformInput::MouseMove(MouseMoveEvent {
                            pressed_button: Some(button),
                            modifiers,
                            position: end,
                        }),
                        cx,
                    );
                })
                .unwrap();
                capture(&mut cx, s3_window, "s3-resizing.png");
                cx.update_window(s3_window.into(), |_, w, cx| {
                    w.dispatch_event(
                        PlatformInput::MouseUp(MouseUpEvent {
                            button,
                            modifiers,
                            position: end,
                            click_count: 1,
                        }),
                        cx,
                    );
                })
                .unwrap();
                capture(&mut cx, s3_window, "s3-wider-names.png");
                let from = point(px(1160.), px(477.));
                let to = point(px(842.), px(306.));
                cx.update_window(s3_window.into(), |_, w, cx| {
                    w.dispatch_event(
                        PlatformInput::MouseDown(MouseDownEvent {
                            button,
                            modifiers,
                            position: from,
                            click_count: 1,
                            first_mouse: false,
                        }),
                        cx,
                    );
                    w.dispatch_event(
                        PlatformInput::MouseMove(MouseMoveEvent {
                            pressed_button: Some(button),
                            modifiers,
                            position: from - point(px(2.), px(12.)),
                        }),
                        cx,
                    );
                    let _ = w.draw(cx);
                    w.dispatch_event(
                        PlatformInput::MouseMove(MouseMoveEvent {
                            pressed_button: Some(button),
                            modifiers,
                            position: to,
                        }),
                        cx,
                    );
                })
                .unwrap();
                capture(&mut cx, s3_window, "file-marquee.png");
                cx.update_window(s3_window.into(), |_, w, cx| {
                    w.dispatch_event(
                        PlatformInput::MouseUp(MouseUpEvent {
                            button,
                            modifiers,
                            position: to,
                            click_count: 1,
                        }),
                        cx,
                    );
                })
                .unwrap();
                cx.run_until_parked();
                assert_eq!(
                    cx.read_entity(&s3_view, |app, _| app
                        .active_tab()
                        .unwrap()
                        .files()
                        .unwrap()
                        .panes[1]
                        .selected_count()),
                    5
                );
                click_at(&mut cx, s3_window, 881., 107.);
                capture(&mut cx, s3_window, "inline-path.png");
                assert_eq!(
                    cx.read_entity(&s3_view, |app, _| app.focused_target()),
                    rift_app::FocusedTarget::FilePath(1)
                );
                cx.update_window(s3_window.into(), |_, w, cx| {
                    w.dispatch_keystroke(gpui::Keystroke::parse("escape").unwrap(), cx);
                })
                .unwrap();
                cx.read_entity(&s3_view, |app, _| {
                    let widths = app.settings().settings().file_columns;
                    assert_eq!(widths[0], Default::default());
                    assert_eq!(widths[1].modified, Some(96));
                });
            }
            cx.update_window(s3_window.into(), |_, w, cx| {
                w.dispatch_keystroke(
                    gpui::Keystroke::parse(if cfg!(target_os = "macos") {
                        "cmd-p"
                    } else {
                        "ctrl-shift-p"
                    })
                    .unwrap(),
                    cx,
                );
            })
            .unwrap();
            capture(&mut cx, s3_window, "library-active-s3.png");
            assert!(cx.read_entity(&s3_view, |app, _| app.active_tab().is_none()
                && app.tabs().len() == 2));
            cx.update_entity(&s3_view, |app, cx| {
                app.select_tab(0);
                cx.notify();
            });
            capture(&mut cx, s3_window, "session-terminal.png");
            #[cfg(target_os = "macos")]
            {
                let motion = std::env::var_os("RIFT_CAPTURE_MULTI").is_some();
                if motion {
                    capture_cursor_motion(&mut cx, s3_window);
                }
                cx.read_entity(&s3_view, |app, _| {
                    app.tabs()[0].write_terminal_bytes(b"ls\r").unwrap()
                });
                let deadline = Instant::now() + Duration::from_secs(5);
                let (x, y, readme, docs) = loop {
                    cx.advance_clock(Duration::from_millis(32));
                    cx.run_until_parked();
                    let hit = cx.read_entity(&s3_view, |app, cx| {
                        let TabKind::LocalTerminal { session, .. } = &app.tabs()[0].kind else {
                            return None;
                        };
                        let screen = session.snapshot();
                        let (row, line) = screen
                            .lines
                            .iter()
                            .enumerate()
                            .find(|(_, line)| line.contains("Cargo.toml"))?;
                        let col = line.find("Cargo.toml")? + 4;
                        let readme = line.find("README.md")? + 4;
                        let docs = line.find("docs")? + 2;
                        let sys = cx.text_system();
                        let settings = app.settings().settings();
                        let face = sys.resolve_font(&font(resolve_terminal_font_family(
                            &settings.embedded_font_family,
                            &sys.all_font_names(),
                        )));
                        let size = px(settings.embedded_font_size);
                        let cw = f32::from(sys.advance(face, size, 'M').unwrap().width);
                        let lh = f32::from(sys.ascent(face, size) + sys.descent(face, size))
                            .max(f32::from(size) * 1.35)
                            .ceil();
                        Some((
                            16. + cw * col as f32,
                            58. + lh * (row as f32 + 0.5),
                            16. + cw * readme as f32,
                            16. + cw * docs as f32,
                        ))
                    });
                    if let Some(hit) = hit {
                        break hit;
                    }
                    assert!(Instant::now() < deadline, "missing Cargo.toml in ls output");
                    thread::sleep(Duration::from_millis(12));
                };
                cx.update_window(s3_window.into(), |_, window, cx| {
                    let _ = window.draw(cx);
                })
                .unwrap();
                let reveal = |cx: &mut HeadlessAppContext, shift: bool| {
                    cx.update_window(s3_window.into(), |_, w, cx| {
                        w.dispatch_event(
                            gpui::PlatformInput::ModifiersChanged(gpui::ModifiersChangedEvent {
                                modifiers: gpui::Modifiers {
                                    shift,
                                    ..gpui::Modifiers::none()
                                },
                                capslock: gpui::Capslock { on: false },
                            }),
                            cx,
                        );
                    })
                    .unwrap();
                    cx.run_until_parked();
                };
                reveal(&mut cx, true);
                capture(&mut cx, s3_window, "ls-reveal.png");
                reveal(&mut cx, false);
                let multi = gpui::Modifiers {
                    platform: true,
                    ..gpui::Modifiers::none()
                };
                click_with_modifiers(&mut cx, s3_window, x, y, multi);
                reveal(&mut cx, false);
                cx.advance_clock(Duration::from_millis(250));
                capture(&mut cx, s3_window, "ls-selected.png");
                reveal(&mut cx, true);
                for (i, col) in [readme, docs].into_iter().enumerate() {
                    click_with_modifiers(&mut cx, s3_window, col, y, multi);
                    if motion {
                        for frame in 0..=6 {
                            cx.advance_clock(Duration::from_millis(33));
                            capture(
                                &mut cx,
                                s3_window,
                                &format!("frames/select-{i}-{frame}.png"),
                            );
                        }
                    }
                }
                capture(&mut cx, s3_window, "ls-multi-held.png");
                reveal(&mut cx, false);
                cx.advance_clock(Duration::from_millis(250));
                capture(&mut cx, s3_window, "ls-multi.png");
                // Opening one name in a group must leave the terminal visible.
                click_with_modifiers(
                    &mut cx,
                    s3_window,
                    readme,
                    y,
                    gpui::Modifiers {
                        alt: true,
                        ..gpui::Modifiers::none()
                    },
                );
                cx.run_until_parked();
                assert!(cx.read_entity(&s3_view, |app, _| {
                    app.focused_target() == rift_app::FocusedTarget::TerminalViewport
                        && app.tabs()[0].files().is_none()
                }));
                capture(&mut cx, s3_window, "terminal-open-single.png");
                let area = cx.read_entity(&s3_view, |app, cx| {
                    let TabKind::LocalTerminal { session, .. } = &app.tabs()[0].kind else {
                        unreachable!()
                    };
                    let screen = session.snapshot();
                    let settings = app.settings().settings();
                    let sys = cx.text_system();
                    let face = sys.resolve_font(&font(resolve_terminal_font_family(
                        &settings.embedded_font_family,
                        &sys.all_font_names(),
                    )));
                    let size = px(settings.embedded_font_size);
                    let cw = f32::from(sys.advance(face, size, 'M').unwrap().width);
                    let lh = f32::from(sys.ascent(face, size) + sys.descent(face, size))
                        .max(f32::from(size) * 1.35)
                        .ceil();
                    let at = |word: &str, after: bool| {
                        let (idx, line) = screen
                            .lines
                            .iter()
                            .enumerate()
                            .find(|(_, line)| line.ends_with(word))
                            .unwrap();
                        let col = if after {
                            line.len()
                        } else {
                            line.find(word).unwrap()
                        };
                        point(px(16. + cw * col as f32), px(58. + lh * (idx as f32 + 0.5)))
                    };
                    (at("rift-core", false), at("rift-protocols", true))
                });
                cx.update_window(s3_window.into(), |_, w, cx| {
                    use gpui::{
                        Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
                        PlatformInput,
                    };
                    let button = MouseButton::Left;
                    let modifiers = Modifiers::none();
                    w.dispatch_event(
                        PlatformInput::MouseDown(MouseDownEvent {
                            position: area.0,
                            button,
                            modifiers,
                            click_count: 1,
                            first_mouse: false,
                        }),
                        cx,
                    );
                    let _ = w.draw(cx);
                    w.dispatch_event(
                        PlatformInput::MouseMove(MouseMoveEvent {
                            position: area.1,
                            pressed_button: Some(button),
                            modifiers,
                        }),
                        cx,
                    );
                    assert!(!cx.has_active_drag());
                    w.dispatch_event(
                        PlatformInput::MouseUp(MouseUpEvent {
                            position: area.1,
                            button,
                            modifiers,
                            click_count: 1,
                        }),
                        cx,
                    );
                })
                .unwrap();
                capture(&mut cx, s3_window, "terminal-selected-lines.png");
                reveal(&mut cx, true);
                capture(&mut cx, s3_window, "terminal-selected-shift.png");
                reveal(&mut cx, false);
                cx.update_window(s3_window.into(), |_, w, cx| {
                    w.dispatch_keystroke(gpui::Keystroke::parse("escape").unwrap(), cx);
                    let _ = w.draw(cx);
                })
                .unwrap();
                for col in [x, readme, docs] {
                    click_with_modifiers(&mut cx, s3_window, col, y, multi);
                    cx.update_window(s3_window.into(), |_, w, cx| {
                        let _ = w.draw(cx);
                    })
                    .unwrap();
                }
                reveal(&mut cx, false);
                cx.update_window(s3_window.into(), |_, w, cx| {
                    let _ = w.draw(cx);
                })
                .unwrap();
                drag_selection_to_bucket(&mut cx, s3_window, (readme, y), motion);
                capture(&mut cx, s3_window, "ls-send-multi.png");
                cx.update_window(s3_window.into(), |_, w, cx| {
                    w.dispatch_keystroke(gpui::Keystroke::parse("escape").unwrap(), cx);
                })
                .unwrap();
                cx.update_entity(&s3_view, |app, cx| {
                    app.select_tab(0);
                    cx.notify();
                });
            }
            let toggle_sidebar = |cx: &mut HeadlessAppContext| {
                cx.update_window(s3_window.into(), |_, w, cx| {
                    w.dispatch_keystroke(
                        gpui::Keystroke::parse(if cfg!(target_os = "macos") {
                            "cmd-b"
                        } else {
                            "ctrl-shift-b"
                        })
                        .unwrap(),
                        cx,
                    );
                })
                .unwrap();
                cx.run_until_parked();
            };
            toggle_sidebar(&mut cx);
            assert!(cx.read_entity(&s3_view, |app, _| !app.sidebar_collapsed()));
            capture(&mut cx, s3_window, "session-terminal-sidebar.png");
            cx.update_entity(&s3_view, |app, cx| {
                app.select_tab(1);
                cx.notify();
            });
            capture(&mut cx, s3_window, "s3-sidebar.png");
            toggle_sidebar(&mut cx);
            cx.update_entity(&s3_view, |app, cx| {
                app.toggle_theme();
                cx.notify();
            });
            capture(&mut cx, s3_window, "s3-light.png");
            cx.update_entity(&s3_view, |app, cx| {
                app.toggle_theme();
                app.close_tab_async(0, cx);
                assert_eq!(app.tabs().len(), 1);
                assert_eq!(app.active_tab().unwrap().id, 2);
            });
            capture(&mut cx, s3_window, "s3-only.png");
            click_at(&mut cx, s3_window, 610., 68.);
            capture(&mut cx, s3_window, "s3-single.png");
            cx.read_entity(&s3_view, |app, _| {
                let panes = &app.active_tab().unwrap().files().unwrap().panes;
                assert!(panes[0].choose_server && panes[0].current_path.is_empty());
                assert!(!panes[1].choose_server);
            });
            #[cfg(unix)]
            capture_terminal_drag(&mut cx, s3_window, &fixture);
            cx.update_entity(&s3_view, |app, cx| {
                while !app.tabs().is_empty() {
                    app.close_tab_async(0, cx);
                }
            });
            cx.run_until_parked();
            #[cfg(unix)]
            capture_live_ssh(&mut cx, &fixture);
            let connect = |index: usize, path: &str| {
                let profile = ConnectionProfile::new(
                    format!("test-{index}"),
                    format!("回环服务 {index}"),
                    ConnectionConfig::Sftp(SftpConfig {
                        host: "127.0.0.1".into(),
                        port: fixture.ports[index],
                        username: "fixture".into(),
                        remote_path: path.into(),
                        ..Default::default()
                    }),
                );
                let mut auth = SessionAuth {
                    password: fixture.password.clone(),
                    ..Default::default()
                };
                let Err(ProtocolError::UntrustedHost(pin)) =
                    rift_protocols::open_storage(&profile, &auth)
                else {
                    panic!()
                };
                auth.trusted_fingerprint = pin;
                let fs = rift_protocols::open_storage(&profile, &auth).unwrap();
                let mut pane = FilePane::new(Arc::from(fs), Some(profile));
                pane.load();
                pane
            };
            let right = connect(1, "/dst");
            cx.update_entity(&view, |app, cx| {
                let browser = app.active_tab_mut().unwrap().files_mut().unwrap();
                browser.panes[1] = right;
                let mut local = FilePane::local(rift_protocols::LocalFs::new(&project));
                local.load();
                browser.panes[0] = local;
                browser.panes[0].select_only(project.join("README.md").display().to_string());
                cx.notify();
            });
            capture(&mut cx, window, "files-sftp.png");
            let mut left = connect(0, "/src");
            left.select_only("/src/hello 中文.txt".into());
            cx.update_entity(&view, |app, cx| {
                let browser = app.active_tab_mut().unwrap().files_mut().unwrap();
                browser.panes[0] = left;
                app.copy_selected(0, cx);
            });
            cx.run_until_parked();
            cx.read_entity(&view, |app, _| {
                let browser = app.active_tab().unwrap().files().unwrap();
                let transfer = browser
                    .transfer
                    .as_ref()
                    .unwrap()
                    .result
                    .as_ref()
                    .unwrap()
                    .as_ref()
                    .unwrap();
                assert_eq!(transfer.direct, 1);
                assert!(
                    browser.panes[1]
                        .entries
                        .iter()
                        .any(|e| e.name == "hello 中文.txt")
                );
            });
            capture(&mut cx, window, "files-direct.png");
            cx.update_entity(&view, |app, cx| {
                app.close_tab_async(app.tabs().len() - 1, cx);
                cx.notify();
            });
        }
        let narrow = cx
            .open_window(size(px(650.), px(440.)), |window, cx| {
                let view = cx.new(|cx| RiftApp::new(narrow_store, cx));
                window.focus(&view.read(cx).focus_handle(cx), cx);
                view
            })
            .unwrap();
        let narrow_view = narrow.entity(&cx).unwrap();
        capture(&mut cx, narrow, "library-narrow.png");
        cx.update_entity(&narrow_view, |app, cx| {
            app.open_terminals_manager_tab();
            browse(app);
            cx.notify();
        });
        capture(&mut cx, narrow, "files-narrow.png");
        cx.update_entity(&narrow_view, |app, cx| {
            app.open_edit_profile("staging");
            cx.notify();
        });
        capture(&mut cx, narrow, "form-narrow.png");
        cx.update_entity(&narrow_view, |app, cx| {
            app.close_new_profile_modal();
            cx.notify();
        });
        cx.run_until_parked();
        cx.update_window(narrow.into(), |_, window, cx| {
            let binding = if cfg!(target_os = "macos") {
                "cmd-k"
            } else {
                "ctrl-shift-k"
            };
            window.dispatch_keystroke(gpui::Keystroke::parse(binding).unwrap(), cx);
        })
        .unwrap();
        capture(&mut cx, narrow, "session-narrow.png");
    }

    println!(
        "text_rendering OK ({} system font families, term font '{}', verified in {:?})",
        font_names.len(),
        resolved_term_font,
        start.elapsed()
    );
}

#[cfg(target_os = "macos")]
fn check_font_library(cx: &mut HeadlessAppContext, has_renderer: bool) {
    use gpui::{ExternalPaths, FileDropEvent, PlatformInput};
    use rift_core::SettingsStore;
    use std::fs;
    let tmp = tempfile::tempdir().unwrap();
    let settings = tmp.path().join("settings.toml");
    let path = tmp.path().join("字体样例.TTF");
    let source = include_bytes!("../../../vendor/fonts/FiraCode/FiraCode-Regular.ttf");
    fs::write(&path, source).unwrap();
    let open = |cx: &mut HeadlessAppContext| {
        let window = cx
            .open_window(size(px(1260.), px(780.)), |window, cx| {
                let view = cx.new(|cx| {
                    let mut app = RiftApp::with_dependencies(
                        ProfileStore::new_in_memory(),
                        SettingsStore::load_or_default(&settings).unwrap(),
                        Arc::new(rift_desktop::SystemTerminalLauncher),
                        cx,
                    );
                    app.open_terminals_manager_tab();
                    app
                });
                window.focus(&view.read(cx).focus_handle(cx), cx);
                view
            })
            .unwrap();
        cx.run_until_parked();
        cx.advance_clock(Duration::from_millis(280));
        cx.update_window(window.into(), |_, w, cx| {
            let _ = w.draw(cx);
        })
        .unwrap();
        window
    };
    let window = open(cx);
    let mut imported = false;
    for y in (260..=500).step_by(20) {
        let position = point(px(614.), px(y as f32));
        for event in [
            FileDropEvent::Entered {
                position,
                paths: ExternalPaths(vec![path.clone(), path.clone()].into()),
            },
            FileDropEvent::Pending { position },
            FileDropEvent::Submit { position },
        ] {
            cx.update_window(window.into(), |_, w, cx| {
                w.dispatch_event(PlatformInput::FileDrop(event), cx);
            })
            .unwrap();
            cx.run_until_parked();
        }
        if SettingsStore::load_or_default(&settings)
            .unwrap()
            .settings()
            .embedded_font_family
            == "Fira Code"
        {
            imported = true;
            break;
        }
    }
    let stored = SettingsStore::load_or_default(&settings).unwrap();
    assert!(imported);
    assert_eq!(stored.settings().embedded_font_family, "Fira Code");
    let dir = tmp.path().join("fonts");
    assert_eq!(dir.read_dir().unwrap().count(), 1, "duplicate drop");
    assert_eq!(fs::read(&path).unwrap(), source.as_slice());
    fs::rename(&path, tmp.path().join("original.ttf")).unwrap();
    let next = open(cx);
    for y in (170..=320).step_by(12) {
        click_at(cx, next, 834., y as f32);
        if next
            .entity(cx)
            .unwrap()
            .read_with(cx, |a, _| a.focused_target())
            == rift_app::FocusedTarget::FontSearch
        {
            break;
        }
    }
    cx.update_window(next.into(), |_, w, cx| {
        let _ = w.draw(cx);
    })
    .unwrap();
    let view = next.entity(cx).unwrap();
    assert_eq!(
        view.read_with(cx, |a, _| a.focused_target()),
        rift_app::FocusedTarget::FontSearch
    );
    if has_renderer && std::env::var_os("RIFT_SCREENSHOT_DIR").is_some() {
        save_review_image!(
            "font-library.png",
            &cx.capture_screenshot(next.into()).unwrap()
        );
    }
    for handle in [window, next] {
        cx.update_window(handle.into(), |_, w, _| w.remove_window())
            .unwrap();
    }
}

/// In-memory review fixtures. No keys are read and no network request is made.
fn capture_host_library(cx: &mut HeadlessAppContext) {
    use rift_core::{LoginIdentity, SettingsStore, SshAuth};
    let mut store = ProfileStore::with_starter_profiles();
    let mut settings = SettingsStore::new_in_memory();
    if std::env::var_os("RIFT_CAPTURE_CREDENTIALS").is_some() {
        use rift_core::{DriveKind, HostArray, HostDrive, HostDrives, HostHardware};
        use sha2::{Digest, Sha256};
        settings.settings_mut().connection_list_view = true;
        for user in ["ifly3", "ifly"] {
            let profile = rift_core::parse_quick_uri(&format!("ssh://{user}@192.0.2.103")).unwrap();
            store.add(profile).unwrap();
            let destination = format!(
                "{:x}",
                Sha256::digest(format!("192.0.2.103\0{}\0{user}\0\0\0", 22).as_bytes())
            );
            settings
                .settings_mut()
                .ssh_systems
                .insert(destination.clone(), "ubuntu".into());
            let (cpu, cores, sockets, gpu, memory) = if user == "ifly3" {
                (
                    "AMD Ryzen 9 9950X 16-Core Processor",
                    16,
                    1,
                    "AMD Radeon RX 7900 XTX",
                    "64 GB · DDR5",
                )
            } else {
                (
                    "Intel(R) Xeon(R) Platinum 8358P CPU @ 2.60GHz",
                    64,
                    2,
                    "NVIDIA A30",
                    "1.1 TB · DDR4",
                )
            };
            settings.settings_mut().ssh_hardware.insert(
                destination,
                HostHardware {
                    cpu: cpu.into(),
                    cpu_cores: Some(cores),
                    cpu_threads: Some(cores * 2),
                    cpu_sockets: Some(sockets),
                    gpu: gpu.into(),
                    memory: memory.into(),
                    drives: HostDrives {
                        ssd: 2,
                        ssd_bytes: 8_160_000_000_000,
                        logical_bytes: 18_000_000_000_000,
                        devices: vec![
                            HostDrive {
                                kind: DriveKind::Ssd,
                                system: true,
                                bytes: 480_000_000_000,
                                model: String::new(),
                            },
                            HostDrive {
                                kind: DriveKind::Logical,
                                system: false,
                                bytes: 18_000_000_000_000,
                                model: String::new(),
                            },
                            HostDrive {
                                kind: DriveKind::Ssd,
                                system: false,
                                bytes: 7_680_000_000_000,
                                model: String::new(),
                            },
                        ],
                        arrays: vec![HostArray {
                            level: "RAID 5".into(),
                            members: 4,
                        }],
                        ..Default::default()
                    },
                    last_rtt_ms: Some(8),
                },
            );
        }
    }
    store.create_group("生产环境").unwrap();
    store.create_group("个人项目").unwrap();
    for (id, name, user, key) in [
        ("ops", "运维", "ops", "id_ed25519"),
        ("build", "持续集成", "builder", "build_rsa"),
    ] {
        settings
            .settings_mut()
            .login_identities
            .push(LoginIdentity {
                protocol: rift_core::ProtocolKind::Ssh,
                id: id.into(),
                name: name.into(),
                username: user.into(),
                key_path: Some(format!("~/.ssh/{key}").into()),
                has_password: false,
            });
    }
    for (id, name, uri) in [
        (
            "gateway",
            "运维跳板机",
            "ssh://ops@gateway.example.com:2222",
        ),
        ("staging", "预发布环境", "ssh://ops@staging.example.com"),
        ("dev", "开发服务器", "ssh://ops@dev.example.com"),
        ("archive", "共享文档", "smb://nas.example.com/team"),
        (
            "bucket",
            "构建产物",
            "s3://build-artifacts?endpoint=https://storage.example.com",
        ),
    ] {
        let mut profile = rift_core::parse_quick_uri(uri).unwrap();
        profile.id = id.into();
        profile.name = name.into();
        if matches!(id, "dev" | "archive" | "bucket") {
            profile.group = Some("研发环境".into());
        }
        if id == "staging" {
            profile.tags = vec!["前端".into(), "测试".into()];
            profile.group = Some("测试环境".into());
        }
        if let ConnectionConfig::Ssh(c) = &mut profile.config {
            c.auth = SshAuth::PrivateKey {
                key_path: "~/.ssh/id_ed25519".into(),
                has_passphrase: true,
            };
            if id == "dev" {
                c.jump_profile_id = Some("gateway".into());
                profile.tags = vec!["开发".into(), "后端".into()];
            }
        }
        store.add(profile).unwrap();
    }
    let win = cx
        .open_window(size(px(1260.), px(780.)), |w, cx| {
            let view = cx.new(|cx| {
                RiftApp::with_dependencies(
                    store,
                    settings,
                    Arc::new(rift_desktop::SystemTerminalLauncher),
                    cx,
                )
            });
            w.focus(&view.read(cx).focus_handle(cx), cx);
            view
        })
        .unwrap();
    let view = win.entity(cx).unwrap();
    let shot = |cx: &mut HeadlessAppContext, filename: &str| {
        cx.run_until_parked();
        cx.update_window(win.into(), |_, w, cx| {
            let _ = w.draw(cx);
        })
        .unwrap();
        cx.advance_clock(Duration::from_millis(320));
        cx.update_window(win.into(), |_, w, cx| {
            let _ = w.draw(cx);
        })
        .unwrap();
        save_review_image!(filename, &cx.capture_screenshot(win.into()).unwrap());
    };
    if std::env::var_os("RIFT_CAPTURE_EDITIONS").is_some() {
        cx.update_entity(&view, |app, cx| {
            app.set_windows_caption(true);
            cx.notify();
        });
        shot(cx, "windows-connections.png");
        // Empty hitboxes also pass layout tests. Verify visible glyphs.
        let frame = cx.capture_screenshot(win.into()).unwrap();
        let scale = frame.width() as f32 / 1260.;
        for shift in [23., 69., 115.] {
            let x = frame.width() - (shift * scale) as u32;
            let y = (23. * scale) as u32;
            let r = (9. * scale) as u32;
            let pixels = (x - r..x + r)
                .map(|sx| {
                    (y - r..y + r)
                        .filter(|sy| frame.get_pixel(sx, *sy)[1] > 95)
                        .count()
                })
                .sum::<usize>();
            assert!(pixels >= 6, "missing window control at {x} ({pixels})");
        }
        #[cfg(feature = "online")]
        {
            click_at(cx, win, 78., 188.);
            shot(cx, "windows-account.png");
        }
        cx.update_entity(&view, |app, cx| {
            app.open_terminals_manager_tab();
            cx.notify();
        });
        shot(cx, "windows-updates.png");
        return;
    }
    if std::env::var_os("RIFT_CAPTURE_CREDENTIALS").is_some() {
        shot(cx, "connections.png");
        click_button(
            cx,
            win,
            309.,
            257.,
            gpui::Modifiers::none(),
            gpui::MouseButton::Right,
        );
        shot(cx, "connections-menu.png");
        click_at(cx, win, 379., 374.);
        shot(cx, "host-details.png");
        click_at(cx, win, 150., 522.);
        cx.update_entity(&view, |app, cx| {
            app.open_new_profile_modal(Some(rift_core::ProtocolKind::Ssh));
            cx.notify();
        });
        shot(cx, "host-editor.png");
        click_at(cx, win, 1211., 412.);
        shot(cx, "identity-menu.png");
        cx.update_window(win.into(), |_, w, cx| {
            w.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx);
        })
        .unwrap();
        shot(cx, "identity-picked.png");
        cx.update_entity(&view, |app, cx| {
            app.close_new_profile_modal();
            app.open_keychain(cx);
        });
        shot(cx, "library-credentials.png");
        click_at(cx, win, 367., 231.);
        shot(cx, "key-import.png");
        assert!(cx.read_entity(&view, |app, _| app.is_new_profile_modal_open()));
        cx.update_entity(&view, |app, cx| {
            app.close_new_profile_modal();
            cx.notify();
        });
        cx.update_entity(&view, |app, cx| {
            app.open_terminals_manager_tab();
            cx.notify();
        });
        shot(cx, "settings.png");
        return;
    }
    shot(cx, "connection-groups.png");
    click_at(cx, win, 170., 158.);
    shot(cx, "group-menu.png");
    click_at(cx, win, 610., 648.);
    cx.update_entity(&view, |app, cx| {
        app.open_edit_profile("dev");
        cx.notify();
    });
    shot(cx, "ssh-host.png");
    click_at(cx, win, 900., 218.);
    shot(cx, "ssh-groups.png");
    click_at(cx, win, 1115., 218.);
    shot(cx, "ssh-tags.png");
    click_at(cx, win, 1126., 603.);
    shot(cx, "ssh-gateways.png");
    click_at(cx, win, 1100., 595.);
    click_at(cx, win, 1171., 268.);
    shot(cx, "s3-metadata.png");
    click_at(cx, win, 1210., 342.);
    shot(cx, "s3-region.png");
    // Exercise the same SSH password form and in-memory vault as the UI tests.
    cx.update_window(win.into(), |_, w, cx| {
        use gpui::EntityInputHandler;
        view.update(cx, |app, cx| {
            app.close_new_profile_modal();
            app.open_edit_profile("gateway");
            app.set_focused_target(rift_app::FocusedTarget::ProfilePassword);
            app.replace_text_in_range(None, "Demo-Only_8vB#2", w, cx);
        });
        w.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_entity(&view, |app, cx| {
        assert!(!app.is_new_profile_modal_open());
        app.open_keychain(cx);
    });
    shot(cx, "ssh-keys.png");
    click_at(cx, win, 94., 72.);
    cx.update_entity(&view, |app, cx| {
        app.open_edit_profile("gateway");
        cx.notify();
    });
    shot(cx, "credential-saved.png");
    click_at(cx, win, 884., 387.);
    shot(cx, "credential-reveal.png");
    cx.update_entity(&view, |app, cx| {
        app.close_new_profile_modal();
        app.open_edit_profile("bucket");
        cx.notify();
    });
    shot(cx, "credential-bucket.png");
    cx.update_entity(&view, |app, cx| {
        app.close_new_profile_modal();
        app.open_keychain(cx);
    });
    shot(cx, "credential-library.png");
    click_at(cx, win, 1180., 72.);
    shot(cx, "credential-new.png");
    click_at(cx, win, 1156., 263.);
    shot(cx, "credential-new-s3.png");
    cx.update_window(win.into(), |_, w, cx| {
        use gpui::EntityInputHandler;
        use rift_app::FocusedTarget;
        view.update(cx, |app, cx| {
            for (field, value) in [
                (FocusedTarget::ProfileName, "构建服务"),
                (FocusedTarget::ProfileAccessId, "demo-only-id"),
                (FocusedTarget::ProfilePassword, "demo-only-secret"),
            ] {
                app.set_focused_target(field);
                app.replace_text_in_range(None, value, w, cx);
            }
        });
        w.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx);
    })
    .unwrap();
    cx.run_until_parked();
    cx.read_entity(&view, |app, _| {
        assert!(
            app.settings()
                .settings()
                .login_identities
                .iter()
                .any(|id| id.protocol == rift_core::ProtocolKind::S3)
        );
    });
    shot(cx, "credential-shared.png");
    if let Some(path) = std::env::var_os("RIFT_CAPTURE_SETTINGS") {
        use gpui::{MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput};
        use std::io::Write;
        let mut output = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
        let gear = point(px(1231.5), px(751.5));
        let modifiers = gpui::Modifiers::none();
        let button = MouseButton::Left;
        for n in 0..50 {
            cx.advance_clock(Duration::from_micros(16667));
            cx.update_window(win.into(), |_, w, cx| {
                let input = match n {
                    3 => Some(PlatformInput::MouseMove(MouseMoveEvent {
                        position: gear,
                        pressed_button: None,
                        modifiers,
                    })),
                    12 => Some(PlatformInput::MouseDown(MouseDownEvent {
                        position: gear,
                        button,
                        modifiers,
                        click_count: 1,
                        first_mouse: false,
                    })),
                    16 => Some(PlatformInput::MouseUp(MouseUpEvent {
                        position: gear,
                        button,
                        modifiers,
                        click_count: 1,
                    })),
                    37 => Some(PlatformInput::MouseMove(MouseMoveEvent {
                        position: point(px(978.), px(470.)),
                        pressed_button: None,
                        modifiers,
                    })),
                    _ => None,
                };
                if let Some(event) = input {
                    w.dispatch_event(event, cx);
                }
            })
            .unwrap();
            cx.run_until_parked();
            cx.update_window(win.into(), |_, w, cx| {
                let _ = w.draw(cx);
            })
            .unwrap();
            let frame = cx.capture_screenshot(win.into()).unwrap();
            if n == 0 {
                eprintln!("motion size {:?}", frame.dimensions());
            }
            if matches!(n, 18 | 23 | 29 | 48) {
                save_review_image!(&format!("frames/settings-{n}.png"), &frame);
            }
            output.write_all(frame.as_raw()).unwrap();
        }
        assert!(cx.read_entity(&view, |app, _| matches!(
            app.active_tab().map(|t| &t.kind),
            Some(TabKind::TerminalsManager)
        )));
        cx.update_entity(&view, |app, cx| app.open_keychain(cx));
        shot(cx, "credentials-return.png");
    }
    click_at(cx, win, 306., 232.);
    shot(cx, "ssh-new-key.png");
    cx.update_window(win.into(), |_, w, _| w.remove_window())
        .unwrap();
}

fn click_at(cx: &mut HeadlessAppContext, window: gpui::WindowHandle<RiftApp>, x: f32, y: f32) {
    click_with_modifiers(cx, window, x, y, gpui::Modifiers::none());
}

fn click_with_modifiers(
    cx: &mut HeadlessAppContext,
    window: gpui::WindowHandle<RiftApp>,
    x: f32,
    y: f32,
    modifiers: gpui::Modifiers,
) {
    click_button(cx, window, x, y, modifiers, gpui::MouseButton::Left);
}

fn click_button(
    cx: &mut HeadlessAppContext,
    window: gpui::WindowHandle<RiftApp>,
    x: f32,
    y: f32,
    modifiers: gpui::Modifiers,
    button: gpui::MouseButton,
) {
    use gpui::{MouseDownEvent, MouseUpEvent, PlatformInput};
    cx.update_window(window.into(), |_, win, cx| {
        let position = point(px(x), px(y));
        win.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                position,
                button,
                modifiers,
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        win.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                position,
                button,
                modifiers,
                click_count: 1,
            }),
            cx,
        );
    })
    .unwrap();
    cx.run_until_parked();
}

#[cfg(unix)]
fn capture_live_ssh(cx: &mut HeadlessAppContext, fixture: &fixtures::Fixture) {
    use rift_core::{ForwardKind, ForwardRule, SettingsStore, SshAuth, SshConfig};
    use rift_desktop::{SshOptions, SystemTerminalLauncher};
    let mut store = ProfileStore::new_in_memory();
    let mut settings = SettingsStore::new_in_memory();
    let ports = std::fs::read_to_string(fixture.base.join("test-ports")).unwrap();
    let mut ports = ports.split_whitespace().map(|s| s.parse::<u16>().unwrap());
    let echo = ports.next().unwrap();
    let remote = ports.next().unwrap();
    let local = std::net::TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let review_tabs = std::env::var_os("RIFT_CAPTURE_TABS").is_some();
    settings.settings_mut().connection_list_view = review_tabs;
    let host_name = format!("fixture@127.0.0.1:{}", fixture.ports[0]);
    let first = if review_tabs {
        store = ProfileStore::with_starter_profiles();
        std::fs::write(
            fixture.base.join("a.os-release"),
            "ID=cachyos\nID_LIKE=arch\n",
        )
        .unwrap();
        std::fs::write(
            fixture.base.join("b.os-release"),
            "ID=ubuntu\nID_LIKE=debian\n",
        )
        .unwrap();
        let mut bucket =
            rift_core::parse_quick_uri("s3://artifacts?endpoint=https://storage.example.com")
                .unwrap();
        let mut local = store.get("local-default").unwrap().clone();
        local.group = Some("Local".into());
        local.name = "Zsh".into();
        store.upsert(local).unwrap();
        bucket.group = Some("存储".into());
        bucket.id = "review-storage".into();
        bucket.name = "研发制品".into();
        store.add(bucket).unwrap();
        host_name.as_str()
    } else {
        "开发服务器"
    };
    for (n, name) in [first, "预发布环境", "构建节点"].iter().enumerate() {
        let config = SshConfig {
            host: "127.0.0.1".into(),
            username: "fixture".into(),
            port: fixture.ports[n],
            auth: SshAuth::PrivateKey {
                key_path: fixture.base.join("identity"),
                has_passphrase: false,
            },
            ..Default::default()
        };
        let mut profile =
            ConnectionProfile::new(format!("lab-{n}"), *name, ConnectionConfig::Ssh(config));
        if review_tabs {
            profile.group = Some(if n == 1 { "VPS" } else { "开发环境" }.into());
        }
        let (label, kind, bind_port, target_port) = [
            ("测试服务", ForwardKind::Local, local, echo),
            ("本地回调", ForwardKind::Remote, remote, 3000),
            ("内网代理", ForwardKind::Dynamic, 1080, 0),
        ][n];
        settings.settings_mut().port_forwards.push(ForwardRule {
            id: n as u64 + 1,
            profile_id: profile.id.clone(),
            ssh_endpoint: profile.endpoint_summary(),
            name: label.into(),
            kind,
            bind_host: "127.0.0.1".into(),
            bind_port,
            target_host: if target_port == 0 {
                String::new()
            } else {
                "127.0.0.1".into()
            },
            target_port,
        });
        store.add(profile).unwrap();
    }
    let window = cx
        .open_window(size(px(1260.), px(780.)), |w, cx| {
            let view = cx.new(|cx| {
                RiftApp::with_dependencies(store, settings, Arc::new(SystemTerminalLauncher), cx)
            });
            w.focus(&view.read(cx).focus_handle(cx), cx);
            view
        })
        .unwrap();
    let view = window.entity(cx).unwrap();
    let draw = |cx: &mut HeadlessAppContext, name: &str| {
        cx.run_until_parked();
        cx.advance_clock(Duration::from_millis(225));
        cx.update_window(window.into(), |_, w, cx| {
            let _ = w.draw(cx);
        })
        .unwrap();
        save_review_image!(name, &cx.capture_screenshot(window.into()).unwrap());
    };
    cx.update_entity(&view, |app, cx| {
        app.set_ssh_options(SshOptions {
            isolated_hosts: Some(fixture.base.join("pretrusted")),
        });
        app.open_embedded_profile(app.store().get("lab-0").unwrap().clone());
        cx.notify();
    });
    let end = Instant::now() + Duration::from_secs(8);
    loop {
        cx.advance_clock(Duration::from_millis(40));
        cx.run_until_parked();
        if cx.read_entity(&view, |app, _| app.tabs()[0].ssh_session().is_some()) {
            break;
        }
        assert!(Instant::now() < end, "SSH fixture login timed out");
        thread::sleep(Duration::from_millis(20));
    }
    if review_tabs {
        cx.update_entity(&view, |app, cx| {
            app.open_embedded_local_terminal(
                "Zsh".into(),
                LocalTerminalConfig {
                    shell: Some("/bin/sh".into()),
                    env: [("PS1".into(), "$ ".into())].into(),
                    ..Default::default()
                },
            );
            app.open_embedded_profile(app.store().get("lab-1").unwrap().clone());
            app.select_tab(0);
            cx.notify();
        });
        loop {
            cx.advance_clock(Duration::from_millis(60));
            cx.run_until_parked();
            if cx.read_entity(&view, |app, _| {
                app.settings().settings().ssh_systems.len() == 2
            }) {
                break;
            }
            assert!(Instant::now() < end, "missing platform badges");
            thread::sleep(Duration::from_millis(25));
        }
        draw(cx, "session-titles.png");
        click_button(
            cx,
            window,
            311.,
            23.,
            gpui::Modifiers::none(),
            gpui::MouseButton::Right,
        );
        draw(cx, "session-menu.png");
        cx.update_window(window.into(), |_, w, cx| {
            w.dispatch_keystroke(gpui::Keystroke::parse("escape").unwrap(), cx);
        })
        .unwrap();
        click_at(cx, window, 60., 22.);
        draw(cx, "session-library.png");
        cx.update_window(window.into(), |_, w, _| w.remove_window())
            .unwrap();
        return;
    }
    cx.update_entity(&view, |app, cx| app.toggle_files_panel(cx));
    draw(cx, "ssh-panel.png");
    cx.update_entity(&view, |app, cx| app.open_port_forwards(cx));
    draw(cx, "forwards.png");
    click_at(cx, window, 1161., 193.);
    draw(cx, "forward-running.png");
    assert!(
        cx.read_entity(&view, |app, _| app.forwarding_active(1)),
        "the live forwarding control must start a real tunnel"
    );
    cx.update_entity(&view, |app, cx| app.open_keychain(cx));
    draw(cx, "keychain.png");

    // Exercise the real file-list keyboard action. The headless platform
    // records the system open request and never launches an external app.
    cx.update_entity(&view, |app, cx| {
        app.select_tab(0);
        app.active_tab()
            .unwrap()
            .write_terminal_bytes(b"ll-demo\r")
            .unwrap();
        app.navigate_active_dir_async("/src".into(), cx);
    });
    cx.run_until_parked();
    cx.update_entity(&view, |app, cx| {
        let pane = app
            .active_tab_mut()
            .unwrap()
            .files_mut()
            .unwrap()
            .current_mut();
        assert!(pane.entries.iter().any(|e| e.path == "/src/server.toml"));
        pane.select_only("/src/server.toml".into());
        app.set_focused_target(rift_app::FocusedTarget::None);
        cx.notify();
    });
    cx.run_until_parked();
    cx.update_window(window.into(), |_, w, cx| {
        w.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx);
    })
    .unwrap();
    cx.run_until_parked();
    draw(cx, "ssh-session-files.png");
    click_at(cx, window, 1060., 22.);
    draw(cx, "ssh-editor.png");
    cx.update_entity(&view, |app, cx| {
        while !app.tabs().is_empty() {
            app.close_tab_async(0, cx);
        }
    });
    cx.run_until_parked();
}

#[cfg(unix)]
fn capture_terminal_drag(
    cx: &mut HeadlessAppContext,
    window: gpui::WindowHandle<RiftApp>,
    fixture: &fixtures::Fixture,
) {
    use gpui::{
        Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput,
    };
    use rift_core::{SshAuth, SshConfig};
    let view = window.entity(cx).unwrap();
    cx.update_entity(&view, |app, cx| {
        app.set_ssh_options(rift_desktop::SshOptions {
            isolated_hosts: Some(fixture.base.join("pretrusted")),
        });
        app.open_embedded_profile(ConnectionProfile::new(
            "build",
            "构建服务器",
            ConnectionConfig::Ssh(SshConfig {
                host: "127.0.0.1".into(),
                port: fixture.ports[0],
                username: "fixture".into(),
                auth: SshAuth::PrivateKey {
                    key_path: fixture.base.join("identity"),
                    has_passphrase: false,
                },
                ..Default::default()
            }),
        ));
        cx.notify();
    });
    let end = Instant::now() + Duration::from_secs(10);
    let mut sent = false;
    let (x, y) = loop {
        cx.advance_clock(Duration::from_millis(32));
        cx.run_until_parked();
        let found = cx.read_entity(&view, |app, cx| {
            let tab = app.active_tab()?;
            if tab.ssh_session().is_some() && !sent {
                tab.write_terminal_bytes(b"ll-demo\r").unwrap();
                sent = true;
            }
            let TabKind::LocalTerminal { session, .. } = &tab.kind else {
                return None;
            };
            let snapshot = session.snapshot();
            let (row, line) = snapshot
                .lines
                .iter()
                .enumerate()
                .find(|(_, l)| l.ends_with("build-1.14.tar.gz"))?;
            let col = line.find("build-1.14.tar.gz")? + 6;
            let system = cx.text_system();
            let settings = app.settings().settings();
            let face = system.resolve_font(&font(resolve_terminal_font_family(
                &settings.embedded_font_family,
                &system.all_font_names(),
            )));
            let size = px(settings.embedded_font_size);
            let cw = f32::from(system.advance(face, size, 'M').unwrap().width);
            let lh = f32::from(system.ascent(face, size) + system.descent(face, size))
                .max(f32::from(size) * 1.35)
                .ceil();
            Some((16. + cw * col as f32, 58. + lh * (row as f32 + 0.5)))
        });
        if let Some(hit) = found {
            break hit;
        }
        assert!(Instant::now() < end, "missing SSH listing");
        thread::sleep(Duration::from_millis(20));
    };
    let draw = |cx: &mut HeadlessAppContext, name: &str| {
        cx.run_until_parked();
        cx.advance_clock(Duration::from_millis(225));
        cx.update_window(window.into(), |_, w, cx| {
            let _ = w.draw(cx);
        })
        .unwrap();
        save_review_image!(name, &cx.capture_screenshot(window.into()).unwrap());
    };
    let button = MouseButton::Left;
    let mods = Modifiers {
        shift: true,
        ..Modifiers::none()
    };
    let event = |cx: &mut HeadlessAppContext, input: PlatformInput| {
        cx.update_window(window.into(), |_, w, cx| {
            w.dispatch_event(input, cx);
        })
        .unwrap();
        cx.run_until_parked();
    };
    let move_to = |cx: &mut HeadlessAppContext, x: f32, y: f32, pressed: bool| {
        event(
            cx,
            PlatformInput::MouseMove(MouseMoveEvent {
                position: point(px(x), px(y)),
                pressed_button: pressed.then_some(button),
                modifiers: mods,
            }),
        );
    };
    draw(cx, "terminal-listing.png");
    move_to(cx, x, y, false);
    draw(cx, "terminal-highlight.png");
    event(
        cx,
        PlatformInput::MouseDown(MouseDownEvent {
            position: point(px(x), px(y)),
            button,
            modifiers: mods,
            click_count: 1,
            first_mouse: false,
        }),
    );
    move_to(cx, x + 10., y + 1., true);
    let capture_motion = std::env::var_os("RIFT_CAPTURE_MOTION").is_some();
    if capture_motion {
        for frame in 0..=42 {
            let t = frame as f32 / 42.;
            let t = t * t * (3. - 2. * t);
            let u = 1. - t;
            let mx = u * u * (x + 10.) + 2. * u * t * 505. + t * t * TRANSFER_X;
            let my = u * u * (y + 1.) + 2. * u * t * 620. + t * t * TAB_Y;
            move_to(cx, mx, my, true);
            cx.advance_clock(Duration::from_millis(40));
            draw(cx, &format!("motion/move-{frame:02}.png"));
        }
    }
    move_to(cx, 519., 393., true);
    cx.advance_clock(Duration::from_millis(280));
    draw(cx, "terminal-drag.png");
    move_to(cx, TRANSFER_X, TAB_Y, true);
    draw(cx, "terminal-target.png");
    event(
        cx,
        PlatformInput::MouseUp(MouseUpEvent {
            position: point(px(TRANSFER_X), px(TAB_Y)),
            button,
            modifiers: mods,
            click_count: 1,
        }),
    );
    draw(cx, "terminal-send.png");
    assert_eq!(
        cx.read_entity(&view, |app, _| app.focused_target()),
        rift_app::FocusedTarget::SendTo
    );
    cx.update_window(window.into(), |_, w, cx| {
        w.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx);
    })
    .unwrap();
    cx.run_until_parked();
    draw(cx, "terminal-sent.png");
    if capture_motion {
        for frame in 0..=16 {
            cx.advance_clock(Duration::from_millis(50));
            draw(cx, &format!("motion/done-{frame:02}.png"));
        }
    }
    cx.read_entity(&view, |app, _| {
        let files = app.active_tab().unwrap().files().unwrap();
        assert!(
            files.panes[1]
                .entries
                .iter()
                .any(|e| e.name == "build-1.14.tar.gz")
        );
        assert_eq!(
            files
                .transfer
                .as_ref()
                .unwrap()
                .result
                .as_ref()
                .unwrap()
                .as_ref()
                .unwrap()
                .relayed,
            1
        );
        assert_eq!(app.tabs().len(), 2);
    });
}

#[cfg(target_os = "macos")]
fn draw_motion_frame(cx: &mut HeadlessAppContext, window: gpui::WindowHandle<RiftApp>, file: &str) {
    cx.run_until_parked();
    cx.update_window(window.into(), |_, w, cx| {
        let _ = w.draw(cx);
    })
    .unwrap();
    save_review_image!(file, &cx.capture_screenshot(window.into()).unwrap());
}

#[cfg(target_os = "macos")]
fn capture_cursor_motion(cx: &mut HeadlessAppContext, window: gpui::WindowHandle<RiftApp>) {
    let view = window.entity(cx).unwrap();
    draw_motion_frame(cx, window, "frames/idle.png");
    for (step, (input, expected)) in [
        (b"ls -lh".as_slice(), "ls -lh"),
        (b" crates", "ls -lh crates"),
        (b"\x15", ""),
    ]
    .into_iter()
    .enumerate()
    {
        cx.read_entity(&view, |app, _| {
            app.tabs()[0].write_terminal_bytes(input).unwrap()
        });
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let ready = cx.read_entity(&view, |app, _| {
                let TabKind::LocalTerminal { session, .. } = &app.tabs()[0].kind else {
                    unreachable!()
                };
                let screen = session.snapshot();
                screen.lines[screen.cursor_row as usize].trim_end()
                    == format!("rift $ {expected}").trim_end()
            });
            if ready {
                break;
            }
            assert!(Instant::now() < deadline, "waiting for shell echo");
            thread::sleep(Duration::from_millis(8));
        }
        for frame in 0..=8 {
            cx.advance_clock(Duration::from_millis(18));
            draw_motion_frame(cx, window, &format!("frames/cursor-{step}-{frame}.png"));
        }
    }
}

#[cfg(target_os = "macos")]
fn drag_selection_to_bucket(
    cx: &mut HeadlessAppContext,
    window: gpui::WindowHandle<RiftApp>,
    (x, y): (f32, f32),
    motion: bool,
) {
    use gpui::{
        Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput,
    };
    let view = window.entity(cx).unwrap();
    let button = MouseButton::Left;
    let modifiers = Modifiers {
        shift: true,
        ..Modifiers::none()
    };
    let dispatch = |cx: &mut HeadlessAppContext, ev: PlatformInput| {
        cx.update_window(window.into(), |_, w, cx| {
            w.dispatch_event(ev, cx);
        })
        .unwrap();
        cx.run_until_parked();
    };
    dispatch(
        cx,
        PlatformInput::MouseDown(MouseDownEvent {
            position: point(px(x), px(y)),
            button,
            click_count: 1,
            modifiers,
            first_mouse: false,
        }),
    );
    let n = if motion { 30 } else { 2 };
    for frame in 0..=n {
        let t = frame as f32 / n as f32;
        let t = t * t * (3. - 2. * t);
        let u = 1. - t;
        let mx = u * u * (x + 11.) + 2. * u * t * 480. + t * t * TRANSFER_X;
        let my = u * u * (y + 2.) + 2. * u * t * 620. + t * t * TAB_Y;
        dispatch(
            cx,
            PlatformInput::MouseMove(MouseMoveEvent {
                position: point(px(mx), px(my)),
                pressed_button: Some(button),
                modifiers,
            }),
        );
        cx.advance_clock(Duration::from_millis(if motion { 33 } else { 125 }));
        if motion {
            draw_motion_frame(cx, window, &format!("frames/drag-{frame:02}.png"));
        }
        if frame == n / 2 {
            draw_motion_frame(cx, window, "ls-drag-multi.png");
        }
    }
    dispatch(
        cx,
        PlatformInput::MouseUp(MouseUpEvent {
            position: point(px(TRANSFER_X), px(TAB_Y)),
            button,
            modifiers,
            click_count: 1,
        }),
    );
    let end = Instant::now() + Duration::from_secs(4);
    while !cx.read_entity(&view, |app, _| {
        app.focused_target() == rift_app::FocusedTarget::SendTo
    }) {
        assert!(
            Instant::now() < end,
            "multi-file drag did not reach the bucket"
        );
        cx.advance_clock(Duration::from_millis(32));
        cx.run_until_parked();
        cx.update_window(window.into(), |_, w, cx| {
            let _ = w.draw(cx);
        })
        .unwrap();
        thread::sleep(Duration::from_millis(8));
    }
}

/// Optional native frame capture for visual review. Advance the GPUI clock,
/// never sleep between frames. Only in-memory bookmarks and the repository
/// directory appear in this window.
fn capture_workspace_switches(cx: &mut HeadlessAppContext, dir: &std::path::Path) {
    use std::io::Write;
    let mut profiles = ProfileStore::with_starter_profiles();
    let mut bucket =
        rift_core::parse_quick_uri("s3://builds?endpoint=https://storage.example.com").unwrap();
    bucket.id = "builds".into();
    bucket.name = "构建仓库".into();
    profiles.add(bucket).unwrap();
    let window = cx
        .open_window(size(px(1060.), px(610.)), |w, cx| {
            let view = cx.new(|cx| RiftApp::new(profiles, cx));
            w.focus(&view.read(cx).focus_handle(cx), cx);
            view
        })
        .unwrap();
    let view = window.entity(cx).unwrap();
    let key = |cx: &mut HeadlessAppContext, mac: &'static str, other: &'static str| {
        cx.update_window(window.into(), |_, w, cx| {
            let binding = if cfg!(target_os = "macos") {
                mac
            } else {
                other
            };
            w.dispatch_keystroke(gpui::Keystroke::parse(binding).unwrap(), cx);
        })
        .unwrap();
    };
    let record = |cx: &mut HeadlessAppContext, name: &str| {
        let mut file = std::fs::File::create(dir.join(format!("{name}.rgba"))).unwrap();
        for frame in 0..=10 {
            if frame != 0 {
                cx.advance_clock(Duration::from_millis(25));
            }
            cx.run_until_parked();
            cx.update_window(window.into(), |_, w, cx| {
                let _ = w.draw(cx);
            })
            .unwrap();
            let image = cx.capture_screenshot(window.into()).unwrap();
            file.write_all(image.as_raw()).unwrap();
            if frame == 0 {
                eprintln!("{name} — {:?}", image.dimensions());
            }
        }
    };
    cx.run_until_parked();
    let project = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap();
    cx.update_entity(&view, |app, cx| {
        app.open_local_files_tab(rift_protocols::LocalFs::new(&project));
        cx.notify();
    });
    cx.run_until_parked();
    cx.advance_clock(Duration::from_millis(250));
    key(cx, "cmd-p", "ctrl-shift-p");
    record(cx, "library");
    click_at(cx, window, 904., 23.);
    record(cx, "list");
    assert!(cx.read_entity(&view, |app, _| {
        app.settings().settings().connection_list_view
    }));
    click_at(cx, window, 871., 23.);
    record(cx, "grid");
    let theme_y = 610. - 14. - 14.5 - 38.;
    click_at(cx, window, 1031.5, theme_y);
    record(cx, "light");
    assert!(!cx.read_entity(&view, |app, _| app.is_dark_mode()));
    click_at(cx, window, 1031.5, theme_y);
    record(cx, "dark");
    key(cx, "cmd-o", "ctrl-shift-o");
    record(cx, "files");
    key(cx, "cmd-t", "ctrl-shift-t");
    record(cx, "picker");
    key(cx, "cmd-,", "ctrl-shift-,");
    record(cx, "settings");
    key(cx, "cmd-p", "ctrl-shift-p");
    record(cx, "back");
    cx.update_entity(&view, |app, cx| {
        while !app.tabs().is_empty() {
            app.close_tab_async(0, cx);
        }
    });
    cx.run_until_parked();
}

/// Render representative library contents without making remote connections.
fn capture_library_demo(cx: &mut HeadlessAppContext) {
    let mut store = ProfileStore::with_starter_profiles();
    for (id, label, group, uri) in [
        (
            "gate",
            "开发跳板机",
            "研发环境",
            "ssh://ops@bastion.example.com",
        ),
        (
            "dev",
            "应用服务器",
            "研发环境",
            "ssh://deploy@api.dev.example.com:2222",
        ),
        (
            "test",
            "联调服务器",
            "研发环境",
            "ssh://test@staging.example.com",
        ),
        (
            "bucket",
            "项目构建存储",
            "存储与归档",
            "s3://release-artifacts?endpoint=https://s3.example.com",
        ),
        (
            "archive",
            "共享文件",
            "存储与归档",
            "smb://team@files.example.com/releases",
        ),
        ("backup", "备份存储", "存储与归档", "s3://project-backups"),
        ("ci", "自动化构建", "研发环境", "ssh://build@ci.example.com"),
    ] {
        let mut profile = rift_core::parse_quick_uri(uri).unwrap();
        profile.id = id.into();
        profile.name = label.into();
        profile.group = Some(group.into());
        store.add(profile).unwrap();
    }
    let mut settings = rift_core::SettingsStore::new_in_memory();
    settings.settings_mut().recent_profiles =
        ["gate", "dev", "test", "bucket", "archive", "backup", "ci"]
            .map(String::from)
            .into();
    let window = cx
        .open_window(size(px(1260.), px(780.)), |window, cx| {
            let app = cx.new(|cx| {
                RiftApp::with_dependencies(
                    store,
                    settings,
                    Arc::new(rift_desktop::SystemTerminalLauncher),
                    cx,
                )
            });
            window.focus(&app.read(cx).focus_handle(cx), cx);
            app
        })
        .unwrap();
    let view = window.entity(cx).unwrap();
    let shot = |cx: &mut HeadlessAppContext, name: &str| {
        cx.run_until_parked();
        cx.advance_clock(Duration::from_millis(225));
        cx.update_window(window.into(), |_, w, cx| {
            let _ = w.draw(cx);
        })
        .unwrap();
        save_review_image!(name, &cx.capture_screenshot(window.into()).unwrap());
    };
    let shortcut = |cx: &mut HeadlessAppContext, key: &str| {
        let binding = match (cfg!(target_os = "macos"), key) {
            (true, "t") => "cmd-t",
            (false, "t") => "ctrl-shift-t",
            (true, "p") => "cmd-p",
            (false, "p") => "ctrl-shift-p",
            (true, "b") => "cmd-b",
            (false, "b") => "ctrl-shift-b",
            _ => unreachable!(),
        };
        cx.update_window(window.into(), |_, w, cx| {
            w.dispatch_keystroke(gpui::Keystroke::parse(binding).unwrap(), cx);
        })
        .unwrap();
        cx.run_until_parked();
    };
    cx.update_entity(&view, |app, cx| {
        app.open_saved_profile_async("local-default", cx)
    });
    cx.run_until_parked();
    shortcut(cx, "p");
    assert!(cx.read_entity(&view, |app, _| app.active_tab().is_none()));
    shot(cx, "library-grid.png");
    click_at(cx, window, 1104., 71.);
    assert!(cx.read_entity(&view, |app, _| {
        app.settings().settings().connection_list_view
    }));
    shot(cx, "library-list.png");
    shortcut(cx, "b");
    shot(cx, "library-sidebar.png");
    shortcut(cx, "b");
    cx.update_entity(&view, |app, cx| {
        app.set_search_query("build");
        cx.notify();
    });
    shot(cx, "library-search.png");
    shortcut(cx, "t");
    shot(cx, "new-session.png");
    let hover = |cx: &mut HeadlessAppContext, x, y| {
        cx.update_window(window.into(), |_, w, cx| {
            w.dispatch_event(
                gpui::PlatformInput::MouseMove(gpui::MouseMoveEvent {
                    position: point(px(x), px(y)),
                    pressed_button: None,
                    modifiers: gpui::Modifiers::none(),
                }),
                cx,
            );
        })
        .unwrap();
        cx.run_until_parked();
    };
    if let Some(path) = std::env::var_os("RIFT_CAPTURE_GLASS") {
        // Capture the two lower buttons from the native GPUI window.
        use std::io::Write;
        let mut out = std::fs::File::create(path).unwrap();
        for n in 0..90 {
            let t = n as f32;
            let (x, y) = match n {
                9..=34 => (
                    1231.5 + 10. * ((t - 9.) * 0.22).cos(),
                    713.5 + 5. * ((t - 9.) * 0.22).sin(),
                ),
                43..=68 => (
                    1231.5 + 10. * ((t - 43.) * 0.22).cos(),
                    751.5 + 5. * ((t - 43.) * 0.22).sin(),
                ),
                _ => (1152., 725.),
            };
            hover(cx, x, y);
            cx.advance_clock(Duration::from_millis(33));
            cx.update_window(window.into(), |_, w, cx| {
                let _ = w.draw(cx);
            })
            .unwrap();
            let image = cx.capture_screenshot(window.into()).unwrap();
            let width = image.width() as usize;
            let height = image.height() as usize;
            let (w, h) = (width * 64 / 1260, height * 128 / 780);
            writeln!(out, "P6\n{w} {h}\n255").unwrap();
            let mut pixels = Vec::with_capacity(w * h * 3);
            for row in image.as_raw().chunks_exact(width * 4).skip(height - h) {
                for pixel in row.as_chunks::<4>().0.iter().skip(width - w) {
                    pixels.extend_from_slice(&pixel[..3]);
                }
            }
            out.write_all(&pixels).unwrap();
        }
    }
    hover(cx, 1231.5, 675.5);
    cx.advance_clock(Duration::from_millis(160));
    shot(cx, "glass-hover.png");
    cx.advance_clock(Duration::from_millis(850));
    shot(cx, "glass-label.png");
    hover(cx, 1160., 675.5);
    cx.advance_clock(Duration::from_millis(230));
    cx.update_window(window.into(), |_, w, cx| {
        use gpui::EntityInputHandler;
        view.update(cx, |app, cx| app.replace_text_in_range(None, "研发", w, cx));
        w.dispatch_keystroke(gpui::Keystroke::parse("down").unwrap(), cx);
    })
    .unwrap();
    shot(cx, "new-session-search.png");
    cx.update_entity(&view, |app, cx| {
        while !app.tabs().is_empty() {
            app.close_tab_async(0, cx);
        }
    });
    cx.run_until_parked();
}

/// Use the native macOS shell and BSD ls. The test platform records system
/// open requests without launching a viewer or touching user documents.
#[cfg(target_os = "macos")]
fn capture_reflowed_listing(cx: &mut HeadlessAppContext) {
    use gpui::{Modifiers, ModifiersChangedEvent, PlatformInput};

    let root = tempfile::tempdir().unwrap();
    let downloads = root.path().join("Downloads");
    let name = "示例项目文件归档测试-测试环境_id1001_样例数据_多版本汇总_20240101090001";
    for leaf in [
        name,
        "示例项目文件归档测试-测试环境_id1001_样例数据_多版本汇总_20240101090002",
        "参考资料",
    ] {
        std::fs::create_dir_all(downloads.join(leaf)).unwrap();
    }
    std::fs::write(downloads.join("联调记录 12 月.txt"), "文件识别测试").unwrap();
    let window = cx
        .open_window(size(px(1260.), px(780.)), |w, cx| {
            let app = cx.new(|cx| RiftApp::new(ProfileStore::new_in_memory(), cx));
            w.focus(&app.read(cx).focus_handle(cx), cx);
            app
        })
        .unwrap();
    let view = window.entity(cx).unwrap();
    cx.update_entity(&view, |app, cx| {
        app.open_embedded_local_terminal(
            "本地终端".into(),
            LocalTerminalConfig {
                shell: Some("/bin/zsh".into()),
                args: vec!["-dfi".into()],
                working_dir: Some(downloads.clone()),
                env: [
                    ("PS1".into(), "%F{cyan}Downloads %f❯ ".into()),
                    ("LC_ALL".into(), "en_US.UTF-8".into()),
                    ("CLICOLOR_FORCE".into(), "1".into()),
                    ("HOME".into(), root.path().display().to_string()),
                ]
                .into(),
                ..Default::default()
            },
        );
        cx.notify();
    });
    let wait = |cx: &mut HeadlessAppContext, needle: &str| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cx.advance_clock(Duration::from_millis(30));
            cx.run_until_parked();
            let snap = cx.read_entity(&view, |app, _| {
                let TabKind::LocalTerminal { session, .. } = &app.active_tab().unwrap().kind else {
                    unreachable!()
                };
                session.snapshot()
            });
            if snap.lines.concat().contains(needle) {
                return snap;
            }
            assert!(
                Instant::now() < deadline,
                "missing {needle}: {:?}",
                snap.lines
            );
            thread::sleep(Duration::from_millis(12));
        }
    };
    let draw = |cx: &mut HeadlessAppContext, name: &str, mods: Modifiers| {
        cx.update_window(window.into(), |_, w, cx| {
            w.dispatch_event(
                PlatformInput::ModifiersChanged(ModifiersChangedEvent {
                    modifiers: mods,
                    capslock: gpui::Capslock { on: false },
                }),
                cx,
            );
        })
        .unwrap();
        cx.advance_clock(Duration::from_millis(220));
        cx.run_until_parked();
        cx.advance_clock(Duration::from_millis(225));
        cx.update_window(window.into(), |_, w, cx| {
            let _ = w.draw(cx);
        })
        .unwrap();
        save_review_image!(name, &cx.capture_screenshot(window.into()).unwrap());
    };
    wait(cx, "Downloads ❯");
    cx.read_entity(&view, |app, _| {
        app.active_tab()
            .unwrap()
            .write_terminal_bytes(b"ls -lh\r")
            .unwrap()
    });
    let wide = wait(cx, "20240101090002");
    assert!(wide.lines.iter().any(|s| s.ends_with(name)));
    draw(cx, "filename-full.png", Modifiers::none());
    click_button(
        cx,
        window,
        398.,
        180.,
        Modifiers {
            shift: true,
            ..Modifiers::none()
        },
        gpui::MouseButton::Right,
    );
    draw(cx, "terminal-context.png", Modifiers::none());
    cx.update_window(window.into(), |_, w, cx| {
        w.dispatch_keystroke(gpui::Keystroke::parse("escape").unwrap(), cx);
    })
    .unwrap();
    cx.update_entity(&view, |app, cx| app.toggle_files_panel(cx));
    let narrow = wait(cx, "20240101090002");
    assert!(narrow.cols < wide.cols);
    let row = narrow
        .lines
        .windows(2)
        .position(|rows| rows.concat().ends_with(name))
        .unwrap()
        + 1;
    assert!(narrow.wrapped_rows[row - 1]);
    assert!(narrow.lines[row - 1..=row].concat().ends_with(name));
    let alt = Modifiers {
        alt: true,
        ..Modifiers::none()
    };
    draw(cx, "filename-option.png", alt);
    let multi = Modifiers {
        platform: true,
        ..Modifiers::none()
    };
    for r in [row, row + 2] {
        click_with_modifiers(cx, window, 20., 58. + 18. * (r as f32 + 0.5), multi);
    }
    draw(cx, "filename-command.png", multi);
    draw(
        cx,
        "filename-shift.png",
        Modifiers {
            shift: true,
            ..Modifiers::none()
        },
    );
    draw(cx, "terminal-send-places.png", Modifiers::none());
    cx.update_window(window.into(), |_, w, cx| {
        w.dispatch_keystroke(gpui::Keystroke::parse("escape").unwrap(), cx);
    })
    .unwrap();
    // Put the real prompt near the bottom of the viewport, where a
    // left-hand overlay would mask the start of the listing and input.
    cx.update_entity(&view, |app, cx| app.toggle_files_panel(cx));
    cx.run_until_parked();
    let send = |cx: &mut HeadlessAppContext, bytes| {
        cx.read_entity(&view, |app, _| {
            app.active_tab()
                .unwrap()
                .write_terminal_bytes(bytes)
                .unwrap()
        });
    };
    send(cx, b"printf '\\033[999;1H'\r\r\r\rls -1G\rstty size\r");
    let bottom = wait(cx, &format!("{} {}", wide.rows, wide.cols));
    assert_eq!(bottom.cols, wide.cols);
    draw(cx, "terminal-right.png", Modifiers::none());
    send(cx, b"printf '%*s\\n' $COLUMNS 'edge test'\r");
    let occupied = wait(cx, "    edge test");
    assert_eq!(occupied.cols, wide.cols);
    draw(cx, "terminal-edge.png", Modifiers::none());
    cx.update_entity(&view, |app, cx| app.close_tab_async(0, cx));
    cx.run_until_parked();
}

/// Real PTY -> emulator -> native GPUI renderer. The sample contains explicit
/// RGB cells, an alternate screen, and Powerline glyphs at fractional advances.
#[cfg(unix)]
fn verify_terminal_surface(cx: &mut HeadlessAppContext) {
    use rift_core::{SettingsStore, TerminalColor, TerminalCursorStyle};
    let root = tempfile::tempdir().unwrap();
    let win = cx
        .open_window(size(px(920.), px(780.)), |w, cx| {
            let v = cx.new(|cx| {
                let mut settings = SettingsStore::new_in_memory();
                settings.settings_mut().terminal_cursor_style = TerminalCursorStyle::Bar;
                RiftApp::with_dependencies(
                    ProfileStore::new_in_memory(),
                    settings,
                    Arc::new(rift_desktop::SystemTerminalLauncher),
                    cx,
                )
            });
            w.focus(&v.read(cx).focus_handle(cx), cx);
            v
        })
        .unwrap();
    let view = win.entity(cx).unwrap();
    let script = r#"stty -echo
read start
printf '\033[?25l\033[2J\033[H\033[38;2;208;83;16m\033[48;2;208;83;16m\033[38;2;250;239;192m      \033[0m\033[38;2;208;83;16m\033[0m\r\nCAP_READY'
read prompt
printf '\033[2J\033[H\033[38;2;208;83;16m\033[48;2;208;83;16m\033[38;2;250;239;192m deploy \033[38;2;208;83;16;48;2;209;142;30m\033[38;2;250;239;192m ~/app \033[38;2;209;142;30;48;2;60;122;125m\033[38;2;250;239;192m main \033[38;2;60;122;125;48;2;53;49;47m\033[38;2;250;239;192m 20:49 \033[0;38;2;53;49;47m\033[0m\r\n'
printf '\033[32m❯\033[0m ls -1\r\nCargo.toml\r\nREADME.md\r\n\033[36msrc\033[0m\r\n\033[32m❯\033[0m tar -czvf demo.tar.gz src\033[11D\033[?25h'
read next
printf '\033[?1049h\033[?25l\033[48;2;0;0;0m\033[2J\033[H\033[38;2;110;204;165m CPU \033[48;2;32;168;77m       \033[48;2;0;0;0m   20%%\r\n'
printf '\033[3;2H\033[38;2;205;206;215m进程监控  ·  内存 46%%'
read done"#;
    cx.update_entity(&view, |app, cx| {
        app.open_embedded_local_terminal(
            "开发环境".into(),
            LocalTerminalConfig {
                shell: Some("/bin/sh".into()),
                args: vec!["-c".into(), script.into()],
                working_dir: Some(root.path().into()),
                ..Default::default()
            },
        );
        cx.notify();
    });
    let screen = |cx: &mut HeadlessAppContext| {
        cx.read_entity(&view, |app, _| {
            let TabKind::LocalTerminal { session, .. } = &app.active_tab().unwrap().kind else {
                unreachable!()
            };
            session.snapshot()
        })
    };
    let draw = |cx: &mut HeadlessAppContext| {
        cx.run_until_parked();
        cx.update_window(win.into(), |_, w, cx| {
            let _ = w.draw(cx);
        })
        .unwrap();
        cx.advance_clock(Duration::from_millis(400));
        cx.update_window(win.into(), |_, w, cx| {
            let _ = w.draw(cx);
        })
        .unwrap();
    };
    let advance = |cx: &mut HeadlessAppContext, needle: &str| {
        cx.read_entity(&view, |app, _| {
            app.active_tab()
                .unwrap()
                .write_terminal_bytes(b"\r")
                .unwrap()
        });
        let end = Instant::now() + Duration::from_secs(5);
        while !screen(cx).lines.iter().any(|s| s.contains(needle)) {
            assert!(Instant::now() < end, "missing PTY marker {needle}");
            thread::sleep(Duration::from_millis(10));
        }
        draw(cx);
    };
    draw(cx);
    advance(cx, "CAP_READY");
    let img = cx.capture_screenshot(win.into()).unwrap();
    let scale = img.width() as f32 / 920.;
    let orange = |x, y| {
        let v = img.get_pixel(x, y);
        v[0].abs_diff(208) < 5 && v[1].abs_diff(83) < 5 && v[2].abs_diff(16) < 5
    };
    // Join between the solid half circles and the rectangular body. Find
    // the band by its colour rather than assuming a particular font width.
    let mut widest = 0;
    for y in (57. * scale) as u32..(75. * scale) as u32 {
        let mut run = 0;
        for x in (15. * scale) as u32..(100. * scale) as u32 {
            run = if orange(x, y) { run + 1 } else { 0 };
            widest = widest.max(run);
        }
    }
    let advance_width = (920. - 32.) / f32::from(screen(cx).cols);
    assert!(
        widest as f32 >= 7.6 * advance_width * scale,
        "broken prompt join: {widest}"
    );
    advance(cx, "README.md");
    let img = cx.capture_screenshot(win.into()).unwrap();
    save_review_image!("prompt-caps.png", &img);
    // The isolated prompt contains just one accent-coloured shape, a thin
    // caret on top of an existing character. Check native pixels at any scale.
    let mut caret_width = 0;
    for x in (14. * scale) as u32..(300. * scale) as u32 {
        let height = ((60. * scale) as u32..(200. * scale) as u32)
            .filter(|&y| {
                let v = img.get_pixel(x, y);
                v[0].abs_diff(166) < 5 && v[1].abs_diff(175) < 5 && v[2].abs_diff(255) < 5
            })
            .count();
        if height as f32 > 12. * scale {
            caret_width += 1;
        }
    }
    assert!(
        (1.0..=3.0).contains(&(caret_width as f32 / scale)),
        "incorrect bar width {caret_width} at {scale}x"
    );
    advance(cx, "CPU");
    let snap = screen(cx);
    assert!(snap.alternate_screen);
    assert_eq!(snap.cells[1][2].background, TerminalColor::Rgb(0, 0, 0));
    let img = cx.capture_screenshot(win.into()).unwrap();
    save_review_image!("monitor-background.png", &img);
    let pixel = |x: f32, y: f32| img.get_pixel((x * scale) as u32, (y * scale) as u32);
    assert_eq!(
        pixel(6., 148.),
        pixel(105., 148.),
        "alternate grid differs from its padding"
    );
    assert!(
        img.pixels()
            .filter(|v| v[0] == 32 && v[1] == 168 && v[2] == 77)
            .count()
            > 100
    );
    cx.update_entity(&view, |app, cx| app.close_tab_async(0, cx));
    cx.run_until_parked();

    // Optional local btop smoke test, isolated configuration, no saved screen.
    if let Some(binary) = std::env::var_os("RIFT_TEST_BTOP") {
        let path = root.path().to_string_lossy().into_owned();
        cx.update_entity(&view, |app, cx| {
            app.open_embedded_local_terminal(
                "监控".into(),
                LocalTerminalConfig {
                    shell: Some(binary.to_string_lossy().into_owned()),
                    working_dir: Some(root.path().into()),
                    env: [
                        ("HOME".into(), path.clone()),
                        ("XDG_CONFIG_HOME".into(), path),
                        ("TERM".into(), "xterm-256color".into()),
                        ("COLORTERM".into(), "truecolor".into()),
                    ]
                    .into(),
                    ..Default::default()
                },
            );
            cx.notify();
        });
        draw(cx);
        let deadline = Instant::now() + Duration::from_secs(9);
        loop {
            let snap = screen(cx);
            let black = snap
                .cells
                .iter()
                .flatten()
                .filter(|cell| cell.background == TerminalColor::Rgb(0, 0, 0))
                .count();
            let total = usize::from(snap.rows) * usize::from(snap.cols);
            if snap.alternate_screen && black > total / 2 {
                eprintln!("btop explicit black cells {black}/{total}");
                break;
            }
            assert!(
                Instant::now() < deadline,
                "btop did not render, alt={} black={black}/{total}",
                snap.alternate_screen
            );
            thread::sleep(Duration::from_millis(40));
        }
        draw(cx);
        let btop = cx.capture_screenshot(win.into()).unwrap();
        let dark = btop
            .pixels()
            .filter(|c| c[0] == 0 && c[1] == 0 && c[2] == 0)
            .count();
        assert!(
            dark < btop.as_raw().len() / 40,
            "full black grid persists: {dark} pixels"
        );
        cx.read_entity(&view, |app, _| {
            app.active_tab()
                .unwrap()
                .write_terminal_bytes(b"q")
                .unwrap()
        });
        cx.update_entity(&view, |app, cx| app.close_tab_async(0, cx));
    }
    cx.update_window(win.into(), |_, w, _| w.remove_window())
        .unwrap();
}

/// A real pair, only loopback services and disposable PTYs. Never render a
/// pairing code, a real host address or the caller's saved connection library.
#[cfg(unix)]
fn capture_devices(cx: &mut HeadlessAppContext) {
    use gpui::EntityInputHandler;
    use rift_link::{DeviceKey, Link};
    use rift_server::{Database, RiftServer};
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let db = Arc::new(Database::open(temp.path()).unwrap());
    let server = runtime
        .block_on(RiftServer::start(
            db.clone(),
            "127.0.0.1:0".parse().unwrap(),
            None,
        ))
        .unwrap();
    let code = db
        .bootstrap(&format!("http://{}", server.address()), None)
        .unwrap()
        .encode()
        .unwrap();
    let owner = runtime.block_on(DeviceKey::pair(&code, "Studio")).unwrap();
    let host = runtime
        .block_on(Link::start(owner, false, Arc::new(|| {})))
        .unwrap();
    let cfg=LocalTerminalConfig{shell:Some("/bin/sh".into()),args:vec!["-c".into(),
        "printf '\\033[36mStudio\\033[0m  ~/workspace\\r\\n$ echo Ready\\r\\nReady\\r\\n$ '; exec cat".into()],
        working_dir:Some(temp.path().into()),..Default::default()};
    let pty = Arc::new(
        rift_desktop::LocalPtySession::spawn(&cfg, rift_core::TerminalSize::DEFAULT, None).unwrap(),
    );
    let _share = host.share(pty.clone(), "项目终端", false).unwrap();
    let invitation = runtime.block_on(host.invite()).unwrap();
    let win = cx
        .open_window(size(px(1120.), px(720.)), |w, cx| {
            let view = cx.new(|cx| RiftApp::new(ProfileStore::with_starter_profiles(), cx));
            w.focus(&view.read(cx).focus_handle(cx), cx);
            view
        })
        .unwrap();
    let view = win.entity(cx).unwrap();
    let draw = |cx: &mut HeadlessAppContext| {
        cx.run_until_parked();
        cx.advance_clock(Duration::from_millis(360));
        cx.update_window(win.into(), |_, w, cx| {
            let _ = w.draw(cx);
        })
        .unwrap();
        cx.run_until_parked();
    };
    draw(cx);
    click_at(cx, win, 80., 143.);
    draw(cx);
    save_review_image!("pair.png", &cx.capture_screenshot(win.into()).unwrap());
    cx.update_window(win.into(), |_, w, cx| {
        view.update(cx, |app, cx| {
            assert_eq!(app.focused_target(), rift_app::FocusedTarget::PairCode);
            app.replace_text_in_range(None, &invitation, w, cx);
        });
        w.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx);
    })
    .unwrap();
    let end = Instant::now() + Duration::from_secs(12);
    loop {
        draw(cx);
        if cx.read_entity(&view, |app, _| app.settings().settings().device_paired) {
            break;
        }
        assert!(Instant::now() < end, "no pairing");
        thread::sleep(Duration::from_millis(30));
    }
    cx.update_entity(&view, |a, _| {
        a.open_embedded_local_terminal("本机终端".into(), cfg)
    });
    draw(cx);
    click_at(cx, win, 54., 24.);
    draw(cx);
    click_at(cx, win, 82., 143.);
    for _ in 0..10 {
        draw(cx);
        thread::sleep(Duration::from_millis(45));
    }
    save_review_image!("devices.png", &cx.capture_screenshot(win.into()).unwrap());
    cx.update_window(win.into(), |_, w, _| w.remove_window())
        .unwrap();
    host.close();
    runtime.block_on(server.shutdown()).unwrap();
}

/// Optional native renderer check with a real monitor in one pane and a
/// loopback SSH session in the other. Never read a user's btop configuration.
#[cfg(unix)]
fn capture_terminal_panes(cx: &mut HeadlessAppContext, fixture: &fixtures::Fixture) {
    use gpui::{
        Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput,
    };
    use rift_core::{SshAuth, SshConfig};
    let root = fixture.base.join("home");
    std::fs::create_dir_all(root.join("btop")).unwrap();
    std::fs::write(root.join("btop/btop.conf"),
        "shown_boxes = \"cpu mem\"\nshow_disks = false\ndisable_mouse = false\ntheme_background = false\n").unwrap();
    let window = cx
        .open_window(size(px(1480.), px(836.)), |w, cx| {
            let view = cx.new(|cx| {
                let mut app = RiftApp::new(ProfileStore::new_in_memory(), cx);
                app.set_ssh_options(rift_desktop::SshOptions {
                    isolated_hosts: Some(fixture.base.join("pretrusted")),
                });
                app.open_profile_async(
                    ConnectionProfile::new(
                        "stage",
                        "构建服务器",
                        ConnectionConfig::Ssh(SshConfig {
                            host: "127.0.0.1".into(),
                            username: "fixture".into(),
                            port: fixture.ports[0],
                            auth: SshAuth::PrivateKey {
                                key_path: fixture.base.join("identity"),
                                has_passphrase: false,
                            },
                            ..Default::default()
                        }),
                    ),
                    cx,
                );
                app
            });
            w.focus(&view.read(cx).focus_handle(cx), cx);
            view
        })
        .unwrap();
    let view = window.entity(cx).unwrap();
    let frame = |cx: &mut HeadlessAppContext| {
        cx.run_until_parked();
        cx.advance_clock(Duration::from_millis(250));
        cx.update_window(window.into(), |_, w, cx| {
            let _ = w.draw(cx);
        })
        .unwrap();
    };
    let ready = |cx: &mut HeadlessAppContext, idx: usize, needle: &str| {
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            frame(cx);
            let ok = cx.read_entity(&view, |app, _| {
                let TabKind::LocalTerminal { session, .. } = &app.tabs()[idx].kind else {
                    return false;
                };
                session.snapshot().lines.iter().any(|l| l.contains(needle))
            });
            if ok {
                break;
            }
            assert!(Instant::now() < deadline, "waiting for {needle}");
            thread::sleep(Duration::from_millis(40));
        }
        frame(cx);
    };
    ready(cx, 0, "SSH 测试会话已就绪");
    cx.read_entity(&view, |app, _| {
        app.tabs()[0].write_terminal_bytes(b"ll-demo\r").unwrap()
    });
    ready(cx, 0, "server.toml");
    cx.update_entity(&view, |app, cx| {
        app.open_embedded_local_terminal(
            "btop".into(),
            LocalTerminalConfig {
                shell: Some("/bin/sh".into()),
                args: vec!["-c".into(), "exec btop".into()],
                working_dir: Some(root.clone()),
                env: [
                    ("HOME".into(), root.display().to_string()),
                    ("XDG_CONFIG_HOME".into(), root.display().to_string()),
                    ("LANG".into(), "en_US.UTF-8".into()),
                    ("LC_ALL".into(), "en_US.UTF-8".into()),
                ]
                .into(),
                ..Default::default()
            },
        );
        cx.notify();
    });
    ready(cx, 1, "menu");
    save_review_image!(
        "monitor.png",
        &cx.capture_screenshot(window.into()).unwrap()
    );
    let send = |cx: &mut HeadlessAppContext, event| {
        cx.update_window(window.into(), |_, w, cx| {
            w.dispatch_event(event, cx);
        })
        .unwrap();
        frame(cx);
    };
    // Drag the SSH tab to the left half of the current local terminal.
    let pos = |x, y| point(px(x), px(y));
    let button = MouseButton::Left;
    let modifiers = Modifiers::none();
    send(
        cx,
        PlatformInput::MouseDown(MouseDownEvent {
            position: pos(263., 23.),
            button,
            modifiers,
            click_count: 1,
            first_mouse: false,
        }),
    );
    for position in [pos(263., 38.), pos(318., 264.), pos(236., 375.)] {
        send(
            cx,
            PlatformInput::MouseMove(MouseMoveEvent {
                position,
                pressed_button: Some(button),
                modifiers,
            }),
        );
    }
    save_review_image!(
        "pane-drag.png",
        &cx.capture_screenshot(window.into()).unwrap()
    );
    send(
        cx,
        PlatformInput::MouseUp(MouseUpEvent {
            position: pos(236., 375.),
            button,
            modifiers,
            click_count: 1,
        }),
    );
    ready(cx, 1, "menu");
    thread::sleep(Duration::from_millis(480));
    frame(cx);
    save_review_image!("panes.png", &cx.capture_screenshot(window.into()).unwrap());
    // Reorder the two members using the title bar, then put them back.
    // The following btop click also checks the viewport after both moves.
    for (start, target) in [(377., 227.), (244., 395.)] {
        send(
            cx,
            PlatformInput::MouseDown(MouseDownEvent {
                position: pos(start, 23.),
                button,
                modifiers,
                click_count: 1,
                first_mouse: false,
            }),
        );
        for x in [start + 8., target] {
            send(
                cx,
                PlatformInput::MouseMove(MouseMoveEvent {
                    position: pos(x, 23.),
                    pressed_button: Some(button),
                    modifiers,
                }),
            );
        }
        if start > target {
            save_review_image!(
                "tab-reordering.png",
                &cx.capture_screenshot(window.into()).unwrap()
            );
        }
        send(
            cx,
            PlatformInput::MouseUp(MouseUpEvent {
                position: pos(target, 23.),
                button,
                modifiers,
                click_count: 1,
            }),
        );
        frame(cx);
        if start > target {
            save_review_image!(
                "tabs-reordered.png",
                &cx.capture_screenshot(window.into()).unwrap()
            );
        }
    }
    let menu_x = cx.read_entity(&view, |app, cx| {
        let TabKind::LocalTerminal { session, .. } = &app.tabs()[1].kind else {
            unreachable!()
        };
        let screen = session.snapshot();
        assert!(screen.cols < 120, "terminal did not split");
        let system = cx.text_system();
        let settings = app.settings().settings();
        let face = system.resolve_font(&font(resolve_terminal_font_family(
            &settings.embedded_font_family,
            &system.all_font_names(),
        )));
        let cw = f32::from(
            system
                .advance(face, px(settings.embedded_font_size), 'M')
                .unwrap()
                .width,
        );
        let start = screen.lines[0]
            .split_once("menu")
            .unwrap()
            .0
            .chars()
            .count();
        740. + 16. + (start as f32 + 1.5) * cw
    });
    click_at(cx, window, menu_x, 65.);
    ready(cx, 1, "┬ ┬┌─┐┬  ┌─┐");
    save_review_image!(
        "panes-menu.png",
        &cx.capture_screenshot(window.into()).unwrap()
    );
    cx.update_entity(&view, |app, cx| {
        while !app.tabs().is_empty() {
            app.close_tab_async(0, cx);
        }
    });
    cx.run_until_parked();
    cx.update_window(window.into(), |_, w, _| w.remove_window())
        .unwrap();
}
