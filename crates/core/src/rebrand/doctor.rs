//! Inline no-leak verification gate between `apply()` and the receipt (EMP-01).
//!
//! Ported from `template_press.rebrand.doctor`. Scans the pressed target for any
//! surviving source-identity token in paths, symlinks, or UTF-8 file contents (both
//! compiled [`SubstitutionTable`] mode and legacy rule/field mode), and attaches E8
//! `.gitignore` near-miss hints for untracked leaks.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::clean::py_repr;
use super::identity::{
    DISPLAY_FORM_NAMES, Identity, ValidationError, cargo_field_values, cargo_name_pairs,
    display_forms, field_renames_paths, find_token_span_from, occurs,
};
use super::inventory::{
    IndexKind, SurfaceSnapshot, WorktreeKind, capture_surface_snapshot,
    core_excludes_from_snapshot, select_inline_doctor_entries,
};
use super::keep_names::{component_kept_spans, kept_spans, literal_occurs, matches_outside_kept};
use super::pathing::{ROOT_CONTROL, is_root_press, symlink_target_posix};
use super::rules::{ReplaceRule, Rules, rule_matches_path};
use super::safety::{
    SafetyError, assert_ancestors_real, is_reparse_or_symlink, read_regular_nofollow,
    readlink_nofollow,
};
use super::substitutions::{
    HuntConsumer, HuntPolicy, ProvenanceKind, RenderedSubstitution, SubstitutionError,
    SubstitutionTable, Surface, hunt_occurs, row_matches_scope,
};
use super::verifier::{decode_text, ignore_near_miss};

/// One source-identity leftover reported by [`find_leaks`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leak {
    /// Target-relative POSIX path.
    pub path: String,
    /// Identity field name (`"package_name"`, `"replace_rule"`, `"io"`, ...).
    pub field: String,
    /// Surviving source value or literal.
    pub value: String,
    /// Surface (`"content"`, `"path"`, `"symlink"`, or `"unverifiable"`).
    pub where_kind: String,
    /// Optional E8 near-miss diagnostic note for untracked entries.
    pub note: Option<String>,
}

/// Optional parameters controlling [`find_leaks`].
#[derive(Debug, Clone, Default)]
pub struct FindLeaksOptions<'a> {
    /// Destination identity; when `Some`, only changed fields are scanned.
    pub dest: Option<&'a Identity>,
    /// Display forms expanded from `display_name` (defaults to [`DISPLAY_FORM_NAMES`]).
    pub display_form_names: Option<&'a [String]>,
    /// Identity fields matched in substring (boundary-free) mode.
    pub substring_fields: BTreeSet<String>,
    /// Pre-rendered `[[replace]]` `(rule, from, to)` triples (legacy path).
    pub rendered_rules: &'a [(ReplaceRule, String, String)],
    /// Executed `(old_prefix, new_prefix)` renames from `ApplyReport.renamed`.
    pub renamed: &'a [(String, String)],
    /// Pre-compiled substitution table (when `Some`, drives compiled doctor hunts).
    pub table: Option<&'a SubstitutionTable>,
}

fn root_control_set() -> BTreeSet<String> {
    ROOT_CONTROL.iter().map(|s| (*s).to_owned()).collect()
}

fn attach_leak_hints(
    target: &Path,
    leaks: Vec<Leak>,
    untracked: &BTreeSet<String>,
    core_excludes: Option<&Path>,
) -> Vec<Leak> {
    if untracked.is_empty() {
        return leaks;
    }
    let mut cache: BTreeMap<String, Option<String>> = BTreeMap::new();
    let mut out = Vec::with_capacity(leaks.len());
    for mut leak in leaks {
        if untracked.contains(&leak.path) {
            let note = cache
                .entry(leak.path.clone())
                .or_insert_with(|| ignore_near_miss(target, Path::new(&leak.path), core_excludes))
                .clone();
            if note.is_some() {
                leak.note = note;
            }
        }
        out.push(leak);
    }
    out
}

fn read_for_scan(path: &Path) -> Result<Option<String>, SafetyError> {
    let bytes = read_regular_nofollow(path)?;
    Ok(decode_text(bytes))
}

