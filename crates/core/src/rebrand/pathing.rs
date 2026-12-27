//! Neutral path coordinates, POSIX normalization, and deterministic glob matchers.
//!
//! Ported from `template_press.rebrand.pathing`. Shared by the rewrite engine and the
//! independent verifier.

use std::collections::BTreeMap;
use std::path::Path;

use super::identity::ValidationError;
#[cfg(feature = "config")]
use super::rules::{ReplaceRule, Rules, rule_matches_path};

/// Tool-owned control paths under `press/` that are never rewritten or user-targeted.
pub const ROOT_CONTROL: &[&str] = &[
    "press/press-source.toml",
    "press/press-rules.toml",
    "press/press-receipt.toml",
    "press/press-answers.toml",
];

/// Lockfile basenames eligible for the default hermetic-verify regeneration exemption.
pub const REGENERATE_EXEMPTIBLE: &[&str] = &[
    "uv.lock",
    "bun.lock",
    "package-lock.json",
    "pnpm-lock.yaml",
    "Cargo.lock",
];

/// Whether one relative path component is the protected root control directory (`press`).
#[must_use]
pub fn is_root_press(rel: &Path, index: usize) -> bool {
    index == 0
        && rel
            .components()
            .next()
            .is_some_and(|c| c.as_os_str() == "press")
}

/// Whether `ch` matches Python's `str.isprintable()` contract (ASCII `0x20..=0x7E` or non-control,
/// non-separator Unicode characters).
#[must_use]
pub(crate) fn is_python_printable(ch: char) -> bool {
    if ch.is_ascii() {
        return (' '..='~').contains(&ch);
    }
    !ch.is_control()
        && !matches!(
            ch,
            '\u{00A0}' | '\u{1680}' | '\u{2000}'
                ..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}'
        )
}

/// Normalize a POSIX path identically to Python's `posixpath.normpath`.
#[must_use]
pub fn posix_normpath(path: &str) -> String {
    if path.is_empty() {
        return ".".to_owned();
    }
    let initial_slashes = if path.starts_with("//") && !path.starts_with("///") {
        2
    } else if path.starts_with('/') {
        1
    } else {
        0
    };
    let mut comps: Vec<&str> = Vec::new();
    for comp in path.split('/') {
        if comp.is_empty() || comp == "." {
            continue;
        }
        if comp != ".."
            || (initial_slashes == 0 && comps.is_empty())
            || comps.last().copied() == Some("..")
        {
            comps.push(comp);
        } else if !comps.is_empty() {
            comps.pop();
        }
    }
    let mut out = String::with_capacity(path.len());
    for _ in 0..initial_slashes {
        out.push('/');
    }
    out.push_str(&comps.join("/"));
    if out.is_empty() { ".".to_owned() } else { out }
}

/// Join two POSIX paths identically to Python's `posixpath.join`.
#[must_use]
pub fn posix_join(base: &str, other: &str) -> String {
    if other.starts_with('/') {
        return other.to_owned();
    }
    if base.is_empty() || base == "." {
        return other.to_owned();
    }
    if base.ends_with('/') {
        format!("{base}{other}")
    } else {
        format!("{base}/{other}")
    }
}

/// Parent directory of a POSIX path identically to Python's `posixpath.dirname`.
#[must_use]
pub fn posix_dirname(path: &str) -> &str {
    match path.rfind('/') {
        Some(0) => "/",
        Some(idx) => &path[..idx],
        None => "",
    }
}

/// Basename of a POSIX path identically to Python's `posixpath.basename`.
#[must_use]
pub fn posix_basename(path: &str) -> &str {
    match path.rfind('/') {
        Some(idx) => &path[idx + 1..],
        None => path,
    }
}

/// Normalize a relative symlink target against the symlink's own directory.
#[must_use]
pub fn symlink_target_posix(rel: &str, link: &str) -> String {
    let parent = posix_dirname(rel);
    let joined = if parent.is_empty() {
        link.to_owned()
    } else {
        posix_join(parent, link)
    };
    posix_normpath(&joined)
}

