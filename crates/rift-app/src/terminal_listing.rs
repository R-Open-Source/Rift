//! Map path candidates in the rendered terminal to their exact grid cells.
//! Detection does no filesystem or network I/O and never evaluates shell text.
mod parse;
pub(crate) use parse::input_start;

use std::{collections::HashMap, ops::Range, sync::LazyLock};

use regex::Regex;
use rift_core::{FileKind, TerminalSnapshot};

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ListingItem {
    pub name: String,
    // Plain "ls" does not indicate file type. Never infer it from color.
    pub kind: Option<FileKind>,
    pub spans: Vec<(usize, Range<usize>)>,
    // The visible row minus this offset is stable while scrolling through
    // history. Preserve the original display string for out-of-view copies.
    pub offset: usize,
    pub display: String,
    pub bytes: Option<u64>,
    directory: String,
    cd: bool,
}

impl ListingItem {
    pub(crate) fn source_directory(&self, cwd: Option<&str>) -> Option<String> {
        let dir = &self.directory;
        if dir.starts_with('/') || dir == "~" || dir.starts_with("~/") {
            return Some(dir.clone());
        }
        let cwd = cwd?;
        // "cd a/b/" is often still on screen *after* the shell moved
        // there. Do not append the same relative directory a second time.
        if self.cd {
            let target = std::path::Path::new(dir).join(&self.name);
            if std::path::Path::new(cwd).ends_with(&target) {
                return Some(std::path::Path::new(cwd).parent()?.to_str()?.to_owned());
            }
        }
        if dir == ".." || dir.starts_with("../") {
            let mut root = std::path::PathBuf::from(cwd);
            for part in dir.split('/') {
                if part == ".." {
                    if !root.pop() {
                        return None;
                    }
                } else {
                    root.push(part);
                }
            }
            return root.to_str().map(str::to_owned);
        }
        if dir.is_empty() || dir == "." {
            return Some(cwd.to_owned());
        }
        Some(format!("{}/{}", cwd.trim_end_matches('/'), dir))
    }

    pub(crate) fn location(&self) -> (isize, usize) {
        (
            self.spans[0].0 as isize - self.offset as isize,
            self.spans[0].1.start,
        )
    }

    pub(crate) fn shares_parent(&self, other: &Self) -> bool {
        self.directory == other.directory && self.cd == other.cd
    }

    pub(crate) fn is_directory(&self) -> bool {
        self.kind == Some(FileKind::Directory)
    }

    pub(crate) fn matches(&self, kind: FileKind, size: u64) -> bool {
        matches!(kind, FileKind::File | FileKind::Directory)
            && self.kind.is_none_or(|k| k == kind)
            && self.bytes.is_none_or(|n| n == size)
    }

    /// Explicit selection is also useful for filenames in unfamiliar layouts.
    pub(crate) fn selected(text: &str, spans: Vec<(usize, Range<usize>)>) -> Option<Self> {
        if spans.is_empty() || text.chars().any(char::is_control) {
            return None;
        }
        let text = text.trim();
        let mut item = parse::path(text, None, "", false)?;
        item.spans = spans;
        Some(item)
    }
}

/// A bounded snapshot, populated on the background executor for local shells.
/// It lets "foo bar" beat "foo" when both names exist in a column listing.
#[derive(Default)]
pub(crate) struct Names {
    entries: HashMap<String, FileKind>,
    longest: usize,
}

impl Names {
    pub(crate) fn insert(&mut self, name: String, kind: FileKind) {
        if self.entries.len() < 8192 && valid_leaf(&name) {
            self.longest = self.longest.max(name.len());
            self.entries.insert(name, kind);
        }
    }
    pub(crate) fn read(cwd: &str) -> Self {
        let mut names = Self::default();
        if let Ok(entries) = std::fs::read_dir(cwd) {
            for entry in entries.take(8192).flatten() {
                let (Ok(name), Ok(kind)) = (entry.file_name().into_string(), entry.file_type())
                else {
                    continue;
                };
                names.insert(
                    name,
                    if kind.is_dir() {
                        FileKind::Directory
                    } else if kind.is_file() {
                        FileKind::File
                    } else {
                        FileKind::Symlink
                    },
                );
            }
        }
        names
    }

