//! Read the identity-bearing keys of a target's root `package.json`.
//!
//! Ported from `template_press.rebrand.node_manifest`. The manifest is untrusted input, so
//! every key is optional and strictly type-checked; anything absent or malformed returns `None`.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::Value;

use super::safety::{read_regular_nofollow, resolve_path_non_strict};

const AUTHOR_MAX_CHARS: usize = 1024;
const MAX_JSON_NESTING: usize = 256;

const DEPENDENCY_SECTIONS: &[&str] = &[
    "dependencies",
    "devDependencies",
    "peerDependencies",
    "optionalDependencies",
];

static ORIGIN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:https?://github\.com/|git@github\.com:)([^/]+)/([^/]+?)(?:\.git)?/?$")
        .expect("valid static origin regex")
});

/// Identity-bearing fields extracted from a target's root `package.json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeManifest {
    /// Package `"name"` (may be scoped, e.g. `"@org/pkg"`).
    pub name: Option<String>,
    /// Parsed author name.
    pub author: Option<String>,
    /// Parsed author email.
    pub email: Option<String>,
    /// All exposed binary command names (string-form falls back to unscoped `name`).
    pub bins: Vec<String>,
    /// GitHub owner parsed from `"repository"`.
    pub owner: Option<String>,
    /// GitHub repo name parsed from `"repository"`.
    pub repo_name: Option<String>,
    /// Object-form `"bin"` keys only (empty for string-form `"bin"`).
    pub named_bins: Vec<String>,
    /// Deduplicated keys across all four npm dependency tables in declaration order.
    pub dependency_names: Vec<String>,
}

/// Strip `@scope/` prefix (`"@scope/pkg"` -> `"pkg"`); unscoped names are returned unchanged.
#[must_use]
pub fn unscoped(name: &str) -> &str {
    if name.starts_with('@')
        && let Some((_, rest)) = name.split_once('/')
    {
        return rest;
    }
    name
}