fn reverse_renamed_posix(posix: &str, renamed: &[(String, String)]) -> String {
    let mut ordered: Vec<(&str, &str)> = renamed
        .iter()
        .map(|(o, n)| (o.as_str(), n.as_str()))
        .collect();
    ordered.sort_by_key(|a| std::cmp::Reverse(a.1.len()));
    let mut cur = posix.to_owned();
    for _ in 0..=ordered.len() {
        let mut changed = false;
        for &(old, new) in &ordered {
            if cur == new {
                cur = old.to_owned();
                changed = true;
                break;
            }
            if cur.starts_with(new) && cur.as_bytes().get(new.len()) == Some(&b'/') {
                cur = format!("{old}{}", &cur[new.len()..]);
                changed = true;
                break;
            }
        }
        if !changed {
            break;
        }
    }
    cur
}

fn rule_scope_hits_legacy(rule: &ReplaceRule, posix: &str, renamed: &[(String, String)]) -> bool {
    rule_matches_path(rule, posix)
        || rule_matches_path(rule, &reverse_renamed_posix(posix, renamed))
}

fn table_scope_hits(
    row: &RenderedSubstitution,
    current: &str,
    table: &SubstitutionTable,
    executed: &BTreeSet<String>,
) -> bool {
    let source = table.rename_plan.reverse_translate(current, Some(executed));
    row_matches_scope(row, current) || row_matches_scope(row, &source)
}

fn table_symlink_scope_hits(
    row: &RenderedSubstitution,
    current_target: &str,
    table: &SubstitutionTable,
    executed: &BTreeSet<String>,
) -> bool {
    if table_scope_hits(row, current_target, table, executed) {
        return true;
    }
    let source_target = table
        .rename_plan
        .reverse_translate(current_target, Some(executed));
    for step in &table.rename_plan.steps {
        if !executed.contains(&step.step_id) || !step.row_ids.contains(&row.row_id) {
            continue;
        }
        let matches_old = source_target == step.old_prefix
            || (source_target.starts_with(&step.old_prefix)
                && source_target.as_bytes().get(step.old_prefix.len()) == Some(&b'/'));
        let matches_new = current_target == step.new_prefix
            || (current_target.starts_with(&step.new_prefix)
                && current_target.as_bytes().get(step.new_prefix.len()) == Some(&b'/'));
        if matches_old || matches_new {
            return true;
        }
    }
    false
}

fn leak_field(row: &RenderedSubstitution, policy: &HuntPolicy) -> String {
    if row.provenance[0].kind == ProvenanceKind::ReplaceRule {
        return "replace_rule".to_owned();
    }
    policy
        .matcher
        .identity_field
        .clone()
        .unwrap_or_else(|| row.provenance[0].name.clone())
}

fn occurs_outside_kept(
    text: &str,
    field_name: &str,
    value: &str,
    substring_fields: &BTreeSet<String>,
    kept: &[(usize, usize)],
) -> Result<bool, ValidationError> {
    if kept.is_empty() {
        return occurs(text, field_name, value, substring_fields);
    }
    if substring_fields.contains(field_name) {
        return Ok(literal_occurs(text, value, kept));
    }
    let mut first_err: Option<ValidationError> = None;
    let spans = matches_outside_kept(text, kept, |t, pos| {
        if first_err.is_some() {
            return None;
        }
        match find_token_span_from(t, field_name, value, pos) {
            Ok(span) => span,
            Err(err) => {
                first_err = Some(err);
                None
            }
        }
    });
    if let Some(err) = first_err {
        return Err(err);
    }
    Ok(!spans.is_empty())
}

fn unverifiable_leak(posix: &str) -> Leak {
    Leak {
        path: posix.to_owned(),
        field: "io".to_owned(),
        value: "unreadable".to_owned(),
        where_kind: "unverifiable".to_owned(),
        note: None,
    }
}

