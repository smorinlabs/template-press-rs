//! Rebrand engine: enumerate, plan, and apply identity rewrites on a target.
//!
//! Ported from `template_press.rebrand.engine`. Scan-based (ARCH-03): every tracked
//! text file is a replace candidate, and every path component containing an identity
//! token is a rename candidate.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use super::clean::{printable_or_repr, py_repr};
use super::identity::{
    DISPLAY_FORM_NAMES, Identity, ValidationError, cargo_bin_env_pairs, cargo_field_values,
    cargo_name_pairs, cargo_split_roles, display_forms, exact_name_rank, find_token_spans,
    pair_renames_paths,
};
use super::inventory::{
    IndexKind, SurfaceEntry, SurfaceSnapshot, WorktreeKind, capture_surface_snapshot, listed_paths,
    select_content_rewrite_entries, select_copy_entries, select_rename_entries,
    select_verifier_entries, tracked_path_strings,
};
use super::keep_names::{kept_spans, outside_kept};
use super::matcher::{OccurrenceKind, classify_occurrence};
use super::pathing::{
    ROOT_CONTROL, exempt_regenerated_paths, posix_dirname, symlink_target_posix, translate_path,
};
use super::pipeline::{
    MatcherKind, MatcherSpec, PipelineCandidate, StabilitySink, validate_pipeline,
};
use super::rules::{ReplaceRule, Rules, render_replace_pattern};
use super::safety::{
    FsyncPolicy, HardlinkPolicy, SafeRelPath, SafetyError, assert_ancestors_real,
    assert_under_root, chmod_nofollow, create_symlink_auto, file_identity_nofollow,
    file_mode_for_restore, is_reparse_or_symlink, lstat_io, readlink_nofollow, remove_symlink_io,
    rename_noreplace_best_effort, require_rename_noreplace_host_support, safe_write_with_sync,
};
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "ios",
    target_os = "windows"
))]
use super::safety::{rename_noreplace, require_rename_noreplace_support};
use super::substitutions::{
    ProvenanceKind, RenamePlan, RenameStep, SubstitutionError, SubstitutionTable, Surface,
    compile_substitution_table, declared_rule_triples, revalidate_substitution_table,
    rewrite_file_cow, row_matches_scope,
};

/// Marker files identifying a `press/` directory as template-press's own control directory.
/// Used only for the `stray_press_dirs` advisory — never for rewrite/scan exemptions.
pub const CONTROL_MARKERS: [&str; 3] = [
    "press-source.toml",
    "press-rules.toml",
    "press-receipt.toml",
];

const COVERAGE_WARNING_PATH_CAP: usize = 20;

/// Entry kind returned by [`copy_paths`] and [`scan_paths`], determined without following symlinks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PathEntryKind {
    /// Regular file.
    File,
    /// Symbolic link leaf.
    Symlink,
    /// Gitlink (submodule mount point).
    Gitlink,
    /// Non-regular / non-symlink / unexpected directory node that cannot be scanned.
    Unscannable,
}

impl PathEntryKind {
    /// Wire string representation matching Python `PathEntry.kind`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Symlink => "symlink",
            Self::Gitlink => "gitlink",
            Self::Unscannable => "unscannable",
        }
    }
}

/// A relative target path paired with its no-follow [`PathEntryKind`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathEntry {
    /// Target-relative path.
    pub rel: PathBuf,
    /// No-follow node kind.
    pub kind: PathEntryKind,
}

impl PathEntry {
    /// POSIX-normalized relative path string.
    #[must_use]
    pub fn rel_posix(&self) -> String {
        self.rel.to_string_lossy().replace('\\', "/")
    }
}

/// Kind of one entry in a dry-run / preview [`Plan`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PlanItemKind {
    /// Content substitution hit on a file.
    Replace,
    /// Shallowest-prefix path rename step.
    Rename,
}

impl PlanItemKind {
    /// Lowercase label matching Python `PlanItem.kind`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Replace => "replace",
            Self::Rename => "rename",
        }
    }
}

/// One planned content substitution or path rename item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanItem {
    /// Replace or rename kind.
    pub kind: PlanItemKind,
    /// Target-relative POSIX path.
    pub path: String,
    /// Human-readable description of the change.
    pub detail: String,
}

impl PlanItem {
    /// Render one aligned plan line matching Python `PlanItem.render()`.
    #[must_use]
    pub fn render(&self) -> String {
        format!(
            "  [{:<7}] {}  \u{2014}  {}",
            self.kind.as_str(),
            self.path,
            self.detail
        )
    }
}

/// Resolved rebrand plan returned by [`build_plan`]; executes nothing.
#[derive(Debug, Clone, Default)]
pub struct Plan {
    /// Ordered planned replace and rename items.
    pub items: Vec<PlanItem>,
    /// Shallowest-prefix source -> destination rename mapping.
    pub renames: BTreeMap<String, String>,
    /// Rendered `[[replace]]` rule `(rule, from, to)` triples.
    pub rendered_rules: Vec<(ReplaceRule, String, String)>,
    /// Compiled substitution table driving both plan and apply.
    pub table: Option<SubstitutionTable>,
    /// Plan-time non-fatal E5(a) declared-removal coverage advisories.
    pub removal_warnings: Vec<String>,
    /// Plan-time non-fatal E9(b) prefix-only stale-config advisories.
    pub prefix_warnings: Vec<String>,
    /// Non-control `press/` directories discovered in the target.
    pub stray_press_dirs: Vec<String>,
}

impl Plan {
    /// Render the human-readable plan preview matching Python `Plan.render()`.
    #[must_use]
    pub fn render(&self) -> String {
        if self.items.is_empty() {
            return "(plan is empty \u{2014} nothing to do)".to_owned();
        }
        let mut lines = Vec::with_capacity(self.items.len() + 1);
        lines.push("Plan:".to_owned());
        for item in &self.items {
            lines.push(item.render());
        }
        lines.join("\n")
    }

    /// Item counts keyed by `"replace"` and `"rename"`.
    #[must_use]
    pub fn counts(&self) -> BTreeMap<&'static str, usize> {
        let mut out = BTreeMap::from([("replace", 0usize), ("rename", 0usize)]);
        for item in &self.items {
            *out.entry(item.kind.as_str()).or_insert(0) += 1;
        }
        out
    }
}

/// Result of probing planned rename filesystems for atomic no-replace support.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RenamePreflight {
    /// Unique filesystem device IDs checked.
    pub checked_devices: BTreeSet<u64>,
    /// Subset of `checked_devices` lacking atomic no-replace rename support.
    pub unsafe_devices: BTreeSet<u64>,
    /// Human-readable capability refusal diagnostics for `unsafe_devices`.
    pub problems: Vec<String>,
    /// Whether an operational filesystem probe ran (false for read-only dry-run).
    pub operational: bool,
}

impl RenamePreflight {
    /// Return `true` when every checked rename filesystem supports atomic no-replace.
    #[must_use]
    pub fn atomic(&self) -> bool {
        self.unsafe_devices.is_empty()
    }
}

/// Summary of mutations and skips performed by [`apply`] / [`apply_with_options`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApplyReport {
    /// Relative paths whose content or symlink target was rewritten.
    pub replaced: Vec<String>,
    /// Executed `(old_prefix, new_prefix)` path moves.
    pub renamed: Vec<(String, String)>,
    /// Human-readable skip records (binary, symlink, occupied destination, failed command).
    pub skipped: Vec<String>,
    /// Declared `[[regenerate]]` source paths regenerated cleanly.
    pub regenerated: Vec<String>,
    /// Declared `[[reset]]` source paths written.
    pub reset: Vec<String>,
    /// Declared `[[remove]]` post-rename paths deleted.
    pub removed: Vec<String>,
    /// Executed [`RenameStep::step_id`] identifiers.
    pub executed_rename_step_ids: Vec<String>,
    /// Declared `[[edit]]` source paths edited cleanly.
    pub edited: Vec<String>,
}

impl ApplyReport {
    /// Render the single-line summary matching Python `ApplyReport.render()`.
    #[must_use]
    pub fn render(&self) -> String {
        format!(
            "Applied: {} replaced, {} renamed, {} reset, {} removed, \
             {} edited, {} regenerated, {} skipped.",
            self.replaced.len(),
            self.renamed.len(),
            self.reset.len(),
            self.removed.len(),
            self.edited.len(),
            self.regenerated.len(),
            self.skipped.len(),
        )
    }
}

/// Execution options for [`apply_with_options`].
#[derive(Debug, Clone, Copy)]
pub struct ApplyOptions<'a> {
    /// Allow guarded non-atomic rename fallback when the filesystem lacks `NOREPLACE`.
    pub allow_unsafe_rename: bool,
    /// Optional precomputed filesystem preflight from [`preflight_rename_noreplace`].
    pub rename_preflight: Option<&'a RenamePreflight>,
    /// Optional precompiled [`SubstitutionTable`] from [`build_plan`].
    pub table: Option<&'a SubstitutionTable>,
    /// Durability fsync policy for file writes (`FsyncPolicy::Sync` for real presses).
    pub fsync: FsyncPolicy,
}

impl Default for ApplyOptions<'_> {
    fn default() -> Self {
        Self {
            allow_unsafe_rename: false,
            rename_preflight: None,
            table: None,
            fsync: FsyncPolicy::Sync,
        }
    }
}

/// Occurrence tally for one identity field across tracked text files (spec E9(b)).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrefixCounts {
    /// Source identity value being tallied.
    pub value: String,
    /// Number of whole-token occurrences.
    pub whole: usize,
    /// Insertion-ordered `(compound_token, count)` pairs for prefix occurrences.
    pub prefix_tokens: Vec<(String, usize)>,
}

impl PrefixCounts {
    fn record_prefix(&mut self, token: String) {
        if let Some((_, count)) = self.prefix_tokens.iter_mut().find(|(t, _)| *t == token) {
            *count += 1;
        } else {
            self.prefix_tokens.push((token, 1));
        }
    }