/// Case-sensitive glob match with exact Python `fnmatch.fnmatchcase` semantics (`*` crosses `/`).
///
/// Uses an iterative two-row DP over Unicode scalar values so pathological patterns like
/// `"*a*a*a*a*b"` always run in worst-case `O(|text| * |pattern|)` without backtracking.
#[must_use]
pub fn fnmatch_case(text: &str, pattern: &str) -> bool {
    #[derive(Clone)]
    enum Token {
        Star,
        Any,
        Char(char),
        Class {
            negated: bool,
            ranges: Vec<(char, char)>,
        },
    }

    let pchars: Vec<char> = pattern.chars().collect();
    let mut tokens: Vec<Token> = Vec::with_capacity(pchars.len());
    let mut i = 0;
    while i < pchars.len() {
        match pchars[i] {
            '*' => {
                if !matches!(tokens.last(), Some(Token::Star)) {
                    tokens.push(Token::Star);
                }
                i += 1;
            }
            '?' => {
                tokens.push(Token::Any);
                i += 1;
            }
            '[' => {
                let mut j = i + 1;
                if j < pchars.len() && pchars[j] == '!' {
                    j += 1;
                }
                if j < pchars.len() && pchars[j] == ']' {
                    j += 1;
                }
                while j < pchars.len() && pchars[j] != ']' {
                    j += 1;
                }
                if j >= pchars.len() {
                    tokens.push(Token::Char('['));
                    i += 1;
                } else {
                    let mut idx = i + 1;
                    let negated = if idx < j && pchars[idx] == '!' {
                        idx += 1;
                        true
                    } else {
                        false
                    };
                    let mut ranges = Vec::new();
                    while idx < j {
                        if idx + 2 < j && pchars[idx + 1] == '-' {
                            let lo = pchars[idx];
                            let hi = pchars[idx + 2];
                            if lo <= hi {
                                ranges.push((lo, hi));
                            }
                            idx += 3;
                        } else {
                            let ch = pchars[idx];
                            ranges.push((ch, ch));
                            idx += 1;
                        }
                    }
                    tokens.push(Token::Class { negated, ranges });
                    i = j + 1;
                }
            }
            ch => {
                tokens.push(Token::Char(ch));
                i += 1;
            }
        }
    }

    let tchars: Vec<char> = text.chars().collect();
    let m = tokens.len();
    let mut dp = vec![false; m + 1];
    dp[0] = true;
    for (k, tok) in tokens.iter().enumerate() {
        if matches!(tok, Token::Star) {
            dp[k + 1] = dp[k];
        } else {
            break;
        }
    }

    let mut next = vec![false; m + 1];
    for &ch in &tchars {
        next.fill(false);
        for (k, tok) in tokens.iter().enumerate() {
            next[k + 1] = match tok {
                Token::Star => next[k] || dp[k + 1],
                Token::Any => dp[k],
                Token::Char(expected) => dp[k] && ch == *expected,
                Token::Class { negated, ranges } => {
                    let hit = ranges.iter().any(|&(lo, hi)| ch >= lo && ch <= hi);
                    dp[k] && (hit != *negated)
                }
            };
        }
        std::mem::swap(&mut dp, &mut next);
    }
    dp[m]
}

/// Segment-aware POSIX path match mirroring Python's `PurePosixPath.full_match`.
///
/// `**` matches zero or more whole path segments; other segments match via [`fnmatch_case`].
#[must_use]
pub fn posix_full_match(path: &str, pattern: &str) -> bool {
    let p_segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let pat_segs: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let m = pat_segs.len();
    let mut dp = vec![false; m + 1];
    dp[0] = true;
    for (k, &seg) in pat_segs.iter().enumerate() {
        if seg == "**" {
            dp[k + 1] = dp[k];
        } else {
            break;
        }
    }
    let mut next = vec![false; m + 1];
    for &seg in &p_segs {
        next.fill(false);
        for (k, &pseg) in pat_segs.iter().enumerate() {
            next[k + 1] = if pseg == "**" {
                next[k] || dp[k + 1]
            } else {
                dp[k] && fnmatch_case(seg, pseg)
            };
        }
        std::mem::swap(&mut dp, &mut next);
    }
    dp[m]
}