fn opt_trimmed_str(val: Option<&Value>) -> Option<String> {
    let trimmed = val?.as_str()?.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn parse_author_string(raw: &str) -> (Option<String>, Option<String>) {
    let end = raw.find(['<', '(']).unwrap_or(raw.len());
    let name_part = &raw[..end];
    let mut rest = raw[end..].trim();
    let mut email_part: Option<&str> = None;

    if let Some(after_lt) = rest.strip_prefix('<') {
        let Some(close) = after_lt.find('>') else {
            return (None, None);
        };
        let inside = &after_lt[..close];
        if inside.contains('<') {
            return (None, None);
        }
        email_part = Some(inside);
        rest = after_lt[close + 1..].trim_start();
    }
    if let Some(after_lp) = rest.strip_prefix('(') {
        let Some(close) = after_lp.find(')') else {
            return (None, None);
        };
        rest = after_lp[close + 1..].trim();
    }
    if !rest.is_empty() {
        return (None, None);
    }
    let name = {
        let t = name_part.trim();
        (!t.is_empty()).then(|| t.to_owned())
    };
    let email = email_part.and_then(|e| {
        let t = e.trim();
        (!t.is_empty()).then(|| t.to_owned())
    });
    (name, email)
}

fn parse_author(raw: Option<&Value>) -> (Option<String>, Option<String>) {
    let Some(val) = raw else {
        return (None, None);
    };
    if let Some(obj) = val.as_object() {
        return (
            opt_trimmed_str(obj.get("name")),
            opt_trimmed_str(obj.get("email")),
        );
    }
    if let Some(s) = val.as_str()
        && s.chars().count() <= AUTHOR_MAX_CHARS
    {
        return parse_author_string(s);
    }
    (None, None)
}

fn parse_bins(raw: Option<&Value>, name: Option<&str>) -> Vec<String> {
    let Some(val) = raw else {
        return Vec::new();
    };
    if val.is_string() {
        return name
            .map(|n| vec![unscoped(n).to_owned()])
            .unwrap_or_default();
    }
    if let Some(obj) = val.as_object() {
        return obj.keys().filter(|k| !k.is_empty()).cloned().collect();
    }
    Vec::new()
}

fn parse_dependency_names(obj: &serde_json::Map<String, Value>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for section in DEPENDENCY_SECTIONS {
        if let Some(table) = obj.get(*section).and_then(Value::as_object) {
            for key in table.keys() {
                if seen.insert(key.clone()) {
                    out.push(key.clone());
                }
            }
        }
    }
    out
}

fn parse_repository(raw: Option<&Value>) -> (Option<String>, Option<String>) {
    let Some(val) = raw else {
        return (None, None);
    };
    let url_val = val.as_object().map_or(Some(val), |obj| obj.get("url"));
    let Some(text) = opt_trimmed_str(url_val) else {
        return (None, None);
    };
    let cleaned = text.strip_prefix("git+").unwrap_or(&text);
    let Some(caps) = ORIGIN_RE.captures(cleaned) else {
        return (None, None);
    };
    (Some(caps[1].to_owned()), Some(caps[2].to_owned()))
}

fn within_nesting_limit(text: &str) -> bool {
    let mut depth: usize = 0;
    for byte in text.bytes() {
        match byte {
            b'{' | b'[' => {
                depth += 1;
                if depth > MAX_JSON_NESTING {
                    return false;
                }
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    true
}

/// Read the root `package.json` identity keys, or `None` when absent, symlinked, or malformed.
#[must_use]
pub fn read_node_manifest(target: &Path) -> Option<NodeManifest> {
    let root = resolve_path_non_strict(target).ok()?;
    let bytes = read_regular_nofollow(&root.join("package.json")).ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    let without_bom = text.strip_prefix('\u{feff}').unwrap_or(text);
    if !within_nesting_limit(without_bom) {
        return None;
    }
    let data: Value = serde_json::from_str(without_bom).ok()?;
    let obj = data.as_object()?;

    let name = opt_trimmed_str(obj.get("name"));
    let (author, email) = parse_author(obj.get("author"));
    let (owner, repo_name) = parse_repository(obj.get("repository"));
    let raw_bin = obj.get("bin");
    let named_bins = if raw_bin.is_some_and(Value::is_object) {
        parse_bins(raw_bin, None)
    } else {
        Vec::new()
    };

    Some(NodeManifest {
        bins: parse_bins(raw_bin, name.as_deref()),
        name,
        author,
        email,
        owner,
        repo_name,
        named_bins,
        dependency_names: parse_dependency_names(obj),
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use tempfile::TempDir;

    use super::{read_node_manifest, unscoped};
    use crate::rebrand::safety::{create_symlink_auto, resolve_target_path};

    fn canonical_tempdir() -> (TempDir, PathBuf) {
        let td = TempDir::new().expect("create tempdir");
        let path = resolve_target_path(Path::new("."), td.path());
        (td, path)
    }

    #[test]
    fn unscoped_and_valid_manifest_parsing() {
        assert_eq!(unscoped("@acme/widget-api"), "widget-api");
        assert_eq!(unscoped("plain-pkg"), "plain-pkg");

        let (_td, dir) = canonical_tempdir();
        fs::write(
            dir.join("package.json"),
            r#"{
                "name": "@acme/widget-api",
                "author": "Ann Lee <ann@example.test> (https://example.test)",
                "bin": {"acme-cli": "cli.js", "other": "o.js"},
                "repository": "git+https://github.com/example-org/acme-widget.git",
                "dependencies": {"zod": "3"},
                "devDependencies": {"vitest": "2", "zod": "3"},
                "peerDependencies": {"react": "19"},
                "optionalDependencies": {"fsevents": "2"}
            }"#,
        )
        .expect("write package.json");
        let m = read_node_manifest(&dir).expect("manifest");
        assert_eq!(m.name.as_deref(), Some("@acme/widget-api"));
        assert_eq!(m.author.as_deref(), Some("Ann Lee"));
        assert_eq!(m.email.as_deref(), Some("ann@example.test"));
        assert_eq!(m.owner.as_deref(), Some("example-org"));
        assert_eq!(m.repo_name.as_deref(), Some("acme-widget"));
        assert_eq!(m.bins, vec!["acme-cli", "other"]);
        assert_eq!(m.named_bins, vec!["acme-cli", "other"]);
        assert_eq!(
            m.dependency_names,
            vec!["zod", "vitest", "react", "fsevents"]
        );

        // Object author, string bin, object repo, BOM.
        fs::write(
            dir.join("package.json"),
            b"\xef\xbb\xbf{\"name\":\"@acme/w\",\"author\":{\"name\":\"Bob\",\"email\":\"b@e.test\"},\"bin\":\"cli.js\",\"repository\":{\"type\":\"git\",\"url\":\"git@github.com:org/repo.git\"}}",
        )
        .expect("write bom");
        let m2 = read_node_manifest(&dir).expect("manifest bom");
        assert_eq!(m2.author.as_deref(), Some("Bob"));
        assert_eq!(m2.email.as_deref(), Some("b@e.test"));
        assert_eq!(m2.bins, vec!["w"]);
        assert!(m2.named_bins.is_empty());
        assert_eq!(m2.owner.as_deref(), Some("org"));
        assert_eq!(m2.repo_name.as_deref(), Some("repo"));
    }

    #[test]
    fn malformed_author_json_and_symlink_manifest_return_none() {
        let (_td, dir) = canonical_tempdir();
        assert_eq!(read_node_manifest(&dir), None);

        // Malformed author strings become (None, None) without rejecting the manifest.
        for bad_author in [
            "\"Ann <unclosed\"",
            "\"Ann <a<b@c>\"",
            "\"Ann (unclosed\"",
            "\"Ann (url) trailing\"",
            "123",
        ] {
            fs::write(
                dir.join("package.json"),
                format!(
                    "{{\"name\":\"pkg\",\"author\":{bad_author},\"repository\":\"not-github\"}}"
                ),
            )
            .expect("write");
            let m = read_node_manifest(&dir).expect("manifest");
            assert_eq!((m.author, m.email), (None, None));
            assert_eq!((m.owner, m.repo_name), (None, None));
        }

        // Malformed JSON / non-object / deeply nested return None.
        let deep = "[".repeat(500);
        for raw in ["{not json", "[]", "\u{feff}{bad", &deep] {
            fs::write(dir.join("package.json"), raw).expect("write");
            assert_eq!(read_node_manifest(&dir), None);
        }

        {
            let real = dir.join("real.json");
            fs::write(&real, "{\"name\":\"pkg\"}").expect("write real");
            let sub = dir.join("sub");
            fs::create_dir_all(&sub).expect("mkdir sub");
            create_symlink_auto(&real, &sub.join("package.json"), false).expect("symlink");
            assert_eq!(read_node_manifest(&sub), None);
        }
    }
}