    fn merge(&mut self, other: Self) {
        self.whole += other.whole;
        for (token, n) in other.prefix_tokens {
            if let Some((_, count)) = self.prefix_tokens.iter_mut().find(|(t, _)| *t == token) {
                *count += n;
            } else {
                self.prefix_tokens.push((token, n));
            }
        }
    }
}

fn root_control_set() -> BTreeSet<String> {
    ROOT_CONTROL.iter().map(|s| (*s).to_owned()).collect()
}

fn is_excluded(rel: &Path, rules: &Rules) -> bool {
    let posix = rel.to_string_lossy().replace('\\', "/");
    if rules.exclude_files.contains(&posix) {
        return true;
    }
    posix
        .split('/')
        .any(|part| rules.exclude_dirs.contains(part))
}

fn press_dirs(files: &[PathBuf]) -> BTreeSet<String> {
    let mut dirs = BTreeSet::new();
    for rel in files {
        let posix = rel.to_string_lossy().replace('\\', "/");
        let parts: Vec<&str> = posix.split('/').collect();
        for i in 0..parts.len().saturating_sub(1) {
            if parts[i] == "press" {
                dirs.insert(parts[..=i].join("/"));
            }
        }
    }
    dirs
}

fn control_press_dirs(target: &Path, directories: &BTreeSet<String>) -> BTreeSet<String> {
    directories
        .iter()
        .filter(|dir| {
            CONTROL_MARKERS
                .iter()
                .any(|marker| target.join(dir.as_str()).join(marker).is_file())
        })
        .cloned()
        .collect()
}

/// Return sorted `press/` directories that carry no control marker file.
pub fn stray_press_dirs(
    target: &Path,
    snapshot: Option<&SurfaceSnapshot>,
) -> Result<Vec<String>, SafetyError> {
    let owned_snap;
    let snap = match snapshot {
        Some(s) => s,
        None => {
            owned_snap = capture_surface_snapshot(target)?;
            &owned_snap
        }
    };
    let mut directories = press_dirs(&listed_paths(snap));
    if target.join("press").is_dir() {
        directories.insert("press".to_owned());
    }
    let controls = control_press_dirs(target, &directories);
    Ok(directories.difference(&controls).cloned().collect())
}

fn validate_rewrite_snapshot(
    target: &Path,
    snapshot: &SurfaceSnapshot,
    rules: &Rules,
) -> Result<(), SafetyError> {
    let rc = root_control_set();
    for entry in &snapshot.entries {
        let posix = entry.rel_posix();
        if rc.contains(&posix) || is_excluded(&entry.rel, rules) {
            continue;
        }
        let unscannable = entry.worktree_kind == WorktreeKind::Other
            || (entry.worktree_kind == WorktreeKind::Directory
                && entry.index_kind != Some(IndexKind::Gitlink));
        if !unscannable {
            continue;
        }
        if entry.worktree_kind == WorktreeKind::Other
            && entry.index_kind != Some(IndexKind::Gitlink)
        {
            assert_ancestors_real(&target.join(&entry.rel), target)?;
        }
        return Err(SafetyError::Violation {
            detail: format!(
                "unscannable worktree entry must be resolved before rebrand: \
                 {posix} ({})",
                entry.worktree_kind.as_str()
            ),
        });
    }
    Ok(())
}

fn entry_to_path_entry(entry: &SurfaceEntry) -> PathEntry {
    let kind = if entry.worktree_kind == WorktreeKind::Symlink {
        PathEntryKind::Symlink
    } else if entry.worktree_kind == WorktreeKind::File {
        PathEntryKind::File
    } else if entry.index_kind == Some(IndexKind::Gitlink)
        && matches!(
            entry.worktree_kind,
            WorktreeKind::Directory | WorktreeKind::Missing
        )
    {
        PathEntryKind::Gitlink
    } else {
        PathEntryKind::Unscannable
    };
    PathEntry {
        rel: entry.rel.clone(),
        kind,
    }
}

pub(crate) fn copy_paths_from_snapshot(snapshot: &SurfaceSnapshot) -> Vec<PathEntry> {
    let mut entries: Vec<PathEntry> = select_copy_entries(snapshot)
        .into_iter()
        .filter(|entry| {
            !entry
                .rel
                .components()
                .any(|c| c.as_os_str() == std::ffi::OsStr::new(".git"))
        })
        .map(|entry| entry_to_path_entry(&entry))
        .collect();
    entries.sort_by_key(PathEntry::rel_posix);
    entries
}

/// Present Git-listed nodes plus opaque gitlink placeholders, sorted by POSIX path.
pub fn copy_paths(target: &Path) -> Result<Vec<PathEntry>, SafetyError> {
    let snapshot = capture_surface_snapshot(target)?;
    Ok(copy_paths_from_snapshot(&snapshot))
}

/// All non-excluded tracked + untracked content candidate files (and symlinks) under `target`.
pub fn iter_target_files(target: &Path, rules: &Rules) -> Result<Vec<PathBuf>, SafetyError> {
    let snapshot = capture_surface_snapshot(target)?;
    let rc = root_control_set();
    let mut entries =
        select_content_rewrite_entries(&snapshot, &rules.exclude_files, &rules.exclude_dirs, &rc);
    let symlinks = select_rename_entries(&snapshot, &rules.exclude_files, &rules.exclude_dirs, &rc)
        .into_iter()
        .filter(|e| e.worktree_kind == WorktreeKind::Symlink);
    entries.extend(symlinks);
    entries.sort_by_key(SurfaceEntry::rel_posix);
    Ok(entries.into_iter().map(|e| target.join(e.rel)).collect())
}

/// Files eligible for content/path rewrite (alias for [`iter_target_files`]).
pub fn rewrite_paths(target: &Path, rules: &Rules) -> Result<Vec<PathBuf>, SafetyError> {
    iter_target_files(target, rules)
}

pub(crate) fn scan_paths_from_snapshot(
    snapshot: &SurfaceSnapshot,
    rules: &Rules,
    renamed: &[(String, String)],
) -> Result<Vec<PathEntry>, SubstitutionError> {
    let rename_map: BTreeMap<String, String> = renamed.iter().cloned().collect();
    let exempt_lockfiles: BTreeSet<String> = exempt_regenerated_paths(rules, &rename_map)?
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    let rc = root_control_set();
    let selected = select_verifier_entries(snapshot, &rules.verify_ignore, &rc, &exempt_lockfiles);
    Ok(selected.iter().map(entry_to_path_entry).collect())
}

/// Verifier scan candidates: `copy_paths` minus `ROOT_CONTROL`, exempt regenerated lockfiles, and `verify_ignore`.
pub fn scan_paths(
    target: &Path,
    rules: &Rules,
    renamed: &[(String, String)],
) -> Result<Vec<PathEntry>, SubstitutionError> {
    let snapshot = capture_surface_snapshot(target)?;
    scan_paths_from_snapshot(&snapshot, rules, renamed)
}

fn raw_replacement_pairs(
    source: &Identity,
    dest: &Identity,
    display_form_names: &[String],
) -> Vec<(String, String, String)> {
    let src: BTreeMap<&str, String> = source.as_ordered_fields().into_iter().collect();
    let dst: BTreeMap<&str, String> = dest.as_ordered_fields().into_iter().collect();
    let mut pairs: Vec<(String, String, String)> = Vec::new();
    for (k, sv) in source.as_ordered_fields() {
        if k == "display_name" {
            continue;
        }
        if let Some(dv) = dst.get(k)
            && *dv != sv
        {
            pairs.push((k.to_owned(), sv, dv.clone()));
        }
    }
    if let (Some(sd), Some(dd)) = (src.get("display_name"), dst.get("display_name")) {
        let sf = display_forms(sd);
        let df = display_forms(dd);
        for form in display_form_names {
            if let (Some(sv), Some(dv)) = (sf.get(form), df.get(form))
                && sv != dv
            {
                pairs.push((format!("display_name_{form}"), sv.to_owned(), dv.to_owned()));
            }
        }
    }
    pairs.extend(cargo_name_pairs(source, dest));
    pairs.extend(cargo_bin_env_pairs(source, dest));

    let mut display_seen = BTreeSet::new();
    let mut coalesced = Vec::with_capacity(pairs.len());
    for (tag, cur, repl) in pairs {
        if tag.starts_with("display_name_") && !display_seen.insert(cur.clone()) {
            continue;
        }
        coalesced.push((tag, cur, repl));
    }
    coalesced.sort_by_key(|(tag, cur, _)| (std::cmp::Reverse(cur.len()), exact_name_rank(tag)));
    coalesced
}

type PipelineInputs = (
    Vec<PipelineCandidate>,
    BTreeMap<String, (String, String, String)>,
    BTreeMap<String, (ReplaceRule, String, String)>,
);

