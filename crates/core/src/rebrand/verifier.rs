//! Occurrence-level paranoid scanner for `press verify` (Task 7, E8).
//!
//! Ported from `template_press.rebrand.verifier`. Returns one [`Finding`] per surviving
//! occurrence of a changed source identity value or rendered `[[replace]]` FROM literal,
//! without following symlinks, and attaches best-effort E8 `.gitignore` near-miss hints
//! for untracked entries.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::Serialize;
use tempfile::TempDir;

use super::clean::py_repr;
use super::identity::{CARGO_EXACT_PREFIX, Identity, ValidationError, cargo_ident, display_forms};
use super::inventory::{
    IndexKind, SurfaceEntry, SurfaceSnapshot, WorktreeKind, capture_surface_snapshot,
    core_excludes_from_snapshot, run_git, select_rename_entries, select_verifier_entries,
    worktree_kind,
};
use super::keep_names::{find_outside_kept_compiled, kept_spans, matches_outside_kept};
use super::matcher::{MatchMode, build_matcher_regex, identity_pattern_key};
use super::pathing::{
    ROOT_CONTROL, exempt_regenerated_paths, is_root_press, reverse_renamed_path, rule_scope_hits,
    symlink_target_posix, translate_path,
};
use super::rules::{ReplaceRule, Rules, render_replace_pattern, rule_matches_path};
use super::safety::{
    DEVNULL, DirFdCache, git_hardening_args, is_regular_lstat, path_to_git_bytes,
    read_regular_nofollow, scrubbed_git_env,
};
use super::substitutions::{SubstitutionError, rewrite_scope};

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
struct CompiledScanField {
    field: String,
    value: String,
    mode: MatchMode,
    regex: Option<regex::Regex>,
}

