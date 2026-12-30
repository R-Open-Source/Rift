//! Recognize paths without evaluating shell syntax. A command line can
//! provide context for its following output, never permission to read a file.
use super::*;

pub(super) type Hit = (Range<usize>, ListingItem);

#[derive(Default, Clone, Copy, PartialEq)]
enum Layout {
    #[default]
    Text,
    Columns,
    OnePerLine,
    Long,
    Tree,
}

#[derive(Default)]
pub(super) struct Parser {
    layout: Layout,
    base: String,
    branches: Vec<String>,
    classify: bool,
}

fn dangerous(c: char) -> bool {
    c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{fffd}')
}

fn plain_word(raw: &str) -> &str {
    for q in ['\'', '"'] {
        if let Some(s) = raw.strip_prefix(q).and_then(|s| s.strip_suffix(q)) {
            return s;
        }
    }
    raw
}

pub(super) fn path(raw: &str, kind: Option<FileKind>, base: &str, cd: bool) -> Option<ListingItem> {
    let word = plain_word(raw);
    let word = word.replace("\\ ", " ");
    let text = word.strip_prefix("./").unwrap_or(&word);
    let mut leaf_path = text;
    while let Some(rest) = leaf_path.strip_prefix("../") {
        leaf_path = rest;
    }
    if leaf_path.is_empty()
        || leaf_path.starts_with('/') && leaf_path != text
        || text.starts_with("…/")
        || text.starts_with(".../")
        || text.len() + base.len() > 4096
        || text.contains("://")
        || text.starts_with("//")
        || text.contains(['\\', '*', '?', '|', '`'])
        || text.contains("$(")
        || text.chars().any(dangerous)
        || leaf_path.split('/').any(|part| part == ".." || part == ".")
    {
        return None;
    }
    let directory = cd || text.ends_with('/');
    let text = text.trim_end_matches('/');
    let (parent, name) = match text.rsplit_once('/') {
        Some(("", name)) => ("/", name),
        Some(pair) => pair,
        None => ("", text),
    };
    if !valid_leaf(name) || name == "~" || name.starts_with('$') {
        return None;
    }
    let directory_arg = if parent.starts_with('/')
        || parent == "~"
        || parent.starts_with("~/")
        || base.is_empty()
    {
        parent.to_owned()
    } else if parent.is_empty() {
        base.to_owned()
    } else {
        format!("{}/{}", base.trim_end_matches('/'), parent)
    };
    Some(ListingItem {
        name: name.to_owned(),
        kind: if directory {
            Some(FileKind::Directory)
        } else {
            kind
        },
        directory: directory_arg,
        cd,
        bytes: None,
        spans: Vec::new(),
        offset: 0,
        display: String::new(),
    })
}

// Offset into the displayed line, independent of ANSI colors. Only accept
// actual prompt separators, not an arbitrary "ls" token in a log message.
fn prompt_ends(line: &str) -> impl Iterator<Item = usize> + '_ {
    line.char_indices().filter_map(|(i, c)| {
        let shell = matches!(c, '$' | '#' | '%' | '>' | '›' | '»' | 'λ' | '❯' | '❱');
        let arrow = matches!(c, '➜' | '➤' | '➝' | '➞' | '→' | '➔' | '➙' | '➟' | '➢');
        let nerd_font = matches!(c, '\u{f432}' | '\u{f105}' | '\u{f101}' | '\u{f061}');
        if shell || arrow || nerd_font {
            let end = i + c.len_utf8();
            if (end == line.len() || line[end..].starts_with(' '))
                && !line[..i].ends_with(['-', '='])
                && (i == 0
                    || !line[..i].contains("  ")
                    || line[..i].trim_end().ends_with(['$', '#', '>']))
            {
                return Some(end);
            }
        }
        None
    })
}

fn prompt(line: &str) -> Option<usize> {
    let end = prompt_ends(line).last()?;
    Some(line.len() - line[end..].trim_start().len())
}

/// Keep leading spaces typed by the user. A later " > " may be a redirection.
pub(crate) fn input_start(line: &str) -> Option<usize> {
    let end = prompt_ends(line).next().or_else(|| {
        let (i, c) = line
            .char_indices()
            .rfind(|(_, c)| matches!(c, '\u{e0b0}' | '\u{e0b2}' | '\u{e0b4}'))?;
        Some(i + c.len_utf8())
    })?;
    Some(end + usize::from(line[end..].starts_with(' ')))
}

fn end_of_word(text: &str) -> usize {
    let mut escaped = false;
    let mut quote = None;
    for (i, c) in text.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if c == '\\' && quote != Some('\'') {
            escaped = true;
            continue;
        }
        if let Some(q) = quote {
            if c == q {
                quote = None;
            }
        } else if c.is_whitespace() {
            return i;
        } else if matches!(c, '\'' | '"') && (i == 0 || text[..i].ends_with('=')) {
            quote = Some(c);
        }
    }
    text.len()
}

