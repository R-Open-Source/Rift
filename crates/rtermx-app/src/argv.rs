use rtermx_core::CoreError;

/// Splits a user-entered argument list without invoking a shell or expanding any values.
///
/// Whitespace separates arguments outside quotes. Single and double quotes preserve spaces
/// and can be combined with unquoted segments; `''` and `""` each produce an empty argument.
/// Outside quotes, a backslash escapes whitespace, quotes, or another backslash. Inside double
/// quotes it escapes only `"` and `\`. Other backslashes are literal so Windows paths work.
/// Everything inside single quotes is literal. Variables, command substitutions, and wildcards
/// are always passed unchanged to the program.
pub(crate) fn parse_args(raw: &str) -> Result<Vec<String>, CoreError> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut started = false;
    let mut chars = raw.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch == '\0' {
            return Err(CoreError::Validation("终端参数不能包含 NUL 空字符".into()));
        }

        match quote {
            Some('\'') => {
                if ch == '\'' {
                    quote = None;
                } else {
                    current.push(ch);
                }
            }
            Some('"') => match ch {
                '"' => quote = None,
                '\\' if matches!(chars.peek(), Some('"' | '\\')) => {
                    current.push(chars.next().expect("peeked escape character"));
                }
                _ => current.push(ch),
            },
            None => match ch {
                '\'' | '"' => {
                    quote = Some(ch);
                    started = true;
                }
                '\\' => {
                    let Some(&next) = chars.peek() else {
                        return Err(CoreError::Validation(
                            "终端参数末尾的反斜杠转义不完整；若需要反斜杠本身，请写成 \\\\".into(),
                        ));
                    };
                    if next.is_whitespace() || matches!(next, '\'' | '"' | '\\') {
                        current.push(chars.next().expect("peeked escape character"));
                    } else {
                        current.push(ch);
                    }
                    started = true;
                }
                ch if ch.is_whitespace() => {
                    if started {
                        args.push(std::mem::take(&mut current));
                        started = false;
                    }
                }
                _ => {
                    current.push(ch);
                    started = true;
                }
            },
            Some(_) => unreachable!("only single and double quote delimiters are stored"),
        }
    }

    if let Some(delimiter) = quote {
        return Err(CoreError::Validation(format!(
            "终端参数中的 {delimiter} 引号尚未闭合"
        )));
    }
    if started {
        args.push(current);
    }
    Ok(args)
}

#[cfg(test)]
mod tests {
    use super::parse_args;

    #[test]
    fn keeps_quoted_paths_and_argument_templates_together() {
        assert_eq!(
            parse_args(
                r#"--config-file "/Users/me/My Config/config" '--title=开发 环境' --cwd="{cwd}""#
            )
            .unwrap(),
            [
                "--config-file",
                "/Users/me/My Config/config",
                "--title=开发 环境",
                "--cwd={cwd}",
            ]
        );
    }

    #[test]
    fn preserves_empty_arguments_and_combines_adjacent_segments() {
        assert_eq!(
            parse_args("  '' \"\" pre' middle '\"suffix\"\tend\n").unwrap(),
            ["", "", "pre middle suffix", "end"]
        );
        assert!(parse_args(" \t\n").unwrap().is_empty());
    }

    #[test]
    fn handles_escaped_spaces_quotes_and_backslashes() {
        assert_eq!(
            parse_args(r#"My\ Config \'literal\' \"double\" \\ "a\"b\\c" 'a\b'"#).unwrap(),
            [
                "My Config",
                "'literal'",
                "\"double\"",
                "\\",
                "a\"b\\c",
                "a\\b"
            ]
        );
    }

    #[test]
    fn preserves_windows_paths_without_treating_letters_as_escapes() {
        assert_eq!(
            parse_args(r#"C:\Users\dev\config "C:\Program Files\terminal.exe" C:\My\ Folder"#)
                .unwrap(),
            [
                r"C:\Users\dev\config",
                r"C:\Program Files\terminal.exe",
                r"C:\My Folder",
            ]
        );
    }

    #[test]
    fn shell_syntax_is_literal_and_never_expanded() {
        assert_eq!(
            parse_args(r#"$HOME "$(touch /tmp/not-executed)" `whoami` *.txt ~ ; | >"#).unwrap(),
            [
                "$HOME",
                "$(touch /tmp/not-executed)",
                "`whoami`",
                "*.txt",
                "~",
                ";",
                "|",
                ">",
            ]
        );
    }

    #[test]
    fn rejects_incomplete_quotes_escapes_and_nul() {
        for input in ["'unfinished", "\"unfinished", "trailing\\", "a\0b"] {
            assert!(
                parse_args(input).is_err(),
                "accepted malformed input {input:?}"
            );
        }
    }
}
