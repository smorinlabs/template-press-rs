//! Occurrence-level paranoid scanner for `press verify` (Task 7, E8).
//!
//! Ported from `template_press.rebrand.verifier`. Returns one [`Finding`] per surviving
//! occurrence of a changed source identity value or rendered `[[replace]]` FROM literal,
//! without following symlinks, and attaches best-effort E8 `.gitignore` near-miss hints
//! for untracked entries.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::Serialize;
use tempfile::TempDir;

use super::clean::py_repr;
use super::identity::{CARGO_EXACT_PREFIX, Identity, ValidationError, cargo_ident};
use super::inventory::{
    IndexKind, SurfaceSnapshot, WorktreeKind, capture_surface_snapshot,
    core_excludes_from_snapshot, run_git, select_rename_entries, select_verifier_entries,
};
use super::keep_names::{
    component_kept_spans, find_outside_kept, kept_spans, matches_outside_kept,
};
use super::matcher::{MatchMode, identity_pattern_key};
use super::pathing::{
    ROOT_CONTROL, exempt_regenerated_paths, is_root_press, reverse_renamed_path, rule_scope_hits,
    symlink_target_posix,
};
use super::rules::{ReplaceRule, Rules, render_replace_pattern, rule_matches_path};
use super::safety::{
    assert_ancestors_real, git_hardening_args, is_regular_lstat, read_regular_nofollow,
    readlink_nofollow, scrubbed_git_env,
};
use super::substitutions::SubstitutionError;

/// One occurrence of a changed source-identity value in the scanned target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    /// Target-relative POSIX path.
    pub path: String,
    /// Identity field name (`"app_name"`, `"replace_rule"`, `"io"`, ...).
    pub field: String,
    /// Source identity value or literal that survived.
    pub value: String,
    /// Surface where the occurrence was found (`"content"`, `"filename"`, `"dirname"`,
    /// `"symlink"`, `"binary"`, or `"unscannable"`).
    #[serde(rename = "where")]
    pub where_kind: String,
    /// 1-based line number for `"content"` findings (`None` otherwise).
    pub line: Option<usize>,
    /// 0-based character offset (`"content"`) or byte offset (`"binary"`), `None` otherwise.
    pub col: Option<usize>,
    /// Surrounding line, component, or symlink text (empty for binary/unscannable).
    pub context: String,
    /// Optional E8 diagnostic hint for untracked directory-only `.gitignore` near-misses.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Parameters controlling [`scan`].
#[derive(Debug, Clone)]
pub struct ScanOptions<'a> {
    /// Ordered identity field names to scan.
    pub fields: &'a [String],
    /// Subset of fields scanned in boundary-free substring mode.
    pub substring_fields: &'a BTreeSet<String>,
    /// Selected press rules.
    pub rules: &'a Rules,
    /// Executed `(old_prefix, new_prefix)` renames from `ApplyReport.renamed`.
    pub renamed: &'a [(String, String)],
    /// Optional pre-press surface snapshot used to derive scoped path-rule ancestor triggers.
    pub source_snapshot: Option<&'a SurfaceSnapshot>,
}