    fn longest_match(&self, line: &str) -> Option<&str> {
        let limit = line.len().min(self.longest);
        if limit == 0 {
            return None;
        }
        let mut best = None;
        for end in line
            .char_indices()
            .map(|(i, _)| i)
            .chain([line.len()])
            .take_while(|&i| i <= limit)
        {
            if end > 0
                && (end == line.len() || line.as_bytes()[end] == b' ')
                && let Some((name, _)) = self.entries.get_key_value(&line[..end])
            {
                best = Some(name.as_str());
            }
        }
        best
    }
}

// GNU/BSD ls, including ACL markers, human-readable sizes, localized month
// names and ISO dates. Chinese ls can join month and day or pad a single
// digit with a space. Older entries show a year instead of a clock.
fn long_entry(line: &str) -> Option<(Range<usize>, FileKind, Option<u64>)> {
    static LIST: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"(?x)^
        (?P<type>[-d])[rwxXstST-]{9}[.@+]?\s+
        [0-9]+\s+\S+\s+\S+\s+
        (?P<size>[0-9]+(?:[.,][0-9]+)?[a-zA-Z]*)\s+
        (?:
            [0-9]{4}-[0-9]{2}-[0-9]{2}\s+[0-9]{1,2}:[0-9]{2}(?::[0-9]{2}(?:\.[0-9]+)?\s+[+-][0-9]{4})?
          | [0-9]{4}年\s*[0-9]{1,2}月\s*[0-9]{1,2}日
          | [0-9]{1,2}月\s*[0-9]{1,2}日\s+(?:[0-9]{1,2}:[0-9]{2}(?::[0-9]{2})?|[0-9]{4}年?)
          | \S+\s+\S+\s+(?:[0-9]{1,2}:[0-9]{2}|[0-9]{4})
        )\s+(?P<name>.+)$"
    ).expect("valid ls format")
    });
    if !matches!(line.as_bytes().first(), Some(b'-' | b'd')) {
        return None;
    }
    let fields = LIST.captures(line)?;
    let kind = if &fields["type"] == "d" {
        FileKind::Directory
    } else {
        FileKind::File
    };
    let name = fields.name("name")?;
    let mut range = name.range();
    let raw = name.as_str();
    if kind.is_container() && raw.ends_with('/')
        || kind == FileKind::File
            && raw.ends_with('*')
            && line.get(1..10).is_some_and(|mode| mode.contains('x'))
    {
        range.end -= 1;
    }
    let word = &line[range.clone()];
    if word.len() >= 2
        && (word.starts_with('\'') && word.ends_with('\'')
            || word.starts_with('"') && word.ends_with('"'))
    {
        range.start += 1;
        range.end -= 1;
    }
    let name = &line[range.clone()];
    if !valid_leaf(name) {
        return None;
    }
    let bytes = (kind == FileKind::File)
        .then(|| fields["size"].parse().ok())
        .flatten();
    Some((range, kind, bytes))
}