fn compile_changed_fields(
    changed: Vec<(String, String)>,
    substring_fields: &BTreeSet<String>,
) -> Vec<CompiledScanField> {
    changed
        .into_iter()
        .map(|(field, value)| {
            let mode = if substring_fields.contains(&field) {
                MatchMode::Substring
            } else {
                MatchMode::Boundary
            };
            let regex = build_matcher_regex(&value, mode);
            CompiledScanField {
                field,
                value,
                mode,
                regex,
            }
        })
        .collect()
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

fn copy_one_gitignore(target_dir: &Path, mirror_dir: &Path) {
    let src = target_dir.join(".gitignore");
    if !is_regular_lstat(&src) {
        return;
    }
    if let Ok(data) = read_regular_nofollow(&src) {
        let _ = fs::write(mirror_dir.join(".gitignore"), data);
    }
}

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
        .unwrap_or_else(|| std::ffi::OsString::from(DEVNULL));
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
#[must_use]
pub fn ignore_near_miss(target: &Path, rel: &Path, core_excludes: Option<&Path>) -> Option<String> {
    let posix_bytes = path_to_git_bytes(rel);
    let leaf_query = literal_query_bytes(&posix_bytes, false);
    let as_leaf = check_ignore_probe(target, &leaf_query, core_excludes)?;
    if as_leaf.status.code() != Some(1) {
        return None;
    }
    let dir_stdout = dir_form_probe(target, rel, &posix_bytes, core_excludes)?;
    format_ignore_near_miss(&dir_stdout, target)
}

/// Attach cached E8 `ignore_near_miss` notes to findings whose paths are untracked.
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

pub(crate) fn changed_fields(
    source: &Identity,
    dest: &Identity,
    fields: &[String],
    substring_fields: &BTreeSet<String>,
) -> Vec<(String, String)> {
    let mut changed = Vec::new();
    for f in fields {
        if let (Some(sv), Some(dv)) = (source.field_value(f), dest.field_value(f))
            && sv != dv
        {
            changed.push((f.clone(), sv));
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

/// Text that [`scan`] and [`scan_pressed`] never report: names of other projects, and new names that
/// happen to contain an old one.
#[derive(Clone, Default)]
struct Accepted<'a> {
    keep_names: &'a [String],
    new_names: BTreeSet<String>,
    /// What each `[[replace]]` rule writes. Accepted only where that rule applies.
    replaced: Vec<(&'a ReplaceRule, String)>,
}

impl Accepted<'_> {
    /// Also accept what the rules that pass `applies` write.
    fn with_rules(
        &self,
        mut applies: impl FnMut(&ReplaceRule) -> Result<bool, ValidationError>,
    ) -> Result<Self, ValidationError> {
        let mut accepted = self.clone();
        for (rule, text) in &self.replaced {
            if applies(rule)? {
                accepted.new_names.insert(text.clone());
            }
        }
        Ok(accepted)
    }

    fn spans(&self, text: &str) -> Vec<(usize, usize)> {
        let mut spans = kept_spans(text, self.keep_names);
        self.add_new_names(text, &mut spans);
        spans
    }

    fn component_spans(&self, parts: &[&str], index: usize) -> Vec<(usize, usize)> {
        let offset: usize = parts[..index].iter().map(|p| p.len() + 1).sum();
        let end = offset + parts[index].len();
        // A scoped name such as `@orbit/tools` spans two components, so search the whole path.
        self.spans(&parts.join("/"))
            .into_iter()
            .filter(|&(low, high)| low < end && high > offset)
            .map(|(low, high)| (low.max(offset) - offset, high.min(end) - offset))
            .collect()
    }

    fn add_new_names(&self, text: &str, spans: &mut Vec<(usize, usize)>) {
        for name in &self.new_names {
            spans.extend(literal_spans(text, name, &[]));
        }
    }
}

/// Every spelling of the names in `dest` that a press writes on purpose.
fn new_names(dest: &Identity) -> BTreeSet<String> {
    let mut names: BTreeSet<String> = dest
        .as_ordered_fields()
        .into_iter()
        .map(|(_, value)| value)
        .collect();
    names.insert(dest.package_name.replace('_', "-"));
    if let Some(display) = &dest.display_name {
        let forms = display_forms(display);
        names.extend([forms.spaced, forms.pascal, forms.camel]);
    }
    for name in dest.cargo_names.values() {
        names.extend([name.clone(), cargo_ident(name)]);
    }
    names.remove("");
    names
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
    changed: &[CompiledScanField],
    specs: &[RuleScanSpec],
    renamed: &[(String, String)],
    accepted: &Accepted<'_>,
) -> Result<Vec<Finding>, ValidationError> {
    let path_rules = rule_path_matches(posix, specs, renamed, true)?;
    let any_field_hits = changed
        .iter()
        .any(|cf| cf.regex.as_ref().is_some_and(|re| re.is_match(posix)));
    let any_rule_hits = path_rules
        .iter()
        .any(|spec| !spec.from_value.is_empty() && posix.contains(&spec.from_value));
    if !any_field_hits && !any_rule_hits {
        return Ok(Vec::new());
    }

    let accepted =
        accepted.with_rules(|rule| Ok(rule.paths && rule_scope_hits(rule, posix, renamed)?))?;
    let mut findings = Vec::new();
    let parts: Vec<&str> = posix.split('/').filter(|p| !p.is_empty()).collect();
    let last_index = parts.len().saturating_sub(1);
    let leaf_len = parts.last().map_or(0, |s| s.len());
    let name_start = posix.len().saturating_sub(leaf_len);
    let posix_kept = accepted.spans(posix);

    for cf in changed {
        if cf.field != "npm_name" || !cf.value.contains('/') {
            continue;
        }
        let Some(ref re) = cf.regex else {
            continue;
        };
        for (_start, end) in find_outside_kept_compiled(posix, cf.mode, re, &posix_kept) {
            let where_kind = if end > name_start {
                "filename"
            } else {
                "dirname"
            };
            findings.push(Finding {
                path: posix.to_owned(),
                field: cf.field.clone(),
                value: cf.value.clone(),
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
        let kept = accepted.component_spans(&parts, i);
        for cf in changed {
            let Some(ref re) = cf.regex else {
                continue;
            };
            for _ in find_outside_kept_compiled(comp, cf.mode, re, &kept) {
                findings.push(Finding {
                    path: posix.to_owned(),
                    field: cf.field.clone(),
                    value: cf.value.clone(),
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

fn scan_symlink(
    cache: &DirFdCache,
    rel: &Path,
    posix: &str,
    changed: &[CompiledScanField],
    specs: &[RuleScanSpec],
    renamed: &[(String, String)],
    accepted: &Accepted<'_>,
) -> Result<Vec<Finding>, ValidationError> {
    let Ok(link) = cache.readlink_nofollow(rel) else {
        return Ok(vec![unscannable_finding(posix)]);
    };
    let mut findings = Vec::new();
    let link_target_posix = symlink_target_posix(posix, &link);
    let link_rules = rule_symlink_matches(&link_target_posix, specs, renamed)?;
    let kept = accepted
        .with_rules(|rule| {
            Ok(rewrite_scope(posix, "symlink", &link).is_some()
                && link_rules.iter().any(|spec| spec.rule == *rule))
        })?
        .spans(&link);
    for cf in changed {
        let Some(ref re) = cf.regex else {
            continue;
        };
        for _ in find_outside_kept_compiled(&link, cf.mode, re, &kept) {
            findings.push(Finding {
                path: posix.to_owned(),
                field: cf.field.clone(),
                value: cf.value.clone(),
                where_kind: "symlink".to_owned(),
                line: None,
                col: None,
                context: link.clone(),
                note: None,
            });
        }
    }
    for spec in link_rules {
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
    changed: &[CompiledScanField],
    specs: &[RuleScanSpec],
    renamed: &[(String, String)],
    accepted: &Accepted<'_>,
) -> Result<Vec<Finding>, ValidationError> {
    let content_rules = rule_path_matches(posix, specs, renamed, false)?;
    // Whole-file fast path: regexes never match across newlines, so if neither any
    // compiled field regex nor any rule literal appears anywhere in `text`, every line
    // is guaranteed clean without line-splitting or kept-span computation.
    let active_fields: Vec<&CompiledScanField> = changed
        .iter()
        .filter(|cf| cf.regex.as_ref().is_some_and(|re| re.is_match(text)))
        .collect();
    let active_rules: Vec<&RuleScanSpec> = content_rules
        .into_iter()
        .filter(|spec| !spec.from_value.is_empty() && text.contains(&spec.from_value))
        .collect();
    if active_fields.is_empty() && active_rules.is_empty() {
        return Ok(Vec::new());
    }

    let mut findings = Vec::new();
    for (idx, line) in splitlines_py(text).into_iter().enumerate() {
        let line_has_field = active_fields
            .iter()
            .any(|cf| cf.regex.as_ref().is_some_and(|re| re.is_match(line)));
        let line_has_rule = active_rules
            .iter()
            .any(|spec| line.contains(&spec.from_value));
        if !line_has_field && !line_has_rule {
            continue;
        }
        let lineno = idx + 1;
        let kept = accepted.spans(line);
        if line_has_field {
            for cf in &active_fields {
                let Some(ref re) = cf.regex else {
                    continue;
                };
                for (start, _end) in find_outside_kept_compiled(line, cf.mode, re, &kept) {
                    let col = line[..start].chars().count();
                    findings.push(Finding {
                        path: posix.to_owned(),
                        field: cf.field.clone(),
                        value: cf.value.clone(),
                        where_kind: "content".to_owned(),
                        line: Some(lineno),
                        col: Some(col),
                        context: line.to_owned(),
                        note: None,
                    });
                }
            }
        }
        if line_has_rule {
            for spec in &active_rules {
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
    }
    Ok(findings)
}

/// The text of a file in UTF-8, or in UTF-16 with a byte order mark.
#[must_use]
pub fn decode_text(data: Vec<u8>) -> Option<String> {
    String::from_utf8(data).map_or_else(|err| decode_utf16(err.as_bytes()), Some)
}

/// The text of a UTF-16 file that starts with a byte order mark.
fn decode_utf16(data: &[u8]) -> Option<String> {
    let (mark, body) = data.split_first_chunk::<2>()?;
    let read: fn([u8; 2]) -> u16 = match mark {
        [0xff, 0xfe] => u16::from_le_bytes,
        [0xfe, 0xff] => u16::from_be_bytes,
        _ => return None,
    };
    let (units, rest) = body.as_chunks::<2>();
    let text = String::from_utf16(&units.iter().map(|&unit| read(unit)).collect::<Vec<_>>());
    text.ok().filter(|_| rest.is_empty())
}

fn bytes_to_latin1(data: &[u8]) -> String {
    data.iter().map(|&b| char::from(b)).collect()
}

fn scan_binary(
    data: &[u8],
    posix: &str,
    changed: &[CompiledScanField],
    accepted: &Accepted<'_>,
    cargo_lit_rows: &[(String, String, Vec<String>)],
) -> Vec<Finding> {
    let latin1 = bytes_to_latin1(data);
    let latin1_kept_names: Vec<String> = accepted
        .keep_names
        .iter()
        .map(|name| bytes_to_latin1(name.as_bytes()))
        .collect();
    let latin1_accepted = Accepted {
        keep_names: &latin1_kept_names,
        new_names: accepted
            .new_names
            .iter()
            .map(|name| bytes_to_latin1(name.as_bytes()))
            .collect(),
        ..Accepted::default()
    };
    let kept = latin1_accepted.spans(&latin1);

    let mut findings = Vec::new();
    for cf in changed {
        if cf.value.is_empty() {
            continue;
        }
        let mut offsets: BTreeSet<usize> = match cf.regex {
            Some(ref re) => find_outside_kept_compiled(&latin1, cf.mode, re, &kept)
                .into_iter()
                .map(|(start, _)| latin1[..start].chars().count())
                .collect(),
            None => BTreeSet::new(),
        };
        let needle_latin1 = bytes_to_latin1(cf.value.as_bytes());
        for (start, _) in literal_spans(&latin1, &needle_latin1, &kept) {
            offsets.insert(latin1[..start].chars().count());
        }
        for idx in offsets {
            findings.push(Finding {
                path: posix.to_owned(),
                field: cf.field.clone(),
                value: cf.value.clone(),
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

#[expect(
    clippy::too_many_arguments,
    reason = "internal per-file scan helper threading precomputed scan tables"
)]
fn scan_file(
    cache: &DirFdCache,
    rel: &Path,
    posix: &str,
    changed: &[CompiledScanField],
    specs: &[RuleScanSpec],
    renamed: &[(String, String)],
    accepted: &Accepted<'_>,
    cargo_lit_rows: &[(String, String, Vec<String>)],
) -> Result<Vec<Finding>, ValidationError> {
    let Ok(data) = cache.read_regular_nofollow(rel) else {
        return Ok(vec![unscannable_finding(posix)]);
    };
    let scan_text = |text: &str| {
        let accepted = accepted
            .with_rules(|rule| Ok(rule.content && rule_scope_hits(rule, posix, renamed)?))?;
        scan_content(text, posix, changed, specs, renamed, &accepted)
    };
    match String::from_utf8(data) {
        Ok(text) => scan_text(&text),
        Err(err) => {
            let bytes = err.into_bytes();
            let mut findings = scan_binary(&bytes, posix, changed, accepted, cargo_lit_rows);
            if let Some(text) = decode_utf16(&bytes) {
                findings.extend(scan_text(&text)?);
            }
            Ok(findings)
        }
    }
}

/// Return the subset of `(field, value)` needles that do not appear anywhere in `target`'s
/// scanned surface (paths, symlink targets, or UTF-8 and UTF-16 regular file contents).
///
/// Uses a root-pinned `DirFdCache` and exits immediately as soon as every needle has been
/// observed, avoiding reading the full repository when all required fields are present.
pub fn find_absent_values(
    target: &Path,
    rules: &Rules,
    needles: &[(&str, &str)],
    substring_fields: &BTreeSet<String>,
) -> Result<Vec<String>, SubstitutionError> {
    find_absent_values_with_snapshot(target, rules, needles, substring_fields, None)
}

/// Snapshot-reusing variant of [`find_absent_values`].
pub fn find_absent_values_with_snapshot(
    target: &Path,
    rules: &Rules,
    needles: &[(&str, &str)],
    substring_fields: &BTreeSet<String>,
    snapshot: Option<&SurfaceSnapshot>,
) -> Result<Vec<String>, SubstitutionError> {
    if needles.is_empty() {
        return Ok(Vec::new());
    }
    let compiled: Vec<(&str, &str, MatchMode, Option<regex::Regex>)> = needles
        .iter()
        .map(|&(field, value)| {
            let mode = if substring_fields.contains(field) {
                MatchMode::Substring
            } else {
                MatchMode::Boundary
            };
            (field, value, mode, build_matcher_regex(value, mode))
        })
        .collect();
    let mut found = vec![false; compiled.len()];
    let mut remaining = compiled.len();

    let mut scan_text = |text: &str| -> bool {
        for (idx, (_, _, mode, re)) in compiled.iter().enumerate() {
            if found[idx] {
                continue;
            }
            if let Some(regex) = re
                && !super::matcher::find_occurrences_compiled(text, *mode, regex).is_empty()
            {
                found[idx] = true;
                remaining -= 1;
            }
        }
        remaining == 0
    };

    let entries = match snapshot {
        Some(snap) => super::engine::scan_paths_from_snapshot(snap, rules, &[])?,
        None => super::engine::scan_paths(target, rules, &[])?,
    };
    let cache = DirFdCache::open(target)?;
    for entry in &entries {
        let posix = entry.rel_posix();
        if scan_text(&posix) {
            return Ok(Vec::new());
        }
        let done = match entry.kind {
            super::engine::PathEntryKind::Symlink => cache
                .readlink_nofollow(&entry.rel)
                .ok()
                .is_some_and(|link| scan_text(&link)),
            super::engine::PathEntryKind::File => cache
                .read_regular_nofollow(&entry.rel)
                .ok()
                .and_then(decode_text)
                .is_some_and(|text| scan_text(&text)),
            super::engine::PathEntryKind::Gitlink | super::engine::PathEntryKind::Unscannable => {
                false
            }
        };
        if done {
            return Ok(Vec::new());
        }
    }

    Ok(compiled
        .into_iter()
        .enumerate()
        .filter_map(|(idx, (field, _, _, _))| (!found[idx]).then(|| field.to_owned()))
        .collect())
}

/// Occurrence-level scan of `target` for surviving SOURCE identity values and rule literals.
pub fn scan(
    target: &Path,
    source: &Identity,
    dest: &Identity,
    opts: &ScanOptions<'_>,
) -> Result<Vec<Finding>, SubstitutionError> {
    scan_accepting(target, source, dest, opts, false)
}

/// [`scan`] for a project pressed to names that a person chose.
///
/// A chosen name can contain an old one, such as `jane@acmewidget.dev` in a press from
/// `acme-widget`. Text that belongs to a new name is not reported. Nor is a listed file that no
/// longer exists, because the press renamed or removed it.
pub fn scan_pressed(
    target: &Path,
    source: &Identity,
    dest: &Identity,
    opts: &ScanOptions<'_>,
) -> Result<Vec<Finding>, SubstitutionError> {
    scan_accepting(target, source, dest, opts, true)
}

/// Replace the old path of each renamed file with its new one, and drop removed files.
///
/// A press leaves the Git index alone, so the index still lists the old paths. Git does not list a
/// new path that it ignores, so that file would otherwise be missed.
fn follow_renames(
    target: &Path,
    entries: Vec<SurfaceEntry>,
    renamed: &BTreeMap<String, String>,
) -> Result<Vec<SurfaceEntry>, SubstitutionError> {
    let is_missing = |e: &SurfaceEntry| {
        e.worktree_kind == WorktreeKind::Missing && e.index_kind != Some(IndexKind::Gitlink)
    };
    let (missing, present): (Vec<_>, Vec<_>) = entries.into_iter().partition(is_missing);
    let mut by_path: BTreeMap<PathBuf, SurfaceEntry> =
        present.into_iter().map(|e| (e.rel.clone(), e)).collect();
    for entry in missing {
        let rel = PathBuf::from(translate_path(&entry.rel_posix(), renamed)?);
        let worktree_kind = worktree_kind(target, &rel);
        if worktree_kind != WorktreeKind::Missing {
            by_path.entry(rel.clone()).or_insert(SurfaceEntry {
                rel,
                worktree_kind,
                ..entry
            });
        }
    }
    Ok(by_path.into_values().collect())
}

fn scan_accepting(
    target: &Path,
    source: &Identity,
    dest: &Identity,
    opts: &ScanOptions<'_>,
    is_pressed: bool,
) -> Result<Vec<Finding>, SubstitutionError> {
    let mut new = BTreeSet::new();
    let mut replaced = Vec::new();
    if is_pressed {
        new = new_names(dest);
        for rule in &opts.rules.replace {
            replaced.push((rule, render_replace_pattern(&rule.pattern, dest)?));
        }
    }
    let accepted = Accepted {
        keep_names: &opts.rules.keep_names,
        new_names: new,
        replaced,
    };
    let changed = compile_changed_fields(
        changed_fields(source, dest, opts.fields, opts.substring_fields),
        opts.substring_fields,
    );
    let cargo_lit_rows = cargo_literals(source, dest);
    let renamed_map: BTreeMap<String, String> = opts.renamed.iter().cloned().collect();
    let exempt_paths: BTreeSet<String> = exempt_regenerated_paths(opts.rules, &renamed_map)?
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    let mut snapshot = capture_surface_snapshot(target)?;
    if is_pressed {
        snapshot.entries = follow_renames(target, snapshot.entries, &renamed_map)?;
    }
    let rule_specs = rule_scan_specs(
        source,
        dest,
        opts.rules,
        opts.source_snapshot.unwrap_or(&snapshot),
    )?;
    let rc = root_control_set();
    let selected =
        select_verifier_entries(&snapshot, &opts.rules.verify_ignore, &rc, &exempt_paths);
    tracing::debug!(
        files = selected.len(),
        "scanning the pressed copy for leftovers"
    );
    let untracked: BTreeSet<String> = selected
        .iter()
        .filter(|e| !e.tracked)
        .map(SurfaceEntry::rel_posix)
        .collect();
    let core_excludes = core_excludes_from_snapshot(&snapshot);
    let cache = DirFdCache::open(target)?;

    let scan_chunk =
        |chunk: &[super::inventory::SurfaceEntry]| -> Result<Vec<Finding>, ValidationError> {
            let mut local = Vec::new();
            for entry in chunk {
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
                local.extend(scan_path_components(
                    &posix,
                    &changed,
                    &rule_specs,
                    opts.renamed,
                    &accepted,
                )?);
                match kind {
                    ScanKind::Gitlink => {}
                    ScanKind::Symlink => {
                        local.extend(scan_symlink(
                            &cache,
                            &entry.rel,
                            &posix,
                            &changed,
                            &rule_specs,
                            opts.renamed,
                            &accepted,
                        )?);
                    }
                    ScanKind::Unscannable => local.push(unscannable_finding(&posix)),
                    ScanKind::File => {
                        local.extend(scan_file(
                            &cache,
                            &entry.rel,
                            &posix,
                            &changed,
                            &rule_specs,
                            opts.renamed,
                            &accepted,
                            &cargo_lit_rows,
                        )?);
                    }
                }
            }
            Ok(local)
        };

    let workers = super::safety::parallel_worker_count(selected.len());
    let findings = if workers <= 1 {
        scan_chunk(&selected)?
    } else {
        let chunk_size = selected.len().div_ceil(workers);
        let chunk_results: Vec<Result<Vec<Finding>, ValidationError>> =
            std::thread::scope(|scope| {
                let handles: Vec<_> = selected
                    .chunks(chunk_size)
                    .map(|chunk| scope.spawn(move || scan_chunk(chunk)))
                    .collect();
                handles
                    .into_iter()
                    .map(|h| {
                        h.join().unwrap_or_else(|_| {
                            Err(ValidationError::new("verifier scan worker panicked"))
                        })
                    })
                    .collect()
            });
        let mut merged = Vec::new();
        for res in chunk_results {
            merged.extend(res?);
        }
        merged
    };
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
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use tempfile::TempDir;

    use super::{ScanOptions, ignore_near_miss, scan};
    use crate::rebrand::identity::Identity;
    use crate::rebrand::rules::{ReplaceRule, Rules};
    use crate::rebrand::safety::{
        create_symlink_auto, git_hardening_args, resolve_target_path, scrubbed_git_env,
    };

    fn canonical_tempdir() -> (TempDir, PathBuf) {
        let td = TempDir::new().expect("tempdir");
        let p = resolve_target_path(Path::new("."), td.path());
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
        create_symlink_auto("src/demo_widget/LIT_dw", &repo.join("dangling_link"), false)
            .expect("sym");
        fs::write(repo.join(".gitignore"), "cache_dir/\n").expect("gitignore");
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "init"]);

        // Untracked symlink whose bare name matches directory-only `cache_dir/` -> E8 near-miss hint via mirror!
        create_symlink_auto("src/demo_widget/target", &repo.join("cache_dir"), false)
            .expect("untracked sym");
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
        create_symlink_auto("old_dir/LIT_dw", &repo.join("link_old"), false).expect("sym");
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
        let nonexistent_abs = base.join("does_not_exist_abs/ignore");
        assert_eq!(
            super::render_note_source(&nonexistent_abs.to_string_lossy(), &repo),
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
        let cache = super::DirFdCache::open(&repo).expect("cache");
        let nothing_accepted = super::Accepted::default();
        let bad_sf = super::scan_file(
            &cache,
            Path::new("new_dir"),
            "new_dir",
            &[],
            &[],
            &[],
            &nothing_accepted,
            &[],
        )
        .expect("scan_file dir");
        assert_eq!(bad_sf[0].where_kind, "unscannable");
        let bad_sl = super::scan_symlink(
            &cache,
            Path::new("does_not_exist"),
            "does_not_exist",
            &[],
            &[],
            &[],
            &nothing_accepted,
        )
        .expect("scan_symlink missing");
        assert_eq!(bad_sl[0].where_kind, "unscannable");
    }

    #[test]
    fn a_scoped_new_name_is_accepted_across_path_components() {
        let accepted = super::Accepted {
            new_names: BTreeSet::from(["@orbit/acmewidget".to_owned()]),
            ..super::Accepted::default()
        };
        let parts = ["docs", "@orbit", "acmewidget"];
        assert_eq!(accepted.component_spans(&parts, 0), []);
        assert_eq!(accepted.component_spans(&parts, 1), [(0, 6)]);
        assert_eq!(accepted.component_spans(&parts, 2), [(0, 10)]);
    }

    #[test]
    fn find_absent_values_covers_paths_symlinks_contents_and_early_exit() {
        let (_td, base) = canonical_tempdir();
        let repo = base.join("repo");
        fs::create_dir_all(repo.join("sub/nested")).expect("dirs");
        fs::write(repo.join(".gitignore"), "ignored/\n").expect("root gi");
        fs::write(repo.join("sub/.gitignore"), "deep_dir/\n").expect("sub gi");
        fs::write(repo.join("sub/nested/deep_dir"), "not a dir\n").expect("file");
        fs::write(repo.join("sub/demo_widget.txt"), "hello world\n").expect("path match");
        fs::write(
            repo.join("sub/body.txt"),
            "contains gluedNeedleValue here\n",
        )
        .expect("body");
        create_symlink_auto("link_target_token", &repo.join("sub/sym_ref"), false)
            .expect("symlink");
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "t@example.com"]);
        git(&repo, &["config", "user.name", "Test"]);
        git(
            &repo,
            &[
                "add",
                ".gitignore",
                "sub/.gitignore",
                "sub/demo_widget.txt",
                "sub/body.txt",
                "sub/sym_ref",
            ],
        );
        git(&repo, &["commit", "-q", "-m", "init"]);

        // Exercise nested directory copy_ignore_chain via ignore_near_miss.
        let note = super::ignore_near_miss(&repo, Path::new("sub/nested/deep_dir"), None);
        assert!(note.is_some());

        let rules = Rules::default();
        let empty: BTreeSet<String> = BTreeSet::new();
        // Empty needles returns immediately.
        assert!(
            super::find_absent_values(&repo, &rules, &[], &empty)
                .expect("empty")
                .is_empty()
        );
        // Early exit on path match alone.
        assert!(
            super::find_absent_values(&repo, &rules, &[("package_name", "demo_widget")], &empty)
                .expect("path early exit")
                .is_empty()
        );
        // Symlink + substring content match + genuinely absent needle.
        let mut sub_fields = BTreeSet::new();
        sub_fields.insert("custom_sub".to_owned());
        let absent = super::find_absent_values(
            &repo,
            &rules,
            &[
                ("symlink_field", "link_target_token"),
                ("custom_sub", "NeedleValue"),
                ("missing_field", "never_appears_anywhere"),
            ],
            &sub_fields,
        )
        .expect("find absent");
        assert_eq!(absent, vec!["missing_field".to_owned()]);

        // Early exit after observing symlink + content needles (zero absent).
        let snap = super::super::inventory::capture_surface_snapshot(&repo).expect("snap");
        let none_absent = super::find_absent_values_with_snapshot(
            &repo,
            &rules,
            &[
                ("symlink_field", "link_target_token"),
                ("custom_sub", "NeedleValue"),
            ],
            &sub_fields,
            Some(&snap),
        )
        .expect("all present");
        assert!(none_absent.is_empty());

        // Scoped npm_name in dirname & filename + root press/ skip + path replace rule.
        fs::create_dir_all(repo.join("vendor/@demolabs/demo-widget")).expect("npm dir");
        fs::write(
            repo.join("vendor/@demolabs/demo-widget/index.js"),
            "export const x = 1;\n",
        )
        .expect("npm file");
        fs::create_dir_all(repo.join("press")).expect("press dir");
        fs::write(repo.join("press/demo_widget.md"), "ok\n").expect("press file");
        git(
            &repo,
            &[
                "add",
                "vendor/@demolabs/demo-widget/index.js",
                "press/demo_widget.md",
            ],
        );
        git(&repo, &["commit", "-q", "-m", "add npm and press"]);
        let s_id = src_id();
        let d_id = dst_id();
        let fields = vec!["npm_name".to_owned(), "package_name".to_owned()];
        let rules_with_path = Rules {
            replace: vec![ReplaceRule {
                pattern: "{package_name}".to_owned(),
                reason: "test path replace".to_owned(),
                files: vec!["sub/**".to_owned()],
                paths: true,
                content: false,
            }],
            ..Rules::default()
        };
        let renamed = vec![("old_sub".to_owned(), "sub".to_owned())];
        let opts = ScanOptions {
            fields: &fields,
            substring_fields: &empty,
            rules: &rules_with_path,
            renamed: &renamed,
            source_snapshot: None,
        };
        let findings = scan(&repo, &s_id, &d_id, &opts).expect("scan npm");
        assert!(
            findings
                .iter()
                .any(|f| f.field == "npm_name" && f.where_kind == "dirname")
        );
        assert!(
            !findings
                .iter()
                .any(|f| f.path == "press/demo_widget.md" && f.where_kind == "dirname")
        );
    }
}