fn words(line: &str) -> impl Iterator<Item = &str> {
    let mut rest = line;
    std::iter::from_fn(move || {
        rest = rest.trim_start();
        if rest.is_empty() {
            return None;
        }
        let (word, next) = rest.split_at(end_of_word(rest));
        rest = next;
        Some(word)
    })
}

pub(super) fn listed_folder(command: &str) -> Option<String> {
    let mut args = words(command).skip(1).filter(|s| !s.starts_with('-'));
    let arg = args.next()?;
    let arg = plain_word(arg).replace("\\ ", " ");
    let arg = arg.strip_prefix("./").unwrap_or(&arg);
    if args.next().is_some()
        || matches!(arg, "" | "." | "..")
        || arg.contains(['$', '*', '?', '|', ';', '&', '<', '>', '`', '\\'])
        || arg.contains("://")
        || arg.split('/').skip_while(|&s| s == "..").any(|s| s == "..")
        || arg.chars().any(dangerous)
    {
        return None;
    }
    Some(arg.to_owned())
}

// For scrollback with the original command above the visible area, require
// multiple aligned cells and at least one filename-shaped token.
fn looks_like_columns(line: &str) -> bool {
    if !line.contains("  ") || line.contains([':', '=', '|', '@']) {
        return false;
    }
    let mut total = 0;
    let mut recognizable = 0;
    let mut gaps = 0;
    let mut remaining = line;
    for word in line.split_whitespace() {
        if !word
            .chars()
            .all(|c| c.is_alphanumeric() || "-._/".contains(c))
        {
            return false;
        }
        let offset = remaining.len() - remaining.trim_start().len();
        if total > 0 && offset >= 2 {
            gaps += 1;
        }
        remaining = &remaining[offset + word.len()..];
        total += 1;
        if path_shape(word) {
            recognizable += 1;
        }
    }
    total >= 3 && (gaps >= 2 && recognizable >= 1 || gaps >= 1 && recognizable >= 2)
}

fn path_shape(s: &str) -> bool {
    if s.contains("://") || s.starts_with('-') || s.contains('@') {
        return false;
    }
    if s.starts_with('/') || s.starts_with("./") || s.starts_with("../") || s.starts_with("~/") {
        return true;
    }
    let leaf = s.rsplit('/').next().unwrap_or(s);
    if s.contains('/') && !s.starts_with('.') && !s.chars().all(|c| c.is_numeric() || c == '/') {
        let host = s.split('/').next().unwrap_or("");
        return !s.contains(':')
            && !matches!(
                host,
                "application" | "text" | "image" | "audio" | "video" | "HTTP" | "http"
            )
            && !host.starts_with("www.")
            && !host.chars().all(|c| c.is_ascii_digit() || c == '.')
            && ![".org", ".net", ".com", ".cn", ".io", ".edu"]
                .iter()
                .any(|s| host.ends_with(s));
    }
    if matches!(
        leaf,
        "LICENSE"
            | "Makefile"
            | "Dockerfile"
            | "README"
            | "CHANGELOG"
            | "Gemfile"
            | "Procfile"
            | "Justfile"
            | "Cargo.lock"
            | "CMakeLists.txt"
            | "go.mod"
            | "go.sum"
    ) {
        return true;
    }
    if let Some(hidden) = leaf.strip_prefix('.') {
        return hidden.starts_with(|c: char| c.is_alphanumeric()) && !s.contains("..");
    }
    let Some((stem, ext)) = leaf.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && ext.len() <= 12
        && ext.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && ext.chars().all(|c| c.is_ascii_alphanumeric())
        && !matches!(
            ext,
            "com" | "org" | "net" | "io" | "cn" | "dev" | "edu" | "gov" | "co"
        )
}

fn bare_range(raw: &str) -> Range<usize> {
    static LOCATION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?::[0-9]+(?::[0-9]+)?|\([0-9]+(?:,[0-9]+)?\))[:),;]*$").unwrap()
    });
    let s = if let Some((prefix, s)) = raw.split_once('=')
        && (prefix.starts_with('-') || prefix.chars().all(|c| c == '_' || c.is_alphanumeric()))
    {
        s
    } else {
        raw
    };
    let s = s.trim_start_matches(['(', '[', '<']);
    let start = raw.len() - s.len();
    let s = if let Some(m) = LOCATION.find(s) {
        &s[..m.start()]
    } else {
        s.trim_end_matches([',', ';', ':', ')', ']', '>'])
    };
    let name = plain_word(s);
    let start = start + usize::from(name.len() != s.len());
    start..start + name.len()
}