#[derive(Debug, Clone)]
struct RuleScanSpec {
    rule: ReplaceRule,
    from_value: String,
    trigger_prefixes: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScanKind {
    File,
    Symlink,
    Gitlink,
    Unscannable,
}

fn root_control_set() -> BTreeSet<String> {
    ROOT_CONTROL.iter().map(|s| (*s).to_owned()).collect()
}

#[cfg(unix)]
fn copy_one_gitignore(target_dir: &Path, mirror_dir: &Path) {
    let src = target_dir.join(".gitignore");
    if !is_regular_lstat(&src) {
        return;
    }
    if let Ok(data) = read_regular_nofollow(&src) {
        let _ = fs::write(mirror_dir.join(".gitignore"), data);
    }
}

#[cfg(unix)]
fn copy_ignore_chain(target: &Path, rel: &Path, mirror: &Path) {
    let _ = fs::create_dir_all(mirror);
    copy_one_gitignore(target, mirror);
    let mut cur_target = target.to_path_buf();
    let mut cur_mirror = mirror.to_path_buf();
    if let Some(parent) = rel.parent() {
        for part in parent.components() {
            cur_target.push(part);
            cur_mirror.push(part);
            let _ = fs::create_dir_all(&cur_mirror);
            copy_one_gitignore(&cur_target, &cur_mirror);
        }
    }
}

fn literal_query_bytes(posix: &[u8], as_dir: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(posix.len() + 4);
    out.extend_from_slice(b"./");
    out.extend_from_slice(posix);
    if as_dir {
        out.push(b'/');
    }
    out.push(0);
    out
}

#[cfg(unix)]
fn check_ignore_probe(
    target: &Path,
    query: &[u8],
    core_excludes: Option<&Path>,
) -> Option<std::process::Output> {
    run_git(
        target,
        &["check-ignore", "--no-index", "-v", "-z", "--stdin"],
        Some(query),
        true,
        core_excludes,
        false,
    )
    .ok()
}

#[cfg(unix)]
fn dir_form_probe(
    target: &Path,
    rel: &Path,
    posix_bytes: &[u8],
    core_excludes: Option<&Path>,
) -> Option<Vec<u8>> {
    let query = literal_query_bytes(posix_bytes, true);
    let direct = check_ignore_probe(target, &query, core_excludes)?;
    match direct.status.code() {
        Some(0) => return Some(direct.stdout),
        Some(1) => return None,
        _ => {}
    }
    let tmp = TempDir::new().ok()?;
    let mirror = tmp.path();
    copy_ignore_chain(target, rel, mirror);
    let excludes = core_excludes
        .map(|p| p.as_os_str().to_os_string())
        .unwrap_or_else(|| std::ffi::OsString::from("/dev/null"));
    let mut excl_arg = std::ffi::OsString::from("core.excludesFile=");
    excl_arg.push(excludes);
    let mut child = Command::new("git")
        .arg("-C")
        .arg(target)
        .arg(format!("--work-tree={}", mirror.display()))
        .args(git_hardening_args())
        .arg("-c")
        .arg(excl_arg)
        .args(["check-ignore", "--no-index", "-v", "-z", "--stdin"])
        .env_clear()
        .envs(scrubbed_git_env(None, None))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .ok()?;
    if let Some(mut handle) = child.stdin.take() {
        use std::io::Write as _;
        let _ = handle.write_all(&query);
    }
    let mirrored = child.wait_with_output().ok()?;
    mirrored.status.success().then_some(mirrored.stdout)
}

#[cfg(unix)]
fn render_note_source(source: &str, target: &Path) -> String {
    let path = Path::new(source);
    if !path.is_absolute() {
        return source.to_owned();
    }
    let Ok(resolved) = fs::canonicalize(path) else {
        return "<core.excludesFile>".to_owned();
    };
    if let Ok(resolved_target) = fs::canonicalize(target)
        && let Ok(rel) = resolved.strip_prefix(&resolved_target)
    {
        return rel.to_string_lossy().replace('\\', "/");
    }
    if let Ok(common) = run_git(
        target,
        &["rev-parse", "--git-common-dir"],
        None,
        false,
        None,
        false,
    ) && common.status.success()
    {
        let raw = String::from_utf8_lossy(&common.stdout);
        let raw_trimmed = raw.trim();
        let mut common_dir = PathBuf::from(raw_trimmed);
        if !common_dir.is_absolute() {
            common_dir = target.join(common_dir);
        }
        if let Ok(resolved_common) = fs::canonicalize(&common_dir)
            && let Ok(rel_common) = resolved.strip_prefix(&resolved_common)
        {
            return format!(".git/{}", rel_common.to_string_lossy().replace('\\', "/"));
        }
    }
    "<core.excludesFile>".to_owned()
}

#[cfg(unix)]
fn format_ignore_near_miss(stdout: &[u8], target: &Path) -> Option<String> {
    let parts: Vec<&[u8]> = stdout.split(|&b| b == 0).collect();
    if parts.len() < 4 {
        return None;
    }
    let source = String::from_utf8_lossy(parts[0]).into_owned();
    let lineno = String::from_utf8_lossy(parts[1]).into_owned();
    let pattern = String::from_utf8_lossy(parts[2]).into_owned();
    if source.is_empty() || lineno.is_empty() || pattern.is_empty() {
        return None;
    }
    let source = render_note_source(&source, target);
    if pattern.ends_with('/') {
        Some(format!(
            "this untracked entry is not ignored \u{2014} {source}:{lineno} pattern {} matches \
             directories only. git add -A would commit it. Ignore it without the trailing slash, \
             remove it, or list its name under verify_ignore.",
            py_repr(&pattern)
        ))
    } else {
        Some(format!(
            "this untracked entry is not ignored \u{2014} {source}:{lineno} pattern {} matches \
             this path only as a directory. git add -A would commit it. remove the entry, or list \
             its name under verify_ignore.",
            py_repr(&pattern)
        ))
    }
}

/// E8: diagnose a directory-only `.gitignore` pattern near-miss for one UNTRACKED entry.
#[cfg(unix)]
#[must_use]
pub fn ignore_near_miss(target: &Path, rel: &Path, core_excludes: Option<&Path>) -> Option<String> {
    let posix_bytes = rel.as_os_str().as_bytes();
    let leaf_query = literal_query_bytes(posix_bytes, false);
    let as_leaf = check_ignore_probe(target, &leaf_query, core_excludes)?;
    if as_leaf.status.code() != Some(1) {
        return None;
    }
    let dir_stdout = dir_form_probe(target, rel, posix_bytes, core_excludes)?;
    format_ignore_near_miss(&dir_stdout, target)
}

/// Attach cached E8 `ignore_near_miss` notes to findings whose paths are untracked.
#[cfg(unix)]
#[must_use]
pub fn attach_ignore_hints(
    target: &Path,
    findings: Vec<Finding>,
    untracked: &BTreeSet<String>,
    core_excludes: Option<&Path>,
) -> Vec<Finding> {
    if untracked.is_empty() {
        return findings;
    }
    let mut cache: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut out = Vec::with_capacity(findings.len());
    for mut finding in findings {
        if untracked.contains(&finding.path) {
            let note = cache
                .entry(finding.path.clone())
                .or_insert_with(|| {
                    ignore_near_miss(target, Path::new(&finding.path), core_excludes)
                })
                .clone();
            if note.is_some() {
                finding.note = note;
            }
        }
        out.push(finding);
    }
    out
}

fn rule_scan_specs(
    source: &Identity,
    dest: &Identity,
    rules: &Rules,
    source_snapshot: &SurfaceSnapshot,
) -> Result<Vec<RuleScanSpec>, ValidationError> {
    let rc = root_control_set();
    let rename_entries = select_rename_entries(
        source_snapshot,
        &rules.exclude_files,
        &rules.exclude_dirs,
        &rc,
    );
    let mut seen: BTreeSet<(String, String, BTreeSet<String>, bool, bool)> = BTreeSet::new();
    let mut specs = Vec::new();
    for rule in &rules.replace {
        let from_value = render_replace_pattern(&rule.pattern, source)?;
        let to_value = render_replace_pattern(&rule.pattern, dest)?;
        if from_value == to_value {
            continue;
        }
        let mut trigger_prefixes = BTreeSet::new();
        if rule.paths {
            for entry in &rename_entries {
                let posix = entry.rel_posix();
                if !rule_matches_path(rule, &posix) {
                    continue;
                }
                let parts: Vec<&str> = posix.split('/').collect();
                for (idx, component) in parts.iter().enumerate() {
                    if is_root_press(&entry.rel, idx) {
                        continue;
                    }
                    if component.replace(&from_value, &to_value) == *component {
                        continue;
                    }
                    trigger_prefixes.insert(parts[..=idx].join("/"));
                    break;
                }
            }
        }
        let key = (
            from_value.clone(),
            to_value,
            rule.files.iter().cloned().collect::<BTreeSet<String>>(),
            rule.paths,
            rule.content,
        );
        if seen.insert(key) {
            specs.push(RuleScanSpec {
                rule: rule.clone(),
                from_value,
                trigger_prefixes: trigger_prefixes.into_iter().collect(),
            });
        }
    }
    Ok(specs)
}

fn changed_fields(
    source: &Identity,
    dest: &Identity,
    fields: &[String],
    substring_fields: &BTreeSet<String>,
) -> Vec<(String, String)> {
    let src: BTreeMap<&str, String> = source.as_ordered_fields().into_iter().collect();
    let dst: BTreeMap<&str, String> = dest.as_ordered_fields().into_iter().collect();
    let mut changed = Vec::new();
    for f in fields {
        if let (Some(sv), Some(dv)) = (src.get(f.as_str()), dst.get(f.as_str()))
            && sv != dv
        {
            changed.push((f.clone(), sv.clone()));
        }
    }
    let mut hunted: BTreeSet<String> = changed
        .iter()
        .filter(|(f, _)| !substring_fields.contains(f))
        .map(|(_, v)| identity_pattern_key(v))
        .collect();
    for (role, name) in &source.cargo_names {
        let dest_name = dest
            .cargo_names
            .get(role)
            .map_or(name.as_str(), String::as_str);
        if dest_name == name {
            continue;
        }
        let field = format!("{CARGO_EXACT_PREFIX}{role}");
        let pat = identity_pattern_key(name);
        if hunted.insert(pat) {
            changed.push((field, name.clone()));
        }
    }
    changed
}

fn cargo_literals(source: &Identity, dest: &Identity) -> Vec<(String, String, Vec<String>)> {
    let mut out = Vec::new();
    for (role, name) in &source.cargo_names {
        let dest_name = dest
            .cargo_names
            .get(role)
            .map_or(name.as_str(), String::as_str);
        if dest_name == name {
            continue;
        }
        let spellings: BTreeSet<String> = [name.clone(), cargo_ident(name), name.replace('_', "-")]
            .into_iter()
            .collect();
        out.push((
            format!("{CARGO_EXACT_PREFIX}{role}"),
            name.clone(),
            spellings.into_iter().collect(),
        ));
    }
    out.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
    out
}

fn literal_spans(text: &str, needle: &str, kept: &[(usize, usize)]) -> Vec<(usize, usize)> {
    if needle.is_empty() {
        return Vec::new();
    }
    if !kept.is_empty() {
        return matches_outside_kept(text, kept, |t, pos| {
            t[pos..]
                .find(needle)
                .map(|rel| (pos + rel, pos + rel + needle.len()))
        });
    }
    let mut spans = Vec::new();
    let mut pos = 0usize;
    while let Some(rel) = text[pos..].find(needle) {
        let start = pos + rel;
        let end = start + needle.len();
        spans.push((start, end));
        pos = end;
    }
    spans
}

fn rule_path_matches<'a>(
    posix: &str,
    specs: &'a [RuleScanSpec],
    renamed: &[(String, String)],
    paths: bool,
) -> Result<Vec<&'a RuleScanSpec>, ValidationError> {
    let mut out = Vec::new();
    for spec in specs {
        let active = if paths {
            spec.rule.paths
        } else {
            spec.rule.content
        };
        if active && rule_scope_hits(&spec.rule, posix, renamed)? {
            out.push(spec);
        }
    }
    Ok(out)
}

