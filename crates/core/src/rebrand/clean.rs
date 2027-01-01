//! Declared cleanup rendering, directory Git argv, and hardened subprocess I/O.
//!
//! Ported from `template_press.rebrand.clean`. Cleanup is a standalone verb,
//! never a phase of `press rebrand`.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::LazyLock;

use regex::Regex;

use super::identity::{Identity, ValidationError};
use super::rules::CleanRule;
use super::safety::{DEVNULL, SafeRelPath, git_hardening_args, scrubbed_git_env};

static PLACEHOLDER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{([a-z_]+)\}").expect("valid placeholder regex"));

/// Return `true` when `ch` is considered printable for single-line terminal rendering.
#[must_use]
pub(crate) fn is_printable_char(ch: char) -> bool {
    ch == ' '
        || (!ch.is_control()
            && !matches!(
                ch,
                '\u{200B}'..='\u{200F}'
                    | '\u{2028}'..='\u{202E}'
                    | '\u{FEFF}'
                    | '\u{E0000}'..='\u{E007F}'
            ))
}

/// Python-compatible single-quoted `repr()` for strings (escapes control chars and backslashes).
#[must_use]
pub fn py_repr(value: &str) -> String {
    let use_double = value.contains('\'') && !value.contains('"');
    let quote = if use_double { '"' } else { '\'' };
    let mut out = String::with_capacity(value.len() + 2);
    out.push(quote);
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if c == quote => {
                out.push('\\');
                out.push(quote);
            }
            c if is_printable_char(c) => out.push(c),
            c if (c as u32) <= 0xff => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\x{:02x}", c as u32);
            }
            c if (c as u32) <= 0xffff => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\U{:08x}", c as u32);
            }
        }
    }
    out.push(quote);
    out
}

/// Render `value` unchanged when printable, otherwise Python-escaped onto one line.
#[must_use]
pub(crate) fn printable_or_repr(value: &str) -> String {
    if value.chars().any(|ch| !is_printable_char(ch)) {
        py_repr(value)
    } else {
        value.to_owned()
    }
}

/// POSIX shell quoting matching Python's `shlex.quote`.
#[must_use]
pub(crate) fn shlex_quote(word: &str) -> String {
    if word.is_empty() {
        return "''".to_owned();
    }
    let safe = word.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'_' | b'@' | b'%' | b'+' | b'=' | b':' | b',' | b'.' | b'/' | b'-'
            )
    });
    if safe {
        return word.to_owned();
    }
    format!("'{}'", word.replace('\'', "'\"'\"'"))
}