fn find_table_leaks(
    target: &Path,
    rules: &Rules,
    table: &SubstitutionTable,
    renamed: &[(String, String)],
    snapshot: Option<&SurfaceSnapshot>,
) -> Result<Vec<Leak>, SubstitutionError> {
    let executed = table.rename_plan.executed_ids_for(renamed);
    let doctor_hunts: Vec<(&RenderedSubstitution, &HuntPolicy)> = table
        .rows
        .iter()
        .flat_map(|row| {
            row.hunts
                .iter()
                .filter(|policy| policy.consumer == HuntConsumer::Doctor)
                .map(move |policy| (row, policy))
        })
        .collect();
    let defaults = Rules::default();
    let owned_snapshot;
    let snapshot = match snapshot {
        Some(existing) => existing,
        None => {
            owned_snapshot = capture_surface_snapshot(target)?;
            &owned_snapshot
        }
    };
    let rc = root_control_set();
    let entries = select_inline_doctor_entries(
        snapshot,
        &defaults.exclude_files,
        &defaults.exclude_dirs,
        &rules.verify_ignore,
        &rc,
    );
    let untracked: BTreeSet<String> = entries
        .iter()
        .filter(|e| !e.tracked)
        .map(super::inventory::SurfaceEntry::rel_posix)
        .collect();
    let core_excludes = core_excludes_from_snapshot(snapshot);
    let mut leaks = Vec::new();

    for entry in &entries {
        if entry.worktree_kind == WorktreeKind::Missing
            && entry.index_kind != Some(IndexKind::Gitlink)
        {
            continue;
        }
        let posix = entry.rel_posix();
        let path = target.join(&entry.rel);
        let source_posix = table.rename_plan.reverse_translate(&posix, Some(&executed));
        let scoped_hunts: Vec<(&RenderedSubstitution, &HuntPolicy)> = doctor_hunts
            .iter()
            .copied()
            .filter(|(row, _)| {
                row_matches_scope(row, &posix) || row_matches_scope(row, &source_posix)
            })
            .collect();
        let parts: Vec<&str> = posix.split('/').filter(|p| !p.is_empty()).collect();
        for (idx, component) in parts.iter().enumerate() {
            if is_root_press(&entry.rel, idx) {
                continue;
            }
            let kept = component_kept_spans(&parts, idx, &table.keep_names);
            for &(row, policy) in &scoped_hunts {
                if policy.surfaces.contains(&Surface::Path)
                    && hunt_occurs(row, policy, component, &kept)?
                {
                    leaks.push(Leak {
                        path: posix.clone(),
                        field: leak_field(row, policy),
                        value: row.from_value.clone(),
                        where_kind: "path".to_owned(),
                        note: None,
                    });
                }
            }
        }
        let posix_kept = kept_spans(&posix, &table.keep_names);
        for &(row, policy) in &scoped_hunts {
            if policy.matcher.identity_field.as_deref() == Some("npm_name")
                && policy.surfaces.contains(&Surface::Path)
                && row.from_value.contains('/')
                && hunt_occurs(row, policy, &posix, &posix_kept)?
            {
                leaks.push(Leak {
                    path: posix.clone(),
                    field: "npm_name".to_owned(),
                    value: row.from_value.clone(),
                    where_kind: "path".to_owned(),
                    note: None,
                });
            }
        }
        if entry.index_kind == Some(IndexKind::Gitlink)
            && matches!(
                entry.worktree_kind,
                WorktreeKind::Directory | WorktreeKind::Missing
            )
        {
            continue;
        }
        if entry.worktree_kind == WorktreeKind::Other
            || assert_ancestors_real(&path, target).is_err()
        {
            leaks.push(unverifiable_leak(&posix));
            continue;
        }
        if entry.worktree_kind == WorktreeKind::Symlink {
            let Ok(link) = readlink_nofollow(&path) else {
                leaks.push(unverifiable_leak(&posix));
                continue;
            };
            let link_target = symlink_target_posix(&posix, &link);
            let link_kept = kept_spans(&link, &table.keep_names);
            for &(row, policy) in &doctor_hunts {
                if policy.surfaces.contains(&Surface::Symlink)
                    && table_symlink_scope_hits(row, &link_target, table, &executed)
                    && hunt_occurs(row, policy, &link, &link_kept)?
                {
                    leaks.push(Leak {
                        path: posix.clone(),
                        field: leak_field(row, policy),
                        value: row.from_value.clone(),
                        where_kind: "symlink".to_owned(),
                        note: None,
                    });
                }
            }
            continue;
        }
        if entry.worktree_kind != WorktreeKind::File {
            leaks.push(unverifiable_leak(&posix));
            continue;
        }
        let Ok(maybe_text) = read_for_scan(&path) else {
            leaks.push(unverifiable_leak(&posix));
            continue;
        };
        let Some(text) = maybe_text else {
            continue;
        };
        let text_kept = kept_spans(&text, &table.keep_names);
        for &(row, policy) in &scoped_hunts {
            if policy.surfaces.contains(&Surface::Content)
                && hunt_occurs(row, policy, &text, &text_kept)?
            {
                leaks.push(Leak {
                    path: posix.clone(),
                    field: leak_field(row, policy),
                    value: row.from_value.clone(),
                    where_kind: "content".to_owned(),
                    note: None,
                });
            }
        }
    }
    Ok(attach_leak_hints(target, leaks, &untracked, core_excludes))
}