fn rule_symlink_matches<'a>(
    target_posix: &str,
    specs: &'a [RuleScanSpec],
    renamed: &[(String, String)],
) -> Result<Vec<&'a RuleScanSpec>, ValidationError> {
    let source_target = reverse_renamed_path(target_posix, renamed)?;
    let mut out = Vec::new();
    for spec in specs {
        if !spec.rule.paths {
            continue;
        }
        let direct = rule_scope_hits(&spec.rule, target_posix, renamed)?;
        let triggered = spec.trigger_prefixes.iter().any(|prefix| {
            source_target == *prefix
                || (source_target.starts_with(prefix)
                    && source_target.as_bytes().get(prefix.len()) == Some(&b'/'))
        });
        if direct || triggered {
            out.push(spec);
        }
    }
    Ok(out)
}

fn scan_path_components(
    posix: &str,
    changed: &[(String, String)],
    substring_fields: &BTreeSet<String>,
    specs: &[RuleScanSpec],
    renamed: &[(String, String)],
    keep_names: &[String],
) -> Result<Vec<Finding>, ValidationError> {
    let mut findings = Vec::new();
    let parts: Vec<&str> = posix.split('/').filter(|p| !p.is_empty()).collect();
    let last_index = parts.len().saturating_sub(1);
    let path_rules = rule_path_matches(posix, specs, renamed, true)?;
    let leaf_len = parts.last().map_or(0, |s| s.len());
    let name_start = posix.len().saturating_sub(leaf_len);
    let posix_kept = kept_spans(posix, keep_names);

    for (field, value) in changed {
        if field != "npm_name" || !value.contains('/') {
            continue;
        }
        let mode = if substring_fields.contains(field) {
            MatchMode::Substring
        } else {
            MatchMode::Boundary
        };
        for (_start, end) in find_outside_kept(posix, field, value, mode, &posix_kept) {
            let where_kind = if end > name_start {
                "filename"
            } else {
                "dirname"
            };
            findings.push(Finding {
                path: posix.to_owned(),
                field: field.clone(),
                value: value.clone(),
                where_kind: where_kind.to_owned(),
                line: None,
                col: None,
                context: posix.to_owned(),
                note: None,
            });
        }
    }

    for (i, comp) in parts.iter().enumerate() {
        if is_root_press(Path::new(posix), i) {
            continue;
        }
        let where_kind = if i == last_index {
            "filename"
        } else {
            "dirname"
        };
        let kept = component_kept_spans(&parts, i, keep_names);
        for (field, value) in changed {
            let mode = if substring_fields.contains(field) {
                MatchMode::Substring
            } else {
                MatchMode::Boundary
            };
            for _ in find_outside_kept(comp, field, value, mode, &kept) {
                findings.push(Finding {
                    path: posix.to_owned(),
                    field: field.clone(),
                    value: value.clone(),
                    where_kind: where_kind.to_owned(),
                    line: None,
                    col: None,
                    context: (*comp).to_owned(),
                    note: None,
                });
            }
        }
        for spec in &path_rules {
            for _ in literal_spans(comp, &spec.from_value, &kept) {
                findings.push(Finding {
                    path: posix.to_owned(),
                    field: "replace_rule".to_owned(),
                    value: spec.from_value.clone(),
                    where_kind: where_kind.to_owned(),
                    line: None,
                    col: None,
                    context: (*comp).to_owned(),
                    note: None,
                });
            }
        }
    }
    Ok(findings)
}