fn pipeline_inputs(
    source: &Identity,
    dest: &Identity,
    rules: &Rules,
) -> Result<PipelineInputs, ValidationError> {
    let mut pair_by_id = BTreeMap::new();
    let mut rule_by_id = BTreeMap::new();
    let mut candidates = Vec::new();

    for (idx, rule) in rules.replace.iter().enumerate() {
        let decl_idx = idx + 1;
        let frm = render_replace_pattern(&rule.pattern, source)?;
        let to = render_replace_pattern(&rule.pattern, dest)?;
        if frm == to {
            continue;
        }
        let row_id = format!("replace:{decl_idx}");
        rule_by_id.insert(row_id.clone(), (rule.clone(), frm.clone(), to.clone()));
        let mut surfaces = BTreeSet::new();
        if rule.content {
            surfaces.insert("content".to_owned());
        }
        if rule.paths {
            surfaces.insert("path".to_owned());
            surfaces.insert("symlink".to_owned());
        }
        candidates.push(PipelineCandidate {
            row_id,
            from_value: frm,
            to_value: to,
            rewrite_surfaces: surfaces,
            matcher: MatcherSpec {
                algorithm: MatcherKind::Literal,
                identity_field: None,
                substring: false,
            },
            files: rule.files.clone(),
            provenance: vec![format!(
                "replace[{decl_idx}] pattern={} reason={}",
                py_repr(&rule.pattern),
                py_repr(&rule.reason)
            )],
            ambiguity_family: None,
        });
    }

    let split_declared: Vec<&str> = rules.cargo_split.iter().map(|s| s.role.as_str()).collect();
    let split_roles = cargo_split_roles(source, dest, split_declared);
    let split_sources: BTreeSet<&str> = source
        .cargo_names
        .iter()
        .filter(|(role, _)| split_roles.contains(role.as_str()))
        .map(|(_, name)| name.as_str())
        .collect();
    let raw_pairs: Vec<(String, String, String)> =
        raw_replacement_pairs(source, dest, &rules.display_forms)
            .into_iter()
            .filter(|(tag, cur, _)| {
                !(tag == "package_name" && split_sources.contains(cur.as_str()))
            })
            .collect();

    let mut provenance_by_values: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    for (tag, cur, repl) in &raw_pairs {
        provenance_by_values
            .entry((cur.clone(), repl.clone()))
            .or_default()
            .push(format!("identity:{tag}"));
    }

    for (idx, pair) in raw_pairs.into_iter().enumerate() {
        let (tag, cur, repl) = pair;
        let row_id = format!("identity:{}:{tag}", idx + 1);
        let mut identity_surfaces = BTreeSet::from(["content".to_owned()]);
        if pair_renames_paths(&tag, &cur, &repl) {
            identity_surfaces.insert("path".to_owned());
        }
        if !tag.starts_with("display_name_") {
            identity_surfaces.insert("symlink".to_owned());
        }
        let prov = provenance_by_values
            .get(&(cur.clone(), repl.clone()))
            .cloned()
            .unwrap_or_default();
        let ambiguity_family = tag
            .starts_with("display_name_")
            .then(|| "display_name".to_owned());
        let matcher = MatcherSpec {
            algorithm: MatcherKind::Conservative,
            identity_field: Some(tag.clone()),
            substring: rules.substring_rewrite_fields.contains(&tag),
        };
        pair_by_id.insert(row_id.clone(), (tag, cur.clone(), repl.clone()));
        candidates.push(PipelineCandidate {
            row_id,
            from_value: cur,
            to_value: repl,
            rewrite_surfaces: identity_surfaces,
            matcher,
            files: Vec::new(),
            provenance: prov,
            ambiguity_family,
        });
    }

    Ok((candidates, pair_by_id, rule_by_id))
}

type ValidatedReplacements = (
    Vec<(String, String, String)>,
    Vec<(ReplaceRule, String, String)>,
);

fn validated_replacements(
    source: &Identity,
    dest: &Identity,
    rules: &Rules,
) -> Result<ValidatedReplacements, ValidationError> {
    let (candidates, pair_by_id, rule_by_id) = pipeline_inputs(source, dest, rules)?;
    let mut destination_values: BTreeMap<String, String> = dest
        .as_ordered_fields()
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
    if let Some(display) = destination_values.remove("display_name") {
        let rendered = display_forms(&display);
        for form in &rules.display_forms {
            if let Some(val) = rendered.get(form) {
                destination_values.insert(format!("display_name_{form}"), val.to_owned());
            }
        }
    }
    for (field, value) in cargo_field_values(dest) {
        destination_values.insert(field, value);
    }
    let stability_sinks: Vec<StabilitySink> = destination_values
        .into_iter()
        .map(|(field, value)| StabilitySink {
            sink_id: format!("destination:{field}"),
            value,
            provenance: vec![format!("destination identity field:{field}")],
        })
        .collect();
    let normalized = validate_pipeline(&candidates, None, &BTreeSet::new(), &stability_sinks, &[])?;
    let pairs = normalized
        .iter()
        .filter_map(|item| pair_by_id.get(&item.row_id).cloned())
        .collect();
    let rendered = normalized
        .iter()
        .filter_map(|item| rule_by_id.get(&item.row_id).cloned())
        .collect();
    Ok((pairs, rendered))
}

/// Return normalized identity `(field, from, to)` triples after shared pipeline validation.
pub fn replacement_pairs(
    source: &Identity,
    dest: &Identity,
    display_form_names: Option<&[String]>,
) -> Result<Vec<(String, String, String)>, ValidationError> {
    let mut rules = Rules::default();
    if let Some(forms) = display_form_names {
        rules.display_forms = forms.to_vec();
    } else {
        rules.display_forms = DISPLAY_FORM_NAMES.iter().map(|s| (*s).to_owned()).collect();
    }
    let (pairs, _) = validated_replacements(source, dest, &rules)?;
    let mut deduped = Vec::new();
    let mut seen_values = BTreeSet::new();
    for pair in pairs {
        if seen_values.insert((pair.1.clone(), pair.2.clone())) {
            deduped.push(pair);
        }
    }
    Ok(deduped)
}

/// Return normalized declared `[[replace]]` `(rule, from, to)` triples after shared validation.
pub fn rendered_replace_rules(
    rules: &Rules,
    source: &Identity,
    dest: &Identity,
) -> Result<Vec<(ReplaceRule, String, String)>, ValidationError> {
    let (_, rendered) = validated_replacements(source, dest, rules)?;
    Ok(rendered)
}

fn read_text_cached(
    cache: &super::safety::DirFdCache,
    target: &Path,
    rel: &Path,
    expected_kind: Option<WorktreeKind>,
) -> Result<Option<String>, SafetyError> {
    if expected_kind == Some(WorktreeKind::Symlink) {
        let _ = cache.readlink_nofollow(rel)?;
        return Ok(None);
    }
    match cache.read_regular_nofollow(rel) {
        Ok(bytes) => Ok(String::from_utf8(bytes).ok()),
        Err(SafetyError::NonRegularFile { .. }) => {
            if expected_kind == Some(WorktreeKind::File) {
                return Err(SafetyError::Violation {
                    detail: format!(
                        "selected regular file changed before read: {}",
                        target.join(rel).display()
                    ),
                });
            }
            let _ = cache.readlink_nofollow(rel)?;
            Ok(None)
        }
        Err(SafetyError::Io { .. } | SafetyError::NotFound { .. }) => {
            if expected_kind == Some(WorktreeKind::File) {
                return Err(SafetyError::Violation {
                    detail: format!(
                        "selected regular file changed before read: {}",
                        target.join(rel).display()
                    ),
                });
            }
            Ok(None)
        }
        Err(err) => Err(err),
    }
}

fn rename_covered_paths(steps: &[RenameStep]) -> BTreeSet<String> {
    let mut covered = BTreeSet::new();
    for step in steps {
        covered.extend(step.source_entries.iter().cloned());
        for (path, kind) in &step.closure {
            if *kind != WorktreeKind::Directory {
                covered.insert(path.clone());
            }
        }
    }
    covered
}

/// Plan-time non-fatal advisory (spec E5(a)): flag top-level directories whose
/// tracked files are all rewritten without any `[[remove]]`/`[[reset]]`/`verify_ignore`.
#[must_use]
pub fn removal_coverage_warnings(
    rules: &Rules,
    source: &Identity,
    rewrite_paths: &BTreeSet<String>,
    tracked_paths: &BTreeSet<String>,
) -> Vec<String> {
    let mut by_dir: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for path in tracked_paths {
        if let Some((head, _)) = path.split_once('/') {
            by_dir
                .entry(head.to_owned())
                .or_default()
                .push(path.clone());
        }
    }
    let mut declared_dirs: BTreeSet<String> = BTreeSet::new();
    for rule in &rules.remove {
        if let Some((head, _)) = rule.file.split_once('/') {
            declared_dirs.insert(head.to_owned());
        }
    }
    for rule in &rules.reset {
        if let Some((head, _)) = rule.file.split_once('/') {
            declared_dirs.insert(head.to_owned());
        }
    }
    for rule in &rules.remove_dirs {
        let head = rule
            .dir
            .split_once('/')
            .map_or(rule.dir.as_str(), |(h, _)| h);
        declared_dirs.insert(head.to_owned());
    }

    let mut warnings = Vec::new();
    for (dirname, mut files) in by_dir {
        if matches!(
            dirname.as_str(),
            "src" | "tests" | "crates" | "examples" | "benches" | ".config" | "ci"
        ) || dirname == source.package_name
        {
            continue;
        }
        if declared_dirs.contains(&dirname) || rules.verify_ignore.contains(&dirname) {
            continue;
        }
        files.sort();
        if files.iter().all(|f| rewrite_paths.contains(f)) {
            let mut lines = vec![format!(
                "warning: {} tracked files under {}/ will be rewritten to the new identity \
                 and no rule removes or resets them \u{2014} declare [[remove]] or [rules] \
                 verify_ignore if this is template history",
                files.len(),
                printable_or_repr(&dirname)
            )];
            for path in files.iter().take(COVERAGE_WARNING_PATH_CAP) {
                lines.push(format!("  {}", printable_or_repr(path)));
            }
            if files.len() > COVERAGE_WARNING_PATH_CAP {
                lines.push(format!(
                    "  and {} more",
                    files.len() - COVERAGE_WARNING_PATH_CAP
                ));
            }
            warnings.push(lines.join("\n"));
        }
    }
    warnings
}

fn prefix_check_fields(table: &SubstitutionTable, rules: &Rules) -> BTreeMap<String, String> {
    let mut fields = BTreeMap::new();
    for row in &table.rows {
        if !row.rewrite_surfaces.contains(&Surface::Content) {
            continue;
        }
        for prov in &row.provenance {
            if matches!(
                prov.kind,
                ProvenanceKind::Identity | ProvenanceKind::DisplayForm
            ) && prov.name != "app_name"
                && prov.name != "app_name_upper"
                && !rules.substring_rewrite_fields.contains(&prov.name)
            {
                fields.insert(prov.name.clone(), row.from_value.clone());
            }
        }
    }
    fields
}