/// Scan `target` for surviving source-identity tokens after a press.
pub fn find_leaks(
    target: &Path,
    source: &Identity,
    rules: &Rules,
    opts: &FindLeaksOptions<'_>,
) -> Result<Vec<Leak>, SubstitutionError> {
    find_leaks_with_snapshot(target, source, rules, opts, None)
}

/// Snapshot-reusing variant of [`find_leaks`].
pub fn find_leaks_with_snapshot(
    target: &Path,
    source: &Identity,
    rules: &Rules,
    opts: &FindLeaksOptions<'_>,
    snapshot: Option<&SurfaceSnapshot>,
) -> Result<Vec<Leak>, SubstitutionError> {
    tracing::debug!("checking for leftovers of the old identity");
    if let Some(table) = opts.table {
        return find_table_leaks(target, rules, table, opts.renamed, snapshot);
    }

    let default_forms: Vec<String> = DISPLAY_FORM_NAMES.iter().map(|s| (*s).to_owned()).collect();
    let display_form_names = opts.display_form_names.unwrap_or(&default_forms);

    let expand = |id: &Identity| -> Vec<(String, String)> {
        let mut out = Vec::new();
        for (k, v) in id.as_ordered_fields() {
            if k == "display_name" {
                let forms = display_forms(&v);
                for form in display_form_names {
                    if let Some(fv) = forms.get(form.as_str()) {
                        out.push((format!("display_name_{form}"), fv.to_owned()));
                    }
                }
            } else {
                out.push((k.to_owned(), v));
            }
        }
        out
    };

    let mut fields: Vec<(String, String)> = expand(source);
    if let Some(dest) = opts.dest {
        let dst_map: BTreeMap<String, String> = expand(dest).into_iter().collect();
        fields.retain(|(k, v)| dst_map.get(k).map(String::as_str) != Some(v.as_str()));
        for (tag, cur, _new) in cargo_name_pairs(source, dest) {
            fields.push((tag, cur));
        }
    } else {
        for (k, v) in cargo_field_values(source) {
            fields.push((k, v));
        }
    }
    let fields_map: BTreeMap<&str, &str> = fields
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let mut path_fields: Vec<String> = fields
        .iter()
        .filter(|(f, v)| field_renames_paths(f, v))
        .map(|(f, _)| f.clone())
        .collect();
    for form in display_form_names {
        let key = format!("display_name_{form}");
        if !path_fields.contains(&key) {
            path_fields.push(key);
        }
    }

    let defaults = Rules::default();
    let owned_snapshot;
    let snapshot = match snapshot {
        Some(existing) => existing,
        None => {
            owned_snapshot = capture_surface_snapshot(target)?;
            &owned_snapshot
        }
    };
    let rc = root_control_set();
    let entries = select_inline_doctor_entries(
        snapshot,
        &defaults.exclude_files,
        &defaults.exclude_dirs,
        &rules.verify_ignore,
        &rc,
    );
    let untracked: BTreeSet<String> = entries
        .iter()
        .filter(|e| !e.tracked)
        .map(super::inventory::SurfaceEntry::rel_posix)
        .collect();
    let core_excludes = core_excludes_from_snapshot(snapshot);
    let mut leaks = Vec::new();

    for entry in &entries {
        if entry.worktree_kind == WorktreeKind::Missing
            && entry.index_kind != Some(IndexKind::Gitlink)
        {
            continue;
        }
        let posix = entry.rel_posix();
        let path = target.join(&entry.rel);
        let path_rules: Vec<&str> = opts
            .rendered_rules
            .iter()
            .filter(|(rule, _, _)| rule.paths && rule_scope_hits_legacy(rule, &posix, opts.renamed))
            .map(|(_, frm, _)| frm.as_str())
            .collect();
        let parts: Vec<&str> = posix.split('/').filter(|p| !p.is_empty()).collect();
        for (idx, component) in parts.iter().enumerate() {
            if is_root_press(&entry.rel, idx) {
                continue;
            }
            let kept = component_kept_spans(&parts, idx, &rules.keep_names);
            for field_name in &path_fields {
                if let Some(&value) = fields_map.get(field_name.as_str())
                    && occurs_outside_kept(
                        component,
                        field_name,
                        value,
                        &opts.substring_fields,
                        &kept,
                    )?
                {
                    leaks.push(Leak {
                        path: posix.clone(),
                        field: field_name.clone(),
                        value: value.to_owned(),
                        where_kind: "path".to_owned(),
                        note: None,
                    });
                }
            }
            for &frm in &path_rules {
                if literal_occurs(component, frm, &kept) {
                    leaks.push(Leak {
                        path: posix.clone(),
                        field: "replace_rule".to_owned(),
                        value: frm.to_owned(),
                        where_kind: "path".to_owned(),
                        note: None,
                    });
                }
            }
        }
        if let Some(&npm_name) = fields_map.get("npm_name")
            && npm_name.contains('/')
            && occurs_outside_kept(
                &posix,
                "npm_name",
                npm_name,
                &opts.substring_fields,
                &kept_spans(&posix, &rules.keep_names),
            )?
        {
            leaks.push(Leak {
                path: posix.clone(),
                field: "npm_name".to_owned(),
                value: npm_name.to_owned(),
                where_kind: "path".to_owned(),
                note: None,
            });
        }
        if entry.index_kind == Some(IndexKind::Gitlink)
            && matches!(
                entry.worktree_kind,
                WorktreeKind::Directory | WorktreeKind::Missing
            )
        {
            continue;
        }
        if entry.worktree_kind == WorktreeKind::Other
            || assert_ancestors_real(&path, target).is_err()
        {
            leaks.push(unverifiable_leak(&posix));
            continue;
        }
        if entry.worktree_kind == WorktreeKind::Symlink {
            let Ok(link) = readlink_nofollow(&path) else {
                leaks.push(unverifiable_leak(&posix));
                continue;
            };
            let link_kept = kept_spans(&link, &rules.keep_names);
            for (field_name, value) in &fields {
                if occurs_outside_kept(
                    &link,
                    field_name,
                    value,
                    &opts.substring_fields,
                    &link_kept,
                )? {
                    leaks.push(Leak {
                        path: posix.clone(),
                        field: field_name.clone(),
                        value: value.clone(),
                        where_kind: "symlink".to_owned(),
                        note: None,
                    });
                }
            }
            let link_target_posix = symlink_target_posix(&posix, &link);
            for (rule, frm, _) in opts.rendered_rules {
                if rule.paths
                    && rule_scope_hits_legacy(rule, &link_target_posix, opts.renamed)
                    && literal_occurs(&link, frm, &link_kept)
                {
                    leaks.push(Leak {
                        path: posix.clone(),
                        field: "replace_rule".to_owned(),
                        value: frm.clone(),
                        where_kind: "symlink".to_owned(),
                        note: None,
                    });
                }
            }
            continue;
        }
        if entry.worktree_kind != WorktreeKind::File
            || std::fs::symlink_metadata(&path).is_ok_and(|m| is_reparse_or_symlink(&m))
        {
            leaks.push(unverifiable_leak(&posix));
            continue;
        }
        let Ok(maybe_text) = read_for_scan(&path) else {
            leaks.push(unverifiable_leak(&posix));
            continue;
        };
        let Some(text) = maybe_text else {
            continue;
        };
        let text_kept = kept_spans(&text, &rules.keep_names);
        for (field_name, value) in &fields {
            if occurs_outside_kept(&text, field_name, value, &opts.substring_fields, &text_kept)? {
                leaks.push(Leak {
                    path: posix.clone(),
                    field: field_name.clone(),
                    value: value.clone(),
                    where_kind: "content".to_owned(),
                    note: None,
                });
            }
        }
        for (rule, frm, _) in opts.rendered_rules {
            if rule.content
                && rule_scope_hits_legacy(rule, &posix, opts.renamed)
                && literal_occurs(&text, frm, &text_kept)
            {
                leaks.push(Leak {
                    path: posix.clone(),
                    field: "replace_rule".to_owned(),
                    value: frm.clone(),
                    where_kind: "content".to_owned(),
                    note: None,
                });
            }
        }
    }
    Ok(attach_leak_hints(target, leaks, &untracked, core_excludes))
}