#[cfg(unix)]
#[expect(
    clippy::too_many_arguments,
    reason = "internal per-symlink scan helper threading precomputed scan tables"
)]
fn scan_symlink(
    target: &Path,
    rel: &Path,
    posix: &str,
    changed: &[(String, String)],
    substring_fields: &BTreeSet<String>,
    specs: &[RuleScanSpec],
    renamed: &[(String, String)],
    keep_names: &[String],
) -> Result<Vec<Finding>, ValidationError> {
    let Ok(link) = readlink_nofollow(&target.join(rel)) else {
        return Ok(vec![unscannable_finding(posix)]);
    };
    let mut findings = Vec::new();
    let kept = kept_spans(&link, keep_names);
    for (field, value) in changed {
        let mode = if substring_fields.contains(field) {
            MatchMode::Substring
        } else {
            MatchMode::Boundary
        };
        for _ in find_outside_kept(&link, field, value, mode, &kept) {
            findings.push(Finding {
                path: posix.to_owned(),
                field: field.clone(),
                value: value.clone(),
                where_kind: "symlink".to_owned(),
                line: None,
                col: None,
                context: link.clone(),
                note: None,
            });
        }
    }
    let link_target_posix = symlink_target_posix(posix, &link);
    for spec in rule_symlink_matches(&link_target_posix, specs, renamed)? {
        for _ in literal_spans(&link, &spec.from_value, &kept) {
            findings.push(Finding {
                path: posix.to_owned(),
                field: "replace_rule".to_owned(),
                value: spec.from_value.clone(),
                where_kind: "symlink".to_owned(),
                line: None,
                col: None,
                context: link.clone(),
                note: None,
            });
        }
    }
    Ok(findings)
}