fn tally_prefix_occurrences(
    text: &str,
    fields: &BTreeMap<String, String>,
    counts: &mut BTreeMap<String, PrefixCounts>,
    keep_names: &[String],
) -> Result<(), ValidationError> {
    if !fields
        .values()
        .any(|value| !value.is_empty() && text.contains(value.as_str()))
    {
        return Ok(());
    }
    let kept = kept_spans(text, keep_names);
    for (field_name, value) in fields {
        if !value.is_empty() && !text.contains(value.as_str()) {
            continue;
        }
        let Some(tally) = counts.get_mut(field_name) else {
            continue;
        };
        for (start, end) in find_token_spans(text, field_name, value)? {
            if !kept.is_empty() && outside_kept(&[(start, end)], &kept).is_empty() {
                continue;
            }
            match classify_occurrence(text, (start, end)) {
                OccurrenceKind::Prefix(token) => tally.record_prefix(token),
                OccurrenceKind::Whole => tally.whole += 1,
            }
        }
    }
    Ok(())
}

/// Plan-time non-fatal advisory (spec E9(b)): flag fields occurring only as prefixes.
#[must_use]
pub fn prefix_only_warnings(counts: &BTreeMap<String, PrefixCounts>) -> Vec<String> {
    let mut warnings = Vec::new();
    for (field_name, tally) in counts {
        if tally.whole != 0 || tally.prefix_tokens.is_empty() {
            continue;
        }
        // Highest count wins; ties keep earliest insertion order (matching Python Counter.most_common).
        let mut best_token = &tally.prefix_tokens[0].0;
        let mut best_count = tally.prefix_tokens[0].1;
        let mut places = 0usize;
        for (tok, count) in &tally.prefix_tokens {
            places += *count;
            if *count > best_count {
                best_count = *count;
                best_token = tok;
            }
        }
        warnings.push(format!(
            "warning: {field_name} {} occurs only as a prefix of {} ({places} places); \
             if the template was renamed, update press/press-source.toml",
            py_repr(&tally.value),
            py_repr(best_token)
        ));
    }
    warnings
}

/// Resolve what [`apply`] would do against `target`; executes nothing.
pub fn build_plan(
    target: &Path,
    source: &Identity,
    dest: &Identity,
    rules: &Rules,
) -> Result<Plan, SubstitutionError> {
    build_plan_with_snapshot(target, source, dest, rules, None)
}

/// Resolve what [`apply`] would do against `target`, optionally reusing an already-verified
/// [`SurfaceSnapshot`] to avoid redundant Git inventory passes.
pub fn build_plan_with_snapshot(
    target: &Path,
    source: &Identity,
    dest: &Identity,
    rules: &Rules,
    snapshot: Option<&SurfaceSnapshot>,
) -> Result<Plan, SubstitutionError> {
    source.validate()?;
    dest.validate()?;
    let owned_snapshot;
    let snapshot = match snapshot {
        Some(existing) => existing,
        None => {
            owned_snapshot = capture_surface_snapshot(target)?;
            &owned_snapshot
        }
    };
    tracing::debug!(entries = snapshot.entries.len(), "planning the rename");
    validate_rewrite_snapshot(target, snapshot, rules)?;
    let table = compile_substitution_table(source, dest, rules, snapshot, Some(target))?;
    let mut plan = Plan {
        stray_press_dirs: stray_press_dirs(target, Some(snapshot))?,
        rendered_rules: declared_rule_triples(&table)?,
        ..Plan::default()
    };

    let rc = root_control_set();
    let content_entries =
        select_content_rewrite_entries(snapshot, &rules.exclude_files, &rules.exclude_dirs, &rc);
    let prefix_fields = prefix_check_fields(&table, rules);
    let mut prefix_counts: BTreeMap<String, PrefixCounts> = prefix_fields
        .iter()
        .map(|(k, v)| {
            (
                k.clone(),
                PrefixCounts {
                    value: v.clone(),
                    whole: 0,
                    prefix_tokens: Vec::new(),
                },
            )
        })
        .collect();

    let cache = super::safety::DirFdCache::open(target)?;
    let process_chunk = |chunk: &[SurfaceEntry]| -> Result<
        (Vec<PlanItem>, BTreeMap<String, PrefixCounts>),
        SubstitutionError,
    > {
        let mut local_items = Vec::new();
        let mut local_counts: BTreeMap<String, PrefixCounts> = prefix_fields
            .iter()
            .map(|(k, v)| {
                (
                    k.clone(),
                    PrefixCounts {
                        value: v.clone(),
                        whole: 0,
                        prefix_tokens: Vec::new(),
                    },
                )
            })
            .collect();
        for entry in chunk {
            let rel_posix = entry.rel_posix();
            if let Some(text) =
                read_text_cached(&cache, target, &entry.rel, Some(entry.worktree_kind))?
            {
                if entry.tracked {
                    tally_prefix_occurrences(
                        &text,
                        &prefix_fields,
                        &mut local_counts,
                        &table.keep_names,
                    )?;
                }
                let (_, changed_rows) = rewrite_file_cow(
                    table.rows.iter().filter(|row| {
                        row.rewrite_surfaces.contains(&Surface::Content)
                            && row_matches_scope(row, &rel_posix)
                    }),
                    &text,
                    &table.keep_names,
                )?;
                for row in changed_rows {
                    let prov = &row.provenance[0];
                    let detail = if prov.kind == ProvenanceKind::ReplaceRule {
                        format!(
                            "rule {} -> {}",
                            py_repr(&row.from_value),
                            py_repr(&row.to_value)
                        )
                    } else {
                        format!("fields=[{}]", py_repr(&prov.name))
                    };
                    local_items.push(PlanItem {
                        kind: PlanItemKind::Replace,
                        path: rel_posix.clone(),
                        detail,
                    });
                }
            }
        }
        Ok((local_items, local_counts))
    };

    let workers = super::safety::parallel_worker_count(content_entries.len());
    if workers <= 1 {
        let (items, counts) = process_chunk(&content_entries)?;
        plan.items.extend(items);
        prefix_counts = counts;
    } else {
        let chunk_size = content_entries.len().div_ceil(workers);
        let chunk_results: Vec<Result<_, SubstitutionError>> = std::thread::scope(|scope| {
            let handles: Vec<_> = content_entries
                .chunks(chunk_size)
                .map(|chunk| scope.spawn(move || process_chunk(chunk)))
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join().unwrap_or_else(|_| {
                        Err(SafetyError::Violation {
                            detail: "build_plan worker panicked".to_owned(),
                        }
                        .into())
                    })
                })
                .collect()
        });
        for chunk_res in chunk_results {
            let (items, local_counts) = chunk_res?;
            plan.items.extend(items);
            for (k, v) in local_counts {
                if let Some(total) = prefix_counts.get_mut(&k) {
                    total.merge(v);
                }
            }
        }
    }

    plan.prefix_warnings = prefix_only_warnings(&prefix_counts);
    for step in &table.rename_plan.steps {
        plan.items.push(PlanItem {
            kind: PlanItemKind::Rename,
            path: step.old_prefix.clone(),
            detail: format!("\u{2192} {}", step.new_prefix),
        });
    }
    plan.renames = table.rename_plan.as_mapping();

    let tracked = tracked_path_strings(snapshot);
    let mut covered_rewrite_paths: BTreeSet<String> = plan
        .items
        .iter()
        .filter(|item| item.kind == PlanItemKind::Replace)
        .map(|item| item.path.clone())
        .collect();
    for path in rename_covered_paths(&table.rename_plan.steps) {
        if tracked.contains(&path) {
            covered_rewrite_paths.insert(path);
        }
    }
    plan.removal_warnings =
        removal_coverage_warnings(rules, source, &covered_rewrite_paths, &tracked);
    plan.table = Some(table);
    Ok(plan)
}

fn preflight_source_prefixes_from_plan(plan: &RenamePlan) -> Vec<String> {
    let mut source_prefixes = Vec::with_capacity(plan.steps.len());
    let mut prior_steps: Vec<(&str, &str)> = Vec::with_capacity(plan.steps.len());
    for step in &plan.steps {
        let mut source_prefix = step.old_prefix.clone();
        for &(old, new) in prior_steps.iter().rev() {
            if source_prefix == new {
                source_prefix = old.to_owned();
            } else if source_prefix.starts_with(new)
                && source_prefix.as_bytes().get(new.len()) == Some(&b'/')
            {
                source_prefix = format!("{old}{}", &source_prefix[new.len()..]);
            }
        }
        source_prefixes.push(source_prefix);
        prior_steps.push((step.old_prefix.as_str(), step.new_prefix.as_str()));
    }
    source_prefixes
}

fn preflight_source_prefixes_from_map(
    renames: &BTreeMap<String, String>,
) -> Result<Vec<String>, ValidationError> {
    let reverse: BTreeMap<String, String> = renames
        .iter()
        .map(|(old, new)| (new.clone(), old.clone()))
        .collect();
    renames
        .keys()
        .map(|old| translate_path(old, &reverse))
        .collect()
}

/// Probe planned rename filesystems for atomic no-replace capability.
pub fn preflight_rename_noreplace(
    target: &Path,
    plan: &RenamePlan,
    allow_unsafe: bool,
    operational: bool,
) -> Result<RenamePreflight, SafetyError> {
    preflight_rename_prefixes(
        target,
        &preflight_source_prefixes_from_plan(plan),
        allow_unsafe,
        operational,
    )
}

/// Probe planned rename filesystems from a raw rename mapping.
pub fn preflight_rename_noreplace_map(
    target: &Path,
    renames: &BTreeMap<String, String>,
    allow_unsafe: bool,
    operational: bool,
) -> Result<RenamePreflight, SubstitutionError> {
    let prefixes = preflight_source_prefixes_from_map(renames)?;
    Ok(preflight_rename_prefixes(
        target,
        &prefixes,
        allow_unsafe,
        operational,
    )?)
}

