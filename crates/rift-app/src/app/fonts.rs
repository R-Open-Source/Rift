//! Searchable terminal font library. Only render visible samples, even on
//! systems with hundreds of installed families.
mod store;
mod view;

use super::*;
use gpui::{PathPromptOptions, ScrollStrategy, TextSystem, UniformListScrollHandle};
use std::borrow::Cow;
use store::CustomFont;

const SYMBOLS: &[u8] =
    include_bytes!("../../../../vendor/fonts/NerdFontsSymbolsOnly/SymbolsNerdFontMono-Regular.ttf");
const BUILTINS: &[(&str, &[&[u8]])] = &[
    (
        "JetBrains Mono",
        &[
            include_bytes!("../../../../vendor/fonts/JetBrainsMono/JetBrainsMono-Regular.ttf"),
            include_bytes!("../../../../vendor/fonts/JetBrainsMono/JetBrainsMono-Italic.ttf"),
            include_bytes!("../../../../vendor/fonts/JetBrainsMono/JetBrainsMono-Bold.ttf"),
            include_bytes!("../../../../vendor/fonts/JetBrainsMono/JetBrainsMono-BoldItalic.ttf"),
        ],
    ),
    (
        "Fira Code",
        &[
            include_bytes!("../../../../vendor/fonts/FiraCode/FiraCode-Regular.ttf"),
            include_bytes!("../../../../vendor/fonts/FiraCode/FiraCode-Bold.ttf"),
        ],
    ),
];

pub(super) fn register_bundled(system: &TextSystem) -> Vec<String> {
    let before = system.all_font_names();
    // A symbol face can supply a missing prompt glyph, but is not a
    // complete font for terminal text or a selectable primary family.
    let mut missing = BUILTINS
        .iter()
        .filter(|(name, _)| !before.iter().any(|f| f.eq_ignore_ascii_case(name)))
        .flat_map(|(_, faces)| faces.iter().map(|&face| Cow::Borrowed(face)))
        .collect::<Vec<_>>();
    if !before
        .iter()
        .any(|n| n.eq_ignore_ascii_case(crate::terminal_view::SYMBOLS))
    {
        missing.push(Cow::Borrowed(SYMBOLS));
    }
    if missing.is_empty() || system.add_fonts(missing).is_err() {
        before
    } else {
        system.all_font_names()
    }
}

fn key(name: &str) -> String {
    name.to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '-' | '_'))
        .collect()
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Filter {
    #[default]
    All,
    Recommended,
    Custom,
}

struct Family {
    name: String,
    key: String,
    recommended: bool,
    custom: bool,
    bundled: bool,
}

pub(super) struct Fonts {
    standard: Vec<String>,
    imported: Vec<CustomFont>,
    families: Vec<Family>,
    pub(super) query: String,
    scope: Filter,
    cursor: usize,
    scroll: UniformListScrollHandle,
    pub(super) busy: bool,
    error: Option<String>,
}

impl Fonts {
    pub(super) fn new(standard: Vec<String>) -> Self {
        let mut fonts = Self {
            standard,
            imported: vec![],
            families: vec![],
            query: String::new(),
            scope: Filter::All,
            cursor: 0,
            scroll: UniformListScrollHandle::new(),
            busy: false,
            error: None,
        };
        fonts.rebuild();
        fonts
    }

    fn rebuild(&mut self) {
        let mut names = self.standard.clone();
        names.extend(self.imported.iter().map(|f| f.family.clone()));
        names.sort_unstable();
        names.dedup();
        // The symbol companion is not a text font and cannot be a primary face.
        names.retain(|n| !n.eq_ignore_ascii_case(crate::terminal_view::SYMBOLS));
        self.families = names
            .into_iter()
            .filter(|n| !n.trim().is_empty() && !n.starts_with(['.', '@']) && n != "LastResort")
            .map(|name| {
                let imported = self.imported.iter().find(|f| f.family == name);
                let key = key(&name);
                let bundled = BUILTINS.iter().any(|(n, _)| n == &name);
                let recommended = bundled
                    || imported.is_some_and(|f| f.monospace)
                    || PREFERRED_MONOSPACE_FAMILIES
                        .iter()
                        .any(|p| p.eq_ignore_ascii_case(&name))
                    || key.contains("mono")
                    || key.contains("fixed")
                    || key.contains("等宽")
                    || (crate::terminal_view::is_symbol_font(&name) && !key.starts_with("symbols"));
                Family {
                    name,
                    key,
                    recommended,
                    custom: imported.is_some(),
                    bundled,
                }
            })
            .collect();
        self.families.sort_by(|a, b| {
            (!a.custom, !a.bundled, !a.recommended, &a.key).cmp(&(
                !b.custom,
                !b.bundled,
                !b.recommended,
                &b.key,
            ))
        });
    }