fn splitlines_py(text: &str) -> Vec<&str> {
    // Mirrors Python str.splitlines() for \n, \r\n, \r (and no trailing empty line after final \n).
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            out.push(&text[start..i]);
            i += 1;
            start = i;
        } else if bytes[i] == b'\r' {
            out.push(&text[start..i]);
            i += 1;
            if i < bytes.len() && bytes[i] == b'\n' {
                i += 1;
            }
            start = i;
        } else {
            i += 1;
        }
    }
    if start < bytes.len() {
        out.push(&text[start..]);
    }
    out
}

fn scan_content(
    text: &str,
    posix: &str,
    changed: &[(String, String)],
    substring_fields: &BTreeSet<String>,
    specs: &[RuleScanSpec],
    renamed: &[(String, String)],
    keep_names: &[String],
) -> Result<Vec<Finding>, ValidationError> {
    let mut findings = Vec::new();
    let content_rules = rule_path_matches(posix, specs, renamed, false)?;
    for (idx, line) in splitlines_py(text).into_iter().enumerate() {
        let lineno = idx + 1;
        let kept = kept_spans(line, keep_names);
        for (field, value) in changed {
            let mode = if substring_fields.contains(field) {
                MatchMode::Substring
            } else {
                MatchMode::Boundary
            };
            for (start, _end) in find_outside_kept(line, field, value, mode, &kept) {
                let col = line[..start].chars().count();
                findings.push(Finding {
                    path: posix.to_owned(),
                    field: field.clone(),
                    value: value.clone(),
                    where_kind: "content".to_owned(),
                    line: Some(lineno),
                    col: Some(col),
                    context: line.to_owned(),
                    note: None,
                });
            }
        }
        for spec in &content_rules {
            for (start, _end) in literal_spans(line, &spec.from_value, &kept) {
                let col = line[..start].chars().count();
                findings.push(Finding {
                    path: posix.to_owned(),
                    field: "replace_rule".to_owned(),
                    value: spec.from_value.clone(),
                    where_kind: "content".to_owned(),
                    line: Some(lineno),
                    col: Some(col),
                    context: line.to_owned(),
                    note: None,
                });
            }
        }
    }
    Ok(findings)
}

fn bytes_to_latin1(data: &[u8]) -> String {
    data.iter().map(|&b| char::from(b)).collect()
}

fn scan_binary(
    data: &[u8],
    posix: &str,
    changed: &[(String, String)],
    substring_fields: &BTreeSet<String>,
    keep_names: &[String],
    cargo_lit_rows: &[(String, String, Vec<String>)],
) -> Vec<Finding> {
    let latin1 = bytes_to_latin1(data);
    let latin1_kept_names: Vec<String> = keep_names
        .iter()
        .map(|name| bytes_to_latin1(name.as_bytes()))
        .collect();
    let kept = kept_spans(&latin1, &latin1_kept_names);

    let mut findings = Vec::new();
    for (field, value) in changed {
        if value.is_empty() {
            continue;
        }
        let mode = if substring_fields.contains(field) {
            MatchMode::Substring
        } else {
            MatchMode::Boundary
        };
        let mut offsets: BTreeSet<usize> = find_outside_kept(&latin1, field, value, mode, &kept)
            .into_iter()
            .map(|(start, _)| latin1[..start].chars().count())
            .collect();
        let needle_latin1 = bytes_to_latin1(value.as_bytes());
        for (start, _) in literal_spans(&latin1, &needle_latin1, &kept) {
            offsets.insert(latin1[..start].chars().count());
        }
        for idx in offsets {
            findings.push(Finding {
                path: posix.to_owned(),
                field: field.clone(),
                value: value.clone(),
                where_kind: "binary".to_owned(),
                line: None,
                col: Some(idx),
                context: String::new(),
                note: None,
            });
        }
    }

    let mut reported: BTreeMap<String, BTreeSet<Option<usize>>> = BTreeMap::new();
    for f in &findings {
        reported.entry(f.field.clone()).or_default().insert(f.col);
    }
    for (field, name, spellings) in cargo_lit_rows {
        let mut offsets = BTreeSet::new();
        for spelling in spellings {
            let needle = bytes_to_latin1(spelling.as_bytes());
            for (start, _) in literal_spans(&latin1, &needle, &kept) {
                offsets.insert(latin1[..start].chars().count());
            }
        }
        let already = reported.entry(field.clone()).or_default();
        let fresh: Vec<usize> = offsets
            .into_iter()
            .filter(|&idx| already.insert(Some(idx)))
            .collect();
        for idx in fresh {
            findings.push(Finding {
                path: posix.to_owned(),
                field: field.clone(),
                value: name.clone(),
                where_kind: "binary".to_owned(),
                line: None,
                col: Some(idx),
                context: String::new(),
                note: None,
            });
        }
    }
    findings
}

fn unscannable_finding(posix: &str) -> Finding {
    Finding {
        path: posix.to_owned(),
        field: "io".to_owned(),
        value: "unreadable".to_owned(),
        where_kind: "unscannable".to_owned(),
        line: None,
        col: None,
        context: String::new(),
        note: None,
    }
}