fn preflight_rename_prefixes(
    target: &Path,
    source_prefixes: &[String],
    allow_unsafe: bool,
    operational: bool,
) -> Result<RenamePreflight, SafetyError> {
    let mut checked_devices = BTreeSet::new();
    let mut unsafe_devices = BTreeSet::new();
    let mut problems = Vec::new();
    for old in source_prefixes {
        let safe_old = SafeRelPath::new(old)?;
        let source = target.join(safe_old.as_posix());
        assert_ancestors_real(&source, target)?;
        let parent = source.parent().unwrap_or(target);
        let device = file_identity_nofollow(parent)?.dev;
        if !checked_devices.insert(device) {
            continue;
        }
        let check = if operational {
            #[cfg(any(
                target_os = "linux",
                target_os = "macos",
                target_os = "ios",
                target_os = "windows"
            ))]
            {
                require_rename_noreplace_support(&source)
            }
            #[cfg(not(any(
                target_os = "linux",
                target_os = "macos",
                target_os = "ios",
                target_os = "windows"
            )))]
            {
                require_rename_noreplace_host_support()
            }
        } else {
            require_rename_noreplace_host_support()
        };
        if let Err(err) = check {
            if matches!(err, SafetyError::AtomicRenameUnavailable { .. }) && allow_unsafe {
                unsafe_devices.insert(device);
                problems.push(err.to_string());
            } else {
                return Err(err);
            }
        }
    }
    Ok(RenamePreflight {
        checked_devices,
        unsafe_devices,
        problems,
        operational,
    })
}

/// Pure POSIX relative path from directory `start` (`""` or `"."` for root) to `target`.
#[must_use]
pub(crate) fn posix_relpath(target: &str, start: &str) -> String {
    let target_parts: Vec<&str> = target
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    let start_parts: Vec<&str> = start
        .split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    let common = target_parts
        .iter()
        .zip(start_parts.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let mut rel: Vec<&str> = vec![".."; start_parts.len() - common];
    rel.extend_from_slice(&target_parts[common..]);
    if rel.is_empty() {
        ".".to_owned()
    } else {
        rel.join("/")
    }
}

fn apply_replacements(
    target: &Path,
    table: &SubstitutionTable,
    rules: &Rules,
    report: &mut ApplyReport,
    fsync: FsyncPolicy,
) -> Result<(), SubstitutionError> {
    let snapshot = SurfaceSnapshot {
        entries: table.rename_plan.source_entries.clone(),
        visibility_inputs: table.rename_plan.visibility_inputs.clone(),
        git_config_inputs: Vec::new(),
        git_config_effective_sha256: String::new(),
        git_config_include_paths: Vec::new(),
    };
    let rc = root_control_set();
    let mut entries =
        select_content_rewrite_entries(&snapshot, &rules.exclude_files, &rules.exclude_dirs, &rc);
    let symlinks = select_rename_entries(&snapshot, &rules.exclude_files, &rules.exclude_dirs, &rc)
        .into_iter()
        .filter(|e| e.worktree_kind == WorktreeKind::Symlink);
    entries.extend(symlinks);
    entries.sort_by_key(SurfaceEntry::rel_posix);

    let cache = super::safety::DirFdCache::open(target)?;
    enum RewriteOutcome {
        Unchanged,
        Skipped(String),
        Modified {
            rel_path: PathBuf,
            rel_posix: String,
            original_text: String,
            new_text: String,
        },
    }
    let eval_entry = |entry: &SurfaceEntry| -> Result<RewriteOutcome, SubstitutionError> {
        let rel = entry.rel_posix();
        let Some(text) = read_text_cached(&cache, target, &entry.rel, Some(entry.worktree_kind))?
        else {
            let path = target.join(&entry.rel);
            let kind = if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
                "symlink"
            } else {
                "binary"
            };
            return Ok(RewriteOutcome::Skipped(format!("replace {rel} ({kind})")));
        };
        let (new_text, _) = rewrite_file_cow(
            table.rows.iter().filter(|row| {
                row.rewrite_surfaces.contains(&Surface::Content) && row_matches_scope(row, &rel)
            }),
            &text,
            &table.keep_names,
        )?;
        if new_text.as_ref() != text {
            let new_text = new_text.into_owned();
            Ok(RewriteOutcome::Modified {
                rel_path: entry.rel.clone(),
                rel_posix: rel,
                original_text: text,
                new_text,
            })
        } else {
            Ok(RewriteOutcome::Unchanged)
        }
    };
    let write_outcome = |outcome: RewriteOutcome,
                         verify_unchanged: bool,
                         report: &mut ApplyReport|
     -> Result<(), SubstitutionError> {
        match outcome {
            RewriteOutcome::Unchanged => {}
            RewriteOutcome::Skipped(msg) => report.skipped.push(msg),
            RewriteOutcome::Modified {
                rel_path,
                rel_posix,
                original_text,
                new_text,
            } => {
                if verify_unchanged
                    && cache.read_regular_nofollow(&rel_path)?.as_slice()
                        != original_text.as_bytes()
                {
                    return Err(SafetyError::Violation {
                        detail: format!("replace source changed during apply: {rel_posix}"),
                    }
                    .into());
                }
                let path = target.join(&rel_path);
                let mode = file_mode_for_restore(&lstat_io(&path, "lstat before write")?);
                let safe_rel = SafeRelPath::from_os_path(&rel_path)?;
                safe_write_with_sync(
                    target,
                    &safe_rel,
                    new_text.as_bytes(),
                    HardlinkPolicy::AllowHardlinks,
                    fsync,
                )?;
                chmod_nofollow(&path, mode)?;
                report.replaced.push(rel_posix);
            }
        }
        Ok(())
    };

    let workers = super::safety::parallel_worker_count(entries.len());
    if workers <= 1 {
        for entry in &entries {
            write_outcome(eval_entry(entry)?, false, report)?;
        }
    } else {
        let eval_chunk =
            |chunk: &[SurfaceEntry]| -> Result<Vec<RewriteOutcome>, SubstitutionError> {
                let mut out = Vec::with_capacity(chunk.len());
                for entry in chunk {
                    out.push(eval_entry(entry)?);
                }
                Ok(out)
            };
        let chunk_size = entries.len().div_ceil(workers);
        let chunk_results: Vec<Result<Vec<RewriteOutcome>, SubstitutionError>> =
            std::thread::scope(|scope| {
                let handles: Vec<_> = entries
                    .chunks(chunk_size)
                    .map(|chunk| scope.spawn(move || eval_chunk(chunk)))
                    .collect();
                handles
                    .into_iter()
                    .map(|h| {
                        h.join().unwrap_or_else(|_| {
                            Err(SafetyError::Violation {
                                detail: "apply_replacements worker panicked".to_owned(),
                            }
                            .into())
                        })
                    })
                    .collect()
            });
        for res in chunk_results {
            for outcome in res? {
                write_outcome(outcome, true, report)?;
            }
        }
    }
    Ok(())
}

fn apply_planned_renames(
    target: &Path,
    plan: &RenamePlan,
    report: &mut ApplyReport,
    rename_preflight: &RenamePreflight,
) -> Result<(), SafetyError> {
    let mut executed = BTreeSet::new();
    for step in &plan.steps {
        let missing: Vec<&str> = step
            .predecessor_step_ids
            .iter()
            .filter(|pred| !executed.contains(pred.as_str()))
            .map(String::as_str)
            .collect();
        if !missing.is_empty() {
            report.skipped.push(format!(
                "rename {} (predecessor did not execute: {})",
                step.old_prefix,
                missing.join(", ")
            ));
            continue;
        }
        let old = &step.old_prefix;
        let new = &step.new_prefix;
        let src = target.join(old);
        let dst = target.join(new);
        if let Ok(meta) = fs::symlink_metadata(&dst) {
            let kind = if is_reparse_or_symlink(&meta) {
                "symlink"
            } else {
                "exists"
            };
            report
                .skipped
                .push(format!("rename {old} (destination {kind})"));
            continue;
        }
        assert_ancestors_real(&dst, target)?;
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).map_err(|err| SafetyError::Io {
                context: format!("create rename destination parent {}", parent.display()),
                source: err,
            })?;
        }
        assert_ancestors_real(&src, target)?;
        let current = fs::symlink_metadata(&src).map_err(|_| SafetyError::Violation {
            detail: format!(
                "rename source changed after capture: {old} (expected {})",
                step.expected_kind.as_str()
            ),
        })?;
        let ft = current.file_type();
        let current_kind = if is_reparse_or_symlink(&current) {
            WorktreeKind::Symlink
        } else if ft.is_file() {
            WorktreeKind::File
        } else if ft.is_dir() {
            WorktreeKind::Directory
        } else {
            WorktreeKind::Other
        };
        if current_kind != step.expected_kind {
            return Err(SafetyError::Violation {
                detail: format!(
                    "rename source changed after capture: {old} (expected {}, found {})",
                    step.expected_kind.as_str(),
                    current_kind.as_str()
                ),
            });
        }
        let src_parent = src.parent().unwrap_or(target);
        let device = file_identity_nofollow(src_parent)?.dev;
        if !rename_preflight.checked_devices.contains(&device) {
            return Err(SafetyError::Violation {
                detail: "rename filesystem changed after capability preflight".to_owned(),
            });
        }
        let res = if rename_preflight.unsafe_devices.contains(&device) {
            rename_noreplace_best_effort(&src, &dst)
        } else {
            #[cfg(any(
                target_os = "linux",
                target_os = "macos",
                target_os = "ios",
                target_os = "windows"
            ))]
            {
                rename_noreplace(&src, &dst)
            }
            #[cfg(not(any(
                target_os = "linux",
                target_os = "macos",
                target_os = "ios",
                target_os = "windows"
            )))]
            {
                rename_noreplace_best_effort(&src, &dst)
            }
        };
        match res {
            Ok(()) => {}
            Err(SafetyError::FileExists { .. }) => {
                return Err(SafetyError::Violation {
                    detail: format!("rename destination appeared after validation: {new}"),
                });
            }
            Err(err) => return Err(err),
        }
        report.renamed.push((old.clone(), new.clone()));
        report.executed_rename_step_ids.push(step.step_id.clone());
        executed.insert(step.step_id.clone());
    }
    Ok(())
}