/// Format a human-readable leak report for stderr (capped at `limit` entries).
#[must_use]
pub fn render_leak_report(leaks: &[Leak], limit: usize) -> String {
    let mut lines = vec![format!(
        "error: {} source-identity leftover(s) \u{2014} rebrand is INCOMPLETE; no receipt written.",
        leaks.len()
    )];
    for leak in leaks.iter().take(limit) {
        lines.push(format!(
            "  [{}] {}: {}={}",
            leak.where_kind,
            leak.path,
            leak.field,
            py_repr(&leak.value)
        ));
        if let Some(ref note) = leak.note {
            lines.push(format!("    note: {note}"));
        }
    }
    if leaks.len() > limit {
        lines.push(format!("  \u{2026} and {} more", leaks.len() - limit));
    }
    lines.push(
        concat!(
            "hint: restore the target (git -C <target> checkout . ; preview with ",
            "git -C <target> clean -n",
            "d ; then git -C <target> clean -fd), fix the ",
            "root cause (or, for content that is VALID to keep, ",
            "add its directory to BOTH extra_exclude_dirs and verify_ignore in ",
            "<target>/press/press-rules.toml \u{2014} the first skips rewriting, the ",
            "second skips this scan; a [symlink] leak is keyed on the link's ",
            "OWN name, not its target's directory, so also add the link's own ",
            "name to verify_ignore), then press again."
        )
        .to_owned(),
    );
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use tempfile::TempDir;

    use super::{FindLeaksOptions, Leak, find_leaks, render_leak_report};
    use crate::rebrand::engine::rendered_replace_rules;
    use crate::rebrand::identity::Identity;
    use crate::rebrand::inventory::capture_surface_snapshot;
    use crate::rebrand::rules::{ReplaceRule, Rules};
    use crate::rebrand::safety::{
        create_symlink_auto, git_hardening_args, resolve_target_path, scrubbed_git_env,
    };
    use crate::rebrand::substitutions::compile_substitution_table;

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
            display_name: Some("Demo Widget".to_owned()),
            npm_name: Some("@demolabs/demo-widget".to_owned()),
            cli_name: None,
            cargo_names: BTreeMap::new(),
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
            display_name: Some("Acme Tool".to_owned()),
            npm_name: Some("@acmelabs/acme-tool".to_owned()),
            cli_name: None,
            cargo_names: BTreeMap::new(),
        }
    }

    #[test]
    fn find_leaks_works_in_compiled_table_and_legacy_modes_and_renders_report() {
        let (_td, base) = canonical_tempdir();
        let repo = base.join("doc_repo");
        init_repo(&repo);
        fs::create_dir_all(repo.join("src/@demolabs/demo-widget")).expect("mk");
        fs::write(
            repo.join("src/@demolabs/demo-widget/DemoWidget.txt"),
            "DemoWidget LIT_dw keep_dw\n",
        )
        .expect("write txt");
        fs::write(repo.join("bin.dat"), b"\xff\xfe").expect("bin");
        create_symlink_auto("src/demo_widget/LIT_dw", &repo.join("link_leak"), false).expect("sym");
        fs::write(repo.join(".gitignore"), "untracked_hint/\n").expect("gi");
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        create_symlink_auto("src/demo_widget/a", &repo.join("untracked_hint"), false)
            .expect("hint sym");

        let src = src_id();
        let dst = dst_id();
        let mut rules = Rules::default();
        rules.keep_names.push("keep_dw".to_owned());
        rules.replace.push(ReplaceRule {
            pattern: "LIT_{app_name}".to_owned(),
            reason: "r".to_owned(),
            files: Vec::new(),
            paths: true,
            content: true,
        });
        let rendered = rendered_replace_rules(&rules, &src, &dst).expect("rr");
        let snap = capture_surface_snapshot(&repo).expect("snap");
        let table =
            compile_substitution_table(&src, &dst, &rules, &snap, Some(&repo)).expect("tbl");

        let tbl_leaks = find_leaks(
            &repo,
            &src,
            &rules,
            &FindLeaksOptions {
                dest: Some(&dst),
                table: Some(&table),
                ..FindLeaksOptions::default()
            },
        )
        .expect("table leaks");
        assert!(tbl_leaks.iter().any(|l| l.where_kind == "content"));
        assert!(
            tbl_leaks
                .iter()
                .any(|l| l.where_kind == "path" && l.field == "npm_name")
        );
        assert!(tbl_leaks.iter().any(|l| l.where_kind == "symlink"));
        assert!(
            tbl_leaks
                .iter()
                .any(|l| l.path == "untracked_hint" && l.note.is_some())
        );

        let leg_leaks = find_leaks(
            &repo,
            &src,
            &rules,
            &FindLeaksOptions {
                dest: Some(&dst),
                rendered_rules: &rendered,
                renamed: &[("old".to_owned(), "src".to_owned())],
                substring_fields: BTreeSet::new(),
                ..FindLeaksOptions::default()
            },
        )
        .expect("legacy leaks");
        assert!(
            leg_leaks
                .iter()
                .any(|l| l.where_kind == "content" && l.field == "replace_rule")
        );
        assert!(
            leg_leaks
                .iter()
                .any(|l| l.where_kind == "symlink" && l.field == "replace_rule")
        );
        assert!(
            leg_leaks
                .iter()
                .any(|l| l.where_kind == "path" && l.field == "npm_name")
        );

        // Full-rebrand mode (dest = None) also works.
        let full_leaks =
            find_leaks(&repo, &src, &rules, &FindLeaksOptions::default()).expect("full");
        assert!(!full_leaks.is_empty());

        let rep = render_leak_report(&tbl_leaks, 2);
        assert!(rep.contains("source-identity leftover(s)"));
        assert!(rep.contains("more"));
        let noted = vec![Leak {
            path: "a".to_owned(),
            field: "app_name".to_owned(),
            value: "dw".to_owned(),
            where_kind: "symlink".to_owned(),
            note: Some("hint text".to_owned()),
        }];
        assert!(render_leak_report(&noted, 20).contains("note: hint text"));
    }

    #[test]
    fn find_leaks_handles_gitlinks_missing_files_renamed_rules_substring_and_press_dir() {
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

        let repo = base.join("edge_doc");
        init_repo(&repo);
        fs::create_dir_all(repo.join("new_dir")).expect("mk new");
        fs::create_dir_all(repo.join("press/sub")).expect("mk press");
        fs::write(repo.join("new_dir/LIT_dw.txt"), "ok\n").expect("lit");
        fs::write(repo.join("press/sub/note.txt"), "clean\n").expect("press note");
        fs::write(repo.join("deleted_later.txt"), "clean\n").expect("del");
        fs::write(repo.join("sub_hit.txt"), "prefix_dw_suffix keep_dw\n").expect("sub_hit");
        create_symlink_auto("old_dir/LIT_dw", &repo.join("link_to_old"), false).expect("sym old");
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
        // Delete tracked file from worktree -> WorktreeKind::Missing skipped cleanly.
        fs::remove_file(repo.join("deleted_later.txt")).expect("rm");

        let mut src = src_id();
        src.cargo_names
            .insert("core".to_owned(), "demo-core".to_owned());
        let mut dst = dst_id();
        dst.cargo_names
            .insert("core".to_owned(), "acme-core".to_owned());
        let mut rules = Rules::default();
        rules.keep_names.push("keep_dw".to_owned());
        rules.replace.push(ReplaceRule {
            pattern: "LIT_{app_name}".to_owned(),
            reason: "r".to_owned(),
            files: vec!["old_dir/**".to_owned()],
            paths: true,
            content: true,
        });

        // Build a synthetic source snapshot that had `old_dir/LIT_dw.txt` so table compiles a rename step!
        let src_repo = base.join("src_snap");
        init_repo(&src_repo);
        fs::create_dir_all(src_repo.join("old_dir")).expect("mk");
        fs::write(src_repo.join("old_dir/LIT_dw.txt"), "LIT_dw\n").expect("w");
        git(&src_repo, &["add", "-A"]);
        git(&src_repo, &["commit", "-q", "-m", "init"]);
        let src_snap = capture_surface_snapshot(&src_repo).expect("src snap");
        let table = compile_substitution_table(&src, &dst, &rules, &src_snap, Some(&src_repo))
            .expect("table");
        let renamed = vec![("old_dir".to_owned(), "new_dir".to_owned())];
        let tbl_leaks = find_leaks(
            &repo,
            &src,
            &rules,
            &FindLeaksOptions {
                dest: Some(&dst),
                renamed: &renamed,
                table: Some(&table),
                ..FindLeaksOptions::default()
            },
        )
        .expect("tbl leaks");
        assert!(
            tbl_leaks
                .iter()
                .any(|l| l.where_kind == "symlink" && l.path == "link_to_old")
        );

        // Legacy mode with substring_fields + rendered_rules + renamed + keep_names.
        let rendered = rendered_replace_rules(&rules, &src, &dst).expect("rr");
        let sub_fields = BTreeSet::from(["app_name".to_owned()]);
        let leg_leaks = find_leaks(
            &repo,
            &src,
            &rules,
            &FindLeaksOptions {
                dest: Some(&dst),
                rendered_rules: &rendered,
                renamed: &renamed,
                substring_fields: sub_fields,
                ..FindLeaksOptions::default()
            },
        )
        .expect("leg leaks");
        assert!(
            leg_leaks
                .iter()
                .any(|l| l.path == "new_dir/LIT_dw.txt" && l.field == "replace_rule")
        );
        assert!(
            leg_leaks
                .iter()
                .any(|l| l.path == "sub_hit.txt" && l.field == "app_name")
        );

        // Direct checks of helper edge cases.
        assert_eq!(
            super::reverse_renamed_posix(
                "new_dir/file.txt",
                &[("old_dir".to_owned(), "new_dir".to_owned())]
            ),
            "old_dir/file.txt"
        );
        assert_eq!(
            super::reverse_renamed_posix(
                "new_dir",
                &[("old_dir".to_owned(), "new_dir".to_owned())]
            ),
            "old_dir"
        );
        assert_eq!(super::unverifiable_leak("x").where_kind, "unverifiable");

        // Exercise table_symlink_scope_hits rename-step fallback (both hit and miss).
        let replace_row = table
            .rows
            .iter()
            .find(|r| {
                r.provenance[0].kind == crate::rebrand::substitutions::ProvenanceKind::ReplaceRule
            })
            .expect("replace row");
        let step_ids: BTreeSet<String> = table
            .rename_plan
            .steps
            .iter()
            .map(|s| s.step_id.clone())
            .collect();
        if let Some(step) = table.rename_plan.steps.first() {
            assert!(super::table_symlink_scope_hits(
                replace_row,
                &step.new_prefix,
                &table,
                &step_ids,
            ));
            assert!(!super::table_symlink_scope_hits(
                replace_row,
                "unrelated/target.txt",
                &table,
                &step_ids,
            ));
        }
    }
}