#[cfg(unix)]
#[expect(
    clippy::too_many_arguments,
    reason = "internal per-file scan helper threading precomputed scan tables"
)]
fn scan_file(
    target: &Path,
    rel: &Path,
    posix: &str,
    changed: &[(String, String)],
    substring_fields: &BTreeSet<String>,
    specs: &[RuleScanSpec],
    renamed: &[(String, String)],
    keep_names: &[String],
    cargo_lit_rows: &[(String, String, Vec<String>)],
) -> Result<Vec<Finding>, ValidationError> {
    let path = target.join(rel);
    if assert_ancestors_real(&path, target).is_err() || !is_regular_lstat(&path) {
        return Ok(vec![unscannable_finding(posix)]);
    }
    let Ok(data) = read_regular_nofollow(&path) else {
        return Ok(vec![unscannable_finding(posix)]);
    };
    match String::from_utf8(data) {
        Ok(text) => scan_content(
            &text,
            posix,
            changed,
            substring_fields,
            specs,
            renamed,
            keep_names,
        ),
        Err(err) => {
            let bytes = err.into_bytes();
            Ok(scan_binary(
                &bytes,
                posix,
                changed,
                substring_fields,
                keep_names,
                cargo_lit_rows,
            ))
        }
    }
}

/// Occurrence-level scan of `target` for surviving SOURCE identity values and rule literals.
#[cfg(unix)]
pub fn scan(
    target: &Path,
    source: &Identity,
    dest: &Identity,
    opts: &ScanOptions<'_>,
) -> Result<Vec<Finding>, SubstitutionError> {
    let changed = changed_fields(source, dest, opts.fields, opts.substring_fields);
    let cargo_lit_rows = cargo_literals(source, dest);
    let renamed_map: BTreeMap<String, String> = opts.renamed.iter().cloned().collect();
    let exempt_paths: BTreeSet<String> = exempt_regenerated_paths(opts.rules, &renamed_map)?
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    let snapshot = capture_surface_snapshot(target)?;
    let rule_specs = rule_scan_specs(
        source,
        dest,
        opts.rules,
        opts.source_snapshot.unwrap_or(&snapshot),
    )?;
    let rc = root_control_set();
    let selected =
        select_verifier_entries(&snapshot, &opts.rules.verify_ignore, &rc, &exempt_paths);
    let untracked: BTreeSet<String> = selected
        .iter()
        .filter(|e| !e.tracked)
        .map(super::inventory::SurfaceEntry::rel_posix)
        .collect();
    let core_excludes = core_excludes_from_snapshot(&snapshot);

    let mut findings = Vec::new();
    for entry in &selected {
        let kind = if entry.worktree_kind == WorktreeKind::Symlink {
            ScanKind::Symlink
        } else if entry.worktree_kind == WorktreeKind::File {
            ScanKind::File
        } else if entry.index_kind == Some(IndexKind::Gitlink)
            && matches!(
                entry.worktree_kind,
                WorktreeKind::Directory | WorktreeKind::Missing
            )
        {
            ScanKind::Gitlink
        } else {
            ScanKind::Unscannable
        };
        let posix = entry.rel_posix();
        findings.extend(scan_path_components(
            &posix,
            &changed,
            opts.substring_fields,
            &rule_specs,
            opts.renamed,
            &opts.rules.keep_names,
        )?);
        match kind {
            ScanKind::Gitlink => {}
            ScanKind::Symlink => {
                findings.extend(scan_symlink(
                    target,
                    &entry.rel,
                    &posix,
                    &changed,
                    opts.substring_fields,
                    &rule_specs,
                    opts.renamed,
                    &opts.rules.keep_names,
                )?);
            }
            ScanKind::Unscannable => findings.push(unscannable_finding(&posix)),
            ScanKind::File => {
                findings.extend(scan_file(
                    target,
                    &entry.rel,
                    &posix,
                    &changed,
                    opts.substring_fields,
                    &rule_specs,
                    opts.renamed,
                    &opts.rules.keep_names,
                    &cargo_lit_rows,
                )?);
            }
        }
    }
    Ok(attach_ignore_hints(
        target,
        findings,
        &untracked,
        core_excludes,
    ))
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use tempfile::TempDir;

    use super::{ScanOptions, ignore_near_miss, scan};
    use crate::rebrand::identity::Identity;
    use crate::rebrand::rules::{ReplaceRule, Rules};
    use crate::rebrand::safety::{git_hardening_args, scrubbed_git_env};

    fn canonical_tempdir() -> (TempDir, PathBuf) {
        let td = TempDir::new().expect("tempdir");
        let p = fs::canonicalize(td.path()).expect("canon");
        (td, p)
    }

    fn git(repo: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(repo)
            .env_clear()
            .envs(scrubbed_git_env(None, None))
            .args(git_hardening_args())
            .args(args)
            .output()
            .expect("spawn git");
        assert!(out.status.success());
    }

    fn init_repo(dir: &Path) {
        fs::create_dir_all(dir).expect("mkdir");
        git(dir, &["init", "-q", "-b", "main"]);
        git(dir, &["config", "user.name", "Test"]);
        git(dir, &["config", "user.email", "test@example.com"]);
    }

    fn src_id() -> Identity {
        Identity {
            package_name: "demo_widget".to_owned(),
            repo_name: "demo-widget".to_owned(),
            app_name: "dw".to_owned(),
            author: "Demo Author".to_owned(),
            email: "demo@example.com".to_owned(),
            owner: "demolabs".to_owned(),
            display_name: None,
            npm_name: Some("@demolabs/demo-widget".to_owned()),
            cli_name: None,
            cargo_names: BTreeMap::from([("core".to_owned(), "demo-core".to_owned())]),
        }
    }

    fn dst_id() -> Identity {
        Identity {
            package_name: "acme_tool".to_owned(),
            repo_name: "acme-tool".to_owned(),
            app_name: "at".to_owned(),
            author: "Acme Author".to_owned(),
            email: "acme@example.com".to_owned(),
            owner: "acmelabs".to_owned(),
            display_name: None,
            npm_name: Some("@acmelabs/acme-tool".to_owned()),
            cli_name: None,
            cargo_names: BTreeMap::from([("core".to_owned(), "acme-core".to_owned())]),
        }
    }

    #[cfg(unix)]
    #[test]
    fn verifier_scans_content_paths_symlinks_binaries_rules_and_e8_near_miss_hints() {
        let (_td, base) = canonical_tempdir();
        let repo = base.join("verify_repo");
        init_repo(&repo);
        fs::create_dir_all(repo.join("src/@demolabs/demo-widget")).expect("mk");
        fs::write(
            repo.join("src/@demolabs/demo-widget/notes.txt"),
            "héllo dw and dw\r\nLIT_dw\nkeep_dw\n",
        )
        .expect("write txt");
        fs::write(
            repo.join("artifact.bin"),
            b"\xff\xfe_ZN9demo_core4main\x00demo-widget",
        )
        .expect("write bin");
        symlink("src/demo_widget/LIT_dw", repo.join("dangling_link")).expect("sym");
        fs::write(repo.join(".gitignore"), "cache_dir/\n").expect("gitignore");
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "init"]);

        // Untracked symlink whose bare name matches directory-only `cache_dir/` -> E8 near-miss hint via mirror!
        symlink("src/demo_widget/target", repo.join("cache_dir")).expect("untracked sym");
        let hint = ignore_near_miss(&repo, Path::new("cache_dir"), None);
        assert!(
            hint.as_deref()
                .is_some_and(|h| h.contains("matches directories only"))
        );

        let mut rules = Rules::default();
        rules.keep_names.push("keep_dw".to_owned());
        rules.replace.push(ReplaceRule {
            pattern: "LIT_{app_name}".to_owned(),
            reason: "r".to_owned(),
            files: Vec::new(),
            paths: true,
            content: true,
        });
        let fields = vec![
            "app_name".to_owned(),
            "package_name".to_owned(),
            "repo_name".to_owned(),
            "owner".to_owned(),
            "npm_name".to_owned(),
        ];
        let sub = BTreeSet::new();
        let opts = ScanOptions {
            fields: &fields,
            substring_fields: &sub,
            rules: &rules,
            renamed: &[],
            source_snapshot: None,
        };
        let findings = scan(&repo, &src_id(), &dst_id(), &opts).expect("scan");
        assert!(
            findings
                .iter()
                .any(|f| f.where_kind == "content" && f.line == Some(1) && f.col == Some(6))
        );
        assert!(
            findings
                .iter()
                .any(|f| f.field == "replace_rule" && f.where_kind == "content")
        );
        assert!(
            findings
                .iter()
                .any(|f| f.field == "npm_name" && f.where_kind == "dirname")
        );
        assert!(
            findings
                .iter()
                .any(|f| f.where_kind == "symlink" && f.field == "replace_rule")
        );
        assert!(
            findings
                .iter()
                .any(|f| f.where_kind == "binary" && f.field == "cargo_exact_core")
        );
        assert!(
            findings
                .iter()
                .any(|f| f.path == "cache_dir" && f.note.is_some())
        );
        // `keep_dw` on line 3 must not trigger an `app_name` finding.
        assert!(
            !findings
                .iter()
                .any(|f| f.line == Some(3) && f.field == "app_name")
        );
    }

    #[cfg(unix)]
    #[test]
    fn verifier_covers_note_sources_gitlinks_unscannable_substring_and_renamed_rules() {
        let (_td, base) = canonical_tempdir();
        let sub = base.join("sub");
        init_repo(&sub);
        fs::write(sub.join("s.txt"), "s\n").expect("s");
        git(&sub, &["add", "-A"]);
        git(&sub, &["commit", "-q", "-m", "sub"]);
        let sub_sha = String::from_utf8(
            Command::new("git")
                .args(["-C", &sub.to_string_lossy(), "rev-parse", "HEAD"])
                .output()
                .expect("sha")
                .stdout,
        )
        .expect("utf8")
        .trim()
        .to_owned();

        let repo = base.join("edge_verify");
        init_repo(&repo);
        fs::create_dir_all(repo.join("new_dir")).expect("mk new");
        fs::create_dir_all(repo.join("press/sub")).expect("mk press");
        fs::write(repo.join("new_dir/LIT_dw.txt"), "prefix_dw_suffix\rkeep_dw").expect("txt");
        fs::write(repo.join("press/sub/ok.txt"), "clean").expect("press");
        fs::write(repo.join("missing_tracked.txt"), "gone").expect("gone");
        fs::write(repo.join("bin_sub.dat"), b"\xffprefix_dw_suffix\x00").expect("bin");
        symlink("old_dir/LIT_dw", repo.join("link_old")).expect("sym");
        git(&repo, &["add", "-A"]);
        git(
            &repo,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{sub_sha},vendor/submod"),
            ],
        );
        git(&repo, &["commit", "-q", "-m", "init"]);
        // Delete tracked file -> WorktreeKind::Missing => ScanKind::Unscannable!
        fs::remove_file(repo.join("missing_tracked.txt")).expect("rm");

        // Build source snapshot with `old_dir/LIT_dw.txt` so trigger_prefixes gets populated.
        let src_repo = base.join("src_verify");
        init_repo(&src_repo);
        fs::create_dir_all(src_repo.join("old_dir")).expect("mk");
        fs::write(src_repo.join("old_dir/LIT_dw.txt"), "LIT_dw\n").expect("w");
        git(&src_repo, &["add", "-A"]);
        git(&src_repo, &["commit", "-q", "-m", "init"]);
        let src_snap =
            crate::rebrand::inventory::capture_surface_snapshot(&src_repo).expect("snap");

        let mut rules = Rules::default();
        rules.keep_names.push("keep_dw".to_owned());
        rules.replace.push(ReplaceRule {
            pattern: "LIT_{app_name}".to_owned(),
            reason: "r".to_owned(),
            files: vec!["old_dir/**".to_owned()],
            paths: true,
            content: true,
        });
        // No-op rule (from == to) exercises the skip branch in rule_scan_specs.
        rules.replace.push(ReplaceRule {
            pattern: "STATIC_LIT".to_owned(),
            reason: "r".to_owned(),
            files: Vec::new(),
            paths: true,
            content: true,
        });

        let fields = vec!["app_name".to_owned(), "npm_name".to_owned()];
        let sub_fields = BTreeSet::from(["app_name".to_owned(), "npm_name".to_owned()]);
        let renamed = vec![("old_dir".to_owned(), "new_dir".to_owned())];
        let opts = ScanOptions {
            fields: &fields,
            substring_fields: &sub_fields,
            rules: &rules,
            renamed: &renamed,
            source_snapshot: Some(&src_snap),
        };
        let findings = scan(&repo, &src_id(), &dst_id(), &opts).expect("scan");
        assert!(
            findings
                .iter()
                .any(|f| f.path == "missing_tracked.txt" && f.where_kind == "unscannable")
        );
        assert!(findings.iter().any(|f| f.path == "new_dir/LIT_dw.txt"
            && f.field == "replace_rule"
            && f.where_kind == "filename"));
        assert!(findings.iter().any(|f| f.path == "link_old"
            && f.field == "replace_rule"
            && f.where_kind == "symlink"));
        assert!(
            findings
                .iter()
                .any(|f| f.path == "bin_sub.dat" && f.where_kind == "binary")
        );

        // Direct checks of render_note_source and format_ignore_near_miss edge cases.
        let in_repo = repo.join(".gitignore");
        fs::write(&in_repo, "foo/\n").expect("gi");
        assert_eq!(
            super::render_note_source(&in_repo.to_string_lossy(), &repo),
            ".gitignore"
        );
        let git_exclude = repo.join(".git/info/exclude");
        assert_eq!(
            super::render_note_source(&git_exclude.to_string_lossy(), &repo),
            ".git/info/exclude"
        );
        assert_eq!(
            super::render_note_source("/nonexistent/path/ignore", &repo),
            "<core.excludesFile>"
        );
        let outside = base.join("global_ignore");
        fs::write(&outside, "x\n").expect("out");
        assert_eq!(
            super::render_note_source(&outside.to_string_lossy(), &repo),
            "<core.excludesFile>"
        );
        assert!(super::format_ignore_near_miss(b"short", &repo).is_none());
        assert!(super::format_ignore_near_miss(b"\x001\0pat\0x", &repo).is_none());
        let non_slash =
            super::format_ignore_near_miss(b".gitignore\x001\0foo\0x", &repo).expect("non slash");
        assert!(non_slash.contains("only as a directory"));

        // literal_spans empty needle + kept spans + scan_file/scan_symlink failure paths.
        assert!(super::literal_spans("abc", "", &[]).is_empty());
        assert!(super::literal_spans("keep_dw", "dw", &[(0, 7)]).is_empty());
        let bad_sf = super::scan_file(
            &repo,
            Path::new("new_dir"),
            "new_dir",
            &[],
            &BTreeSet::new(),
            &[],
            &[],
            &[],
            &[],
        )
        .expect("scan_file dir");
        assert_eq!(bad_sf[0].where_kind, "unscannable");
        let bad_sl = super::scan_symlink(
            &repo,
            Path::new("does_not_exist"),
            "does_not_exist",
            &[],
            &BTreeSet::new(),
            &[],
            &[],
            &[],
        )
        .expect("scan_symlink missing");
        assert_eq!(bad_sl[0].where_kind, "unscannable");
    }
}