/// Translate a source POSIX path through chained shallowest-prefix moves.
pub fn translate_path(
    posix: &str,
    renames: &BTreeMap<String, String>,
) -> Result<String, ValidationError> {
    let mut current = posix.to_owned();
    let limit = renames.len() + 1;
    for _ in 0..limit {
        let mut best: Option<(usize, &str, &str)> = None;
        for (old, new) in renames {
            let matches_prefix = current == *old
                || (current.starts_with(old.as_str())
                    && current.as_bytes().get(old.len()) == Some(&b'/'));
            if matches_prefix {
                let depth = old.bytes().filter(|&b| b == b'/').count();
                if best.is_none_or(|(best_depth, _, _)| depth > best_depth) {
                    best = Some((depth, old.as_str(), new.as_str()));
                }
            }
        }
        let Some((_, old, new)) = best else {
            return Ok(current);
        };
        current = if current == old {
            new.to_owned()
        } else {
            format!("{new}{}", &current[old.len()..])
        };
    }
    Err(ValidationError::new(format!(
        "path translation did not converge for {posix:?} after {limit} passes"
    )))
}

/// Map a current POSIX path back through every executed `(old, new)` prefix move.
pub fn reverse_renamed_path(
    posix: &str,
    renamed: &[(String, String)],
) -> Result<String, ValidationError> {
    let mut ordered: Vec<(&str, &str)> = renamed
        .iter()
        .map(|(old, new)| (old.as_str(), new.as_str()))
        .collect();
    ordered.sort_by_key(|a| std::cmp::Reverse(a.1.len()));

    let mut current = posix.to_owned();
    let limit = ordered.len() + 1;
    for _ in 0..limit {
        let mut matched = false;
        for &(old, new) in &ordered {
            if current == new {
                current = old.to_owned();
                matched = true;
                break;
            }
            if current.starts_with(new) && current.as_bytes().get(new.len()) == Some(&b'/') {
                current = format!("{old}{}", &current[new.len()..]);
                matched = true;
                break;
            }
        }
        if !matched {
            return Ok(current);
        }
    }
    Err(ValidationError::new(format!(
        "reverse path translation did not converge for {current:?}"
    )))
}

/// Match a declared `[[replace]]` scope against current and reverse-source paths.
#[cfg(feature = "config")]
pub fn rule_scope_hits(
    rule: &ReplaceRule,
    posix: &str,
    renamed: &[(String, String)],
) -> Result<bool, ValidationError> {
    if rule_matches_path(rule, posix) {
        return Ok(true);
    }
    let reversed = reverse_renamed_path(posix, renamed)?;
    Ok(rule_matches_path(rule, &reversed))
}