pub(crate) fn valid_leaf(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
        && name.len() <= 1024
        && !name.contains(['/', '\\', '\u{fffd}'])
        && !name.chars().any(|c| {
            c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

/// The offsets emitted by the text parser are UTF-8 bytes. Match them
/// against the VT grid, including tab stops, CJK continuation cells and
/// combining marks, in one pass per logical line.
fn push_hits(
    screen: &TerminalSnapshot,
    first: usize,
    last: usize,
    hits: Vec<parse::Hit>,
    out: &mut Vec<ListingItem>,
) {
    if hits.is_empty() {
        return;
    }
    let mut cells = Vec::new();
    let mut base = 0;
    for row in first..=last {
        let len = screen.lines[row].len();
        let mut offset = 0;
        for (col, cell) in screen.cells[row].iter().enumerate() {
            if offset >= len {
                break;
            }
            if cell.continuation {
                continue;
            }
            cells.push((base + offset, row, col, usize::from(cell.width.max(1))));
            offset += cell.text.len().max(1);
        }
        base += len;
    }
    for (range, mut item) in hits {
        let start = cells.partition_point(|c| c.0 < range.start);
        for &(_, row, col, width) in cells[start..].iter().take_while(|c| c.0 < range.end) {
            if let Some((r, span)) = item.spans.last_mut()
                && *r == row
            {
                span.end = col + width;
            } else {
                item.spans.push((row, col..col + width));
            }
        }
        if !item.spans.is_empty() {
            out.push(item);
        }
    }
}

pub(crate) fn detect(screen: &TerminalSnapshot, names: &Names) -> Vec<ListingItem> {
    if screen.alternate_screen || !screen.alive {
        return Vec::new();
    }
    let mut parser = parse::Parser::default();
    let mut items = Vec::new();
    let mut row = 0;
    while row < screen.lines.len() {
        let first = row;
        while row + 1 < screen.lines.len() && screen.wrapped_rows.get(row) == Some(&true) {
            row += 1;
        }
        let last = row;
        row += 1;
        if screen.wrapped_rows.get(last) == Some(&true) || last - first > 32 {
            parser = parse::Parser::default();
            continue;
        }
        let full;
        let line = if first == last {
            &screen.lines[first]
        } else {
            full = screen.lines[first..=last].concat();
            &full
        };
        let mut hits = parser.line(line, names);
        hits.retain_mut(|(range, item)| {
            let Some(text) = line.get(range.clone()) else {
                return false;
            };
            item.offset = screen.scrollback_offset;
            item.display = text.to_owned();
            true
        });
        push_hits(screen, first, last, hits, &mut items);
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;
    use rift_core::TerminalSize;
    fn items(screen: &TerminalSnapshot) -> Vec<ListingItem> {
        detect(screen, &Names::default())
    }
    use rift_terminal::{TerminalEmulator, Vt100Emulator};

    #[test]
    fn colored_ll_and_chinese_filename_use_cell_columns() {
        let mut term = Vt100Emulator::new(TerminalSize { cols: 106, rows: 6 });
        term.feed(concat!(
            "➜ ll\r\ntotal 175M\r\n",
            "-rwxrwxr-x 1 testuser testuser 175M Dec 16 18:14 \x1b[31mExampleServerAgent_v1.2.3.4b.tar.gz\x1b[0m\r\n",
            "-rw-r--r--@ 1 用户 staff 12 12月 16 18:01 '打包 文件.txt'\r\n",
            "drwxr-xr-x+ 2 me staff 128 2026-12-16 18:01 releases/\r\n",
        ).as_bytes());
        let screen = term.snapshot(true, None);
        let files = items(&screen);
        assert_eq!(files.len(), 3);
        assert_eq!(files[0].name, "ExampleServerAgent_v1.2.3.4b.tar.gz");
        assert_eq!(files[0].bytes, None);
        assert_eq!(files[1].name, "打包 文件.txt");
        assert_eq!(files[1].bytes, Some(12));
        let (row, cols) = &files[1].spans[0];
        assert_eq!(screen.cells[*row][cols.start].text, "打");
        assert_eq!(screen.cells[*row][cols.end - 1].text, "t");
        assert_eq!(files[2].kind, Some(FileKind::Directory));
        assert_eq!(files[2].name, "releases");
    }

    #[test]
    fn handles_explicit_ls_directories_without_evaluating_shell_text() {
        let mut term = Vt100Emulator::new(TerminalSize { cols: 96, rows: 8 });
        term.feed(
            b"dev $ ls -lh crates\r\ntotal 8\r\ndrwxr-xr-x 2 me staff 4 Oct 11 06:45 demo\r\n",
        );
        term.feed(b"$ ll /srv/output\r\n-rw-r--r-- 1 me staff 3 Oct 11 06:45 pkg.tar\r\n");
        let files = items(&term.snapshot(true, None));
        assert_eq!(
            files[0].source_directory(Some("/home/test")).as_deref(),
            Some("/home/test/crates")
        );
        assert_eq!(
            files[1].source_directory(None).as_deref(),
            Some("/srv/output")
        );
        assert_eq!(parse::listed_folder("ll ."), None);
        assert_eq!(parse::listed_folder("ll a b"), None);
        assert_eq!(parse::listed_folder("ll $(pwd)"), None);
        assert_eq!(parse::listed_folder("ll a/../../other"), None);
    }

    #[test]
    fn long_directory_survives_file_panel_resize_and_wide_wraps() {
        let name = "示例项目文件归档测试-测试环境_id1001_样例数据_多版本汇总_20240101090001";
        let prefix = "drwx------@ 6 demo-user1  staff   192B Nov 27 14:58 ";
        let output = format!("❯ ll\r\n{prefix}\x1b[36m{name}\x1b[0m\r\n{prefix}相邻目录\r\n❯ ");
        // Start both with an unwrapped listing and with wide characters
        // straddling the last column. No knowledge of the directory required.
        for initial in [126, 88, 76, 61] {
            let mut term = Vt100Emulator::new(TerminalSize {
                cols: initial,
                rows: 12,
            });
            term.feed(output.as_bytes());
            for cols in [initial, 88, 126, 76, 61, 33, 87, 95, 126] {
                term.resize(TerminalSize { cols, rows: 12 });
                let screen = term.snapshot(true, None);
                let files = items(&screen);
                assert_eq!(files.len(), 2, "{initial} → {cols}: {:?}", screen.lines);
                assert_eq!(files[0].name, name, "{initial} → {cols}");
                assert_eq!(files[0].display, name);
                assert_eq!(files[1].name, "相邻目录");
                let clicked: String = files[0]
                    .spans
                    .iter()
                    .flat_map(|(r, span)| &screen.cells[*r][span.clone()])
                    .map(|cell| cell.text.as_str())
                    .collect();
                assert_eq!(clicked, name);
                assert_eq!(files[0].spans.len() == 1, cols == 126);
            }
        }
    }

    #[test]
    fn soft_wraps_preserve_the_entire_filename() {
        let mut term = Vt100Emulator::new(TerminalSize { cols: 44, rows: 6 });
        term.feed(b"-rw-r--r-- 1 me staff 3 Oct 11 06:45 package-file-name.tar.gz\r\n");
        let files = items(&term.snapshot(true, None));
        assert_eq!(files[0].name, "package-file-name.tar.gz");
        assert_eq!(files[0].spans.len(), 2);
        term.feed(b"\x1b[?1049h-rw-r--r-- 1 me staff 3 Oct 11 06:45 other\r\n");
        assert!(items(&term.snapshot(true, None)).is_empty());
    }

    #[test]
    fn command_lines_links_and_unsafe_names_are_not_sources() {
        for line in [
            "$ cat credentials.txt",
            "ls -l",
            "lrwxrwxrwx 1 a b 3 Jan 1 2025 link -> /etc",
            "-rw-r--r-- 1 me staff 8 Sep 1 17:41 ../key",
            "drwxr-xr-x 2 x x 8 Jul 3 2026 ..",
            "-rw-r--r-- 1 a b 1 Jan 1 2026 dir\\file",
            "-rw-r--r-- 1 a b 1 Jan 1 2026 a\u{202e}exe",
        ] {
            assert!(long_entry(line).is_none(), "{line}");
        }
    }
}

#[cfg(test)]
mod detection_tests {
    use super::*;
    use rift_core::TerminalSize;
    use rift_terminal::{TerminalEmulator, Vt100Emulator};

    fn snapshot(text: &str) -> TerminalSnapshot {
        let mut term = Vt100Emulator::new(TerminalSize {
            cols: 128,
            rows: 22,
        });
        term.feed(text.replace('\n', "\r\n").as_bytes());
        term.snapshot(true, None)
    }

    fn displayed(screen: &TerminalSnapshot, item: &ListingItem) -> String {
        item.spans
            .iter()
            .flat_map(|(r, span)| screen.cells[*r][span.clone()].iter())
            .filter(|c| !c.continuation)
            .map(|c| {
                if c.text.is_empty() {
                    " "
                } else {
                    c.text.as_str()
                }
            })
            .collect()
    }

    fn paths(text: &str) -> Vec<String> {
        detect(&snapshot(text), &Names::default())
            .iter()
            .map(|item| {
                let dir = item.source_directory(Some("/work")).unwrap();
                format!("{}/{}", dir.trim_end_matches('/'), item.name)
            })
            .collect()
    }

    #[test]
    fn ssh_chinese_long_ls_keeps_directories_and_full_names_without_sftp_hints() {
        let screen = snapshot(concat!(
            "➜ ll /srv/work\n总计 101M\n",
            "drwxrwxr-x+ 1 dev staff    92  8月 3日 20:33 \x1b[1;34mbackups\x1b[0m\n",
            "drwxrwxr-x+ 1 dev staff     0  7月21日 15:57 \x1b[1;34mDesktop\x1b[0m\n",
            "drwxrwxr-x+ 1 dev staff   336 12月28日 10:55 Documents\n",
            "drwxrwxr-x+ 1 dev staff   14K 12月22日 14:01 Downloads/\n",
            "drwxr-xr-x+ 1 dev staff  8.8K 2026年 6月 1日 '发布 包'/\n",
            "drwxr-xr-x+ 1 dev staff     0 2025年11月10日 \x1b[36mgo-build-cache\x1b[0m\n",
            "-rw-rw-r--+ 1 dev staff    68 10月23日 14:21 clash_url\n",
            "-rw-rw-r--+ 1 dev staff    80 12月 1日 12:30 无扩展名 文件\n",
            "-rwxr-xr-x+ 1 dev staff  101M 2026年 6月 1日 程序 x86_64.sh*\n",
            "lrwxrwxrwx  1 dev staff     1 12月28日 10:55 linked -> /tmp\n",
            "➜ ",
        ));
        let hits = detect(&screen, &Names::default());
        let expected = [
            "backups",
            "Desktop",
            "Documents",
            "Downloads",
            "发布 包",
            "go-build-cache",
            "clash_url",
            "无扩展名 文件",
            "程序 x86_64.sh",
        ];
        assert_eq!(
            hits.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(),
            expected
        );
        for (i, item) in hits.iter().enumerate() {
            assert_eq!(displayed(&screen, item), expected[i]);
            assert_eq!(item.spans[0].0, i + 2);
            assert_eq!(
                item.kind,
                Some(if i < 6 {
                    FileKind::Directory
                } else {
                    FileKind::File
                })
            );
            assert_eq!(item.source_directory(None).as_deref(), Some("/srv/work"));
        }
        assert!(hits[2].matches(FileKind::Directory, 4096));
        assert!(hits[6].matches(FileKind::File, 68));
        assert!(!hits[6].matches(FileKind::File, 69));
    }

    #[test]
    fn chinese_long_listing_survives_missing_prompt_dates_and_a_numeric_filename() {
        let lines = concat!(
            "drwxr-xr-x  1 root root 1.1K 12月24日 11:25 2026 目录\n",
            "drwxr-xr-x  1 root root   64  2月 9日  2025 历史目录\n",
            "drwxr-xr-x  1 root root   64 2026年 7月21日 归档\n",
            "drwxr-xr-x  1 root root   64  8月 3日 09:05 项目\n",
        );
        let scr = snapshot(lines);
        let hits = detect(&scr, &Names::default());
        assert_eq!(
            hits.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(),
            ["2026 目录", "历史目录", "归档", "项目"]
        );
        for h in &hits {
            assert!(h.is_directory());
            assert_eq!(displayed(&scr, h), h.name);
        }
    }

    #[test]
    fn powerline_prompt_cd_and_every_single_spaced_ls_cell() {
        let screen = snapshot(concat!(
            "  HOST  ~ \n",
            "❯ cd Documents/Dev/Src/rift/\n\n",
            "  HOST  …/rift   main !?  via 🦀 v1.100.1\n",
            "❯ ls\n",
            "Cargo.lock Cargo.toml LICENSE    README.md  \x1b[36mcrates     docs       plugins    target     tools\x1b[0m\n\n",
            "  HOST  …/rift   main !?  via 🦀 v1.100.1\n❯ "
        ));
        for local in [false, true] {
            let mut names = Names::default();
            if local {
                for name in ["crates", "docs", "plugins", "target", "tools"] {
                    names.insert(name.into(), FileKind::Directory);
                }
                for name in ["Cargo.lock", "Cargo.toml", "LICENSE", "README.md"] {
                    names.insert(name.into(), FileKind::File);
                }
            }
            let hits = detect(&screen, &names);
            let cd = &hits[0];
            assert_eq!(cd.name, "rift");
            assert!(cd.is_directory());
            assert_eq!(
                cd.source_directory(Some("/Users/test/Documents/Dev/Src/rift"))
                    .as_deref(),
                Some("/Users/test/Documents/Dev/Src")
            );
            let expected = [
                "Cargo.lock",
                "Cargo.toml",
                "LICENSE",
                "README.md",
                "crates",
                "docs",
                "plugins",
                "target",
                "tools",
            ];
            assert_eq!(
                hits.iter()
                    .skip(1)
                    .map(|i| i.name.as_str())
                    .collect::<Vec<_>>(),
                expected
            );
            for (n, item) in hits[1..].iter().enumerate() {
                assert_eq!(displayed(&screen, item), expected[n]);
                assert_eq!(item.spans, [(5, n * 11..n * 11 + expected[n].len())]);
                if local {
                    assert_eq!(item.is_directory(), n >= 4);
                }
            }
        }
    }

    #[test]
    fn wide_names_quotes_tab_stops_and_classification_suffixes() {
        let screen = snapshot(
            "$ ls -F\n'中文 文档.zip'\t docs/  binary*   .env   COPYRIGHT\nmore\t\t assets/  links@\n$ ",
        );
        let hits = detect(&screen, &Names::default());
        assert_eq!(
            hits.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(),
            [
                "中文 文档.zip",
                "docs",
                "binary",
                ".env",
                "COPYRIGHT",
                "more",
                "assets"
            ]
        );
        assert_eq!(displayed(&screen, &hits[0]), "中文 文档.zip");
        assert_eq!(displayed(&screen, &hits[1]), "docs/");
        assert_eq!(displayed(&screen, &hits[2]), "binary");
        assert!(hits[1].is_directory());
    }

    #[test]
    fn real_names_disambiguate_spaces_and_bare_names_without_a_prompt() {
        let mut names = Names::default();
        for f in ["a", "a b", "release notes.txt", "发布 计划", "private"] {
            names.insert(f.into(), FileKind::File);
        }
        names.insert("link.txt".into(), FileKind::Symlink);
        let screen = snapshot("a b     release notes.txt    发布 计划     private   link.txt");
        let hits = detect(&screen, &names);
        assert_eq!(
            hits.iter().map(|hit| hit.name.as_str()).collect::<Vec<_>>(),
            ["a b", "release notes.txt", "发布 计划", "private"]
        );
        for item in &hits {
            assert_eq!(displayed(&screen, item), item.name);
        }
    }

    #[test]
    fn one_name_per_line_find_tree_and_git_keep_parent_paths() {
        assert_eq!(
            paths("➜ ls -1 builds\nhello world.txt\nCHANGELOG\n❯ "),
            ["/work/builds/hello world.txt", "/work/builds/CHANGELOG"]
        );
        assert_eq!(
            paths("$ find ./src -type f\n./src/docs/read me.md\n./src/目录/a.txt\n$ "),
            ["/work/src/docs/read me.md", "/work/src/目录/a.txt"]
        );
        assert_eq!(
            paths(
                "dev$ tree assets\nassets\n├── ui\n│   ├── wide 标题.svg\n│   └── icons\n│       └── menu.png\n└── app.css\n2 directories, 3 files\n$ "
            ),
            [
                "/work/assets/ui",
                "/work/assets/ui/wide 标题.svg",
                "/work/assets/ui/icons",
                "/work/assets/ui/icons/menu.png",
                "/work/assets/app.css"
            ]
        );
        assert_eq!(
            paths(
                "$ git status --short\n M src/main.rs\n?? new folder/demo.csv\nR  old.txt -> new.txt\n  modified:   module/Cargo.toml\n$ "
            ),
            [
                "/work/src/main.rs",
                "/work/new folder/demo.csv",
                "/work/new.txt",
                "/work/module/Cargo.toml"
            ]
        );
    }

    #[test]
    fn diagnostics_and_arguments_only_include_the_path() {
        let text = "  --> crates/app/main.rs:37:12\n  File \"/srv/项目/test script.py\", line 10\n$ cat '~/my notes.txt' ./log\\ file.txt\ncompile src/main.cpp(114,8): error\n$ tool --output=out/logs/bundle.tar.gz";
        assert_eq!(
            paths(text),
            [
                "/work/crates/app/main.rs",
                "/srv/项目/test script.py",
                "~/my notes.txt",
                "/work/log file.txt",
                "/work/src/main.cpp",
                "/work/out/logs/bundle.tar.gz"
            ]
        );
        let screen = snapshot(text);
        let hits = detect(&screen, &Names::default());
        assert_eq!(displayed(&screen, &hits[0]), "crates/app/main.rs");
        assert_eq!(displayed(&screen, &hits[1]), "/srv/项目/test script.py");
    }

    #[test]
    fn scrolled_columns_parent_paths_and_local_file_uris() {
        assert_eq!(paths("Cargo.lock Cargo.toml LICENSE    README.md  crates     docs       plugins    target     tools").len(),9);
        assert_eq!(
            paths(
                "report ../build/output.tar.gz\nfile:///srv/hello%20world.md\nfile://localhost/data/%E4%B8%AD.txt"
            ),
            [
                "/build/output.tar.gz",
                "/srv/hello world.md",
                "/data/中.txt"
            ]
        );
        assert!(
            paths("file://other-host/etc/passwd\nhttps://example.org/file.txt\n…/partial/name.log")
                .is_empty()
        );
        assert_eq!(
            paths("dev  project  ls -1\nwith spaces.txt\nMakefile\n❯ "),
            ["/work/with spaces.txt", "/work/Makefile"]
        );
    }

    #[test]
    fn ordinary_text_prompts_urls_versions_and_links_do_not_become_files() {
        for line in [
            "build succeeded in 2.14s",
            "at 127.0.0.1:8080, running v1.100.1",
            "user@example.com",
            "https://example.org/archive.tar.gz",
            "ssh://root@127.0.0.1:/src/archive.tgz",
            "   ordinary words from a log",
            "   4 | fn main() {",
            "2026/12/17 19:15:03",
            "$ echo $(date)",
            "lrwxrwxrwx 1 me me 2 Dec 11 12:11 link -> /other/file",
            "drwxr-xr-x 2 me me 10 Oct 3 10:20 ..",
            "error: https://host.com/one/file.txt",
            "INFO listening on 10.4.1.0/24",
            "$ ls\n.\t.. \n$ echo hello",
            "$ ls -F\nfile@\n$ ",
        ] {
            assert!(
                paths(line).is_empty(),
                "{line:?} produced {:?}",
                paths(line)
            );
        }
    }
}