fn find_kind(names: &Names, item: &mut ListingItem) -> bool {
    if item.directory.is_empty()
        && let Some(kind) = names.entries.get(&item.name)
    {
        if !matches!(kind, FileKind::File | FileKind::Directory) {
            return false;
        }
        if item.kind.is_none() {
            item.kind = Some(*kind);
        }
    }
    true
}

fn whole_path(
    line: &str,
    raw: &str,
    base: &str,
    names: &Names,
    kind: Option<FileKind>,
) -> Option<Hit> {
    let text = raw.trim();
    let start = line.len() - raw.trim_start().len();
    let name = plain_word(text);
    let extra = usize::from(text.len() != name.len());
    let mut item = path(name, kind, base, false)?;
    if !find_kind(names, &mut item) {
        return None;
    }
    Some((start + extra..start + extra + name.len(), item))
}

fn git_path(line: &str, names: &Names) -> Option<Hit> {
    static STATUS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"^(?:(?:[MARCUT?!][ MARCUT?!]| [MARCUT?!]) |[ \t]*(?:modified|new file|renamed|copied|已修改|新文件|重命名|修改)：?\s*:?\s+|(?:\+\+\+|---) [ab]/)(.+)$"
    ).unwrap()
    });
    let capture = STATUS.captures(line)?.get(1)?.as_str();
    let path = capture.rsplit_once(" -> ").map_or(capture, |(_, new)| new);
    whole_path(line, path, "", names, None)
}