/// Translated declared outputs covered by the verifier exemption cap or explicit `verify_exempt`.
#[cfg(feature = "config")]
pub fn exempt_regenerated_paths(
    rules: &Rules,
    renamed: &BTreeMap<String, String>,
) -> Result<Vec<(String, String)>, ValidationError> {
    let mut outputs = Vec::new();
    for rule in &rules.regenerate {
        let mut translated = translate_path(&rule.file, renamed)?;
        if rule.raw_dir.is_some() {
            translated.push('/');
        }
        if rule.verify_exempt {
            outputs.push((
                translated,
                format!(
                    "declared regeneration exempted by the target \u{2014} {} \
                     (rebuilt and scanned by the real press's post-command check; \
                     the hermetic sandbox never runs commands)",
                    rule.reason
                ),
            ));
        } else if REGENERATE_EXEMPTIBLE.contains(&posix_basename(&translated)) {
            outputs.push((
                translated,
                "declared regeneration \u{2014} rebuilt and scanned by the real \
                 press's post-command check; the hermetic sandbox never \
                 runs commands, so verify cannot certify it"
                    .to_owned(),
            ));
        }
    }
    Ok(outputs)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use super::{
        REGENERATE_EXEMPTIBLE, ROOT_CONTROL, fnmatch_case, is_python_printable, is_root_press,
        posix_basename, posix_dirname, posix_full_match, posix_join, posix_normpath,
        reverse_renamed_path, symlink_target_posix, translate_path,
    };

    #[test]
    fn posix_helpers_and_root_press_match_python() {
        assert!(ROOT_CONTROL.contains(&"press/press-source.toml"));
        assert!(REGENERATE_EXEMPTIBLE.contains(&"Cargo.lock"));
        assert!(is_root_press(Path::new("press/notes.md"), 0));
        assert!(!is_root_press(Path::new("press/notes.md"), 1));
        assert!(!is_root_press(Path::new("docs/press/notes.md"), 0));

        assert_eq!(posix_normpath(""), ".");
        assert_eq!(posix_normpath("a/./b/../c"), "a/c");
        assert_eq!(posix_normpath("../a/b"), "../a/b");
        assert_eq!(posix_normpath("/a/../b"), "/b");
        assert_eq!(posix_normpath("//a/b"), "//a/b");
        assert_eq!(posix_normpath("///a/b"), "/a/b");
        assert_eq!(posix_join("", "a"), "a");
        assert_eq!(posix_join("a/", "b"), "a/b");
        assert_eq!(posix_join("a", "/b"), "/b");
        assert_eq!(posix_dirname("a/b/c"), "a/b");
        assert_eq!(posix_dirname("/a"), "/");
        assert_eq!(posix_dirname("a"), "");
        assert_eq!(posix_basename("a/b/c"), "c");
        assert_eq!(posix_basename("c"), "c");
        assert_eq!(
            symlink_target_posix("docs/sub/link", "../guide.md"),
            "docs/guide.md"
        );
        assert_eq!(symlink_target_posix("link", "target.md"), "target.md");

        assert!(is_python_printable(' '));
        assert!(is_python_printable('é'));
        assert!(!is_python_printable('\t'));
        assert!(!is_python_printable('\n'));
        assert!(!is_python_printable('\u{00A0}'));
        assert!(!is_python_printable('\u{2028}'));
    }

    #[test]
    fn fnmatch_case_and_full_match_cover_globs_classes_and_starstar() {
        assert!(fnmatch_case("tests/core/test_log.py", "tests/**"));
        assert!(!fnmatch_case("Tests/core/test_log.py", "tests/**"));
        assert!(fnmatch_case("a1.rs", "a[0-9].rs"));
        assert!(!fnmatch_case("ax.rs", "a[0-9].rs"));
        assert!(fnmatch_case("ax.rs", "a[!0-9].rs"));
        assert!(fnmatch_case("a].rs", "a[]x].rs"));
        assert!(fnmatch_case("a[b", "a[b"));
        assert!(fnmatch_case("abc", "a?c"));
        assert!(!fnmatch_case("ac", "a?c"));

        assert!(posix_full_match("crates/core", "crates/*"));
        assert!(!posix_full_match("crates/a/b", "crates/*"));
        assert!(posix_full_match("crates/a/b", "crates/**"));
        assert!(posix_full_match("crates", "crates/**"));
        assert!(posix_full_match("a/b/c.rs", "**/c.rs"));
        assert!(posix_full_match("c.rs", "**/c.rs"));
    }

    #[test]
    fn translate_and_reverse_path_handle_chains_and_cycles() {
        let mut renames = BTreeMap::new();
        renames.insert("src/old".to_owned(), "src/mid".to_owned());
        renames.insert("src/mid".to_owned(), "src/new".to_owned());
        assert_eq!(
            translate_path("src/old/file.rs", &renames).expect("translate"),
            "src/new/file.rs"
        );
        assert_eq!(
            translate_path("src/old", &renames).expect("translate exact"),
            "src/new"
        );
        assert_eq!(
            translate_path("other/file.rs", &renames).expect("untouched"),
            "other/file.rs"
        );

        let pairs = vec![
            ("src/old".to_owned(), "src/mid".to_owned()),
            ("src/mid".to_owned(), "src/new".to_owned()),
        ];
        assert_eq!(
            reverse_renamed_path("src/new/file.rs", &pairs).expect("reverse"),
            "src/old/file.rs"
        );
        assert_eq!(
            reverse_renamed_path("src/new", &pairs).expect("reverse exact"),
            "src/old"
        );

        let mut cycle = BTreeMap::new();
        cycle.insert("a".to_owned(), "b".to_owned());
        cycle.insert("b".to_owned(), "a".to_owned());
        assert!(
            translate_path("a/x", &cycle).is_err(),
            "cycle must fail convergence"
        );
        let rev_cycle = vec![
            ("a".to_owned(), "b".to_owned()),
            ("b".to_owned(), "a".to_owned()),
        ];
        assert!(
            reverse_renamed_path("b/x", &rev_cycle).is_err(),
            "reverse cycle must fail convergence"
        );
    }
}