fn retarget_planned_symlinks(
    target: &Path,
    table: &SubstitutionTable,
    report: &mut ApplyReport,
) -> Result<(), SafetyError> {
    let plan = &table.rename_plan;
    let executed: BTreeSet<String> = report.executed_rename_step_ids.iter().cloned().collect();
    let virtual_map: BTreeMap<(&str, &str), &str> = plan
        .virtual_translations
        .iter()
        .map(|(ls, ts, td)| ((ls.as_str(), ts.as_str()), td.as_str()))
        .collect();
    let expected_links: BTreeMap<&str, &str> = plan
        .symlink_inputs
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let target_root =
        crate::rebrand::safety::canonicalize_clean(target).unwrap_or_else(|_| target.to_path_buf());

    for entry in &plan.source_entries {
        if entry.worktree_kind != WorktreeKind::Symlink {
            continue;
        }
        let source_rel = entry.rel_posix();
        let current_rel = plan.translate(&source_rel, Some(&executed));
        let path = target.join(&current_rel);
        assert_ancestors_real(&path, target)?;
        let link = readlink_nofollow(&path).map_err(|_| SafetyError::Violation {
            detail: format!("symlink changed after capture: {source_rel}"),
        })?;
        let Some(&expected_link) = expected_links.get(source_rel.as_str()) else {
            return Err(SafetyError::Violation {
                detail: format!("symlink was not captured during planning: {source_rel}"),
            });
        };
        if link != expected_link {
            return Err(SafetyError::Violation {
                detail: format!(
                    "symlink changed after capture: {source_rel} (expected {}, found {})",
                    py_repr(expected_link),
                    py_repr(&link)
                ),
            });
        }
        if Path::new(&link).is_absolute() || link.starts_with('/') {
            continue;
        }
        let source_target = symlink_target_posix(&source_rel, &link);
        if source_target == ".." || source_target.starts_with("../") {
            continue;
        }
        let executed_target = plan.translate(&source_target, Some(&executed));
        let final_target = if executed_target != source_target {
            executed_target
        } else if let Some(&virt) = virtual_map.get(&(source_rel.as_str(), source_target.as_str()))
        {
            virt.to_owned()
        } else {
            continue;
        };
        let parent_rel = posix_dirname(&current_rel);
        let new_link = posix_relpath(&final_target, parent_rel);
        if new_link == link {
            continue;
        }
        let parent_abs = path.parent().unwrap_or(target);
        let sink = parent_abs.join(&new_link);
        if assert_under_root(&sink, &target_root).is_err() {
            report
                .skipped
                .push(format!("retarget {current_rel} (escaping target)"));
            continue;
        }
        let Some(meta) = fs::symlink_metadata(&path)
            .ok()
            .filter(is_reparse_or_symlink)
        else {
            report
                .skipped
                .push(format!("retarget {current_rel} (no longer a symlink)"));
            continue;
        };
        let target_is_dir = crate::rebrand::safety::is_dir_symlink(&meta);
        remove_symlink_io(&path, "unlink symlink")?;
        create_symlink_auto(&new_link, &path, target_is_dir).map_err(|err| SafetyError::Io {
            context: format!("recreate symlink {}", path.display()),
            source: err,
        })?;
        report.replaced.push(current_rel);
    }
    Ok(())
}

/// Execute content rewrites, compiled path renames, and planned symlink retargets with defaults.
pub fn apply(
    target: &Path,
    source: &Identity,
    dest: &Identity,
    rules: &Rules,
) -> Result<ApplyReport, SubstitutionError> {
    apply_with_options(target, source, dest, rules, ApplyOptions::default())
}