/// Join `argv` using POSIX shell quoting (`shlex.join`).
#[must_use]
pub(crate) fn shlex_join(argv: &[String]) -> String {
    argv.iter()
        .map(|arg| shlex_quote(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

fn render_one(pattern: &str, values: &BTreeMap<&str, String>) -> Result<String, ValidationError> {
    let mut out = String::with_capacity(pattern.len());
    let mut last = 0usize;
    for caps in PLACEHOLDER_RE.captures_iter(pattern) {
        let whole = caps.get(0).expect("group 0");
        let name = caps.get(1).expect("group 1").as_str();
        let Some(replacement) = values.get(name) else {
            return Err(ValidationError::new(format!(
                "[[clean]] path {pattern:?} references {{{name}}} but \
                 press/press-source.toml does not declare it"
            )));
        };
        out.push_str(&pattern[last..whole.start()]);
        out.push_str(replacement);
        last = whole.end();
    }
    out.push_str(&pattern[last..]);
    Ok(out)
}

/// Render and independently validate every declared `[[clean]]` path in order.
pub fn render_clean_paths(
    rules: &[CleanRule],
    source: &Identity,
) -> Result<Vec<String>, ValidationError> {
    let values: BTreeMap<&str, String> = source.as_ordered_fields().into_iter().collect();
    let mut rendered = Vec::new();
    for rule in rules {
        for pattern in &rule.paths {
            let path = render_one(pattern, &values)?;
            if path.chars().any(|ch| (ch as u32) < 0x20 || ch == '\x7f') {
                return Err(ValidationError::new(format!(
                    "[[clean]] rendered path must not contain control characters: {path:?}"
                )));
            }
            let safe = SafeRelPath::new(&path).map_err(|err| {
                ValidationError::new(format!("[[clean]] rendered path {path:?}: {err}"))
            })?;
            rendered.push(safe.as_posix().to_owned());
        }
    }
    Ok(rendered)
}

/// Build the exact hardened Git invocation for declared clean directory paths.
#[must_use]
pub fn clean_argv(
    git: &Path,
    target: &Path,
    paths: &[String],
    show: bool,
    core_excludes: Option<&Path>,
) -> Vec<String> {
    let mode = if show { "-ndX" } else { "-fdX" };
    let abs_target = std::path::absolute(target).unwrap_or_else(|_| target.to_path_buf());
    let excludes = core_excludes.unwrap_or_else(|| Path::new(DEVNULL));
    let mut argv = vec![
        git.to_string_lossy().into_owned(),
        "-C".to_owned(),
        target.to_string_lossy().into_owned(),
        format!("--work-tree={}", abs_target.to_string_lossy()),
    ];
    argv.extend(git_hardening_args().iter().map(|s| (*s).to_owned()));
    argv.push("-c".to_owned());
    argv.push(format!("core.excludesFile={}", excludes.to_string_lossy()));
    argv.push("--literal-pathspecs".to_owned());
    argv.push("clean".to_owned());
    argv.push(mode.to_owned());
    argv.push("--".to_owned());
    argv.extend(paths.iter().cloned());
    argv
}

/// Render `argv` for display; the scrubbed environment is not represented.
#[must_use]
pub fn shell_join(argv: &[String]) -> String {
    printable_or_repr(&shlex_join(argv))
}

/// Captured result of running a hardened `[[clean]]` Git subprocess.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanOutput {
    /// Process exit status code (`-1` if terminated by signal without a code).
    pub status_code: i32,
    /// Raw stdout bytes.
    pub stdout: Vec<u8>,
    /// Raw stderr bytes.
    pub stderr: Vec<u8>,
}

/// Run `argv` under the scrubbed Git environment and return all exit codes.
pub fn execute_clean(
    argv: &[String],
    target: &Path,
    stdin: Option<&[u8]>,
) -> Result<CleanOutput, io::Error> {
    let Some((program, args)) = argv.split_first() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "clean argv must not be empty",
        ));
    };
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(target)
        .env_clear()
        .envs(scrubbed_git_env(None, None))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if stdin.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    tracing::debug!(program, ?args, "running git clean");
    let mut child = cmd.spawn()?;
    if let Some(input) = stdin
        && let Some(mut handle) = child.stdin.take()
    {
        handle.write_all(input)?;
    }
    let output = child.wait_with_output()?;
    Ok(CleanOutput {
        status_code: output.status.code().unwrap_or(-1),
        stdout: output.stdout,
        stderr: output.stderr,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use tempfile::TempDir;

    use super::{clean_argv, execute_clean, render_clean_paths, shell_join};
    use crate::rebrand::identity::Identity;
    use crate::rebrand::rules::CleanRule;

    fn sample_identity() -> Identity {
        Identity {
            package_name: "demo_widget".to_owned(),
            repo_name: "demo-widget".to_owned(),
            app_name: "dw".to_owned(),
            author: "Demo Author".to_owned(),
            email: "demo@example.com".to_owned(),
            owner: "demolabs".to_owned(),
            display_name: None,
            npm_name: None,
            cli_name: None,
            cargo_names: BTreeMap::new(),
        }
    }

    #[test]
    fn render_clean_paths_expands_and_validates_placeholders() {
        let src = sample_identity();
        let rules = vec![CleanRule {
            paths: vec!["dist/{package_name}".to_owned(), "target".to_owned()],
        }];
        let rendered = render_clean_paths(&rules, &src).expect("render");
        assert_eq!(rendered, vec!["dist/demo_widget", "target"]);

        // Undeclared optional placeholder rejected.
        let missing = vec![CleanRule {
            paths: vec!["{npm_name}".to_owned()],
        }];
        assert!(
            render_clean_paths(&missing, &src)
                .unwrap_err()
                .to_string()
                .contains("does not declare it")
        );

        // Control char and unsafe path rejected.
        let mut ctrl_id = src.clone();
        ctrl_id.author = "bad\nname".to_owned();
        let ctrl_rules = vec![CleanRule {
            paths: vec!["{author}".to_owned()],
        }];
        assert!(
            render_clean_paths(&ctrl_rules, &ctrl_id)
                .unwrap_err()
                .to_string()
                .contains("control characters")
        );
        let escape_rules = vec![CleanRule {
            paths: vec!["../escape".to_owned()],
        }];
        assert!(render_clean_paths(&escape_rules, &src).is_err());
    }

    #[test]
    fn clean_argv_shell_join_and_execute_clean() {
        let td = TempDir::new().expect("tempdir");
        let argv_show = clean_argv(
            Path::new("/usr/bin/git"),
            td.path(),
            &["dist".to_owned(), "a b".to_owned()],
            true,
            None,
        );
        assert!(argv_show.contains(&"-ndX".to_owned()));
        assert!(argv_show.contains(&format!("core.excludesFile={}", super::DEVNULL)));
        assert!(argv_show.ends_with(&["--".to_owned(), "dist".to_owned(), "a b".to_owned()]));

        let argv_run = clean_argv(
            Path::new("/usr/bin/git"),
            td.path(),
            &["dist".to_owned()],
            false,
            Some(Path::new("/tmp/custom.ignore")),
        );
        assert!(argv_run.contains(&"-fdX".to_owned()));
        assert!(argv_run.contains(&"core.excludesFile=/tmp/custom.ignore".to_owned()));

        assert_eq!(
            shell_join(&[
                "git".to_owned(),
                "a b".to_owned(),
                String::new(),
                "it's".to_owned()
            ]),
            "git 'a b' '' 'it'\"'\"'s'"
        );
        assert!(shell_join(&["bad\narg".to_owned()]).contains("\\n"));

        // Empty argv fails cleanly; real subprocess with stdin succeeds.
        assert!(execute_clean(&[], td.path(), None).is_err());
        let out = execute_clean(&["git".to_owned(), "--version".to_owned()], td.path(), None)
            .expect("git --version");
        assert_eq!(out.status_code, 0);
        assert!(String::from_utf8_lossy(&out.stdout).contains("git version"));

        let hashed = execute_clean(
            &[
                "git".to_owned(),
                "hash-object".to_owned(),
                "--stdin".to_owned(),
            ],
            td.path(),
            Some(b"hello\0world"),
        )
        .expect("git hash-object stdin");
        assert_eq!(hashed.status_code, 0);
        assert_eq!(
            String::from_utf8_lossy(&hashed.stdout).trim(),
            "db12d84d7d09898766cc3d68c37aa7d58f6c3702"
        );

        assert_eq!(super::py_repr("a'b"), "\"a'b\"");
        assert_eq!(super::py_repr("a'\"b"), "'a\\'\"b'");
        assert_eq!(
            super::py_repr("a\\b\t\n\r\x07\u{0085}\u{2028}\u{e0001}"),
            "'a\\\\b\\t\\n\\r\\x07\\x85\\u2028\\U000e0001'"
        );
        assert_eq!(super::printable_or_repr("plain"), "plain");
        assert_eq!(super::printable_or_repr("bad\nline"), "'bad\\nline'");
    }
}