fn tree_branch(line: &str) -> Option<(usize, &str)> {
    static TREE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^((?:(?:│|\|| )   )*)(?:├── |└── |\|-- |`-- )(.+)$").unwrap()
    });
    let m = TREE.captures(line)?;
    Some((m.get(1)?.as_str().chars().count() / 4, m.get(2)?.as_str()))
}

impl Parser {
    pub(super) fn line(&mut self, line: &str, names: &Names) -> Vec<Hit> {
        if line.trim().is_empty() {
            *self = Self::default();
            return vec![];
        }
        if let Some((range, kind, bytes)) = long_entry(line) {
            let name = &line[range.clone()];
            let base = if self.base.trim_end_matches('/') == name {
                ""
            } else {
                &self.base
            };
            let mut item = path(name, Some(kind), base, false);
            if let Some(ref mut i) = item {
                i.bytes = bytes;
            }
            return item.map(|item| vec![(range, item)]).unwrap_or_default();
        }
        if ["total ", "总计 ", "合计 "]
            .iter()
            .any(|s| line.starts_with(s))
        {
            self.layout = Layout::Long;
            return vec![];
        }
        if line.contains(" -> ") && line.starts_with('l') {
            return vec![];
        }
        if let Some((depth, name)) = tree_branch(line) {
            if depth > self.branches.len() {
                return vec![];
            }
            self.branches.truncate(depth);
            if name.contains(" -> ") || !valid_leaf(name.trim_end_matches('/')) {
                return vec![];
            }
            let dir = self.branches.iter().fold(self.base.clone(), |path, part| {
                if path.is_empty() {
                    part.clone()
                } else {
                    format!("{}/{}", path.trim_end_matches('/'), part)
                }
            });
            self.branches.push(name.trim_end_matches('/').to_string());
            return whole_path(line, name, &dir, names, None)
                .into_iter()
                .collect();
        }
        if let Some(hit) = git_path(line, names) {
            return vec![hit];
        }

        let mut prefix = prompt(line);
        // Powerline prompts may put a branch and hostname before a command
        // on the same line. Do not turn the prompt segments into file paths.
        if let Some(at) = line.rfind(['\u{e0b0}', '\u{e0b2}', '\u{e0b4}']) {
            let suffix = line[at..].chars().next().unwrap().len_utf8() + at;
            let tail = &line[suffix..];
            prefix = Some(suffix + prompt(tail).unwrap_or(tail.len() - tail.trim_start().len()));
        }
        let command = if let Some(start) = prefix {
            &line[start..]
        } else {
            line
        };
        let bin = command
            .split_whitespace()
            .next()
            .unwrap_or("")
            .rsplit('/')
            .next()
            .unwrap_or("");
        let list = matches!(bin, "ls" | "ll" | "la" | "eza" | "exa" | "lsd" | "dir");
        let paths = matches!(bin, "find" | "fd" | "fdfind")
            || command.starts_with("rg --files")
            || command.starts_with("git ls-files");
        let cd = matches!(bin, "cd" | "pushd" | "z");
        let tree = bin == "tree";
        if prefix.is_some() || (self.layout == Layout::Text && (list || paths || cd || tree)) {
            *self = Self::default();
            if list {
                let options = words(command)
                    .skip(1)
                    .filter_map(|s| s.strip_prefix('-').filter(|s| !s.starts_with('-')))
                    .collect::<String>();
                self.layout = if bin == "ll" || options.contains('l') {
                    Layout::Long
                } else if options.contains('1') {
                    Layout::OnePerLine
                } else {
                    Layout::Columns
                };
                self.classify = options.contains('F');
                self.base = listed_folder(command).unwrap_or_default();
                return vec![];
            }
            if tree {
                self.layout = Layout::Tree;
                self.base = listed_folder(command).unwrap_or_default();
                return vec![];
            }
            if paths {
                self.layout = Layout::OnePerLine;
                return vec![];
            }
            let operands = cd
                || matches!(
                    bin,
                    "cat"
                        | "less"
                        | "more"
                        | "vim"
                        | "vi"
                        | "nvim"
                        | "nano"
                        | "open"
                        | "code"
                        | "head"
                        | "tail"
                        | "stat"
                        | "du"
                        | "file"
                        | "cp"
                        | "mv"
                        | "source"
                        | "bat"
                        | "rm"
                        | "mkdir"
                        | "touch"
                );
            return self.tokens(
                line,
                line.len() - command.len(),
                names,
                Some((cd, operands)),
            );
        }
        if self.layout == Layout::Tree {
            return vec![];
        }
        if self.layout == Layout::Long {
            self.layout = Layout::Text;
            self.base.clear();
        }
        if self.classify && self.layout == Layout::OnePerLine && line.ends_with(['@', '|', '=']) {
            return vec![];
        }
        if self.layout == Layout::OnePerLine && !line.contains(": ") {
            let name = if self.classify {
                line.strip_suffix('*').unwrap_or(line)
            } else {
                line
            };
            let base = if self.base.trim_end_matches('/') == name {
                ""
            } else {
                &self.base
            };
            return whole_path(name, name, base, names, None)
                .into_iter()
                .collect();
        }
        if self.layout == Layout::Columns && line.contains(": ") {
            *self = Self::default();
        }
        self.tokens(line, 0, names, None)
    }

    fn tokens(
        &self,
        line: &str,
        start: usize,
        names: &Names,
        command: Option<(bool, bool)>,
    ) -> Vec<Hit> {
        let mut hits = Vec::new();
        let columns =
            command.is_none() && (self.layout == Layout::Columns || looks_like_columns(line));
        let mut i = start;
        while i < line.len() {
            let rest = line[i..].trim_start();
            if rest.is_empty() {
                break;
            }
            i = line.len() - rest.len();
            let begin = i;
            let first = command.is_some() && begin == start;
            let known = if !first && self.base.is_empty() {
                names.longest_match(rest)
            } else {
                None
            };
            let len = known.map_or_else(|| end_of_word(rest), str::len);
            if len == 0 {
                break;
            }
            i += len;
            let raw = &rest[..len];
            if raw.contains(" -> ") || raw.contains('$') {
                continue;
            }
            if first && !raw.contains('/') {
                continue;
            }
            if known.is_none() && command.is_some() && raw.starts_with('-') && !raw.contains('=') {
                continue;
            }
            let mut range = if known.is_some() {
                0..len
            } else if columns {
                let word = plain_word(raw);
                let off = usize::from(word.len() != raw.len());
                off..off + word.len()
            } else {
                bare_range(raw)
            };
            if self.classify && known.is_none() {
                if raw.ends_with(['@', '|', '=']) {
                    continue;
                }
                if raw.ends_with('*') {
                    range.end = range.end.saturating_sub(1);
                }
            }
            if range.is_empty() {
                continue;
            }
            let text = &raw[range.clone()];
            let decoded;
            let text = if let Some(uri) = text.strip_prefix("file://") {
                let local = uri
                    .strip_prefix("localhost/")
                    .or_else(|| uri.strip_prefix('/'));
                let Some(Ok(value)) =
                    local.map(|v| percent_encoding::percent_decode_str(v).decode_utf8())
                else {
                    continue;
                };
                decoded = format!("/{value}");
                decoded.as_str()
            } else if text.contains("://") {
                continue;
            } else {
                text
            };
            let explicit = command.is_some_and(|(_, operands)| operands && !first);
            if !(columns || explicit || known.is_some() || path_shape(text)) {
                continue;
            }
            let cd = command.is_some_and(|(is_cd, _)| is_cd);
            let base = if columns && self.base.trim_end_matches('/') != text {
                self.base.as_str()
            } else {
                ""
            };
            let Some(mut item) = path(text, None, base, cd) else {
                continue;
            };
            if !find_kind(names, &mut item) {
                continue;
            }
            hits.push((begin + range.start..begin + range.end, item));
        }
        hits
    }
}