    fn matching(&self) -> Vec<usize> {
        let needle = key(&self.query);
        self.families
            .iter()
            .enumerate()
            .filter(|(_, f)| match self.scope {
                Filter::All => true,
                Filter::Recommended => f.recommended,
                Filter::Custom => f.custom,
            })
            .filter_map(|(i, f)| f.key.contains(&needle).then_some(i))
            .collect()
    }

    fn candidate(&self) -> Option<&str> {
        let index = *self.matching().get(self.cursor)?;
        Some(&self.families[index].name)
    }

    pub(super) fn reset_search(&mut self) {
        self.cursor = 0;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
    }
}

enum Job {
    Restore,
    Import(Vec<PathBuf>),
    Remove(String),
}

impl RiftApp {
    pub(super) fn restore_fonts(&mut self, cx: &mut Context<Self>) {
        if self.settings.path().is_some() {
            self.font_job(Job::Restore, cx);
        }
    }

    fn choose_font_files(&mut self, cx: &mut Context<Self>) {
        if self.fonts.busy {
            return;
        }
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("导入字体".into()),
        });
        cx.spawn(async move |this, cx| {
            let paths = prompt.await;
            let _ = this.update(cx, |app, cx| match paths {
                Ok(Ok(Some(files))) if !files.is_empty() => app.font_job(Job::Import(files), cx),
                Ok(Ok(_)) => (),
                _ => {
                    app.fonts.error = Some("无法打开字体选择器，可直接拖入 TTF 或 OTF 文件".into());
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn font_job(&mut self, job: Job, cx: &mut Context<Self>) {
        if self.fonts.busy {
            return;
        }
        let Some(dir) = self
            .settings
            .path()
            .and_then(|p| p.parent())
            .map(|d| d.join("fonts"))
        else {
            self.fonts.error = Some("无法访问应用的字体目录".into());
            cx.notify();
            return;
        };
        let importing = matches!(job, Job::Import(_));
        let removing = matches!(job, Job::Remove(_));
        let files = self.fonts.imported.clone();
        let system = cx.text_system().clone();
        self.fonts.busy = true;
        self.fonts.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let report = cx
                .background_executor()
                .spawn(async move {
                    match job {
                        Job::Restore => store::load(&dir, None, files, &system),
                        Job::Import(paths) => store::load(&dir, Some(paths), files, &system),
                        Job::Remove(family) => store::remove(files, &family),
                    }
                })
                .await;
            let _ = this.update(cx, |app, cx| {
                app.fonts.busy = false;
                app.fonts.error = report.errors.first().map(|first| {
                    if report.errors.len() == 1 {
                        first.clone()
                    } else {
                        format!("{} 个文件未载入 · {first}", report.errors.len())
                    }
                });
                app.fonts.imported = report.files;
                app.fonts.rebuild();
                app.fonts.reset_search();
                let mut names: Vec<_> = app.fonts.families.iter().map(|f| f.name.clone()).collect();
                if app
                    .fonts
                    .standard
                    .iter()
                    .any(|n| n == crate::terminal_view::SYMBOLS)
                {
                    names.push(crate::terminal_view::SYMBOLS.into());
                }
                app.terminal_view_state.borrow_mut().update_fonts(&names);
                let configured = &app.settings.settings().embedded_font_family;
                let resolved = resolve_terminal_font_family(configured, &names);
                if importing && let Some(family) = report.first_family {
                    app.apply_terminal_font(family);
                } else if removing && &resolved != configured {
                    app.apply_terminal_font(resolved);
                } else {
                    app.resolved_terminal_font = resolved;
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_terminal_font(&mut self, family: String) {
        self.settings.settings_mut().embedded_font_family = family.clone();
        self.status_message = format!("终端字体已设为 {family}");
        self.resolved_terminal_font = family;
        self.persist_settings();
        if self.focused_target == FocusedTarget::FontSearch {
            self.focused_target = FocusedTarget::None;
        }
    }

    fn open_font_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.fonts.scope = Filter::All;
        self.fonts.query.clear();
        self.fonts.rebuild();
        if let Some(i) = self
            .fonts
            .families
            .iter()
            .position(|f| f.name == self.resolved_terminal_font)
        {
            self.fonts.families[..=i].rotate_right(1);
        }
        self.fonts.reset_search();
        self.focused_target = FocusedTarget::FontSearch;
        self.sync_text_editor();
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    pub(super) fn font_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !matches!(
            self.active_tab().map(|t| &t.kind),
            Some(TabKind::TerminalsManager)
        ) {
            return false;
        }
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        if (mods.control || mods.platform) && key == "f" {
            self.open_font_picker(window, cx);
            return true;
        }
        if self.focused_target != FocusedTarget::FontSearch {
            return false;
        }
        match key {
            "escape" => self.focused_target = FocusedTarget::None,
            "enter" => {
                if let Some(name) = self.fonts.candidate() {
                    self.apply_terminal_font(name.to_owned());
                }
            }
            "down" | "up" => {
                let last = self.fonts.matching().len().saturating_sub(1);
                let cursor = if key == "down" {
                    (self.fonts.cursor + 1).min(last)
                } else {
                    self.fonts.cursor.saturating_sub(1)
                };
                self.fonts.cursor = cursor;
                self.fonts
                    .scroll
                    .scroll_to_item(cursor, ScrollStrategy::Nearest);
            }
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn family_search_is_normalized_and_deduplicated() {
        let mut fonts = Fonts::new(
            [
                "Menlo",
                "中文等宽",
                "Mono_Regular",
                "JetBrains Mono",
                ".AppleHidden",
                "比例字体",
                "Menlo",
                "Fira Code",
            ]
            .into_iter()
            .map(String::from)
            .collect(),
        );
        assert_eq!(fonts.matching().len(), 6);
        fonts.query = "JetBRAINS-mono".into();
        assert_eq!(fonts.candidate(), Some("JetBrains Mono"));
        fonts.query = "中 文".into();
        assert_eq!(fonts.candidate(), Some("中文等宽"));
        fonts.scope = Filter::Custom;
        assert!(fonts.matching().is_empty());
        fonts.scope = Filter::Recommended;
        fonts.query.clear();
        assert_eq!(fonts.matching().len(), 5);
    }

    #[gpui::test]
    fn font_search_previews_then_commits_and_preserves_settings(cx: &mut gpui::TestAppContext) {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("settings.toml");
        let mut settings = SettingsStore::load_or_default(&path).unwrap();
        settings.settings_mut().embedded_font_family = "Menlo".into();
        let (view, cx) = cx.add_window_view(|window, cx| {
            let mut app = RiftApp::with_dependencies(
                ProfileStore::new_in_memory(),
                settings,
                Arc::new(SystemTerminalLauncher),
                cx,
            );
            app.fonts = Fonts::new(vec![
                "Menlo".into(),
                "Fira Code".into(),
                "JetBrains Mono".into(),
            ]);
            app.open_terminals_manager_tab();
            window.focus(&app.focus_handle, cx);
            app
        });
        cx.simulate_resize(gpui::size(px(1080.), px(760.)));
        cx.run_until_parked();
        let click = |cx: &mut gpui::VisualTestContext, id: &'static str| {
            let at = cx
                .debug_bounds(id)
                .unwrap_or_else(|| panic!("missing {id}"))
                .center();
            cx.simulate_click(at, gpui::Modifiers::none());
            cx.run_until_parked();
        };
        click(cx, "terminal-font-picker");
        cx.simulate_keystrokes("f i r a");
        cx.run_until_parked();
        view.read_with(cx, |app, _| {
            assert_eq!(app.preview_family(), "Fira Code");
            assert_eq!(app.settings().settings().embedded_font_family, "Menlo");
        });
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("font-search").is_none());
        click(cx, "terminal-font-picker");
        cx.simulate_keystrokes("j e t enter");
        cx.run_until_parked();
        assert_eq!(
            SettingsStore::load_or_default(&path)
                .unwrap()
                .settings()
                .embedded_font_family,
            "JetBrains Mono"
        );
        click(cx, "font-import");
        assert!(cx.did_prompt_for_paths());
        cx.simulate_path_prompt_response(|opts| {
            assert!(opts.files && opts.multiple && !opts.directories);
            None
        });
        cx.run_until_parked();
        assert_eq!(
            view.read_with(cx, |app, _| app.preview_family().to_owned()),
            "JetBrains Mono"
        );
    }
}