/// Execute content rewrites, compiled path renames, and planned symlink retargets with options.
pub fn apply_with_options(
    target: &Path,
    source: &Identity,
    dest: &Identity,
    rules: &Rules,
    options: ApplyOptions<'_>,
) -> Result<ApplyReport, SubstitutionError> {
    tracing::debug!("rewriting files and paths");
    source.validate()?;
    dest.validate()?;
    let owned_table;
    let table = match options.table {
        Some(t) => {
            let snap = SurfaceSnapshot {
                entries: t.rename_plan.source_entries.clone(),
                visibility_inputs: t.rename_plan.visibility_inputs.clone(),
                git_config_inputs: Vec::new(),
                git_config_effective_sha256: String::new(),
                git_config_include_paths: Vec::new(),
            };
            validate_rewrite_snapshot(target, &snap, rules)?;
            t
        }
        None => {
            let snapshot = capture_surface_snapshot(target)?;
            validate_rewrite_snapshot(target, &snapshot, rules)?;
            owned_table = compile_substitution_table(source, dest, rules, &snapshot, Some(target))?;
            &owned_table
        }
    };
    revalidate_substitution_table(target, table)?;

    let owned_preflight;
    let rename_preflight = match options.rename_preflight {
        Some(p) => {
            if !p.operational {
                return Err(SafetyError::Violation {
                    detail: "rename execution requires an operational preflight".to_owned(),
                }
                .into());
            }
            if !p.atomic() && !options.allow_unsafe_rename {
                return Err(SafetyError::Violation {
                    detail: "non-atomic rename fallback requires allow_unsafe_rename=True"
                        .to_owned(),
                }
                .into());
            }
            p
        }
        None => {
            owned_preflight = preflight_rename_noreplace(
                target,
                &table.rename_plan,
                options.allow_unsafe_rename,
                true,
            )?;
            &owned_preflight
        }
    };

    for old in preflight_source_prefixes_from_plan(&table.rename_plan) {
        let safe_old = SafeRelPath::new(&old)?;
        let parent_path = target.join(safe_old.as_posix());
        let parent = parent_path.parent().unwrap_or(target);
        let dev = file_identity_nofollow(parent)?.dev;
        if !rename_preflight.checked_devices.contains(&dev) {
            return Err(SafetyError::Violation {
                detail: "rename filesystem changed after capability preflight".to_owned(),
            }
            .into());
        }
    }

    let mut report = ApplyReport::default();
    apply_replacements(target, table, rules, &mut report, options.fsync)?;
    apply_planned_renames(target, &table.rename_plan, &mut report, rename_preflight)?;
    retarget_planned_symlinks(target, table, &mut report)?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use tempfile::TempDir;

    use super::{
        ApplyOptions, PathEntryKind, Plan, PlanItemKind, PrefixCounts, RenamePreflight, apply,
        apply_with_options, build_plan, copy_paths, iter_target_files, posix_relpath,
        prefix_only_warnings, preflight_rename_noreplace, preflight_rename_noreplace_map,
        removal_coverage_warnings, rendered_replace_rules, replacement_pairs, rewrite_paths,
        scan_paths, stray_press_dirs,
    };
    use crate::rebrand::identity::Identity;
    use crate::rebrand::rules::{
        RegenerateRule, RemoveRule, ReplaceRule, ResetRule, ResetStub, Rules,
    };
    use crate::rebrand::safety::{
        FsyncPolicy, create_symlink_auto, git_hardening_args, resolve_target_path, scrubbed_git_env,
    };

    fn canonical_tempdir() -> (TempDir, PathBuf) {
        let td = TempDir::new().expect("tempdir");
        let path = resolve_target_path(Path::new("."), td.path());
        (td, path)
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
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn init_repo(dir: &Path) {
        fs::create_dir_all(dir).expect("mkdir");
        git(dir, &["init", "-q", "-b", "main"]);
        git(dir, &["config", "user.name", "Test"]);
        git(dir, &["config", "user.email", "test@example.com"]);
    }

    fn write(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }
        fs::write(path, text).expect("write");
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
            npm_name: None,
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
            npm_name: None,
            cli_name: None,
            cargo_names: BTreeMap::new(),
        }
    }

    #[test]
    fn posix_relpath_pairs_rules_and_warnings() {
        assert_eq!(posix_relpath("a/b/c.txt", "a/b"), "c.txt");
        assert_eq!(posix_relpath("a/x.txt", "a/b/c"), "../../x.txt");
        assert_eq!(posix_relpath("a/b", "a/b"), ".");
        assert_eq!(posix_relpath("a/b.txt", ""), "a/b.txt");

        let pairs = replacement_pairs(&src_id(), &dst_id(), None).expect("pairs");
        assert!(
            pairs
                .iter()
                .any(|(f, a, b)| f == "package_name" && a == "demo_widget" && b == "acme_tool")
        );
        assert!(pairs.iter().any(|(f, _, _)| f == "display_name_pascal"));

        let rules = Rules {
            replace: vec![ReplaceRule {
                pattern: "X_{app_name}_X".to_owned(),
                reason: "custom".to_owned(),
                files: Vec::new(),
                paths: true,
                content: true,
            }],
            ..Rules::default()
        };
        let rendered = rendered_replace_rules(&rules, &src_id(), &dst_id()).expect("rendered");
        assert_eq!(rendered.len(), 1);
        assert_eq!(rendered[0].1, "X_dw_X");
        assert_eq!(rendered[0].2, "X_at_X");

        // Coverage warnings: top-level `history/` with 21 files triggers cap, `src/` skipped.
        let mut tracked = BTreeSet::new();
        let mut rewritten = BTreeSet::new();
        for i in 0..22 {
            let p = format!("history/f{i:02}.md");
            tracked.insert(p.clone());
            rewritten.insert(p);
        }
        tracked.insert("src/a.py".to_owned());
        rewritten.insert("src/a.py".to_owned());
        tracked.insert("declared/a.md".to_owned());
        rewritten.insert("declared/a.md".to_owned());
        let mut cov_rules = Rules::default();
        cov_rules.remove.push(RemoveRule {
            file: "declared/a.md".to_owned(),
            reason: "r".to_owned(),
        });
        cov_rules.reset.push(ResetRule {
            file: "reset_dir/a.md".to_owned(),
            stub_source: ResetStub::Inline(String::new()),
        });
        let cov_warns = removal_coverage_warnings(&cov_rules, &src_id(), &rewritten, &tracked);
        assert_eq!(cov_warns.len(), 1);
        assert!(cov_warns[0].contains("22 tracked files under history/"));
        assert!(cov_warns[0].contains("and 2 more"));

        // Prefix-only warnings: most common token wins.
        let mut counts = BTreeMap::new();
        counts.insert(
            "repo_name".to_owned(),
            PrefixCounts {
                value: "demo-widget".to_owned(),
                whole: 0,
                prefix_tokens: vec![
                    ("demo-widget-a".to_owned(), 1),
                    ("demo-widget-2".to_owned(), 3),
                ],
            },
        );
        counts.insert(
            "owner".to_owned(),
            PrefixCounts {
                value: "demolabs".to_owned(),
                whole: 1,
                prefix_tokens: vec![("demolabs-x".to_owned(), 2)],
            },
        );
        let pwarns = prefix_only_warnings(&counts);
        assert_eq!(pwarns.len(), 1);
        assert!(pwarns[0].contains("'demo-widget-2' (4 places)"));

        // Empty Plan render & counts.
        let empty_plan = Plan::default();
        assert!(empty_plan.render().contains("nothing to do"));
        assert_eq!(empty_plan.counts()["replace"], 0);
    }

    #[test]
    fn build_plan_apply_symlinks_permissions_and_copy_scan_paths() {
        let (_td, base) = canonical_tempdir();
        let repo = base.join("target");
        init_repo(&repo);
        write(&repo.join("press/press-source.toml"), "[identity]\n");
        write(&repo.join("nested/press/note.txt"), "demo_widget\n");
        write(
            &repo.join("src/demo_widget/demo_widget.sh"),
            "#!/bin/sh\necho Demo Widget demo-widget-2 X_dw_X\n",
        );
        #[cfg(unix)]
        fs::set_permissions(
            repo.join("src/demo_widget/demo_widget.sh"),
            fs::Permissions::from_mode(0o755),
        )
        .expect("chmod 755");
        fs::create_dir_all(repo.join("assets")).expect("mkdir assets");
        fs::write(repo.join("assets/bin.dat"), b"\xff\xfe\x00demo_widget").expect("write bin");
        write(&repo.join("Cargo.lock"), "# demo_widget\n");
        create_symlink_auto(
            "src/demo_widget/demo_widget.sh",
            &repo.join("run_demo_widget"),
            false,
        )
        .expect("symlink");
        create_symlink_auto("src/demo_widget/ghost.txt", &repo.join("dangling"), false)
            .expect("dangling");
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "init"]);

        let mut rules = Rules::default();
        rules.replace.push(ReplaceRule {
            pattern: "X_{app_name}_X".to_owned(),
            reason: "rule".to_owned(),
            files: Vec::new(),
            paths: false,
            content: true,
        });
        rules.regenerate.push(RegenerateRule {
            raw_dir: None,
            file: "Cargo.lock".to_owned(),
            command: vec!["cargo".to_owned(), "generate-lockfile".to_owned()],
            env: Vec::new(),
            scan: crate::rebrand::rules::RegenerateScanMode::Strict,
            verify_exempt: false,
            reason: String::new(),
        });

        let strays = stray_press_dirs(&repo, None).expect("stray");
        assert_eq!(strays, vec!["nested/press"]);

        let cp = copy_paths(&repo).expect("copy_paths");
        assert!(
            cp.iter()
                .any(|e| e.kind == PathEntryKind::Symlink && e.rel_posix() == "run_demo_widget")
        );
        assert!(
            cp.iter()
                .any(|e| e.kind == PathEntryKind::File && e.rel_posix() == "Cargo.lock")
        );
        assert!(!iter_target_files(&repo, &rules).expect("iter").is_empty());
        assert!(!rewrite_paths(&repo, &rules).expect("rewrite").is_empty());

        let sp = scan_paths(&repo, &rules, &[]).expect("scan_paths");
        assert!(!sp.iter().any(|e| e.rel_posix() == "Cargo.lock"));
        assert!(
            !sp.iter()
                .any(|e| e.rel_posix() == "press/press-source.toml")
        );

        let plan = build_plan(&repo, &src_id(), &dst_id(), &rules).expect("plan");
        assert!(plan.render().starts_with("Plan:\n"));
        assert!(plan.counts()["replace"] >= 2);
        assert!(plan.counts()["rename"] >= 2);
        assert!(
            plan.items.iter().any(|i| i.kind == PlanItemKind::Replace
                && i.detail.contains("rule 'X_dw_X' -> 'X_at_X'"))
        );
        assert!(
            plan.prefix_warnings
                .iter()
                .any(|w| w.contains("'demo-widget-2'"))
        );
        assert!(plan.removal_warnings.iter().any(|w| w.contains("nested/")));

        let table = plan.table.as_ref().expect("table");
        let preflight =
            preflight_rename_noreplace(&repo, &table.rename_plan, false, true).expect("preflight");
        assert!(preflight.atomic());
        let dry_pre =
            preflight_rename_noreplace_map(&repo, &plan.renames, true, false).expect("dry pre");
        assert!(!dry_pre.operational);
        assert!(
            apply_with_options(
                &repo,
                &src_id(),
                &dst_id(),
                &rules,
                ApplyOptions {
                    rename_preflight: Some(&dry_pre),
                    table: Some(table),
                    ..ApplyOptions::default()
                },
            )
            .unwrap_err()
            .to_string()
            .contains("operational preflight")
        );

        let fake_unsafe = RenamePreflight {
            checked_devices: preflight.checked_devices.clone(),
            unsafe_devices: preflight.checked_devices.clone(),
            problems: vec!["no atomic".to_owned()],
            operational: true,
        };
        assert!(
            apply_with_options(
                &repo,
                &src_id(),
                &dst_id(),
                &rules,
                ApplyOptions {
                    allow_unsafe_rename: false,
                    rename_preflight: Some(&fake_unsafe),
                    table: Some(table),
                    fsync: FsyncPolicy::SkipSync,
                },
            )
            .unwrap_err()
            .to_string()
            .contains("allow_unsafe_rename=True")
        );

        let report = apply_with_options(
            &repo,
            &src_id(),
            &dst_id(),
            &rules,
            ApplyOptions {
                allow_unsafe_rename: false,
                rename_preflight: Some(&preflight),
                table: Some(table),
                fsync: FsyncPolicy::SkipSync,
            },
        )
        .expect("apply");
        assert!(report.render().starts_with("Applied:"));
        assert!(
            report
                .skipped
                .iter()
                .any(|s| s.contains("assets/bin.dat (binary)"))
        );
        let renamed_sh = repo.join("src/acme_tool/acme_tool.sh");
        assert!(renamed_sh.is_file());
        let sh_text = fs::read_to_string(&renamed_sh).expect("read sh");
        assert!(sh_text.contains("Acme Tool acme-tool-2 X_at_X"));
        #[cfg(unix)]
        {
            let mode = fs::symlink_metadata(&renamed_sh)
                .expect("meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o755);
        }
        assert_eq!(
            fs::read_link(repo.join("run_acme_tool")).expect("readlink"),
            Path::new("src/acme_tool/acme_tool.sh")
        );
        assert_eq!(
            fs::read_link(repo.join("dangling")).expect("readlink dangling"),
            Path::new("src/acme_tool/ghost.txt")
        );

        // Fresh direct apply() without prebuilt table also works.
        let repo2 = base.join("direct");
        init_repo(&repo2);
        write(&repo2.join("src/demo_widget/a.txt"), "demo_widget\n");
        git(&repo2, &["add", "-A"]);
        git(&repo2, &["commit", "-q", "-m", "init"]);
        let report2 = apply(&repo2, &src_id(), &dst_id(), &Rules::default()).expect("direct apply");
        assert_eq!(report2.replaced, vec!["src/demo_widget/a.txt"]);
        assert!(repo2.join("src/acme_tool/a.txt").is_file());
    }

    #[test]
    fn engine_edge_cases_skips_preflight_guards_symlinks_and_warnings() {
        use crate::rebrand::inventory::capture_surface_snapshot;
        use crate::rebrand::rules::{RemoveDirRule, RemoveRule, ResetRule, ResetStub};

        let (_td, base) = canonical_tempdir();

        // stray_press_dirs with a real press/ dir and prebuilt snapshot, plus replacement_pairs with cargo_names.
        let repo_stray = base.join("stray");
        init_repo(&repo_stray);
        write(&repo_stray.join("press/notes.txt"), "not a control file\n");
        git(&repo_stray, &["add", "-A"]);
        git(&repo_stray, &["commit", "-q", "-m", "init"]);
        let snap = capture_surface_snapshot(&repo_stray).expect("snap");
        assert_eq!(
            stray_press_dirs(&repo_stray, Some(&snap)).expect("stray"),
            vec!["press"]
        );

        let mut src_cargo = src_id();
        src_cargo
            .cargo_names
            .insert("core".to_owned(), "demo-core".to_owned());
        let mut dst_cargo = dst_id();
        dst_cargo
            .cargo_names
            .insert("core".to_owned(), "acme-core".to_owned());
        let pairs = replacement_pairs(&src_cargo, &dst_cargo, Some(&["spaced".to_owned()]))
            .expect("cargo pairs");
        assert!(pairs.iter().any(|(f, _, _)| f == "cargo_exact_core"));

        // removal_coverage_warnings with remove/reset/remove_dirs exclusions + cap > 10 files.
        let mut rules_cov = Rules::default();
        rules_cov.remove.push(RemoveRule {
            file: "remdir/a.md".to_owned(),
            reason: "r".to_owned(),
        });
        rules_cov.reset.push(ResetRule {
            file: "rstdir/a.md".to_owned(),
            stub_source: ResetStub::Inline(String::new()),
        });
        rules_cov.remove_dirs.push(RemoveDirRule {
            dir: "rdir/sub".to_owned(),
            reason: "r".to_owned(),
        });
        let mut tracked = BTreeSet::from([
            "remdir/a.md".to_owned(),
            "rstdir/a.md".to_owned(),
            "rdir/a.md".to_owned(),
            "crates/core/lib.rs".to_owned(),
            "examples/demo.rs".to_owned(),
            "benches/perf.rs".to_owned(),
            ".config/nextest.toml".to_owned(),
            "ci/expected.txt".to_owned(),
        ]);
        for i in 0..22 {
            tracked.insert(format!("archive/f{i:02}.md"));
        }
        let cov_warns = removal_coverage_warnings(&rules_cov, &src_id(), &tracked, &tracked);
        assert_eq!(cov_warns.len(), 1);
        assert!(cov_warns[0].contains("archive/"));
        assert!(cov_warns[0].contains("and 2 more"));

        // Destination collision skips rename + cascades to child rename; absolute & escaping symlinks left alone.
        let repo_skip = base.join("skips");
        init_repo(&repo_skip);
        write(
            &repo_skip.join("src/demo_widget/demo_widget.txt"),
            "demo_widget_extra demo_widget_extra\n",
        );
        write(&repo_skip.join("src/acme_tool/keep.txt"), "existing\n");
        create_symlink_auto("/etc/hosts", &repo_skip.join("abs_link"), false).expect("abs");
        create_symlink_auto("../../outside", &repo_skip.join("esc_link"), false).expect("esc");
        git(&repo_skip, &["add", "-A"]);
        git(&repo_skip, &["commit", "-q", "-m", "init"]);

        let plan = build_plan(&repo_skip, &src_id(), &dst_id(), &Rules::default()).expect("plan");
        assert!(plan.render().contains("Plan:"));
        let table = plan.table.as_ref().expect("table");
        let pre =
            preflight_rename_noreplace(&repo_skip, &table.rename_plan, false, true).expect("pre");
        assert!(pre.atomic());
        // Non-operational preflight refused for apply_with_options.
        let non_op = preflight_rename_noreplace(&repo_skip, &table.rename_plan, false, false)
            .expect("non-op");
        assert!(
            apply_with_options(
                &repo_skip,
                &src_id(),
                &dst_id(),
                &Rules::default(),
                ApplyOptions {
                    rename_preflight: Some(&non_op),
                    table: Some(table),
                    ..ApplyOptions::default()
                },
            )
            .is_err()
        );
        // Non-atomic preflight refused unless allow_unsafe_rename is true.
        let mut fake_unsafe = pre.clone();
        fake_unsafe.unsafe_devices.insert(999_999);
        assert!(
            apply_with_options(
                &repo_skip,
                &src_id(),
                &dst_id(),
                &Rules::default(),
                ApplyOptions {
                    rename_preflight: Some(&fake_unsafe),
                    table: Some(table),
                    allow_unsafe_rename: false,
                    ..ApplyOptions::default()
                },
            )
            .is_err()
        );

        let report_skip = apply_with_options(
            &repo_skip,
            &src_id(),
            &dst_id(),
            &Rules::default(),
            ApplyOptions {
                rename_preflight: Some(&pre),
                table: Some(table),
                fsync: FsyncPolicy::SkipSync,
                ..ApplyOptions::default()
            },
        )
        .expect("apply skips");
        assert!(
            report_skip
                .skipped
                .iter()
                .any(|s| s.contains("destination exists"))
        );
        assert!(
            report_skip
                .skipped
                .iter()
                .any(|s| s.contains("predecessor did not execute"))
        );

        // Symlink destination collision + prefix_only_warnings with keep_names.
        let repo_sym_dst = base.join("sym_dst");
        init_repo(&repo_sym_dst);
        write(
            &repo_sym_dst.join("demo_widget.txt"),
            "keep_demo_widget demo_widget_one demo_widget_one\n",
        );
        create_symlink_auto(
            "demo_widget.txt",
            &repo_sym_dst.join("acme_tool.txt"),
            false,
        )
        .expect("sym dst");
        git(&repo_sym_dst, &["add", "-A"]);
        git(&repo_sym_dst, &["commit", "-q", "-m", "init"]);
        let mut keep_rules = Rules::default();
        keep_rules.keep_names.push("keep_demo_widget".to_owned());
        let p2 = build_plan(&repo_sym_dst, &src_id(), &dst_id(), &keep_rules).expect("p2");
        assert!(!p2.prefix_warnings.is_empty());
        let r2 = apply_with_options(
            &repo_sym_dst,
            &src_id(),
            &dst_id(),
            &keep_rules,
            ApplyOptions {
                table: p2.table.as_ref(),
                ..ApplyOptions::default()
            },
        )
        .expect("r2");
        assert!(r2.skipped.iter().any(|s| s.contains("destination symlink")));

        // Keep PathEntryKind::as_str and PlanItemKind::as_str covered.
        assert_eq!(PathEntryKind::File.as_str(), "file");
        assert_eq!(PathEntryKind::Symlink.as_str(), "symlink");
        assert_eq!(PathEntryKind::Gitlink.as_str(), "gitlink");
        assert_eq!(PathEntryKind::Unscannable.as_str(), "unscannable");
        assert_eq!(PlanItemKind::Replace.as_str(), "replace");
        assert_eq!(PlanItemKind::Rename.as_str(), "rename");

        // Unchecked device preflight is rejected at apply_with_options.
        let repo_dev = base.join("dev_check");
        init_repo(&repo_dev);
        write(&repo_dev.join("demo_widget.txt"), "demo_widget\n");
        git(&repo_dev, &["add", "-A"]);
        git(&repo_dev, &["commit", "-q", "-m", "init"]);
        let empty_pre = RenamePreflight {
            checked_devices: BTreeSet::new(),
            unsafe_devices: BTreeSet::new(),
            problems: Vec::new(),
            operational: true,
        };
        assert!(
            apply_with_options(
                &repo_dev,
                &src_id(),
                &dst_id(),
                &Rules::default(),
                ApplyOptions {
                    rename_preflight: Some(&empty_pre),
                    ..ApplyOptions::default()
                },
            )
            .is_err()
        );

        // validate_rewrite_snapshot rejects unscannable WorktreeKind::Other and unexpected Directory.
        let repo_fifo = base.join("fifo_repo");
        init_repo(&repo_fifo);
        write(&repo_fifo.join("a.txt"), "demo_widget\n");
        git(&repo_fifo, &["add", "-A"]);
        git(&repo_fifo, &["commit", "-q", "-m", "init"]);
        let other_snap = crate::rebrand::inventory::SurfaceSnapshot {
            entries: vec![crate::rebrand::inventory::SurfaceEntry {
                rel: PathBuf::from("weird.node"),
                tracked: true,
                index_kind: Some(crate::rebrand::inventory::IndexKind::File),
                worktree_kind: super::WorktreeKind::Other,
            }],
            visibility_inputs: Vec::new(),
            git_config_inputs: Vec::new(),
            git_config_effective_sha256: String::new(),
            git_config_include_paths: Vec::new(),
        };
        assert!(
            super::validate_rewrite_snapshot(&repo_fifo, &other_snap, &Rules::default()).is_err()
        );
        let dir_snap = crate::rebrand::inventory::SurfaceSnapshot {
            entries: vec![crate::rebrand::inventory::SurfaceEntry {
                rel: PathBuf::from("weird_dir"),
                tracked: true,
                index_kind: Some(crate::rebrand::inventory::IndexKind::File),
                worktree_kind: super::WorktreeKind::Directory,
            }],
            visibility_inputs: Vec::new(),
            git_config_inputs: Vec::new(),
            git_config_effective_sha256: String::new(),
            git_config_include_paths: Vec::new(),
        };
        assert!(
            super::validate_rewrite_snapshot(&repo_fifo, &dir_snap, &Rules::default()).is_err()
        );
        assert_eq!(
            super::entry_to_path_entry(&dir_snap.entries[0]).kind,
            PathEntryKind::Unscannable
        );
        let gitlink_entry = crate::rebrand::inventory::SurfaceEntry {
            rel: PathBuf::from("sub"),
            tracked: true,
            index_kind: Some(crate::rebrand::inventory::IndexKind::Gitlink),
            worktree_kind: super::WorktreeKind::Directory,
        };
        assert_eq!(
            super::entry_to_path_entry(&gitlink_entry).kind,
            PathEntryKind::Gitlink
        );
        // read_text_cached refuses file swapped to symlink or deleted when WorktreeKind::File is expected.
        let tmp_f = repo_fifo.join("swap.txt");
        create_symlink_auto("a.txt", &tmp_f, false).expect("sym");
        let fifo_cache = crate::rebrand::safety::DirFdCache::open(&repo_fifo).expect("cache");
        assert!(
            super::read_text_cached(
                &fifo_cache,
                &repo_fifo,
                Path::new("swap.txt"),
                Some(super::WorktreeKind::File)
            )
            .is_err()
        );
        assert!(
            super::read_text_cached(&fifo_cache, &repo_fifo, Path::new("swap.txt"), None)
                .expect("none sym")
                .is_none()
        );
        assert!(
            super::read_text_cached(
                &fifo_cache,
                &repo_fifo,
                Path::new("gone.txt"),
                Some(super::WorktreeKind::File)
            )
            .is_err()
        );
        assert!(
            super::read_text_cached(&fifo_cache, &repo_fifo, Path::new("gone.txt"), None)
                .expect("none gone")
                .is_none()
        );

        // Symlink retargeting detects symlink modified after capture and skips unchanged link.
        let repo_rt = base.join("retarget_toctou");
        init_repo(&repo_rt);
        write(&repo_rt.join("src/demo_widget/a.txt"), "demo_widget\n");
        create_symlink_auto("src/demo_widget/a.txt", &repo_rt.join("link_a"), false)
            .expect("sym a");
        git(&repo_rt, &["add", "-A"]);
        git(&repo_rt, &["commit", "-q", "-m", "init"]);
        let rt_plan = build_plan(&repo_rt, &src_id(), &dst_id(), &Rules::default()).expect("rt");
        let rt_table = rt_plan.table.as_ref().expect("rt table");
        fs::remove_file(repo_rt.join("link_a")).expect("rm link");
        create_symlink_auto("src/demo_widget/other.txt", &repo_rt.join("link_a"), false)
            .expect("swap link");
        let mut fake_rep = super::ApplyReport::default();
        assert!(super::retarget_planned_symlinks(&repo_rt, rt_table, &mut fake_rep).is_err());
        fs::remove_file(repo_rt.join("link_a")).expect("rm link 2");
        assert!(super::retarget_planned_symlinks(&repo_rt, rt_table, &mut fake_rep).is_err());
    }
}
