//! Compile rebrand mechanisms into one immutable [`SubstitutionTable`].
//!
//! Ported from `template_press.rebrand.substitutions`. Renders declared `[[replace]]` rules,
//! identity fields, display forms, Cargo names/splits, and `[project].name` manifest rows into
//! one normalized, validated table with a target-specific [`RenamePlan`] and compiled consumer
//! [`HuntPolicy`] entries.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

use regex::{Regex, RegexBuilder};
use toml::{Table, Value};

use super::cargo_manifest::{
    DeclaredPath, DeclaredPathKind, auto_discovered_bins, cargo_manifest_files,
    declared_cargo_paths, inferred_target_paths, named_target_files, read_cargo_facts,
};
use super::identity::{
    CARGO_BIN_ENV_TAG, CARGO_EXACT_PREFIX, CARGO_IDENT_PREFIX, DISPLAY_FORM_NAMES, Identity,
    ValidationError, cargo_bin_env_pairs, cargo_field_values, cargo_ident, cargo_name_pairs,
    cargo_split_roles, display_forms, distinct_hyphen_form, exact_name_rank, field_renames_paths,
    find_token_span_from, is_cargo_field, occurs, pair_renames_paths, replace_token,
};
use super::inventory::{
    IndexKind, SurfaceEntry, SurfaceSnapshot, VisibilityInput, WorktreeKind,
    capture_surface_snapshot, rewrite_surface_texts_with_snapshot, select_content_rewrite_entries,
    select_rename_entries, select_symlink_entries,
};
use super::keep_names::{
    KeepCheck, RewrittenForms, RowTokenMatcher, Span, check_keep_surfaces, component_kept_spans,
    disjoint_from_kept, disjoint_matches, find_outside_kept, kept_spans, loses_kept_name,
    matches_outside_kept, splice_outside_kept,
};
use super::languages::Language;
use super::matcher::{MatchMode, find_occurrence_from, find_occurrences};
use super::node_manifest::read_node_manifest;
use super::pathing::{
    ROOT_CONTROL, fnmatch_case, posix_basename, posix_dirname, posix_full_match, posix_join,
    posix_normpath, symlink_target_posix,
};
use super::pipeline::{
    MAX_RENAME_PASSES, MatcherKind, MatcherSpec, PipelineCandidate, StabilitySink,
    validate_pipeline,
};
use super::rules::{CargoSplit, ReplaceRule, Rules, render_replace_pattern, rule_matches_path};
use super::rust_text::{
    InlineModule, PathKind, compiled_markdown_lines, cut_module_docs, quoted_spans,
    quoting_renames, rust_code_view, rust_path_literals, rust_source_structure, rust_strings,
    span_within, split_rust_replacements, string_at,
};
use super::safety::{SafetyError, assert_ancestors_real, read_regular_nofollow, readlink_nofollow};

/// Suffix appended to the path-only row of a `[[cargo_split]]` role.
pub const SPLIT_PATH_ROW_SUFFIX: &str = ":path";

/// Suffix appended to the `.rs` content row of a `[[cargo_split]]` role.
pub const SPLIT_RUST_ROW_SUFFIX: &str = ":rust";

static INCLUDE_STR_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\binclude_str\s*!\s*[(\[{]\s*$").expect("valid include_str regex")
});
static DATA_INCLUDE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\binclude_(?:str|bytes)\s*!\s*[(\[{]\s*$").expect("valid data include regex")
});
static RUST_LOG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"RUST_LOG=["']?([^\s"']*)"#).expect("valid RUST_LOG regex"));
static MANIFEST_NAME_LINE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?m)^[ \t]*name[ \t]*=[ \t]*["'][^"'\r\n]+["']"#).expect("valid name line regex")
});

const TARGET_DIRS: &[(&str, &str)] = &[
    ("src/bin", "autobins"),
    ("tests", "autotests"),
    ("benches", "autobenches"),
    ("examples", "autoexamples"),
];

/// Error returned while compiling, validating, or revalidating a substitution table.
#[non_exhaustive]
#[derive(Debug, thiserror::Error)]
pub enum SubstitutionError {
    /// Identity, pipeline stability, or rule validation failure.
    #[error(transparent)]
    Validation(#[from] ValidationError),

    /// Filesystem safety, containment, visibility, or closure violation.
    #[error(transparent)]
    Safety(#[from] SafetyError),
}

/// Target surface rewritten or hunted by a substitution row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Surface {
    /// UTF-8 file contents.
    Content,
    /// Relative path components.
    Path,
    /// Relative symlink target text.
    Symlink,
}

impl Surface {
    /// Wire string representation matching Python's `Surface` literal.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Content => "content",
            Self::Path => "path",
            Self::Symlink => "symlink",
        }
    }
}

/// Downstream consumer that evaluates a compiled [`HuntPolicy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HuntConsumer {
    /// Inline post-rebrand doctor scan.
    Doctor,
    /// `[[reset]]` stub content scan.
    ResetStub,
    /// `[[reset]]` target path scan.
    ResetPath,
    /// Post-`[[regenerate]]` output scan.
    Regeneration,
}

/// Coordinate space in which a [`HuntPolicy`]'s scope globs are evaluated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ScopeCoordinates {
    /// Source coordinates (before path renames).
    Source,
    /// Either current or source coordinates.
    CurrentOrSource,
}

/// Provenance category of a compiled substitution row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ProvenanceKind {
    /// Identity field (`package_name`, `app_name`, `cargo_*`, etc.).
    Identity,
    /// Display-name derived form (`display_name_spaced` / `pascal` / `camel`).
    DisplayForm,
    /// Declared `[[replace]]` rule.
    ReplaceRule,
    /// Root `pyproject.toml` `[project].name` manifest override row.
    ManifestName,
}

/// One identity field, display form, or declaration behind a [`RenderedSubstitution`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Provenance {
    /// Source category.
    pub kind: ProvenanceKind,
    /// Field/form name or `replace[N]`.
    pub name: String,
    /// 1-based declaration index for `[[replace]]` rules.
    pub declaration_index: Option<usize>,
    /// Original unrendered pattern for `[[replace]]` rules.
    pub pattern: Option<String>,
    /// Declared human rationale for `[[replace]]` rules.
    pub reason: Option<String>,
}

/// Declared POSIX path globs; empty means every path.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Scope {
    /// POSIX glob patterns (`fnmatch_case`).
    pub files: Vec<String>,
}

/// How one consumer searches for a surviving source value.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HuntPolicy {
    /// Consumer owning this hunt.
    pub consumer: HuntConsumer,
    /// Matching posture.
    pub matcher: MatcherSpec,
    /// Surfaces hunted.
    pub surfaces: BTreeSet<Surface>,
    /// Scope coordinate space.
    pub scope_coordinates: ScopeCoordinates,
}

/// One normalized, rendered source-to-destination substitution row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedSubstitution {
    /// Stable row identifier (e.g. `"replace:1"`, `"identity:app_name"`).
    pub row_id: String,
    /// Deduplicated provenance list in discovery order.
    pub provenance: Vec<Provenance>,
    /// Rewrite matcher specification.
    pub matcher: MatcherSpec,
    /// Rendered source literal.
    pub from_value: String,
    /// Rendered destination literal.
    pub to_value: String,
    /// Surfaces rewritten by this row.
    pub rewrite_surfaces: BTreeSet<Surface>,
    /// Consumer hunt policies derived from this row and any merged duplicates.
    pub hunts: Vec<HuntPolicy>,
    /// File scope (`files`).
    pub scope: Scope,
    /// Package spelling used for provable string literals in `.rs` files on `[[cargo_split]]` rows.
    pub package_value: Option<String>,
}

/// One executable shallowest-prefix move in a fixed-point [`RenamePlan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameStep {
    /// Stable step identifier (`"rename:<pass>:<index>"`).
    pub step_id: String,
    /// Prefix to rename (current coordinates after prior passes).
    pub old_prefix: String,
    /// Destination prefix.
    pub new_prefix: String,
    /// 1-based rename pass number.
    pub pass_number: usize,
    /// Row IDs that caused this move.
    pub row_ids: Vec<String>,
    /// Sorted source entries carried by this move.
    pub source_entries: Vec<String>,
    /// Expected worktree node kind at `old_prefix`.
    pub expected_kind: WorktreeKind,
    /// Step IDs of earlier passes that touched entries carried by this move.
    pub predecessor_step_ids: Vec<String>,
    /// Authorized no-follow `(rel_posix, WorktreeKind)` closure under `old_prefix`.
    pub closure: Vec<(String, WorktreeKind)>,
    /// Observed worktree kind at `new_prefix` during planning.
    pub destination_kind: Option<WorktreeKind>,
}

/// Ordered target-specific path moves compiled from one [`SurfaceSnapshot`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RenamePlan {
    /// Ordered shallowest-prefix rename steps.
    pub steps: Vec<RenameStep>,
    /// Fingerprinted Git visibility inputs captured during planning.
    pub visibility_inputs: Vec<VisibilityInput>,
    /// `(symlink_rel, dangling_source_target, translated_target)` virtual symlink translations.
    pub virtual_translations: Vec<(String, String, String)>,
    /// Source inventory entries used to authorize closures.
    pub source_entries: Vec<SurfaceEntry>,
    /// `(symlink_rel, raw_link_target)` captured during planning.
    pub symlink_inputs: Vec<(String, String)>,
}

impl RenamePlan {
    /// Compatibility view mapping each ordered `old_prefix` to `new_prefix`.
    #[must_use]
    pub fn as_mapping(&self) -> BTreeMap<String, String> {
        self.steps
            .iter()
            .map(|step| (step.old_prefix.clone(), step.new_prefix.clone()))
            .collect()
    }

    /// Translate a source coordinate through all planned steps (or only `executed_step_ids`).
    #[must_use]
    pub fn translate(&self, posix: &str, executed_step_ids: Option<&BTreeSet<String>>) -> String {
        let mut current = posix.to_owned();
        for step in &self.steps {
            if let Some(exec) = executed_step_ids
                && !exec.contains(&step.step_id)
            {
                continue;
            }
            if current == step.old_prefix {
                current = step.new_prefix.clone();
            } else if current.starts_with(&step.old_prefix)
                && current.as_bytes().get(step.old_prefix.len()) == Some(&b'/')
            {
                current = format!("{}{}", step.new_prefix, &current[step.old_prefix.len()..]);
            }
        }
        current
    }

    /// Translate a current coordinate back through planned steps in reverse order.
    #[must_use]
    pub fn reverse_translate(
        &self,
        posix: &str,
        executed_step_ids: Option<&BTreeSet<String>>,
    ) -> String {
        let mut current = posix.to_owned();
        for step in self.steps.iter().rev() {
            if let Some(exec) = executed_step_ids
                && !exec.contains(&step.step_id)
            {
                continue;
            }
            if current == step.new_prefix {
                current = step.old_prefix.clone();
            } else if current.starts_with(&step.new_prefix)
                && current.as_bytes().get(step.new_prefix.len()) == Some(&b'/')
            {
                current = format!("{}{}", step.old_prefix, &current[step.new_prefix.len()..]);
            }
        }
        current
    }

    /// Resolve executed `(old_prefix, new_prefix)` pairs to stable step IDs.
    #[must_use]
    pub fn executed_ids_for(&self, renamed: &[(String, String)]) -> BTreeSet<String> {
        let pairs: BTreeSet<(&str, &str)> = renamed
            .iter()
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .collect();
        self.steps
            .iter()
            .filter(|step| pairs.contains(&(step.old_prefix.as_str(), step.new_prefix.as_str())))
            .map(|step| step.step_id.clone())
            .collect()
    }
}

/// Ordered rendered substitution rows plus their target-specific [`RenamePlan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubstitutionTable {
    /// Normalized rows in execution order.
    pub rows: Vec<RenderedSubstitution>,
    /// Compiled fixed-point rename plan.
    pub rename_plan: RenamePlan,
    /// Declared `keep_names` protected across every rewrite and hunt.
    pub keep_names: Vec<String>,
}

/// Classification of which `[[cargo_split]]` spelling applies to one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SplitSpelling {
    /// Hyphenated Cargo package spelling.
    Package,
    /// Underscore Rust identifier spelling.
    Identifier,
    /// File matched both `package_files` and `identifier_files` (error).
    Both,
}

fn root_control_set() -> BTreeSet<String> {
    ROOT_CONTROL.iter().map(|s| (*s).to_owned()).collect()
}

fn scope_matches(scope: &Scope, posix: &str) -> bool {
    scope.files.is_empty() || scope.files.iter().any(|pat| fnmatch_case(posix, pat))
}

/// Whether a rendered row's declared scope includes `posix`.
#[must_use]
pub fn row_matches_scope(row: &RenderedSubstitution, posix: &str) -> bool {
    scope_matches(&row.scope, posix)
}

fn project_name(text: &str) -> Option<String> {
    let val: Value = toml::from_str(text).ok()?;
    val.get("project")?
        .as_table()?
        .get("name")?
        .as_str()
        .map(str::to_owned)
}

fn project_name_span(text: &str, from_value: &str, to_value: &str) -> Option<Span> {
    let before = project_name(text);
    for (start, _) in text.match_indices(from_value) {
        let end = start + from_value.len();
        let mut candidate = String::with_capacity(text.len() + to_value.len());
        candidate.push_str(&text[..start]);
        candidate.push_str(to_value);
        candidate.push_str(&text[end..]);
        if project_name(&candidate) != before {
            return Some((start, end));
        }
    }
    None
}

fn rewrite_project_name(text: &str, from_value: &str, to_value: &str) -> String {
    let Some((start, end)) = project_name_span(text, from_value, to_value) else {
        return text.to_owned();
    };
    let mut out = String::with_capacity(text.len() + to_value.len());
    out.push_str(&text[..start]);
    out.push_str(to_value);
    out.push_str(&text[end..]);
    out
}

fn find_conservative_disjoint(
    text: &str,
    field: &str,
    from_value: &str,
    kept: &[Span],
) -> Result<Vec<Span>, ValidationError> {
    let mut first_err: Option<ValidationError> = None;
    let spans = disjoint_matches(text, kept, |t, pos| {
        if first_err.is_some() {
            return None;
        }
        match find_token_span_from(t, field, from_value, pos) {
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
    Ok(spans)
}

fn rewrite_rust_split(
    row: &RenderedSubstitution,
    text: &str,
    kept: &[Span],
) -> Result<(String, Vec<Span>), ValidationError> {
    let field = row.matcher.identity_field.as_deref().unwrap_or("");
    let spans = find_conservative_disjoint(text, field, &row.from_value, kept)?;
    let package_val = row.package_value.as_deref().unwrap_or("");
    let choices =
        split_rust_replacements(text, &spans, &row.from_value, &row.to_value, package_val);

    let mut out = String::with_capacity(text.len());
    let mut copied = 0usize;
    let mut shifts: Vec<(usize, isize)> = Vec::new();
    for (&(start, end), choice_opt) in spans.iter().zip(choices.iter()) {
        let Some(choice) = choice_opt else {
            continue;
        };
        out.push_str(&text[copied..start]);
        out.push_str(choice);
        copied = end;
        shifts.push((
            end,
            choice.len().cast_signed() - (end - start).cast_signed(),
        ));
    }
    out.push_str(&text[copied..]);
    let shifted = kept
        .iter()
        .map(|&(low, high)| {
            let delta: isize = shifts
                .iter()
                .filter(|&&(end, _)| end <= low)
                .map(|&(_, d)| d)
                .sum();
            (
                (low.cast_signed() + delta).cast_unsigned(),
                (high.cast_signed() + delta).cast_unsigned(),
            )
        })
        .collect();
    Ok((out, shifted))
}

fn rewrite_outside_kept(
    row: &RenderedSubstitution,
    text: &str,
    kept: &[Span],
) -> Result<(String, Vec<Span>), ValidationError> {
    if row.package_value.is_some() {
        return rewrite_rust_split(row, text, kept);
    }
    let replaced = if row.provenance[0].kind == ProvenanceKind::ManifestName {
        match project_name_span(text, &row.from_value, &row.to_value) {
            Some(span) if disjoint_from_kept(span, kept) => vec![span],
            _ => Vec::new(),
        }
    } else if row.matcher.algorithm == MatcherKind::Literal || row.matcher.substring {
        disjoint_matches(text, kept, |t, pos| {
            t.get(pos..)
                .and_then(|s| s.find(&row.from_value))
                .map(|rel| (pos + rel, pos + rel + row.from_value.len()))
        })
    } else if row.matcher.algorithm != MatcherKind::Conservative {
        return Err(ValidationError::new(format!(
            "rewrite row {} uses non-rewrite matcher {:?}",
            row.row_id,
            row.matcher.algorithm.as_str()
        )));
    } else {
        let Some(ref field) = row.matcher.identity_field else {
            return Err(ValidationError::new(format!(
                "rewrite row {} has no identity field",
                row.row_id
            )));
        };
        find_conservative_disjoint(text, field, &row.from_value, kept)?
    };
    Ok(splice_outside_kept(text, &replaced, &row.to_value, kept))
}

/// Apply `rows` in order to `text`, preserving `keep_names`; returns updated text and rows that changed it.
fn validate_rewrite_row(row: &RenderedSubstitution) -> Result<(), ValidationError> {
    if row.provenance[0].kind == ProvenanceKind::ManifestName
        || row.package_value.is_some()
        || row.matcher.algorithm == MatcherKind::Literal
        || row.matcher.substring
    {
        return Ok(());
    }
    if row.matcher.algorithm != MatcherKind::Conservative {
        return Err(ValidationError::new(format!(
            "rewrite row {} uses non-rewrite matcher {:?}",
            row.row_id,
            row.matcher.algorithm.as_str()
        )));
    }
    if row.matcher.identity_field.is_none() {
        return Err(ValidationError::new(format!(
            "rewrite row {} has no identity field",
            row.row_id
        )));
    }
    Ok(())
}

/// Apply compiled content rows to `text` without cloning when untouched (`Cow::Borrowed`).
pub(crate) fn rewrite_file_cow<'a, 't, I>(
    rows: I,
    text: &'t str,
    keep_names: &[String],
) -> Result<(std::borrow::Cow<'t, str>, Vec<&'a RenderedSubstitution>), ValidationError>
where
    I: IntoIterator<Item = &'a RenderedSubstitution>,
{
    let mut kept: Option<Vec<Span>> = if keep_names.is_empty() {
        Some(Vec::new())
    } else {
        None
    };
    let mut current = std::borrow::Cow::Borrowed(text);
    let mut changed = Vec::new();
    for row in rows {
        validate_rewrite_row(row)?;
        if !row.from_value.is_empty() && !current.contains(&row.from_value) {
            continue;
        }
        let active_kept = kept.get_or_insert_with(|| kept_spans(&current, keep_names));
        let updated = if active_kept.is_empty() {
            rewrite_with_row(row, &current)?
        } else {
            let (u, next_kept) = rewrite_outside_kept(row, &current, active_kept)?;
            *active_kept = next_kept;
            u
        };
        if updated != current.as_ref() {
            changed.push(row);
            current = std::borrow::Cow::Owned(updated);
        }
    }
    Ok((current, changed))
}

/// Apply compiled content rows in order to `text`, respecting `keep_names`.
pub fn rewrite_file<'a, I>(
    rows: I,
    text: &str,
    keep_names: &[String],
) -> Result<(String, Vec<&'a RenderedSubstitution>), ValidationError>
where
    I: IntoIterator<Item = &'a RenderedSubstitution>,
{
    let (out, changed) = rewrite_file_cow(rows, text, keep_names)?;
    Ok((out.into_owned(), changed))
}

/// Apply one row's rewrite matcher directly to `text`.
pub fn rewrite_with_row(row: &RenderedSubstitution, text: &str) -> Result<String, ValidationError> {
    if row.provenance[0].kind == ProvenanceKind::ManifestName {
        return Ok(rewrite_project_name(text, &row.from_value, &row.to_value));
    }
    if row.package_value.is_some() {
        return Ok(rewrite_rust_split(row, text, &[])?.0);
    }
    if row.matcher.algorithm == MatcherKind::Literal || row.matcher.substring {
        return Ok(text.replace(&row.from_value, &row.to_value));
    }
    if row.matcher.algorithm != MatcherKind::Conservative {
        return Err(ValidationError::new(format!(
            "rewrite row {} uses non-rewrite matcher {:?}",
            row.row_id,
            row.matcher.algorithm.as_str()
        )));
    }
    let Some(ref field) = row.matcher.identity_field else {
        return Err(ValidationError::new(format!(
            "rewrite row {} has no identity field",
            row.row_id
        )));
    };
    replace_token(text, field, &row.from_value, &row.to_value)
}

/// Evaluate one compiled consumer [`HuntPolicy`] against `text` outside `kept` spans.
pub fn hunt_occurs(
    row: &RenderedSubstitution,
    policy: &HuntPolicy,
    text: &str,
    kept: &[Span],
) -> Result<bool, ValidationError> {
    let matcher = &policy.matcher;
    if matcher.algorithm == MatcherKind::Literal {
        if kept.is_empty() {
            return Ok(text.contains(&row.from_value));
        }
        return Ok(!matches_outside_kept(text, kept, |t, pos| {
            t.get(pos..)
                .and_then(|s| s.find(&row.from_value))
                .map(|rel| (pos + rel, pos + rel + row.from_value.len()))
        })
        .is_empty());
    }
    let Some(ref field) = matcher.identity_field else {
        return Err(ValidationError::new(format!(
            "hunt for row {} has no identity field",
            row.row_id
        )));
    };
    if matcher.algorithm == MatcherKind::Paranoid {
        let mode = if matcher.substring {
            MatchMode::Substring
        } else {
            MatchMode::Boundary
        };
        if kept.is_empty() {
            return Ok(!find_occurrences(text, field, &row.from_value, mode).is_empty());
        }
        return Ok(!matches_outside_kept(text, kept, |t, pos| {
            find_occurrence_from(t, field, &row.from_value, mode, pos)
        })
        .is_empty());
    }
    if kept.is_empty() {
        let subs = if matcher.substring {
            BTreeSet::from([field.clone()])
        } else {
            BTreeSet::new()
        };
        return occurs(text, field, &row.from_value, &subs);
    }
    if matcher.substring {
        return Ok(!matches_outside_kept(text, kept, |t, pos| {
            t.get(pos..)
                .and_then(|s| s.find(&row.from_value))
                .map(|rel| (pos + rel, pos + rel + row.from_value.len()))
        })
        .is_empty());
    }
    let mut first_err: Option<ValidationError> = None;
    let found = matches_outside_kept(text, kept, |t, pos| {
        if first_err.is_some() {
            return None;
        }
        match find_token_span_from(t, field, &row.from_value, pos) {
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
    Ok(!found.is_empty())
}

/// Return every compiled `(row, policy)` hunt matching `text` on `surface` for `consumer`.
pub fn matching_hunts<'a>(
    table: &'a SubstitutionTable,
    consumer: HuntConsumer,
    surface: Surface,
    text: &str,
    source_scope_path: &str,
    boundary_identity: bool,
) -> Result<Vec<(&'a RenderedSubstitution, &'a HuntPolicy)>, ValidationError> {
    let kept = kept_spans(text, &table.keep_names);
    let mut matches = Vec::new();
    for row in &table.rows {
        if !row_matches_scope(row, source_scope_path) {
            continue;
        }
        for policy in &row.hunts {
            if policy.consumer != consumer || !policy.surfaces.contains(&surface) {
                continue;
            }
            let occurs_here = if boundary_identity
                && policy.matcher.algorithm == MatcherKind::Paranoid
                && policy.matcher.substring
                && let Some(ref field) = policy.matcher.identity_field
            {
                !find_outside_kept(text, field, &row.from_value, MatchMode::Boundary, &kept)
                    .is_empty()
            } else {
                hunt_occurs(row, policy, text, &kept)?
            };
            if occurs_here {
                matches.push((row, policy));
            }
        }
    }
    Ok(matches)
}

/// Compatibility view of rendered `[[replace]]` rules as `(rule, from_value, to_value)`.
pub fn declared_rule_triples(
    table: &SubstitutionTable,
) -> Result<Vec<(ReplaceRule, String, String)>, ValidationError> {
    let mut triples = Vec::new();
    for row in &table.rows {
        let prov = &row.provenance[0];
        if prov.kind != ProvenanceKind::ReplaceRule {
            continue;
        }
        let (Some(pattern), Some(reason)) = (&prov.pattern, &prov.reason) else {
            return Err(ValidationError::new(format!(
                "declared row {} is missing pattern or reason provenance",
                row.row_id
            )));
        };
        triples.push((
            ReplaceRule {
                pattern: pattern.clone(),
                reason: reason.clone(),
                files: row.scope.files.clone(),
                paths: row.rewrite_surfaces.contains(&Surface::Path),
                content: row.rewrite_surfaces.contains(&Surface::Content),
            },
            row.from_value.clone(),
            row.to_value.clone(),
        ));
    }
    Ok(triples)
}

fn rewrite_component(
    row: &RenderedSubstitution,
    component: &str,
) -> Result<String, ValidationError> {
    if row.matcher.algorithm == MatcherKind::Literal {
        return Ok(component.replace(&row.from_value, &row.to_value));
    }
    if row.matcher.algorithm != MatcherKind::Conservative {
        return Err(ValidationError::new(format!(
            "rename row {} uses non-rewrite matcher {:?}",
            row.row_id,
            row.matcher.algorithm.as_str()
        )));
    }
    let Some(ref field) = row.matcher.identity_field else {
        return Err(ValidationError::new(format!(
            "rename row {} has no identity field",
            row.row_id
        )));
    };
    if row.matcher.substring {
        return Ok(component.replace(&row.from_value, &row.to_value));
    }
    replace_token(component, field, &row.from_value, &row.to_value)
}

fn rewritten_path(
    posix: &str,
    path_rows: &[&RenderedSubstitution],
    keep_names: &[String],
) -> Result<(String, BTreeMap<usize, Vec<String>>), ValidationError> {
    let orig_parts: Vec<&str> = posix.split('/').collect();
    let mut parts: Vec<String> = Vec::with_capacity(orig_parts.len());
    let mut row_ids_by_component: BTreeMap<usize, Vec<String>> = BTreeMap::new();

    for (comp_idx, &component) in orig_parts.iter().enumerate() {
        if comp_idx == 0 && component == "press" {
            parts.push(component.to_owned());
            continue;
        }
        let mut rewritten = component.to_owned();
        let mut kept = component_kept_spans(&orig_parts, comp_idx, keep_names);
        for &row in path_rows {
            if !scope_matches(&row.scope, posix) {
                continue;
            }
            let updated = if kept.is_empty() {
                rewrite_component(row, &rewritten)?
            } else {
                let (u, next_kept) = rewrite_outside_kept(row, &rewritten, &kept)?;
                kept = next_kept;
                u
            };
            if updated != rewritten {
                let ids = row_ids_by_component.entry(comp_idx).or_default();
                if !ids.contains(&row.row_id) {
                    ids.push(row.row_id.clone());
                }
                rewritten = updated;
            }
        }
        if !component.is_empty() && rewritten.is_empty() {
            return Err(ValidationError::new(format!(
                "rename would empty a path component of {posix:?} \u{2014} refusing"
            )));
        }
        if matches!(rewritten.as_str(), "." | "..") {
            return Err(ValidationError::new(format!(
                "rename would collapse a path component of {posix:?} to {rewritten:?} \u{2014} refusing"
            )));
        }
        parts.push(rewritten);
    }
    Ok((parts.join("/"), row_ids_by_component))
}

fn compile_rename_plan(
    rows: &[RenderedSubstitution],
    snapshot: &SurfaceSnapshot,
    keep_names: &[String],
) -> Result<RenamePlan, ValidationError> {
    let path_rows: Vec<&RenderedSubstitution> = rows
        .iter()
        .filter(|row| row.rewrite_surfaces.contains(&Surface::Path))
        .collect();
    let mut current_by_source: BTreeMap<String, String> = snapshot
        .entries
        .iter()
        .map(|entry| {
            let p = entry.rel_posix();
            (p.clone(), p)
        })
        .collect();
    let kind_by_source: BTreeMap<String, WorktreeKind> = snapshot
        .entries
        .iter()
        .map(|entry| (entry.rel_posix(), entry.worktree_kind))
        .collect();
    let mut prior_step_ids_by_source: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut steps: Vec<RenameStep> = Vec::new();

    struct RenameGroup {
        new_prefix: String,
        row_ids: BTreeSet<String>,
        source_entries: BTreeSet<String>,
    }

    for pass_number in 1..=MAX_RENAME_PASSES {
        let mut grouped: BTreeMap<String, RenameGroup> = BTreeMap::new();
        for (source, current) in &current_by_source {
            let (rewritten, row_ids_by_comp) = rewritten_path(current, &path_rows, keep_names)?;
            if rewritten == *current {
                continue;
            }
            let current_parts: Vec<&str> = current.split('/').collect();
            let rewritten_parts: Vec<&str> = rewritten.split('/').collect();
            let shallowest = current_parts
                .iter()
                .zip(rewritten_parts.iter())
                .position(|(before, after)| before != after)
                .expect("rewritten != current implies differing component");
            let old_prefix = current_parts[..=shallowest].join("/");
            let new_prefix = rewritten_parts[..=shallowest].join("/");
            let row_ids: BTreeSet<String> = row_ids_by_comp[&shallowest].iter().cloned().collect();

            if let Some(existing) = grouped.get_mut(&old_prefix) {
                if existing.new_prefix != new_prefix {
                    return Err(ValidationError::new(format!(
                        "shared prefix {old_prefix:?} has conflicting destinations \
                         {:?} and {new_prefix:?}",
                        existing.new_prefix
                    )));
                }
                existing.row_ids.extend(row_ids);
                existing.source_entries.insert(source.clone());
            } else {
                grouped.insert(
                    old_prefix,
                    RenameGroup {
                        new_prefix,
                        row_ids,
                        source_entries: BTreeSet::from([source.clone()]),
                    },
                );
            }
        }

        if grouped.is_empty() {
            return Ok(RenamePlan {
                steps,
                visibility_inputs: snapshot.visibility_inputs.clone(),
                virtual_translations: Vec::new(),
                source_entries: Vec::new(),
                symlink_inputs: Vec::new(),
            });
        }

        let mut ordered_groups: Vec<(String, RenameGroup)> = grouped.into_iter().collect();
        ordered_groups.sort_by(|(a, _), (b, _)| {
            b.split('/')
                .count()
                .cmp(&a.split('/').count())
                .then_with(|| a.cmp(b))
        });

        let mut pass_steps = Vec::with_capacity(ordered_groups.len());
        for (idx, (old_prefix, group)) in ordered_groups.into_iter().enumerate() {
            let RenameGroup {
                new_prefix,
                row_ids,
                source_entries,
            } = group;
            let step_index = idx + 1;
            let mut predecessors = Vec::new();
            for source in &source_entries {
                if let Some(prev) = prior_step_ids_by_source.get(source) {
                    for sid in prev {
                        if !predecessors.contains(sid) {
                            predecessors.push(sid.clone());
                        }
                    }
                }
            }
            let exact_source = source_entries.iter().find(|s| {
                current_by_source.get(s.as_str()).map(String::as_str) == Some(&old_prefix)
            });
            let expected_kind = exact_source
                .and_then(|s| kind_by_source.get(s).copied())
                .unwrap_or(WorktreeKind::Directory);
            let ordered_row_ids = path_rows
                .iter()
                .filter(|r| row_ids.contains(&r.row_id))
                .map(|r| r.row_id.clone())
                .collect();
            pass_steps.push(RenameStep {
                step_id: format!("rename:{pass_number}:{step_index}"),
                old_prefix,
                new_prefix,
                pass_number,
                row_ids: ordered_row_ids,
                source_entries: source_entries.into_iter().collect(),
                expected_kind,
                predecessor_step_ids: predecessors,
                closure: Vec::new(),
                destination_kind: None,
            });
        }

        for step in &pass_steps {
            let prefix_slash = format!("{}/", step.old_prefix);
            for (source, current) in &mut current_by_source {
                if *current != step.old_prefix && !current.starts_with(&prefix_slash) {
                    continue;
                }
                let suffix = &current[step.old_prefix.len()..];
                let moved = format!("{}{suffix}", step.new_prefix);
                if loses_kept_name(current, &moved, keep_names) {
                    return Err(ValidationError::new(format!(
                        "keep_names: moving {:?} to {:?} would change a kept name in {current:?}",
                        step.old_prefix, step.new_prefix
                    )));
                }
                *current = moved;
                prior_step_ids_by_source
                    .entry(source.clone())
                    .or_default()
                    .push(step.step_id.clone());
            }
        }
        steps.extend(pass_steps);
    }

    Err(ValidationError::new(format!(
        "rename plan did not reach a fixpoint after {MAX_RENAME_PASSES} passes"
    )))
}

fn node_kind(path: &Path) -> WorktreeKind {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return WorktreeKind::Missing;
    };
    if super::safety::is_reparse_or_symlink(&meta) {
        return WorktreeKind::Symlink;
    }
    let ft = meta.file_type();
    if ft.is_file() {
        WorktreeKind::File
    } else if ft.is_dir() {
        WorktreeKind::Directory
    } else {
        WorktreeKind::Other
    }
}

fn source_prefix_for_step(step: &RenameStep, prior_steps: &[RenameStep]) -> String {
    let mut source_prefix = step.old_prefix.clone();
    for prior in prior_steps.iter().rev() {
        if source_prefix == prior.new_prefix {
            source_prefix = prior.old_prefix.clone();
        } else if source_prefix.starts_with(&prior.new_prefix)
            && source_prefix.as_bytes().get(prior.new_prefix.len()) == Some(&b'/')
        {
            source_prefix = format!(
                "{}{}",
                prior.old_prefix,
                &source_prefix[prior.new_prefix.len()..]
            );
        }
    }
    source_prefix
}

fn prefix_closure(
    target: &Path,
    source_prefix: &str,
    snapshot: &SurfaceSnapshot,
    phase: &str,
) -> Result<Vec<(String, WorktreeKind)>, SafetyError> {
    let indexed: BTreeMap<String, &SurfaceEntry> = snapshot
        .entries
        .iter()
        .map(|entry| (entry.rel_posix(), entry))
        .collect();
    let prefix_slash = format!("{source_prefix}/");
    if let Some(gitlink) = indexed.iter().find_map(|(posix, entry)| {
        (entry.index_kind == Some(IndexKind::Gitlink)
            && (posix == source_prefix || posix.starts_with(&prefix_slash)))
        .then_some(posix.as_str())
    }) {
        return Err(SafetyError::Violation {
            detail: format!(
                "rename prefix {source_prefix:?} would carry gitlink {gitlink:?} \
                 \u{2014} submodule boundaries are immovable"
            ),
        });
    }

    let root = target.join(source_prefix);
    assert_ancestors_real(&root, target)?;
    let mut closure: Vec<(String, WorktreeKind)> = Vec::new();
    let mut findings: Vec<(String, String)> = Vec::new();

    fn walk(
        target: &Path,
        path: &Path,
        indexed: &BTreeMap<String, &SurfaceEntry>,
        closure: &mut Vec<(String, WorktreeKind)>,
        findings: &mut Vec<(String, String)>,
    ) -> Result<usize, SafetyError> {
        let rel = path
            .strip_prefix(target)
            .unwrap_or(path)
            .to_string_lossy()
            .replace('\\', "/");
        let kind = node_kind(path);
        if kind == WorktreeKind::Missing {
            return Err(SafetyError::Violation {
                detail: format!(
                    "rename prefix closure changed during planning: {rel:?} is missing"
                ),
            });
        }
        closure.push((rel.clone(), kind));
        if kind == WorktreeKind::Directory {
            let mut entries: Vec<_> = fs::read_dir(path)
                .map_err(|err| SafetyError::Violation {
                    detail: format!("cannot inspect rename prefix closure {rel:?}: {err}"),
                })?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|err| SafetyError::Violation {
                    detail: format!("cannot inspect rename prefix closure {rel:?}: {err}"),
                })?;
            entries.sort_by_key(fs::DirEntry::file_name);
            let mut child_count = 0usize;
            for child in entries {
                child_count += walk(target, &child.path(), indexed, closure, findings)?;
            }
            if child_count == 0 {
                findings.push(("empty-dir".to_owned(), rel));
                return Ok(1);
            }
            return Ok(child_count + 1);
        }
        let Some(entry) = indexed.get(&rel) else {
            findings.push(("absent".to_owned(), rel));
            return Ok(1);
        };
        if kind == WorktreeKind::Other || entry.worktree_kind != kind {
            return Err(SafetyError::Violation {
                detail: format!(
                    "rename prefix closure kind mismatch for {rel:?}: \
                     inventory={:?}, worktree={kind:?}",
                    entry.worktree_kind
                ),
            });
        }
        Ok(1)
    }

    walk(target, &root, &indexed, &mut closure, &mut findings)?;
    if !findings.is_empty() {
        return Err(SafetyError::RenameClosureUnauthorized {
            source_prefix: source_prefix.to_owned(),
            findings,
            phase: phase.to_owned(),
        });
    }
    closure.sort();
    Ok(closure)
}

fn enrich_rename_plan(
    target: Option<&Path>,
    mut plan: RenamePlan,
    snapshot: &SurfaceSnapshot,
) -> Result<RenamePlan, SafetyError> {
    let Some(root) = target else {
        return Ok(plan);
    };
    let mut enriched = Vec::with_capacity(plan.steps.len());
    for mut step in plan.steps {
        let source_prefix = source_prefix_for_step(&step, &enriched);
        step.closure = prefix_closure(root, &source_prefix, snapshot, "plan")?;
        step.destination_kind = Some(node_kind(&root.join(&step.new_prefix)));
        enriched.push(step);
    }
    plan.steps = enriched;
    Ok(plan)
}

/// Refuse live closure or destination drift before the first mutation.
pub fn revalidate_rename_plan(target: &Path, plan: &RenamePlan) -> Result<(), SafetyError> {
    let snapshot = SurfaceSnapshot {
        entries: plan.source_entries.clone(),
        visibility_inputs: plan.visibility_inputs.clone(),
        git_config_inputs: Vec::new(),
        git_config_effective_sha256: String::new(),
        git_config_include_paths: Vec::new(),
    };
    let mut prior: Vec<RenameStep> = Vec::with_capacity(plan.steps.len());
    for step in &plan.steps {
        let source_prefix = source_prefix_for_step(step, &prior);
        let current_closure = prefix_closure(target, &source_prefix, &snapshot, "apply")?;
        if current_closure != step.closure {
            return Err(SafetyError::Violation {
                detail: format!("rename prefix closure changed after planning: {source_prefix:?}"),
            });
        }
        let current_destination = node_kind(&target.join(&step.new_prefix));
        if Some(current_destination) != step.destination_kind {
            return Err(SafetyError::Violation {
                detail: format!(
                    "rename destination changed after planning: {:?} \
                     (expected {:?}, found {current_destination:?})",
                    step.new_prefix, step.destination_kind
                ),
            });
        }
        prior.push(step.clone());
    }
    Ok(())
}

fn virtual_path_translation(
    posix: &str,
    path_rows: &[&RenderedSubstitution],
    keep_names: &[String],
) -> Result<String, ValidationError> {
    let mut current = posix.to_owned();
    for _ in 0..MAX_RENAME_PASSES {
        let (rewritten, _) = rewritten_path(&current, path_rows, keep_names)?;
        if rewritten == current {
            return Ok(current);
        }
        current = rewritten;
    }
    Err(ValidationError::new(format!(
        "virtual path translation did not reach a fixpoint after {MAX_RENAME_PASSES} passes for {posix:?}"
    )))
}

fn path_occupant_nofollow(target: &Path, posix: &str) -> Option<(String, bool)> {
    let parts: Vec<&str> = posix.split('/').filter(|p| !p.is_empty()).collect();
    let mut current = target.to_path_buf();
    let mut prefix_parts = Vec::with_capacity(parts.len());
    for (idx, part) in parts.iter().enumerate() {
        prefix_parts.push(*part);
        current.push(part);
        let Ok(meta) = fs::symlink_metadata(&current) else {
            return None;
        };
        let is_sym = super::safety::is_reparse_or_symlink(&meta);
        let ft = meta.file_type();
        if idx < parts.len() - 1 && !is_sym && ft.is_dir() {
            continue;
        }
        return Some((prefix_parts.join("/"), is_sym));
    }
    Some((posix.to_owned(), false))
}

fn compile_virtual_translations(
    target: Option<&Path>,
    rows: &[RenderedSubstitution],
    snapshot: &SurfaceSnapshot,
    keep_names: &[String],
) -> Result<Vec<(String, String, String)>, SubstitutionError> {
    let Some(root) = target else {
        return Ok(Vec::new());
    };
    let path_rows: Vec<&RenderedSubstitution> = rows
        .iter()
        .filter(|row| row.rewrite_surfaces.contains(&Surface::Path))
        .collect();
    let mut translations = Vec::new();
    for entry in select_symlink_entries(snapshot) {
        let link = readlink_nofollow(&root.join(&entry.rel))?;
        if Path::new(&link).is_absolute() || link.starts_with('/') {
            continue;
        }
        let rel_posix = entry.rel_posix();
        let target_posix = symlink_target_posix(&rel_posix, &link);
        if target_posix == ".." || target_posix.starts_with("../") {
            continue;
        }
        if fs::symlink_metadata(root.join(&target_posix)).is_ok() {
            continue;
        }
        if let Some((occupied_prefix, is_symlink)) = path_occupant_nofollow(root, &target_posix)
            && (occupied_prefix == target_posix
                || !is_symlink
                || virtual_path_translation(&occupied_prefix, &path_rows, keep_names)?
                    != occupied_prefix)
        {
            continue;
        }
        let translated = virtual_path_translation(&target_posix, &path_rows, keep_names)?;
        if translated != target_posix {
            translations.push((rel_posix, target_posix, translated));
        }
    }
    Ok(translations)
}

fn compile_symlink_inputs(
    target: Option<&Path>,
    snapshot: &SurfaceSnapshot,
) -> Result<Vec<(String, String)>, SafetyError> {
    let Some(root) = target else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for entry in select_symlink_entries(snapshot) {
        out.push((
            entry.rel_posix(),
            readlink_nofollow(&root.join(&entry.rel))?,
        ));
    }
    Ok(out)
}

fn target_relative_visibility_path(target: &Path, visibility: &VisibilityInput) -> Option<String> {
    let abs_vis = std::path::absolute(&visibility.path).ok()?;
    let abs_target = std::path::absolute(target).ok()?;
    let rel = abs_vis.strip_prefix(&abs_target).ok()?;
    Some(rel.to_string_lossy().replace('\\', "/"))
}

fn validate_visibility_projection(
    target: Option<&Path>,
    rows: &[RenderedSubstitution],
    plan: &RenamePlan,
    snapshot: &SurfaceSnapshot,
    rules: &Rules,
) -> Result<(), SubstitutionError> {
    let Some(root) = target else {
        return Ok(());
    };
    let rc = root_control_set();
    let rewrite_entries =
        select_rename_entries(snapshot, &rules.exclude_files, &rules.exclude_dirs, &rc);
    let rewrite_paths: BTreeSet<String> = rewrite_entries
        .iter()
        .filter(|e| e.worktree_kind == WorktreeKind::File)
        .map(SurfaceEntry::rel_posix)
        .collect();
    let virtual_map: BTreeMap<(&str, &str), &str> = plan
        .virtual_translations
        .iter()
        .map(|(link_src, src_tgt, dst_tgt)| {
            ((link_src.as_str(), src_tgt.as_str()), dst_tgt.as_str())
        })
        .collect();

    for visibility in &plan.visibility_inputs {
        let Some(rel) = target_relative_visibility_path(root, visibility) else {
            continue;
        };
        let translated = plan.translate(&rel, None);
        if translated != rel {
            return Err(SafetyError::Violation {
                detail: format!(
                    "Git visibility input {rel:?} would move to {translated:?}; \
                     the shared surface plan would become stale"
                ),
            }
            .into());
        }
        if visibility.kind == WorktreeKind::File && rewrite_paths.contains(&rel) {
            let bytes = read_regular_nofollow(&root.join(&rel))?;
            if let Ok(text) = String::from_utf8(bytes) {
                let (projected, _) = rewrite_file(
                    rows.iter().filter(|r| {
                        r.rewrite_surfaces.contains(&Surface::Content) && row_matches_scope(r, &rel)
                    }),
                    &text,
                    &rules.keep_names,
                )?;
                if projected != text {
                    return Err(SafetyError::Violation {
                        detail: format!(
                            "content rewrite would change Git visibility input {rel:?}; \
                             change and commit ignore policy separately"
                        ),
                    }
                    .into());
                }
            }
        }
        if visibility.kind != WorktreeKind::Symlink {
            continue;
        }
        let Some(ref link) = visibility.link_text else {
            continue;
        };
        if Path::new(link).is_absolute() || link.starts_with('/') {
            continue;
        }
        let source_target = symlink_target_posix(&rel, link);
        let mut projected_target = plan.translate(&source_target, None);
        if projected_target == source_target
            && let Some(&virt) = virtual_map.get(&(rel.as_str(), source_target.as_str()))
        {
            projected_target = virt.to_owned();
        }
        if projected_target != source_target {
            return Err(SafetyError::Violation {
                detail: format!(
                    "symlink retarget would change Git visibility input {rel:?}; \
                     change and commit ignore policy separately"
                ),
            }
            .into());
        }
    }
    Ok(())
}

/// Recapture Git visibility fingerprints before any authorized mutation.
pub fn revalidate_visibility_inputs(target: &Path, plan: &RenamePlan) -> Result<(), SafetyError> {
    let current = capture_surface_snapshot(target)?.visibility_inputs;
    if current != plan.visibility_inputs {
        return Err(SafetyError::Violation {
            detail: "Git visibility inputs changed after planning; nothing was written".to_owned(),
        });
    }
    Ok(())
}

/// Refuse a position-zero reset that would mutate an active ignore input.
pub fn validate_reset_visibility(
    target: &Path,
    plan: &RenamePlan,
    resets: &[(String, String)],
) -> Result<(), SafetyError> {
    let visibility_by_rel: BTreeMap<String, &VisibilityInput> = plan
        .visibility_inputs
        .iter()
        .filter_map(|item| target_relative_visibility_path(target, item).map(|rel| (rel, item)))
        .collect();
    for (rel, stub) in resets {
        let Some(vis) = visibility_by_rel.get(rel) else {
            continue;
        };
        if vis.kind != WorktreeKind::File
            || read_regular_nofollow(&target.join(rel))? != stub.as_bytes()
        {
            return Err(SafetyError::Violation {
                detail: format!(
                    "reset would change Git visibility input {rel:?}; \
                     change and commit ignore policy separately"
                ),
            });
        }
    }
    Ok(())
}

/// Revalidate all frozen-plan filesystem facts (visibility, closures, destinations, symlinks) before mutation.
pub fn revalidate_substitution_table(
    target: &Path,
    table: &SubstitutionTable,
) -> Result<(), SafetyError> {
    revalidate_visibility_inputs(target, &table.rename_plan)?;
    revalidate_rename_plan(target, &table.rename_plan)?;
    for (rel, expected_link) in &table.rename_plan.symlink_inputs {
        let current_link =
            readlink_nofollow(&target.join(rel)).map_err(|_| SafetyError::Violation {
                detail: format!("symlink changed after planning: {rel:?}"),
            })?;
        if current_link != *expected_link {
            return Err(SafetyError::Violation {
                detail: format!(
                    "symlink changed after planning: {rel:?} \
                     (expected {expected_link:?}, found {current_link:?})"
                ),
            });
        }
    }
    Ok(())
}

fn identity_hunts(
    field: &str,
    matcher: &MatcherSpec,
    renames_paths: bool,
    enabled_display_form: bool,
    disabled_display_form: bool,
) -> Vec<HuntPolicy> {
    let paranoid = MatcherSpec {
        algorithm: MatcherKind::Paranoid,
        identity_field: Some(field.to_owned()),
        substring: matcher.substring,
    };
    let mut hunts = Vec::new();
    if !disabled_display_form {
        let mut doctor_surfaces = BTreeSet::from([Surface::Content, Surface::Symlink]);
        if renames_paths || enabled_display_form || field == "npm_name" {
            doctor_surfaces.insert(Surface::Path);
        }
        hunts.push(HuntPolicy {
            consumer: HuntConsumer::Doctor,
            matcher: matcher.clone(),
            surfaces: doctor_surfaces,
            scope_coordinates: ScopeCoordinates::CurrentOrSource,
        });
    }
    hunts.push(HuntPolicy {
        consumer: HuntConsumer::ResetStub,
        matcher: paranoid.clone(),
        surfaces: BTreeSet::from([Surface::Content]),
        scope_coordinates: ScopeCoordinates::Source,
    });
    hunts.push(HuntPolicy {
        consumer: HuntConsumer::ResetPath,
        matcher: paranoid.clone(),
        surfaces: BTreeSet::from([Surface::Path]),
        scope_coordinates: ScopeCoordinates::Source,
    });
    hunts.push(HuntPolicy {
        consumer: HuntConsumer::Regeneration,
        matcher: paranoid,
        surfaces: BTreeSet::from([Surface::Content, Surface::Path]),
        scope_coordinates: ScopeCoordinates::Source,
    });
    hunts
}

fn declared_hunts(rule: &ReplaceRule) -> Vec<HuntPolicy> {
    let literal = MatcherSpec {
        algorithm: MatcherKind::Literal,
        identity_field: None,
        substring: false,
    };
    let mut hunts = Vec::new();
    let mut doctor_surfaces = BTreeSet::new();
    if rule.content {
        doctor_surfaces.insert(Surface::Content);
    }
    if rule.paths {
        doctor_surfaces.insert(Surface::Path);
        doctor_surfaces.insert(Surface::Symlink);
    }
    if !doctor_surfaces.is_empty() {
        hunts.push(HuntPolicy {
            consumer: HuntConsumer::Doctor,
            matcher: literal.clone(),
            surfaces: doctor_surfaces,
            scope_coordinates: ScopeCoordinates::CurrentOrSource,
        });
    }
    if rule.content {
        hunts.push(HuntPolicy {
            consumer: HuntConsumer::ResetStub,
            matcher: literal.clone(),
            surfaces: BTreeSet::from([Surface::Content]),
            scope_coordinates: ScopeCoordinates::Source,
        });
    }
    if rule.paths {
        hunts.push(HuntPolicy {
            consumer: HuntConsumer::ResetPath,
            matcher: literal.clone(),
            surfaces: BTreeSet::from([Surface::Path]),
            scope_coordinates: ScopeCoordinates::Source,
        });
    }
    let mut regen_surfaces = BTreeSet::new();
    if rule.content {
        regen_surfaces.insert(Surface::Content);
    }
    if rule.paths {
        regen_surfaces.insert(Surface::Path);
    }
    if !regen_surfaces.is_empty() {
        hunts.push(HuntPolicy {
            consumer: HuntConsumer::Regeneration,
            matcher: literal,
            surfaces: regen_surfaces,
            scope_coordinates: ScopeCoordinates::Source,
        });
    }
    hunts
}

fn declared_rows(
    source: &Identity,
    destination: &Identity,
    rules: &Rules,
) -> Result<Vec<RenderedSubstitution>, ValidationError> {
    let mut rows = Vec::new();
    for (idx, rule) in rules.replace.iter().enumerate() {
        let index = idx + 1;
        let from_value = render_replace_pattern(&rule.pattern, source)?;
        let to_value = render_replace_pattern(&rule.pattern, destination)?;
        if from_value == to_value {
            continue;
        }
        let mut rewrite_surfaces = BTreeSet::new();
        if rule.content {
            rewrite_surfaces.insert(Surface::Content);
        }
        if rule.paths {
            rewrite_surfaces.insert(Surface::Path);
        }
        rows.push(RenderedSubstitution {
            row_id: format!("replace:{index}"),
            provenance: vec![Provenance {
                kind: ProvenanceKind::ReplaceRule,
                name: format!("replace[{index}]"),
                declaration_index: Some(index),
                pattern: Some(rule.pattern.clone()),
                reason: Some(rule.reason.clone()),
            }],
            matcher: MatcherSpec {
                algorithm: MatcherKind::Literal,
                identity_field: None,
                substring: false,
            },
            from_value,
            to_value,
            rewrite_surfaces,
            hunts: declared_hunts(rule),
            scope: Scope {
                files: rule.files.clone(),
            },
            package_value: None,
        });
    }
    Ok(rows)
}

/// Which `[[cargo_split]]` spelling applies to `posix` (`Cargo.toml` and `.rs` take precedence).
#[must_use]
pub fn split_spelling(split: &CargoSplit, posix: &str) -> Option<SplitSpelling> {
    if posix_basename(posix) == "Cargo.toml" {
        return Some(SplitSpelling::Package);
    }
    if posix.ends_with(".rs") {
        return Some(SplitSpelling::Identifier);
    }
    let package = split
        .package_files
        .iter()
        .any(|glob| fnmatch_case(posix, glob));
    let ident = split
        .identifier_files
        .iter()
        .any(|glob| fnmatch_case(posix, glob));
    match (package, ident) {
        (true, true) => Some(SplitSpelling::Both),
        (true, false) => Some(SplitSpelling::Package),
        (false, true) => Some(SplitSpelling::Identifier),
        (false, false) => None,
    }
}

/// Declared `[[cargo_split]]` entries whose role is genuinely split by this press.
#[must_use]
pub fn active_cargo_splits(
    source: &Identity,
    destination: &Identity,
    rules: &Rules,
) -> Vec<CargoSplit> {
    let active_roles = cargo_split_roles(
        source,
        destination,
        rules.cargo_split.iter().map(|s| s.role.as_str()),
    );
    rules
        .cargo_split
        .iter()
        .filter(|s| active_roles.contains(&s.role))
        .cloned()
        .collect()
}

fn content_surface_paths_from_snapshot(snapshot: &SurfaceSnapshot, rules: &Rules) -> Vec<String> {
    let rc = root_control_set();
    select_content_rewrite_entries(snapshot, &rules.exclude_files, &rules.exclude_dirs, &rc)
        .into_iter()
        .map(|entry| entry.rel_posix())
        .collect()
}

fn content_surface_paths(
    target: &Path,
    rules: &Rules,
    snapshot: Option<&SurfaceSnapshot>,
) -> Result<Vec<String>, SafetyError> {
    if let Some(snap) = snapshot {
        return Ok(content_surface_paths_from_snapshot(snap, rules));
    }
    let owned = capture_surface_snapshot(target)?;
    Ok(content_surface_paths_from_snapshot(&owned, rules))
}

fn split_rows(
    row: &RenderedSubstitution,
    split: &CargoSplit,
    destination_name: &str,
    paths: &[String],
) -> Vec<RenderedSubstitution> {
    let mut pkg_paths = Vec::new();
    let mut rust_paths = Vec::new();
    let mut declared_ident_paths = Vec::new();
    for path in paths {
        match split_spelling(split, path) {
            Some(SplitSpelling::Package) => pkg_paths.push(path.clone()),
            Some(SplitSpelling::Identifier) => {
                if path.ends_with(".rs") {
                    rust_paths.push(path.clone());
                } else {
                    declared_ident_paths.push(path.clone());
                }
            }
            Some(SplitSpelling::Both) | None => {}
        }
    }
    let field = format!("{CARGO_IDENT_PREFIX}{}", split.role);
    let ident_matcher = MatcherSpec {
        algorithm: MatcherKind::Conservative,
        identity_field: Some(field.clone()),
        substring: row.matcher.substring,
    };
    let mut out = Vec::new();
    if !pkg_paths.is_empty() {
        let mut pkg_row = row.clone();
        pkg_row.rewrite_surfaces = BTreeSet::from([Surface::Content]);
        pkg_row.scope = Scope { files: pkg_paths };
        out.push(pkg_row);
    }
    for (files, suffix, package_value) in [
        (
            rust_paths,
            SPLIT_RUST_ROW_SUFFIX,
            Some(destination_name.to_owned()),
        ),
        (declared_ident_paths, "", None),
    ] {
        if files.is_empty() {
            continue;
        }
        out.push(RenderedSubstitution {
            row_id: format!("identity:{field}{suffix}"),
            provenance: vec![Provenance {
                kind: ProvenanceKind::Identity,
                name: field.clone(),
                declaration_index: None,
                pattern: None,
                reason: None,
            }],
            matcher: ident_matcher.clone(),
            from_value: row.from_value.clone(),
            to_value: cargo_ident(destination_name),
            rewrite_surfaces: BTreeSet::from([Surface::Content]),
            hunts: identity_hunts(&field, &ident_matcher, false, false, false),
            scope: Scope { files },
            package_value,
        });
    }
    if row.rewrite_surfaces.contains(&Surface::Path) {
        let mut path_row = row.clone();
        path_row.row_id = format!("{}{SPLIT_PATH_ROW_SUFFIX}", row.row_id);
        path_row.rewrite_surfaces = BTreeSet::from([Surface::Path]);
        out.push(path_row);
    }
    out
}

fn identity_rows(
    source: &Identity,
    destination: &Identity,
    rules: &Rules,
    target: Option<&Path>,
    snapshot: Option<&SurfaceSnapshot>,
) -> Result<Vec<RenderedSubstitution>, SubstitutionError> {
    let source_ordered = source.as_ordered_fields();
    let dest_map: BTreeMap<&str, String> = destination.as_ordered_fields().into_iter().collect();
    let mut values: Vec<(String, String, String, bool, bool)> = Vec::new();

    for (field, from_value) in source_ordered {
        if field == "display_name" {
            continue;
        }
        let Some(to_value) = dest_map.get(field) else {
            continue;
        };
        if from_value != *to_value {
            values.push((field.to_owned(), from_value, to_value.clone(), false, false));
        }
    }

    if let (Some(src_dn), Some(dst_dn)) = (&source.display_name, &destination.display_name) {
        let src_forms = display_forms(src_dn);
        let dst_forms = display_forms(dst_dn);
        let enabled_forms: BTreeSet<&str> =
            rules.display_forms.iter().map(String::as_str).collect();
        for &form in DISPLAY_FORM_NAMES {
            let from_val = src_forms.get(form).expect("display form");
            let to_val = dst_forms.get(form).expect("display form");
            if from_val == to_val {
                continue;
            }
            let enabled = enabled_forms.contains(form);
            values.push((
                format!("display_name_{form}"),
                from_val.to_owned(),
                to_val.to_owned(),
                enabled,
                !enabled,
            ));
        }
    }

    for (tag, from_value, to_value) in cargo_name_pairs(source, destination)
        .into_iter()
        .chain(cargo_bin_env_pairs(source, destination))
    {
        values.push((tag, from_value, to_value, false, false));
    }

    values.sort_by(|a, b| {
        b.1.chars()
            .count()
            .cmp(&a.1.chars().count())
            .then_with(|| exact_name_rank(&a.0).cmp(&exact_name_rank(&b.0)))
    });

    let mut rows = Vec::with_capacity(values.len());
    for (field, from_value, to_value, enabled_display, disabled_display) in values {
        let is_display = field.starts_with("display_name_");
        let substring = rules.substring_rewrite_fields.contains(&field);
        let matcher = MatcherSpec {
            algorithm: MatcherKind::Conservative,
            identity_field: Some(field.clone()),
            substring,
        };
        let mut rewrite_surfaces = BTreeSet::new();
        if !disabled_display {
            rewrite_surfaces.insert(Surface::Content);
            if pair_renames_paths(&field, &from_value, &to_value) {
                rewrite_surfaces.insert(Surface::Path);
            }
        }
        let kind = if is_display {
            ProvenanceKind::DisplayForm
        } else {
            ProvenanceKind::Identity
        };
        rows.push(RenderedSubstitution {
            row_id: format!("identity:{field}"),
            provenance: vec![Provenance {
                kind,
                name: field.clone(),
                declaration_index: None,
                pattern: None,
                reason: None,
            }],
            hunts: identity_hunts(
                &field,
                &matcher,
                field_renames_paths(&field, &from_value),
                enabled_display,
                disabled_display,
            ),
            matcher,
            from_value,
            to_value,
            rewrite_surfaces,
            scope: Scope::default(),
            package_value: None,
        });
    }

    let splits = active_cargo_splits(source, destination, rules);
    if splits.is_empty() {
        return Ok(rows);
    }
    let paths = match (snapshot, target) {
        (Some(snap), _) => content_surface_paths_from_snapshot(snap, rules),
        (None, Some(root)) => content_surface_paths(root, rules, None)?,
        (None, None) => Vec::new(),
    };
    let by_field: BTreeMap<String, &CargoSplit> = splits
        .iter()
        .map(|s| (format!("{CARGO_EXACT_PREFIX}{}", s.role), s))
        .collect();
    let mut split_out = Vec::with_capacity(rows.len());
    for row in rows {
        if let Some(&split) = by_field.get(&row.provenance[0].name) {
            let dest_name = &destination.cargo_names[&split.role];
            split_out.extend(split_rows(&row, split, dest_name, &paths));
        } else {
            split_out.push(row);
        }
    }
    Ok(split_out)
}

fn manifest_text(target: Option<&Path>, rules: &Rules) -> Option<(String, String)> {
    let root = target?;
    if let Some(ref langs) = rules.languages
        && !langs.contains(&Language::Python)
    {
        return None;
    }
    let bytes = read_regular_nofollow(&root.join("pyproject.toml")).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let name = project_name(&text)?;
    Some((text, name))
}

fn hyphen_rows(
    source: &Identity,
    destination: &Identity,
    target: Option<&Path>,
    rules: &Rules,
) -> Vec<RenderedSubstitution> {
    let Some(hyphen) = distinct_hyphen_form(source, destination) else {
        return Vec::new();
    };
    let field = "package_name_hyphen";
    let proven = manifest_text(target, rules).is_some_and(|(_, name)| name == hyphen);
    let matcher = MatcherSpec {
        algorithm: MatcherKind::Conservative,
        identity_field: Some(field.to_owned()),
        substring: false,
    };
    let rewrite_surfaces = if proven {
        BTreeSet::from([Surface::Content, Surface::Path])
    } else {
        BTreeSet::new()
    };
    vec![RenderedSubstitution {
        row_id: format!("identity:{field}"),
        provenance: vec![Provenance {
            kind: ProvenanceKind::Identity,
            name: field.to_owned(),
            declaration_index: None,
            pattern: None,
            reason: None,
        }],
        hunts: vec![HuntPolicy {
            consumer: HuntConsumer::Doctor,
            matcher: matcher.clone(),
            surfaces: BTreeSet::from([Surface::Content, Surface::Path, Surface::Symlink]),
            scope_coordinates: ScopeCoordinates::CurrentOrSource,
        }],
        matcher,
        from_value: hyphen,
        to_value: destination.package_name.replace('_', "-"),
        rewrite_surfaces,
        scope: Scope::default(),
        package_value: None,
    }]
}

fn manifest_name_rows(
    source: &Identity,
    destination: &Identity,
    target: Option<&Path>,
    rules: &Rules,
) -> Vec<RenderedSubstitution> {
    let hyphen = source.package_name.replace('_', "-");
    let to_value = destination.package_name.replace('_', "-");
    if hyphen == source.package_name
        || hyphen == to_value
        || distinct_hyphen_form(source, destination).is_some()
    {
        return Vec::new();
    }
    let Some((text, proj_name)) = manifest_text(target, rules) else {
        return Vec::new();
    };
    if proj_name != hyphen {
        return Vec::new();
    }
    let dest_map: BTreeMap<&str, String> = destination.as_ordered_fields().into_iter().collect();
    let owners: Vec<&str> = source
        .as_ordered_fields()
        .into_iter()
        .filter(|(name, value)| *name != "package_name" && *value == hyphen)
        .map(|(name, _)| name)
        .collect();
    if !owners.is_empty()
        && owners
            .iter()
            .all(|name| dest_map.get(name).map(String::as_str) == Some(to_value.as_str()))
    {
        return Vec::new();
    }
    let double_quoted = format!("\"{hyphen}\"");
    let single_quoted = format!("'{hyphen}'");
    for m in MANIFEST_NAME_LINE_RE.find_iter(&text) {
        let from_value = m.as_str().trim_start();
        if !from_value.ends_with(&double_quoted) && !from_value.ends_with(&single_quoted) {
            continue;
        }
        let rewritten = from_value.replace(&hyphen, &to_value);
        if rewrite_project_name(&text, from_value, &rewritten) == text {
            continue;
        }
        return vec![RenderedSubstitution {
            row_id: "manifest:name".to_owned(),
            provenance: vec![Provenance {
                kind: ProvenanceKind::ManifestName,
                name: "package_name".to_owned(),
                declaration_index: None,
                pattern: None,
                reason: None,
            }],
            matcher: MatcherSpec {
                algorithm: MatcherKind::Literal,
                identity_field: None,
                substring: false,
            },
            from_value: from_value.to_owned(),
            to_value: rewritten,
            rewrite_surfaces: BTreeSet::from([Surface::Content]),
            hunts: Vec::new(),
            scope: Scope {
                files: vec!["pyproject.toml".to_owned()],
            },
            package_value: None,
        }];
    }
    Vec::new()
}

fn merge_row_metadata(
    owner: &RenderedSubstitution,
    additions: &[&RenderedSubstitution],
) -> RenderedSubstitution {
    let mut provenance = owner.provenance.clone();
    let mut hunts = owner.hunts.clone();
    for add in additions {
        for p in &add.provenance {
            if !provenance.contains(p) {
                provenance.push(p.clone());
            }
        }
        for h in &add.hunts {
            if !hunts.contains(h) {
                hunts.push(h.clone());
            }
        }
    }
    RenderedSubstitution {
        provenance,
        hunts,
        ..owner.clone()
    }
}

fn collapse_display_rows(
    rows: Vec<RenderedSubstitution>,
    rules: &Rules,
) -> Vec<RenderedSubstitution> {
    let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (idx, row) in rows.iter().enumerate() {
        if row.provenance[0].kind == ProvenanceKind::DisplayForm {
            groups.entry(row.from_value.clone()).or_default().push(idx);
        }
    }
    let enabled_order: BTreeMap<String, usize> = rules
        .display_forms
        .iter()
        .enumerate()
        .map(|(i, form)| (format!("display_name_{form}"), i))
        .collect();
    let canonical_order: BTreeMap<String, usize> = DISPLAY_FORM_NAMES
        .iter()
        .enumerate()
        .map(|(i, form)| (format!("display_name_{form}"), i))
        .collect();

    let mut collapsed_by_source: BTreeMap<String, RenderedSubstitution> = BTreeMap::new();
    for (from_value, indices) in groups {
        if indices.len() == 1 {
            collapsed_by_source.insert(from_value, rows[indices[0]].clone());
            continue;
        }
        let enabled: Vec<usize> = indices
            .iter()
            .copied()
            .filter(|&i| enabled_order.contains_key(&rows[i].provenance[0].name))
            .collect();
        let owner_idx = if !enabled.is_empty() {
            *enabled
                .iter()
                .min_by_key(|&&i| enabled_order[&rows[i].provenance[0].name])
                .expect("non-empty enabled")
        } else {
            *indices
                .iter()
                .min_by_key(|&&i| canonical_order[&rows[i].provenance[0].name])
                .expect("non-empty group")
        };
        let additions: Vec<&RenderedSubstitution> = indices
            .iter()
            .copied()
            .filter(|&i| i != owner_idx)
            .map(|i| &rows[i])
            .collect();
        collapsed_by_source.insert(from_value, merge_row_metadata(&rows[owner_idx], &additions));
    }

    let mut result = Vec::with_capacity(rows.len());
    let mut emitted = BTreeSet::new();
    for row in rows {
        if row.provenance[0].kind != ProvenanceKind::DisplayForm {
            result.push(row);
            continue;
        }
        if emitted.insert(row.from_value.clone()) {
            result.push(collapsed_by_source[&row.from_value].clone());
        }
    }
    result
}

fn normalize_rows(
    declared: Vec<RenderedSubstitution>,
    identity: Vec<RenderedSubstitution>,
    rules: &Rules,
) -> Vec<RenderedSubstitution> {
    let collapsed_identity = collapse_display_rows(identity, rules);
    let mut identity_owners: Vec<RenderedSubstitution> =
        Vec::with_capacity(collapsed_identity.len());

    for row in collapsed_identity {
        let dup_idx = identity_owners
            .iter()
            .position(|prior| {
                prior.from_value == row.from_value
                    && prior.to_value == row.to_value
                    && prior.matcher.substring == row.matcher.substring
            })
            .or_else(|| {
                identity_owners.iter().position(|prior| {
                    prior.from_value == row.from_value && prior.to_value == row.to_value
                })
            });
        let keep_separate = match dup_idx {
            None => true,
            Some(idx) => {
                let prior = &identity_owners[idx];
                (matches!(row.provenance[0].name.as_str(), "npm_name" | "cli_name")
                    && row.rewrite_surfaces.contains(&Surface::Path)
                    && !prior.rewrite_surfaces.contains(&Surface::Path))
                    || (row.matcher.substring && !prior.matcher.substring)
                    || row.row_id.ends_with(SPLIT_PATH_ROW_SUFFIX)
                    || (!row.scope.files.is_empty() && row.scope != prior.scope)
            }
        };
        if keep_separate {
            identity_owners.push(row);
        } else if let Some(idx) = dup_idx {
            identity_owners[idx] = merge_row_metadata(&identity_owners[idx], &[&row]);
        }
    }

    let mut normalized: Vec<RenderedSubstitution> =
        Vec::with_capacity(declared.len() + identity_owners.len());
    for row in declared.into_iter().chain(identity_owners) {
        let dup_idx = normalized.iter().position(|prior| {
            prior.matcher == row.matcher
                && prior.from_value == row.from_value
                && prior.to_value == row.to_value
                && prior.rewrite_surfaces == row.rewrite_surfaces
                && prior.hunts == row.hunts
                && prior.scope == row.scope
        });
        if let Some(idx) = dup_idx {
            normalized[idx] = merge_row_metadata(&normalized[idx], &[&row]);
        } else {
            normalized.push(row);
        }
    }
    normalized
}

fn validate_rows(
    rows: &[RenderedSubstitution],
    destination: &Identity,
    rules: &Rules,
    snapshot: &SurfaceSnapshot,
    dangling_target_paths: &[String],
) -> Result<(), ValidationError> {
    let mut candidates = Vec::new();
    for row in rows {
        if row.rewrite_surfaces.is_empty() {
            continue;
        }
        let mut validator_surfaces: BTreeSet<String> = row
            .rewrite_surfaces
            .iter()
            .map(|s| s.as_str().to_owned())
            .collect();
        let prov = &row.provenance[0];
        if prov.kind == ProvenanceKind::ReplaceRule && row.rewrite_surfaces.contains(&Surface::Path)
        {
            validator_surfaces.insert("symlink".to_owned());
        }
        if prov.kind == ProvenanceKind::Identity
            && !prov.name.starts_with("display_name_")
            && row.scope.files.is_empty()
        {
            validator_surfaces.insert("symlink".to_owned());
        }
        let provenance = row
            .provenance
            .iter()
            .map(|item| {
                if item.kind == ProvenanceKind::ReplaceRule {
                    format!(
                        "{} pattern={:?} reason={:?}",
                        item.name,
                        item.pattern.as_deref().unwrap_or(""),
                        item.reason.as_deref().unwrap_or("")
                    )
                } else {
                    item.name.clone()
                }
            })
            .collect();
        candidates.push(PipelineCandidate {
            row_id: row.row_id.clone(),
            from_value: row.from_value.clone(),
            to_value: row.to_value.clone(),
            rewrite_surfaces: validator_surfaces,
            matcher: row.matcher.clone(),
            files: row.scope.files.clone(),
            provenance,
            ambiguity_family: (prov.kind == ProvenanceKind::DisplayForm)
                .then(|| "display_name".to_owned()),
        });
    }

    let mut destination_sinks: BTreeMap<String, String> = destination
        .as_ordered_fields()
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
    if let Some(ref dn) = destination.display_name {
        destination_sinks.remove("display_name");
        let rendered = display_forms(dn);
        for form in &rules.display_forms {
            if let Some(val) = rendered.get(form) {
                destination_sinks.insert(format!("display_name_{form}"), val.to_owned());
            }
        }
    }
    for (k, v) in cargo_field_values(destination) {
        destination_sinks.insert(k, v);
    }

    let mut initial_paths = Vec::new();
    let mut seen_paths = BTreeSet::new();
    for p in snapshot
        .entries
        .iter()
        .map(SurfaceEntry::rel_posix)
        .chain(dangling_target_paths.iter().cloned())
    {
        if seen_paths.insert(p.clone()) {
            initial_paths.push(p);
        }
    }
    let initial_symlink_paths: BTreeSet<String> = snapshot
        .entries
        .iter()
        .filter(|e| e.worktree_kind == WorktreeKind::Symlink)
        .map(SurfaceEntry::rel_posix)
        .collect();
    let sinks: Vec<StabilitySink> = destination_sinks
        .into_iter()
        .map(|(field, value)| StabilitySink {
            sink_id: format!("destination:{field}"),
            value,
            provenance: vec![format!("destination identity field:{field}")],
        })
        .collect();

    validate_pipeline(
        &candidates,
        Some(&initial_paths),
        &initial_symlink_paths,
        &sinks,
        &rules.keep_names,
    )?;
    Ok(())
}

fn stale_emission_err(row: &RenderedSubstitution, output: &str) -> ValidationError {
    ValidationError::new(format!(
        "stale-source emission: {} source {:?} is still found in destination value {output:?}; \
         press in two steps via an intermediate identity",
        row.row_id, row.from_value
    ))
}

fn refuse_cargo_owner_stale_output(
    rows: &[RenderedSubstitution],
    destination: &Identity,
) -> Result<(), ValidationError> {
    let cargo_outputs: BTreeSet<String> = cargo_field_values(destination).into_values().collect();
    let mut outputs = cargo_outputs.clone();
    for row in rows {
        if !row.rewrite_surfaces.is_empty()
            && !row.provenance[0].name.starts_with(CARGO_BIN_ENV_TAG)
        {
            outputs.insert(row.to_value.clone());
        }
    }
    for row in rows {
        if !is_cargo_field(&row.provenance[0].name) {
            continue;
        }
        for policy in &row.hunts {
            let candidates = if policy.consumer == HuntConsumer::Doctor {
                &outputs
            } else {
                &cargo_outputs
            };
            for output in candidates {
                if hunt_occurs(row, policy, output, &[])? {
                    return Err(stale_emission_err(row, output));
                }
            }
        }
    }
    Ok(())
}

fn refuse_regenerated_cargo_leak(
    rows: &[RenderedSubstitution],
    destination: &Identity,
    rules: &Rules,
) -> Result<(), ValidationError> {
    let cargo_outputs: BTreeSet<String> = cargo_field_values(destination).into_values().collect();
    if cargo_outputs.is_empty() {
        return Ok(());
    }
    let regenerated: Vec<&str> = if rules.regenerate.is_empty() {
        vec!["Cargo.lock"]
    } else {
        rules.regenerate.iter().map(|r| r.file.as_str()).collect()
    };
    for row in rows {
        if is_cargo_field(&row.provenance[0].name)
            || !regenerated.iter().any(|path| row_matches_scope(row, path))
        {
            continue;
        }
        for policy in &row.hunts {
            if policy.consumer != HuntConsumer::Regeneration {
                continue;
            }
            for output in &cargo_outputs {
                let kept = kept_spans(output, &rules.keep_names);
                if hunt_occurs(row, policy, output, &kept)? {
                    return Err(stale_emission_err(row, output));
                }
            }
        }
    }
    Ok(())
}

fn compiled_rows(
    source: &Identity,
    destination: &Identity,
    target: Option<&Path>,
    rules: &Rules,
    snapshot: Option<&SurfaceSnapshot>,
) -> Result<Vec<RenderedSubstitution>, SubstitutionError> {
    let mut declared = manifest_name_rows(source, destination, target, rules);
    declared.extend(declared_rows(source, destination, rules)?);
    let mut id_rows = identity_rows(source, destination, rules, target, snapshot)?;
    id_rows.extend(hyphen_rows(source, destination, target, rules));
    id_rows.sort_by_key(|a| std::cmp::Reverse(a.from_value.chars().count()));
    Ok(normalize_rows(declared, id_rows, rules))
}

/// Build a closure applying the real identity content rewrite rows in compiled order.
pub fn identity_row_rewriter(
    source: &Identity,
    destination: &Identity,
    target: Option<&Path>,
    rules: &Rules,
) -> Result<impl Fn(&str) -> Result<String, ValidationError> + use<>, SubstitutionError> {
    identity_row_rewriter_with_snapshot(source, destination, target, rules, None)
}

pub(crate) fn identity_row_rewriter_with_snapshot(
    source: &Identity,
    destination: &Identity,
    target: Option<&Path>,
    rules: &Rules,
    snapshot: Option<&SurfaceSnapshot>,
) -> Result<impl Fn(&str) -> Result<String, ValidationError> + use<>, SubstitutionError> {
    let mut id_rows = identity_rows(source, destination, rules, target, snapshot)?;
    id_rows.extend(hyphen_rows(source, destination, target, rules));
    id_rows.sort_by_key(|a| std::cmp::Reverse(a.from_value.chars().count()));
    let active: Vec<RenderedSubstitution> = normalize_rows(Vec::new(), id_rows, rules)
        .into_iter()
        .filter(|r| r.rewrite_surfaces.contains(&Surface::Content))
        .collect();
    Ok(move |text: &str| {
        let mut current = text.to_owned();
        for row in &active {
            current = rewrite_with_row(row, &current)?;
        }
        Ok(current)
    })
}

fn declared_path_follows(
    before: &DeclaredPath,
    after: &DeclaredPath,
    manifest: &str,
    plan: &RenamePlan,
    directories: &BTreeSet<String>,
) -> bool {
    let old = posix_normpath(&posix_join(posix_dirname(manifest), &before.value));
    let new = posix_normpath(&posix_join(
        posix_dirname(&plan.translate(manifest, None)),
        &after.value,
    ));
    if !before.is_glob() {
        return plan.translate(&old, None) == new;
    }
    if old == ".." || old.starts_with("../") || old.starts_with('/') {
        return before.value == after.value;
    }
    let matched: BTreeSet<String> = directories
        .iter()
        .filter(|path| posix_full_match(path, &old))
        .map(|path| plan.translate(path, None))
        .collect();
    let moved_matched: BTreeSet<String> = directories
        .iter()
        .map(|path| plan.translate(path, None))
        .filter(|moved| posix_full_match(moved, &new))
        .collect();
    matched == moved_matched
}

fn is_removed(path: &str, removed_files: &BTreeSet<String>, removed_dirs: &[String]) -> bool {
    removed_files.contains(path) || removed_dirs.iter().any(|d| path.starts_with(d.as_str()))
}

fn rewritten_texts_with_bin_env(
    target: &Path,
    rows: &[&RenderedSubstitution],
    snapshot: &SurfaceSnapshot,
    rewritten: &BTreeSet<String>,
    removed_files: &BTreeSet<String>,
    removed_dirs: &[String],
    rules: &Rules,
) -> Result<Vec<(String, String, String)>, SubstitutionError> {
    let mut found = Vec::new();
    for entry in &snapshot.entries {
        let path = entry.rel_posix();
        if !entry.tracked
            || entry.worktree_kind != WorktreeKind::File
            || is_removed(&path, removed_files, removed_dirs)
        {
            continue;
        }
        let bytes = read_regular_nofollow(&target.join(&path))?;
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        if !text.contains("CARGO_BIN_EXE_") {
            continue;
        }
        let new_text = if rewritten.contains(&path) {
            rewrite_file(
                rows.iter().copied().filter(|r| row_matches_scope(r, &path)),
                &text,
                &rules.keep_names,
            )?
            .0
        } else {
            text.clone()
        };
        found.push((path, text, new_text));
    }
    Ok(found)
}

fn count_bin_env_tokens(text: &str, name: &str) -> usize {
    let needle = format!("CARGO_BIN_EXE_{name}");
    let bytes = text.as_bytes();
    let mut count = 0usize;
    for (start, _) in text.match_indices(&needle) {
        let end = start + needle.len();
        let next_blocks = bytes
            .get(end)
            .is_some_and(|&b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
        if !next_blocks {
            count += 1;
        }
    }
    count
}

fn bin_env_splits(
    target: &Path,
    manifest: &str,
    data: &Table,
    plan: &RenamePlan,
    new_texts: &[(String, String, String)],
    rewritten: &BTreeSet<String>,
) -> Vec<String> {
    let base = posix_dirname(manifest);
    let mut problems = Vec::new();
    let dir_path = if base.is_empty() {
        target.to_path_buf()
    } else {
        target.join(base)
    };
    for (name, rel) in auto_discovered_bins(&dir_path, data) {
        let moved = plan.translate(&posix_join(base, &rel), None);
        let moved_leaf = posix_basename(&moved);
        let new_name = if rel.ends_with(".rs") {
            moved_leaf.strip_suffix(".rs").unwrap_or(moved_leaf)
        } else {
            moved_leaf
        };
        for (path, old_text, new_text) in new_texts {
            if count_bin_env_tokens(old_text, &name) != count_bin_env_tokens(new_text, new_name) {
                let advice = if rewritten.contains(path) {
                    "Declare a cargo_names table that names this binary, so the \
                     press rewrites the binary and its tokens together"
                } else {
                    "The file is excluded from rewriting; remove the exclusion \
                     or edit the token by hand"
                };
                problems.push(format!(
                    "{path}: CARGO_BIN_EXE_{name} tokens would not match the binary, \
                     which its file would name {new_name:?}. {advice}"
                ));
            }
        }
    }
    problems
}

fn collect_parent_dirs(snapshot: &SurfaceSnapshot) -> BTreeSet<String> {
    let mut dirs = BTreeSet::new();
    for entry in &snapshot.entries {
        let posix = entry.rel_posix();
        let mut cur = posix_dirname(&posix);
        while !cur.is_empty() {
            dirs.insert(cur.to_owned());
            cur = posix_dirname(cur);
        }
    }
    dirs
}

fn file_stem_posix(path: &str) -> &str {
    let base = posix_basename(path);
    match base.rfind('.') {
        Some(idx) if idx > 0 => &base[..idx],
        _ => base,
    }
}

fn inline_dirs(path: &str, inline: &[InlineModule]) -> Vec<String> {
    let base = posix_dirname(path);
    let stem = file_stem_posix(path);
    let (first, rest) = inline.split_first().expect("non-empty inline");
    let mut dirs = Vec::new();
    if let Some(ref p) = first.path {
        dirs.push(posix_normpath(&posix_join(base, p)));
    }
    for cond in &first.conditional_paths {
        dirs.push(posix_normpath(&posix_join(base, cond)));
    }
    if first.path.is_none() {
        dirs.push(posix_normpath(&posix_join(base, &first.name)));
        dirs.push(posix_normpath(&posix_join(
            &posix_join(base, stem),
            &first.name,
        )));
    }
    for module in rest {
        let mut steps: Vec<&str> = Vec::new();
        if let Some(ref p) = module.path {
            steps.push(p.as_str());
        }
        for cond in &module.conditional_paths {
            steps.push(cond.as_str());
        }
        if module.path.is_none() {
            steps.push(module.name.as_str());
        }
        let mut next = Vec::with_capacity(dirs.len() * steps.len());
        for parent in &dirs {
            for step in &steps {
                next.push(posix_normpath(&posix_join(parent, step)));
            }
        }
        dirs = next;
    }
    dirs
}

fn module_places(path: &str, inline: &[InlineModule]) -> Vec<String> {
    if !inline.is_empty() {
        return inline_dirs(path, inline);
    }
    let base = posix_dirname(path);
    vec![base.to_owned(), posix_join(base, file_stem_posix(path))]
}

fn path_attr_dirs(path: &str, inline: &[InlineModule]) -> Vec<String> {
    if !inline.is_empty() {
        return inline_dirs(path, inline);
    }
    vec![posix_dirname(path).to_owned()]
}

fn effective_inline(inline: &[InlineModule]) -> Vec<Vec<&str>> {
    inline
        .iter()
        .map(|module| {
            let mut steps: Vec<&str> = Vec::new();
            if let Some(ref p) = module.path {
                steps.push(p.as_str());
            }
            for cond in &module.conditional_paths {
                steps.push(cond.as_str());
            }
            if module.path.is_none() {
                steps.push(module.name.as_str());
            }
            steps
        })
        .collect()
}

fn opens_with(re: &Regex, code: &str, start: usize) -> bool {
    let mut end = start;
    while end > 0 {
        let prev = code[..end].chars().next_back().expect("char");
        if prev.is_whitespace() {
            end -= prev.len_utf8();
        } else {
            break;
        }
    }
    let mut lower = end.saturating_sub(64);
    while !code.is_char_boundary(lower) {
        lower += 1;
    }
    re.is_match(&code[lower..end])
}

fn compiled_rust_files(
    target: &Path,
    crates: &[(String, Table)],
    files: &BTreeSet<String>,
) -> BTreeSet<String> {
    let mut queue: Vec<String> = Vec::new();
    for (manifest, parsed) in crates {
        let directory = posix_dirname(manifest);
        let package = parsed.get("package").and_then(Value::as_table);
        if package.is_none() && !parsed.contains_key("project") {
            continue;
        }
        let lib = parsed.get("lib").and_then(Value::as_table);
        let bins = parsed.get("bin").and_then(Value::as_array);
        let build = package.and_then(|p| p.get("build"));
        let mut roots: Vec<&str> = Vec::new();
        if build.and_then(Value::as_bool) != Some(false) && !build.is_some_and(Value::is_str) {
            roots.push("build.rs");
        }
        let lib_has_path = lib.and_then(|l| l.get("path")).is_some_and(Value::is_str);
        let autolib = package
            .and_then(|p| p.get("autolib"))
            .and_then(Value::as_bool);
        if !lib_has_path && (lib.is_some() || autolib != Some(false)) {
            roots.push("src/lib.rs");
        }
        let pkg_name = package.and_then(|p| p.get("name")).and_then(Value::as_str);
        let claimed = bins.is_some_and(|arr| {
            pkg_name.is_some_and(|pname| {
                arr.iter().any(|b| {
                    b.as_table().is_some_and(|t| {
                        t.get("name").and_then(Value::as_str) == Some(pname)
                            && t.contains_key("path")
                    })
                })
            })
        });
        let autobins = package
            .and_then(|p| p.get("autobins"))
            .and_then(Value::as_bool);
        let any_unpathed_bin = bins.is_some_and(|arr| {
            arr.iter()
                .any(|b| !b.as_table().is_some_and(|t| t.contains_key("path")))
        });
        if (autobins != Some(false) && !claimed) || any_unpathed_bin {
            roots.push("src/main.rs");
        }
        for root in roots {
            queue.push(posix_normpath(&posix_join(directory, root)));
        }
        for declared in declared_cargo_paths(parsed) {
            if matches!(
                declared.kind,
                DeclaredPathKind::Target | DeclaredPathKind::Build
            ) {
                queue.push(posix_normpath(&posix_join(directory, &declared.value)));
            }
        }
        for file in named_target_files(parsed) {
            queue.push(posix_normpath(&posix_join(directory, &file)));
        }
        for &(sub, auto_key) in TARGET_DIRS {
            if package
                .and_then(|p| p.get(auto_key))
                .and_then(Value::as_bool)
                == Some(false)
            {
                continue;
            }
            let prefix = format!("{}/", posix_join(directory, sub));
            for file in files {
                if let Some(rest) = file.strip_prefix(&prefix) {
                    let parts: Vec<&str> = rest.split('/').collect();
                    if (parts.len() == 1 && rest.ends_with(".rs"))
                        || (parts.len() == 2 && parts[1] == "main.rs")
                    {
                        queue.push(file.clone());
                    }
                }
            }
        }
    }

    let mut reached = BTreeSet::new();
    while let Some(path) = queue.pop() {
        if !files.contains(&path) || !reached.insert(path.clone()) {
            continue;
        }
        let Ok(bytes) = read_regular_nofollow(&target.join(&path)) else {
            continue;
        };
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        let (mods, path_literals) = rust_source_structure(&text);
        let code = rust_code_view(&text);
        for module in mods {
            if !module.attributed {
                for place in module_places(&path, &module.inline) {
                    queue.push(posix_normpath(&posix_join(
                        &place,
                        &format!("{}.rs", module.name),
                    )));
                    queue.push(posix_normpath(&posix_join(
                        &place,
                        &format!("{}/mod.rs", module.name),
                    )));
                }
            }
        }
        let base = posix_dirname(&path);
        for item in path_literals {
            if item.kind == PathKind::InlineDir {
                continue;
            }
            let value = &text[item.literal.content_start..item.literal.content_end];
            if item.kind == PathKind::Include
                && (!value.ends_with(".rs")
                    || opens_with(&DATA_INCLUDE_RE, &code, item.literal.start))
            {
                continue;
            }
            let places = if item.kind == PathKind::Include {
                vec![base.to_owned()]
            } else {
                path_attr_dirs(&path, &item.inline)
            };
            for place in places {
                queue.push(posix_normpath(&posix_join(&place, value)));
            }
        }
    }
    reached
}

fn line_of(text: &str, byte_offset: usize) -> usize {
    text.as_bytes()[..byte_offset.min(text.len())]
        .iter()
        .filter(|&&b| b == b'\n')
        .count()
        + 1
}

fn split_token_matches(value: &str, split_tokens: &[(String, String)]) -> bool {
    split_tokens.iter().any(|(field, name)| {
        find_token_span_from(value, field, name, 0)
            .ok()
            .flatten()
            .is_some()
    })
}

fn rust_source_path_splits(
    path: &str,
    text: &str,
    new_text: &str,
    plan: &RenamePlan,
    files: &BTreeSet<String>,
    directories: &BTreeSet<String>,
    split_tokens: &[(String, String)],
) -> Vec<String> {
    let mut problems = Vec::new();
    let new_path = plan.translate(path, None);
    let base = posix_dirname(path);
    let new_base = posix_dirname(&new_path);
    let (old_mods, old_paths) = rust_source_structure(text);
    let (new_mods, new_paths) = rust_source_structure(new_text);
    if old_paths.len() != new_paths.len() || old_mods.len() != new_mods.len() {
        return vec![format!(
            "{path}: the rewrite changes which Rust paths the file declares"
        )];
    }

    for (old_item, new_item) in old_paths.iter().zip(new_paths.iter()) {
        if old_item.kind != new_item.kind {
            return vec![format!(
                "{path}: the rewrite changes which Rust paths the file declares"
            )];
        }
        let value = &text[old_item.literal.content_start..old_item.literal.content_end];
        let new_value = &new_text[new_item.literal.content_start..new_item.literal.content_end];
        let inline_changed = old_item.kind != PathKind::Include
            && effective_inline(&old_item.inline) != effective_inline(&new_item.inline);
        if value == new_value && !inline_changed {
            continue;
        }
        if split_token_matches(value, split_tokens) {
            continue;
        }
        let old_dirs = if old_item.kind == PathKind::Include {
            vec![base.to_owned()]
        } else {
            path_attr_dirs(path, &old_item.inline)
        };
        let new_dirs = if new_item.kind == PathKind::Include {
            vec![new_base.to_owned()]
        } else {
            path_attr_dirs(&new_path, &new_item.inline)
        };
        if old_dirs.len() != new_dirs.len() {
            return vec![format!(
                "{path}: the rewrite changes which Rust paths the file declares"
            )];
        }
        let targets = if old_item.kind == PathKind::InlineDir {
            directories
        } else {
            files
        };
        let found: Vec<(String, String)> = old_dirs
            .iter()
            .zip(new_dirs.iter())
            .filter_map(|(old_dir, new_dir)| {
                let resolved = posix_normpath(&posix_join(old_dir, value));
                targets
                    .contains(&resolved)
                    .then(|| (resolved, posix_normpath(&posix_join(new_dir, new_value))))
            })
            .collect();
        if !found.is_empty()
            && found
                .iter()
                .all(|(resolved, moved)| plan.translate(resolved, None) == *moved)
        {
            continue;
        }
        if found.is_empty() && old_item.kind == PathKind::InlineDir {
            continue;
        }
        let line = line_of(text, old_item.literal.start);
        if value != new_value {
            problems.push(format!(
                "{path}:{line}: the Rust path {value:?} would become {new_value:?}, \
                 but the press would not move the file it names to match. Rename the \
                 file so a press moves it, add the shared name to keep_names, or edit \
                 the path by hand before pressing"
            ));
        } else {
            problems.push(format!(
                "{path}:{line}: the Rust path {value:?} sits inside a renamed inline \
                 module, but the press would not move the file it names to match. Rename \
                 the directory so a press moves it, add the shared name to keep_names, or \
                 edit the module by hand before pressing"
            ));
        }
    }

    for (old_mod, new_mod) in old_mods.iter().zip(new_mods.iter()) {
        let name = old_mod.name.as_str();
        let new_name = new_mod.name.as_str();
        let inline_changed = effective_inline(&old_mod.inline) != effective_inline(&new_mod.inline);
        if (name == new_name && !inline_changed) || old_mod.attributed {
            continue;
        }
        if name != new_name && split_token_matches(name, split_tokens) && !inline_changed {
            continue;
        }
        let old_dirs = module_places(path, &old_mod.inline);
        let new_dirs = module_places(&new_path, &new_mod.inline);
        if old_dirs.len() != new_dirs.len() {
            return vec![format!(
                "{path}: the rewrite changes which Rust paths the file declares"
            )];
        }
        let mut found_mods: Vec<(String, String, bool)> = Vec::new();
        for (old_dir, new_dir) in old_dirs.iter().zip(new_dirs.iter()) {
            for is_dir_mod in [false, true] {
                let old_file = if is_dir_mod {
                    posix_normpath(&posix_join(old_dir, &format!("{name}/mod.rs")))
                } else {
                    posix_normpath(&posix_join(old_dir, &format!("{name}.rs")))
                };
                if files.contains(&old_file) {
                    found_mods.push((old_file, new_dir.clone(), is_dir_mod));
                }
            }
        }
        if (!found_mods.is_empty() || old_mod.conditional)
            && found_mods.iter().all(|(file, new_dir, is_dir_mod)| {
                let expected = if *is_dir_mod {
                    posix_normpath(&posix_join(new_dir, &format!("{new_name}/mod.rs")))
                } else {
                    posix_normpath(&posix_join(new_dir, &format!("{new_name}.rs")))
                };
                plan.translate(file, None) == expected
            })
        {
            continue;
        }
        let line = line_of(text, old_mod.offset);
        if name != new_name {
            problems.push(format!(
                "{path}:{line}: `mod {name};` would become `mod {new_name};`, but the \
                 press would not rename the module's file to match. Rename the file so a \
                 press moves it, add the shared name to keep_names, or edit the module by \
                 hand before pressing"
            ));
        } else {
            problems.push(format!(
                "{path}:{line}: `mod {name};` sits inside a renamed inline module, but \
                 the press would not move the module's file to match. Rename the directory \
                 so a press moves it, add the shared name to keep_names, or edit the module \
                 by hand before pressing"
            ));
        }
    }
    problems
}

/// Declared Cargo manifest paths and compiled Rust source paths this press would split from their files.
pub fn cargo_path_splits(
    target: &Path,
    source: &Identity,
    destination: &Identity,
    rules: &Rules,
) -> Result<Vec<String>, SubstitutionError> {
    cargo_path_splits_with_snapshot(target, source, destination, rules, None)
}

pub(crate) fn cargo_path_splits_with_snapshot(
    target: &Path,
    source: &Identity,
    destination: &Identity,
    rules: &Rules,
    snapshot: Option<&SurfaceSnapshot>,
) -> Result<Vec<String>, SubstitutionError> {
    let owned_snapshot;
    let snapshot = match snapshot {
        Some(s) => s,
        None => {
            owned_snapshot = capture_surface_snapshot(target)?;
            &owned_snapshot
        }
    };
    let rc = root_control_set();
    let (rows, plan) = match compiled_rows(source, destination, Some(target), rules, Some(snapshot))
    {
        Ok(r) => {
            let rename_snap = SurfaceSnapshot {
                entries: select_rename_entries(
                    snapshot,
                    &rules.exclude_files,
                    &rules.exclude_dirs,
                    &rc,
                ),
                visibility_inputs: snapshot.visibility_inputs.clone(),
                git_config_inputs: Vec::new(),
                git_config_effective_sha256: String::new(),
                git_config_include_paths: Vec::new(),
            };
            match compile_rename_plan(&r, &rename_snap, &rules.keep_names) {
                Ok(p) => (r, p),
                Err(_) => return Ok(Vec::new()),
            }
        }
        Err(SubstitutionError::Validation(_)) => return Ok(Vec::new()),
        Err(err @ SubstitutionError::Safety(_)) => return Err(err),
    };

    let rewritten: BTreeSet<String> =
        select_content_rewrite_entries(snapshot, &rules.exclude_files, &rules.exclude_dirs, &rc)
            .into_iter()
            .map(|e| e.rel_posix())
            .collect();
    let removed_files: BTreeSet<String> = rules.remove.iter().map(|r| r.file.clone()).collect();
    let removed_dirs: Vec<String> = rules
        .remove_dirs
        .iter()
        .map(|r| format!("{}/", r.dir))
        .collect();
    let directories = collect_parent_dirs(snapshot);
    let content_rows: Vec<&RenderedSubstitution> = rows
        .iter()
        .filter(|r| r.rewrite_surfaces.contains(&Surface::Content))
        .collect();
    let new_texts = rewritten_texts_with_bin_env(
        target,
        &content_rows,
        snapshot,
        &rewritten,
        &removed_files,
        &removed_dirs,
        rules,
    )?;

    let mut problems = Vec::new();
    let mut crates: Vec<(String, Table)> = Vec::new();
    for manifest in cargo_manifest_files(target)? {
        if is_removed(&manifest, &removed_files, &removed_dirs) {
            continue;
        }
        let bytes = read_regular_nofollow(&target.join(&manifest))?;
        let text = String::from_utf8(bytes)
            .map_err(|err| ValidationError::new(format!("{manifest}: invalid UTF-8: {err}")))?;
        let new_text = if rewritten.contains(&manifest) {
            rewrite_file(
                content_rows
                    .iter()
                    .copied()
                    .filter(|r| row_matches_scope(r, &manifest)),
                &text,
                &rules.keep_names,
            )?
            .0
        } else {
            text.clone()
        };
        let parsed: Table = toml::from_str(&text)
            .map_err(|err| ValidationError::new(format!("{manifest}: invalid TOML: {err}")))?;
        problems.extend(bin_env_splits(
            target, &manifest, &parsed, &plan, &new_texts, &rewritten,
        ));
        let declared = declared_cargo_paths(&parsed);
        let new_parsed: Table = match toml::from_str(&new_text) {
            Ok(t) => t,
            Err(err) => {
                problems.push(format!("{manifest}: the rewrite breaks its TOML: {err}"));
                crates.push((manifest, parsed));
                continue;
            }
        };
        let rewritten_paths = declared_cargo_paths(&new_parsed);
        let manifest_dir = posix_dirname(&manifest);
        let dir_path = if manifest_dir.is_empty() {
            target.to_path_buf()
        } else {
            target.join(manifest_dir)
        };
        let inferred = inferred_target_paths(&parsed, &new_parsed, &dir_path);
        crates.push((manifest.clone(), parsed));
        let Some(inferred_pairs) = inferred else {
            problems.push(format!(
                "{manifest}: the rewrite changes its declared paths"
            ));
            continue;
        };
        if rewritten_paths.len() != declared.len() {
            problems.push(format!(
                "{manifest}: the rewrite changes its declared paths"
            ));
            continue;
        }
        for (before, after) in declared
            .iter()
            .zip(rewritten_paths.iter())
            .chain(inferred_pairs.iter().map(|(a, b)| (a, b)))
        {
            if !declared_path_follows(before, after, &manifest, &plan, &directories) {
                problems.push(format!(
                    "{manifest}: {} {:?} would become {:?}, but the press would not move \
                     what it points at to match. Rename the path so a press moves it, or \
                     add the shared name to keep_names",
                    before.key, before.value, after.value
                ));
            }
        }
    }

    let split_tokens: Vec<(String, String)> = active_cargo_splits(source, destination, rules)
        .into_iter()
        .map(|s| {
            (
                format!("{CARGO_EXACT_PREFIX}{}", s.role),
                source.cargo_names[&s.role].clone(),
            )
        })
        .collect();
    let files: BTreeSet<String> = snapshot
        .entries
        .iter()
        .filter(|e| e.worktree_kind == WorktreeKind::File)
        .map(SurfaceEntry::rel_posix)
        .collect();
    let mut source_problems: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for path in &rewritten {
        if !path.ends_with(".rs") || is_removed(path, &removed_files, &removed_dirs) {
            continue;
        }
        let Ok(bytes) = read_regular_nofollow(&target.join(path)) else {
            continue;
        };
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        let (new_text, _) = rewrite_file(
            content_rows
                .iter()
                .copied()
                .filter(|r| row_matches_scope(r, path)),
            &text,
            &rules.keep_names,
        )?;
        if new_text != text {
            let found = rust_source_path_splits(
                path,
                &text,
                &new_text,
                &plan,
                &files,
                &directories,
                &split_tokens,
            );
            if !found.is_empty() {
                source_problems.insert(path.clone(), found);
            }
        }
    }
    if !source_problems.is_empty() {
        let compiled = compiled_rust_files(target, &crates, &files);
        for (path, found) in source_problems {
            if compiled.contains(&path) {
                problems.extend(found);
            }
        }
    }
    Ok(problems)
}

fn module_rename_problem(
    step: &RenameStep,
    old_name: &str,
    new_name: &str,
    mod_declared: bool,
) -> Option<String> {
    let parts: Vec<&str> = step.old_prefix.split('/').collect();
    let (leaf, parents) = parts.split_last()?;
    let named = *leaf == old_name || *leaf == format!("{old_name}.rs");
    let problem = format!(
        "{}: renaming it to {:?} gives a Rust module path the package spelling {new_name:?}, \
         which `mod` cannot name. Rename the module first",
        step.old_prefix, step.new_prefix
    );
    if mod_declared && named {
        return Some(problem);
    }
    let last_src = parents.iter().rposition(|&p| p == "src")?;
    let below = &parents[last_src + 1..];
    (below != ["bin"]).then_some(problem)
}

fn is_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
}

fn identifier_contexts(text: &str, name: &str) -> Vec<usize> {
    let bytes = text.as_bytes();
    let token = regex::escape(name);
    let mut offsets = BTreeSet::new();

    // 1. `<name>::`
    let needle_path = format!("{name}::");
    for (start, _) in text.match_indices(&needle_path) {
        if start == 0 || !is_name_byte(bytes[start - 1]) {
            offsets.insert(start);
        }
    }
    // 2. `extern crate <name>` and `use <name>`
    for pat in [
        format!(r"\bextern\s+crate\s+(?P<n>{token})"),
        format!(r"\buse\s+(?P<n>{token})"),
    ] {
        let re = Regex::new(&pat).expect("valid ident context regex");
        for caps in re.captures_iter(text) {
            let m = caps.name("n").expect("group n");
            if !bytes.get(m.end()).is_some_and(|&b| is_name_byte(b)) {
                offsets.insert(m.start());
            }
        }
    }
    // 3. `<name>=(error|warn|info|debug|trace|off)` (case-insensitive)
    let log_re = RegexBuilder::new(&format!(
        r"(?P<n>{token})=(?:error|warn|info|debug|trace|off)\b"
    ))
    .case_insensitive(true)
    .build()
    .expect("valid log filter regex");
    for caps in log_re.captures_iter(text) {
        let m = caps.name("n").expect("group n");
        if m.start() == 0 || !is_name_byte(bytes[m.start() - 1]) {
            offsets.insert(m.start());
        }
    }
    // 4. `RUST_LOG=...`
    for caps in RUST_LOG_RE.captures_iter(text) {
        let g = caps.get(1).expect("group 1");
        let mut pos = g.start();
        let prefix = format!("{name}::");
        for directive in g.as_str().split(',') {
            let target_part = directive.split('=').next().unwrap_or("");
            if target_part == name || target_part.starts_with(&prefix) {
                offsets.insert(pos);
            }
            pos += directive.len() + 1;
        }
    }
    offsets.into_iter().collect()
}

fn doc_included_files(target: &Path, paths: &[String]) -> BTreeMap<String, String> {
    let mut found = BTreeMap::new();
    for path in paths {
        if !path.ends_with(".rs") {
            continue;
        }
        let Ok(bytes) = read_regular_nofollow(&target.join(path)) else {
            continue;
        };
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        if !text.contains("include_str") {
            continue;
        }
        let code = rust_code_view(&text);
        for literal in rust_strings(&text) {
            if !literal.doc.is_empty() || !opens_with(&INCLUDE_STR_RE, &code, literal.start) {
                continue;
            }
            let value = &text[literal.content_start..literal.content_end];
            let resolved = posix_normpath(&posix_join(posix_dirname(path), value));
            found
                .entry(resolved)
                .or_insert_with(|| format!("{path}:{}", line_of(&text, literal.start)));
        }
    }
    found
}

fn doc_included_problems(
    path: &str,
    text: &str,
    new_text: &str,
    new_name: &str,
    role: &str,
    where_included: &str,
) -> Vec<String> {
    let old_lines: Vec<&str> = text.split('\n').collect();
    let new_lines: Vec<&str> = new_text.split('\n').collect();
    if old_lines.len() != new_lines.len() {
        return vec![format!(
            "{path}: the rewrite changes its line count; edit it by hand"
        )];
    }
    let mut lines = BTreeSet::new();
    for number in compiled_markdown_lines(text) {
        if number >= 1
            && number <= new_lines.len()
            && new_lines[number - 1].matches(new_name).count()
                > old_lines[number - 1].matches(new_name).count()
        {
            lines.insert(number);
        }
    }
    let new_ctxs = identifier_contexts(new_text, new_name);
    if new_ctxs.len() > identifier_contexts(text, new_name).len() {
        for offset in new_ctxs {
            lines.insert(line_of(new_text, offset));
        }
    }
    lines
        .into_iter()
        .map(|line| {
            format!(
                "{path}:{line}: {new_name:?} would sit in a code block that rustdoc compiles \
                 as Rust, or where only a Rust identifier fits, because {where_included} includes \
                 this file with include_str!, but package_files gives it the package \
                 spelling. List the file in identifier_files instead, and cover each \
                 span that needs the package spelling, such as a `cargo add` line, with \
                 an exact [[replace]] rule such as \"cargo add {{cargo_exact_{role}}}\""
            )
        })
        .collect()
}

fn rule_hyphen_problems(
    path: &str,
    text: &str,
    new_name: &str,
    role: &str,
    rules: &Rules,
    source: &Identity,
    destination: &Identity,
) -> Result<Vec<String>, ValidationError> {
    let mut found = Vec::new();
    for rule in &rules.replace {
        if !rule.content || !rule_matches_path(rule, path) {
            continue;
        }
        let to_value = render_replace_pattern(&rule.pattern, destination)?;
        let from_value = render_replace_pattern(&rule.pattern, source)?;
        if !to_value.contains(new_name) || from_value == to_value {
            continue;
        }
        if let Some(pos) = text.find(&from_value) {
            found.push(format!(
                "{path}:{}: [[replace]] rule {:?} would write {new_name:?}, the hyphenated \
                 name of [[cargo_split]] role {role:?}, into a Rust file, where only an \
                 identifier fits. Use {{cargo_ident_{role}}} in the pattern, or scope the \
                 rule away from .rs files",
                line_of(text, pos),
                rule.pattern
            ));
        }
    }
    Ok(found)
}

fn rust_path_problems(
    path: &str,
    text: &str,
    new_text: &str,
    old: &str,
    plan: &RenamePlan,
    surface: &BTreeSet<String>,
    directories: &BTreeSet<String>,
) -> Vec<String> {
    let field = format!("{CARGO_EXACT_PREFIX}x");
    let old_items = rust_path_literals(text);
    let new_items = rust_path_literals(new_text);
    if old_items.len() != new_items.len() {
        return vec![format!(
            "{path}: the rewrite changes which Rust paths the file declares"
        )];
    }
    let new_path = plan.translate(path, None);
    let base = posix_dirname(path);
    let new_base = posix_dirname(&new_path);
    let mut problems = Vec::new();
    for (old_item, new_item) in old_items.iter().zip(new_items.iter()) {
        let value = &text[old_item.literal.content_start..old_item.literal.content_end];
        if find_token_span_from(value, &field, old, 0)
            .ok()
            .flatten()
            .is_none()
        {
            continue;
        }
        if old_item.kind != new_item.kind {
            return vec![format!(
                "{path}: the rewrite changes which Rust paths the file declares"
            )];
        }
        let new_value = &new_text[new_item.literal.content_start..new_item.literal.content_end];
        let old_dirs = if old_item.kind == PathKind::Include {
            vec![base.to_owned()]
        } else {
            path_attr_dirs(path, &old_item.inline)
        };
        let new_dirs = if new_item.kind == PathKind::Include {
            vec![new_base.to_owned()]
        } else {
            path_attr_dirs(&new_path, &new_item.inline)
        };
        if old_dirs.len() != new_dirs.len() {
            return vec![format!(
                "{path}: the rewrite changes which Rust paths the file declares"
            )];
        }
        let targets = if old_item.kind == PathKind::InlineDir {
            directories
        } else {
            surface
        };
        let found: Vec<(String, String)> = old_dirs
            .iter()
            .zip(new_dirs.iter())
            .filter_map(|(old_dir, new_dir)| {
                let resolved = posix_normpath(&posix_join(old_dir, value));
                targets
                    .contains(&resolved)
                    .then(|| (resolved, posix_normpath(&posix_join(new_dir, new_value))))
            })
            .collect();
        if !found.is_empty()
            && found
                .iter()
                .all(|(resolved, moved)| plan.translate(resolved, None) == *moved)
        {
            continue;
        }
        let line = line_of(text, old_item.literal.start);
        let detail = if found.is_empty() {
            "no file the press keeps"
        } else {
            "a file whose rename the rewritten string would not follow"
        };
        problems.push(format!(
            "{path}:{line}: the path string {value:?} names {detail}, \
             so the press cannot prove its spelling. Edit the string by hand before pressing"
        ));
    }
    problems
}

/// Preflight check explaining why a target's `[[cargo_split]]` press cannot choose every spelling.
pub fn cargo_split_target_problems(
    target: &Path,
    source: &Identity,
    destination: &Identity,
    rules: &Rules,
) -> Result<Vec<String>, SubstitutionError> {
    cargo_split_target_problems_with_snapshot(target, source, destination, rules, None)
}

/// Snapshot-reusing variant of [`cargo_split_target_problems`].
pub fn cargo_split_target_problems_with_snapshot(
    target: &Path,
    source: &Identity,
    destination: &Identity,
    rules: &Rules,
    snapshot: Option<&SurfaceSnapshot>,
) -> Result<Vec<String>, SubstitutionError> {
    let splits = active_cargo_splits(source, destination, rules);
    if splits.is_empty() {
        return Ok(Vec::new());
    }
    let owned_snapshot;
    let active_snapshot = match snapshot {
        Some(existing) => existing,
        None => {
            owned_snapshot = capture_surface_snapshot(target)?;
            &owned_snapshot
        }
    };
    let removed: BTreeSet<String> = rules.remove.iter().map(|r| r.file.clone()).collect();
    let removed_dirs: Vec<String> = rules
        .remove_dirs
        .iter()
        .map(|r| format!("{}/", r.dir))
        .collect();
    let paths: Vec<String> = content_surface_paths_from_snapshot(active_snapshot, rules)
        .into_iter()
        .filter(|path| !is_removed(path, &removed, &removed_dirs))
        .collect();
    let mut problems = Vec::new();
    for split in &splits {
        for path in &paths {
            if split_spelling(split, path) == Some(SplitSpelling::Both) {
                problems.push(format!(
                    "{path}: matches both package_files and identifier_files of \
                     [[cargo_split]] role {:?}; a file takes one spelling",
                    split.role
                ));
            }
        }
    }
    if !problems.is_empty() {
        return Ok(problems);
    }

    let rows = compiled_rows(
        source,
        destination,
        Some(target),
        rules,
        Some(active_snapshot),
    )?;
    let rename_snapshot = active_snapshot;
    let rc = root_control_set();
    let rename_only = SurfaceSnapshot {
        entries: select_rename_entries(
            rename_snapshot,
            &rules.exclude_files,
            &rules.exclude_dirs,
            &rc,
        ),
        visibility_inputs: rename_snapshot.visibility_inputs.clone(),
        git_config_inputs: Vec::new(),
        git_config_effective_sha256: String::new(),
        git_config_include_paths: Vec::new(),
    };
    let plan = compile_rename_plan(&rows, &rename_only, &rules.keep_names).ok();
    let surface: BTreeSet<String> = rename_snapshot
        .entries
        .iter()
        .map(SurfaceEntry::rel_posix)
        .collect();
    let directories = collect_parent_dirs(rename_snapshot);
    let content_rows: Vec<&RenderedSubstitution> = rows
        .iter()
        .filter(|r| r.rewrite_surfaces.contains(&Surface::Content))
        .collect();
    let mut mod_declared: BTreeSet<String> = BTreeSet::new();
    let included = doc_included_files(target, &paths);

    for path in &paths {
        let bytes = read_regular_nofollow(&target.join(path))?;
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        let (new_text, _) = rewrite_file(
            content_rows
                .iter()
                .copied()
                .filter(|r| row_matches_scope(r, path)),
            &text,
            &rules.keep_names,
        )?;
        let kept = kept_spans(&new_text, &rules.keep_names);
        let is_rs = path.ends_with(".rs");
        let strings = if is_rs {
            rust_strings(&new_text)
        } else {
            Vec::new()
        };
        let quoted = if is_rs {
            quoted_spans(&new_text)
        } else {
            Vec::new()
        };
        if is_rs {
            for offset in cut_module_docs(&text) {
                problems.push(format!(
                    "{path}:{}: the documentation above this `mod` declaration may end \
                     inside a Rust string literal, a block comment, or the arguments of a \
                     `stringify!` or `concat!` call: its doc comment ends that way, or a \
                     `#[doc = ...]` attribute there is not a plain string or names one of \
                     those macros. rustdoc joins the doc comment of the module's own file \
                     to it, so the press cannot read that file's doc comment. Close the \
                     string or comment, or move the attribute into the module's file, \
                     below its doc comment",
                    line_of(&text, offset)
                ));
            }
            for offset in quoting_renames(&text) {
                problems.push(format!(
                    "{path}:{}: renames `stringify!` or `concat!`. A call through the new \
                     name, in this file or another, turns its arguments into text that the \
                     press cannot see, so it cannot choose a spelling there. Call the macro \
                     by its own name before pressing",
                    line_of(&text, offset)
                ));
            }
        }
        for split in &splits {
            let old = &source.cargo_names[&split.role];
            let new_name = &destination.cargo_names[&split.role];
            let role_label = format!("[[cargo_split]] role {:?}", split.role);
            if is_rs {
                let mod_re =
                    Regex::new(&format!(r"\bmod\s+{}\s*;", regex::escape(old))).expect("mod re");
                if mod_re.is_match(&text) {
                    mod_declared.insert(split.role.clone());
                }
                if new_name.contains('-') {
                    problems.extend(rule_hyphen_problems(
                        path,
                        &text,
                        new_name,
                        &split.role,
                        rules,
                        source,
                        destination,
                    )?);
                }
            }
            let exact_field = format!("{CARGO_EXACT_PREFIX}{}", split.role);
            for (start, end) in find_conservative_disjoint(&new_text, &exact_field, old, &kept)? {
                let where_loc = format!("{path}:{}", line_of(&new_text, start));
                let literal = string_at(&strings, (start, end));
                let unread = literal.is_some_and(|l| l.unread);
                if span_within(&quoted, (start, end)) && !unread {
                    problems.push(format!(
                        "{where_loc}: {old:?} is in the arguments of a `stringify!` or \
                         `concat!` call, which turns them into text, so the press cannot \
                         choose {new_name:?} or {:?}. In a doc comment, a call that the press \
                         cannot find the end of holds the rest of the item's doc comments. \
                         Edit the call by hand before pressing",
                        cargo_ident(new_name)
                    ));
                    continue;
                }
                if let Some(lit) = literal {
                    if lit.unread {
                        problems.push(format!(
                            "{where_loc}: {old:?} is in a doc comment that follows a \
                             `#[doc = ...]` attribute the press cannot read: its value is not \
                             a plain string, or holds a quote, a backslash, or a block-comment \
                             marker. A string or a comment from that text may still be open \
                             here, so the press cannot choose {new_name:?} or {:?}. Move the \
                             attribute below the doc comment, or edit the comment by hand \
                             before pressing",
                            cargo_ident(new_name)
                        ));
                        continue;
                    }
                    let (place, remedy) = if !lit.doc.is_empty() {
                        (
                            "in a doc comment that rustdoc may compile as a doctest, where it would sit in a Rust string literal",
                            format!(
                                "Edit the comment by hand before pressing: prose that names the \
                                 crate in backticks, without double quotes, takes {:?}",
                                cargo_ident(new_name)
                            ),
                        )
                    } else {
                        (
                            "inside a Rust string literal",
                            "Edit the string by hand before pressing".to_owned(),
                        )
                    };
                    problems.push(format!(
                        "{where_loc}: {old:?} is {place} that the press cannot prove is a \
                         Cargo feature name, a path to a file it renames, or a CARGO_PKG_NAME \
                         comparison, so it cannot choose {new_name:?} or {:?}. {remedy}",
                        cargo_ident(new_name)
                    ));
                    continue;
                }
                problems.push(format!(
                    "{where_loc}: {old:?} is in no {role_label} list, so the press cannot tell \
                     whether to write {new_name:?} or {:?}. Add the file to package_files or \
                     identifier_files",
                    cargo_ident(new_name)
                ));
            }
            if is_rs && let Some(ref p) = plan {
                problems.extend(rust_path_problems(
                    path,
                    &text,
                    &new_text,
                    old,
                    p,
                    &surface,
                    &directories,
                ));
            }
            if split_spelling(split, path) != Some(SplitSpelling::Package)
                || path.ends_with("Cargo.toml")
            {
                continue;
            }
            if let Some(where_inc) = included.get(path) {
                problems.extend(doc_included_problems(
                    path,
                    &text,
                    &new_text,
                    new_name,
                    &split.role,
                    where_inc,
                ));
                continue;
            }
            let written = identifier_contexts(&new_text, new_name);
            if written.len() <= identifier_contexts(&text, new_name).len() {
                continue;
            }
            for offset in written {
                problems.push(format!(
                    "{path}:{}: {new_name:?} would sit where only a Rust identifier fits \
                     (a `::` path, `extern crate`, `use`, or a log filter such as RUST_LOG), \
                     but package_files gives it the package spelling. List the file in \
                     identifier_files, or cover the span with an exact [[replace]] rule \
                     scoped to the file, with a pattern such as \"{{cargo_ident_<role>}}::\" \
                     or \"extern crate {{cargo_ident_<role>}};\" (or {{package_name}} when \
                     {old:?} is the package_name crate)",
                    line_of(&new_text, offset)
                ));
            }
        }
    }

    for manifest in cargo_manifest_files(target)? {
        if is_removed(&manifest, &removed, &removed_dirs) {
            continue;
        }
        let bytes = read_regular_nofollow(&target.join(&manifest))?;
        let text = String::from_utf8(bytes)
            .map_err(|err| ValidationError::new(format!("{manifest}: invalid UTF-8: {err}")))?;
        let data: Table = toml::from_str(&text)
            .map_err(|err| ValidationError::new(format!("{manifest}: invalid TOML: {err}")))?;
        let lib_name = data
            .get("lib")
            .and_then(Value::as_table)
            .and_then(|t| t.get("name"))
            .and_then(Value::as_str);
        for split in &splits {
            if lib_name == Some(source.cargo_names[&split.role].as_str()) {
                problems.push(format!(
                    "{manifest}: [lib] name {:?} would take the package spelling {:?}, \
                     and Cargo refuses a hyphen in a library name. Remove the explicit \
                     [lib] name, which defaults to the package name's underscore form",
                    source.cargo_names[&split.role], destination.cargo_names[&split.role]
                ));
            }
        }
    }

    let Some(ref p) = plan else {
        return Ok(problems);
    };
    let split_path_rows: BTreeMap<String, &CargoSplit> = splits
        .iter()
        .map(|s| {
            (
                format!(
                    "identity:{CARGO_EXACT_PREFIX}{}{SPLIT_PATH_ROW_SUFFIX}",
                    s.role
                ),
                s,
            )
        })
        .collect();
    for step in &p.steps {
        for row_id in &step.row_ids {
            let Some(&split) = split_path_rows.get(row_id) else {
                continue;
            };
            if let Some(problem) = module_rename_problem(
                step,
                &source.cargo_names[&split.role],
                &destination.cargo_names[&split.role],
                mod_declared.contains(&split.role),
            ) {
                problems.push(problem);
            }
        }
    }
    Ok(problems)
}

fn identity_row_matcher(row: &RenderedSubstitution) -> RowTokenMatcher {
    if row.matcher.substring {
        return RowTokenMatcher::Substring {
            value: row.from_value.clone(),
        };
    }
    match &row.matcher.identity_field {
        Some(field) => RowTokenMatcher::Conservative {
            field: field.clone(),
            value: row.from_value.clone(),
        },
        None => RowTokenMatcher::Substring {
            value: row.from_value.clone(),
        },
    }
}

fn checked_dependency_names(
    target: &Path,
    rules: &Rules,
    removed: &BTreeSet<String>,
) -> Vec<String> {
    if removed.contains("package.json")
        || rules
            .languages
            .as_ref()
            .is_some_and(|langs| !langs.contains(&Language::Node))
    {
        return Vec::new();
    }
    read_node_manifest(target).map_or_else(Vec::new, |m| m.dependency_names)
}

fn checked_cargo_dependency_names(
    target: &Path,
    source: &Identity,
    removed: &BTreeSet<String>,
    languages: &[Language],
) -> Result<Vec<String>, ValidationError> {
    if source.cargo_names.is_empty()
        || removed.contains("Cargo.toml")
        || !languages.contains(&Language::Rust)
        || fs::symlink_metadata(target.join("Cargo.toml")).is_err()
    {
        return Ok(Vec::new());
    }
    Ok(read_cargo_facts(target)?.external_dependencies)
}

/// Run the `keep_names` preflight using this press's real compiled rewrite rows.
pub fn check_target_keep_names(
    target: &Path,
    source: &Identity,
    destination: &Identity,
    rules: &Rules,
    removed: &BTreeSet<String>,
    languages: &[Language],
) -> Result<KeepCheck, SubstitutionError> {
    check_target_keep_names_with_snapshot(
        target,
        source,
        destination,
        rules,
        removed,
        languages,
        None,
    )
}

/// Snapshot-reusing variant of [`check_target_keep_names`].
pub fn check_target_keep_names_with_snapshot(
    target: &Path,
    source: &Identity,
    destination: &Identity,
    rules: &Rules,
    removed: &BTreeSet<String>,
    languages: &[Language],
    snapshot: Option<&SurfaceSnapshot>,
) -> Result<KeepCheck, SubstitutionError> {
    let mut rows = declared_rows(source, destination, rules)?;
    rows.extend(identity_rows(
        source,
        destination,
        rules,
        Some(target),
        snapshot,
    )?);
    rows.extend(hyphen_rows(source, destination, Some(target), rules));
    let compiled = compiled_rows(source, destination, Some(target), rules, snapshot)?;

    let rc = root_control_set();
    let surfaces = rewrite_surface_texts_with_snapshot(
        target,
        &rules.exclude_files,
        &rules.exclude_dirs,
        &rc,
        removed,
        snapshot,
    )?;
    let dep_names = checked_dependency_names(target, rules, removed);
    let cargo_dep_names = checked_cargo_dependency_names(target, source, removed, languages)?;

    let rewritten = |path: &str, where_found: &str, text: &str| -> RewrittenForms {
        let mut scope_path = path.to_owned();
        let surface = if where_found == "content" {
            Surface::Content
        } else {
            Surface::Path
        };
        if where_found == "symlink" {
            scope_path = symlink_target_posix(path, text);
            if Path::new(text).is_absolute()
                || text.starts_with('/')
                || scope_path == ".."
                || scope_path.starts_with("../")
            {
                return RewrittenForms::default();
            }
        }
        let mut tokens = BTreeSet::new();
        let mut literals = BTreeSet::new();
        for row in &rows {
            if !row.rewrite_surfaces.contains(&surface) || !row_matches_scope(row, &scope_path) {
                continue;
            }
            if row.provenance[0].kind == ProvenanceKind::ReplaceRule {
                literals.insert(row.from_value.clone());
            } else {
                tokens.insert(row.from_value.clone());
            }
        }
        let matchers = compiled
            .iter()
            .filter(|row| {
                !matches!(
                    row.provenance[0].kind,
                    ProvenanceKind::ReplaceRule | ProvenanceKind::ManifestName
                ) && row.rewrite_surfaces.contains(&surface)
                    && row_matches_scope(row, &scope_path)
            })
            .map(identity_row_matcher)
            .collect();
        RewrittenForms {
            tokens,
            literals,
            matchers,
        }
    };

    Ok(check_keep_surfaces(
        &surfaces,
        source,
        &rules.keep_names,
        Some(rewritten),
        &dep_names,
        &cargo_dep_names,
    ))
}

/// Render, validate, and compile all rebrand mechanisms for one target into a [`SubstitutionTable`].
pub fn compile_substitution_table(
    source: &Identity,
    destination: &Identity,
    rules: &Rules,
    snapshot: &SurfaceSnapshot,
    target: Option<&Path>,
) -> Result<SubstitutionTable, SubstitutionError> {
    source.validate()?;
    destination.validate()?;
    let rows = compiled_rows(source, destination, target, rules, Some(snapshot))?;
    refuse_cargo_owner_stale_output(&rows, destination)?;
    let rc = root_control_set();
    let rename_snapshot = SurfaceSnapshot {
        entries: select_rename_entries(snapshot, &rules.exclude_files, &rules.exclude_dirs, &rc),
        visibility_inputs: snapshot.visibility_inputs.clone(),
        git_config_inputs: Vec::new(),
        git_config_effective_sha256: String::new(),
        git_config_include_paths: Vec::new(),
    };
    let virtual_translations =
        compile_virtual_translations(target, &rows, snapshot, &rules.keep_names)?;
    let dangling_targets: Vec<String> = virtual_translations
        .iter()
        .map(|(_, src_tgt, _)| src_tgt.clone())
        .collect();
    validate_rows(
        &rows,
        destination,
        rules,
        &rename_snapshot,
        &dangling_targets,
    )?;
    refuse_regenerated_cargo_leak(&rows, destination, rules)?;

    let mut rename_plan = compile_rename_plan(&rows, &rename_snapshot, &rules.keep_names)?;
    rename_plan.virtual_translations = virtual_translations;
    rename_plan.source_entries = snapshot.entries.clone();
    rename_plan.symlink_inputs = compile_symlink_inputs(target, snapshot)?;
    rename_plan = enrich_rename_plan(target, rename_plan, snapshot)?;
    validate_visibility_projection(target, &rows, &rename_plan, snapshot, rules)?;

    Ok(SubstitutionTable {
        rows,
        rename_plan,
        keep_names: rules.keep_names.clone(),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use tempfile::TempDir;

    use super::{
        HuntConsumer, SplitSpelling, Surface, active_cargo_splits, cargo_path_splits,
        cargo_split_target_problems, check_target_keep_names, compile_substitution_table,
        declared_rule_triples, identity_row_rewriter, matching_hunts,
        revalidate_substitution_table, rewrite_file, split_spelling, validate_reset_visibility,
    };
    use crate::rebrand::identity::Identity;
    use crate::rebrand::inventory::{SurfaceSnapshot, capture_surface_snapshot};
    use crate::rebrand::languages::Language;
    use crate::rebrand::rules::{CargoSplit, ReplaceRule, Rules};
    use crate::rebrand::safety::{
        SafetyError, create_symlink_auto, git_hardening_args, resolve_target_path, scrubbed_git_env,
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
    fn compile_table_rewrite_hunts_rename_plan_and_revalidation() {
        let (_td, base) = canonical_tempdir();
        let repo = base.join("target");
        init_repo(&repo);
        write(&repo.join(".gitignore"), "ignored/\n");
        write(
            &repo.join("pyproject.toml"),
            "[project]\nname = \"demo-widget\"\nversion = \"0.1.0\"\n",
        );
        write(
            &repo.join("src/demo_widget/app.py"),
            "TITLE = \"Demo Widget\"\nAPP = \"dw\"\nKEEP = \"demo_widget_keep\"\n",
        );
        create_symlink_auto("src/demo_widget/app.py", &repo.join("link_app"), false)
            .expect("symlink");
        create_symlink_auto(
            "src/demo_widget/dangling.py",
            &repo.join("dangling_link"),
            false,
        )
        .expect("symlink");
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "init"]);

        let rules = Rules {
            keep_names: vec!["demo_widget_keep".to_owned()],
            replace: vec![ReplaceRule {
                pattern: "_{app_name}_owned".to_owned(),
                reason: "custom marker".to_owned(),
                files: vec!["src/**".to_owned()],
                paths: false,
                content: true,
            }],
            ..Rules::default()
        };

        let snap = capture_surface_snapshot(&repo).expect("snapshot");
        let table = compile_substitution_table(&src_id(), &dst_id(), &rules, &snap, Some(&repo))
            .expect("compile table");

        assert!(!table.rename_plan.steps.is_empty());
        assert_eq!(
            table.rename_plan.translate("src/demo_widget/app.py", None),
            "src/acme_tool/app.py"
        );
        assert_eq!(
            table
                .rename_plan
                .reverse_translate("src/acme_tool/app.py", None),
            "src/demo_widget/app.py"
        );
        let mapping = table.rename_plan.as_mapping();
        assert_eq!(
            mapping.get("src/demo_widget").map(String::as_str),
            Some("src/acme_tool")
        );
        let pairs: Vec<(String, String)> = mapping.into_iter().collect();
        let exec_ids = table.rename_plan.executed_ids_for(&pairs);
        assert_eq!(
            table
                .rename_plan
                .translate("src/demo_widget/app.py", Some(&exec_ids)),
            "src/acme_tool/app.py"
        );
        assert_eq!(
            table
                .rename_plan
                .reverse_translate("src/acme_tool/app.py", Some(&exec_ids)),
            "src/demo_widget/app.py"
        );
        assert!(!table.rename_plan.virtual_translations.is_empty());

        let triples = declared_rule_triples(&table).expect("triples");
        assert_eq!(triples.len(), 1);
        assert_eq!(triples[0].1, "_dw_owned");
        assert_eq!(triples[0].2, "_at_owned");

        let sample = "Demo Widget _dw_owned demo_widget demo_widget_keep";
        let (rewritten, changed) = rewrite_file(
            table
                .rows
                .iter()
                .filter(|r| r.rewrite_surfaces.contains(&Surface::Content)),
            sample,
            &table.keep_names,
        )
        .expect("rewrite");
        assert_eq!(rewritten, "Acme Tool _at_owned acme_tool demo_widget_keep");
        assert!(!changed.is_empty());

        // Identity rewriter and hunts (including boundary_identity mode).
        let rewriter =
            identity_row_rewriter(&src_id(), &dst_id(), Some(&repo), &rules).expect("rewriter");
        assert_eq!(rewriter("demo_widget").expect("rw"), "acme_tool");

        let hits = matching_hunts(
            &table,
            HuntConsumer::Regeneration,
            Surface::Content,
            "leftover demo-widget here",
            "Cargo.lock",
            true,
        )
        .expect("hunts");
        assert!(!hits.is_empty());
        let kept_only = matching_hunts(
            &table,
            HuntConsumer::Doctor,
            Surface::Content,
            "demo_widget_keep",
            "src/a.py",
            false,
        )
        .expect("kept hunt");
        assert!(kept_only.is_empty());

        // Revalidation passes cleanly, then refuses symlink drift and reset on .gitignore.
        revalidate_substitution_table(&repo, &table).expect("revalidate clean");
        validate_reset_visibility(
            &repo,
            &table.rename_plan,
            &[(".gitignore".to_owned(), "ignored/\n".to_owned())],
        )
        .expect("identical reset ok");
        assert!(
            validate_reset_visibility(
                &repo,
                &table.rename_plan,
                &[(".gitignore".to_owned(), "changed\n".to_owned())],
            )
            .is_err()
        );

        // Unauthorized ignored file inside renamed dir refuses closure!
        write(&repo.join("src/demo_widget/unlisted.tmp"), "oops");
        fs::write(repo.join(".gitignore"), "ignored/\n*.tmp\n").expect("ignore tmp");
        let snap2 = capture_surface_snapshot(&repo).expect("snap2");
        let err = compile_substitution_table(&src_id(), &dst_id(), &rules, &snap2, Some(&repo))
            .unwrap_err();
        assert!(matches!(
            err,
            super::SubstitutionError::Safety(SafetyError::RenameClosureUnauthorized { .. })
        ));
    }

    #[test]
    fn manifest_name_hyphen_display_collapse_and_visibility_refusals() {
        let (_td, base) = canonical_tempdir();
        let repo = base.join("py");
        init_repo(&repo);
        write(
            &repo.join("pyproject.toml"),
            "[project]\nname = \"demo-widget\"\n",
        );
        // .gitignore containing source token triggers content visibility refusal!
        write(&repo.join(".gitignore"), "demo_widget/\n");
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "init"]);

        let snap = capture_surface_snapshot(&repo).expect("snap");
        let mut dst = dst_id();
        dst.repo_name = "different-repo".to_owned();
        let rules = Rules::default();
        assert!(
            compile_substitution_table(&src_id(), &dst, &rules, &snap, Some(&repo)).is_err(),
            ".gitignore content rewrite refused"
        );

        // Remove source token from .gitignore so manifest:name & distinct_hyphen_form compile.
        write(&repo.join(".gitignore"), "build/\n");
        git(&repo, &["add", ".gitignore"]);
        git(&repo, &["commit", "-q", "-m", "clean ignore"]);
        let snap_clean = capture_surface_snapshot(&repo).expect("clean snap");
        let table = compile_substitution_table(&src_id(), &dst, &rules, &snap_clean, Some(&repo))
            .expect("manifest name row compiled");
        assert!(table.rows.iter().any(|r| r.row_id == "manifest:name"));
        let manifest_row = table
            .rows
            .iter()
            .find(|r| r.row_id == "manifest:name")
            .expect("manifest row");
        assert_eq!(
            super::rewrite_with_row(manifest_row, "[project]\nname = \"demo-widget\"\n")
                .expect("rw"),
            "[project]\nname = \"acme-tool\"\n"
        );

        // Distinct hyphen form when repo_name != package_name.replace('_', '-').
        let mut src_distinct = src_id();
        src_distinct.repo_name = "other-repo".to_owned();
        let table_hyphen =
            compile_substitution_table(&src_distinct, &dst, &rules, &snap_clean, Some(&repo))
                .expect("hyphen row");
        assert!(
            table_hyphen
                .rows
                .iter()
                .any(|r| r.row_id == "identity:package_name_hyphen")
        );

        // Single-word display_name collapses spaced/pascal to one owner row.
        let mut src_one = src_id();
        src_one.display_name = Some("Demo".to_owned());
        let mut dst_one = dst_id();
        dst_one.display_name = Some("Acme".to_owned());
        let empty_snap = SurfaceSnapshot {
            entries: Vec::new(),
            visibility_inputs: Vec::new(),
            git_config_inputs: Vec::new(),
            git_config_effective_sha256: String::new(),
            git_config_include_paths: Vec::new(),
        };
        let collapsed = compile_substitution_table(&src_one, &dst_one, &rules, &empty_snap, None)
            .expect("collapsed display");
        assert_eq!(
            collapsed
                .rows
                .iter()
                .filter(|r| r.from_value == "Demo")
                .count(),
            1
        );
    }

    #[test]
    fn cargo_split_path_splits_and_keep_names_preflight() {
        let (_td, base) = canonical_tempdir();
        let repo = base.join("rustproj");
        init_repo(&repo);
        write(
            &repo.join("Cargo.toml"),
            "[package]\nname = \"oldcore\"\nversion = \"0.1.0\"\n\
             [dependencies]\noldcore-extra = \"1\"\n",
        );
        write(
            &repo.join("src/lib.rs"),
            "#[cfg(feature = \"oldcore\")]\n\
             pub fn f() {\n\
                 assert_eq!(env!(\"CARGO_PKG_NAME\"), \"oldcore\");\n\
                 let _bad = \"oldcore\";\n\
                 let _q = stringify!(oldcore);\n\
             }\n",
        );
        write(
            &repo.join("README.md"),
            "cargo add oldcore\n```rust\nuse oldcore::f;\n```\n",
        );
        write(&repo.join("docs/unlisted.txt"), "mentions oldcore here\n");
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "init"]);

        let mut src = src_id();
        src.cargo_names
            .insert("core".to_owned(), "oldcore".to_owned());
        let mut dst = dst_id();
        dst.cargo_names
            .insert("core".to_owned(), "new-core".to_owned());

        let mut rules = Rules::default();
        rules.cargo_split.push(CargoSplit {
            role: "core".to_owned(),
            package_files: vec!["README.md".to_owned()],
            identifier_files: vec!["docs/*.md".to_owned()],
        });

        assert_eq!(active_cargo_splits(&src, &dst, &rules).len(), 1);
        assert_eq!(
            split_spelling(&rules.cargo_split[0], "Cargo.toml"),
            Some(SplitSpelling::Package)
        );
        assert_eq!(
            split_spelling(&rules.cargo_split[0], "src/lib.rs"),
            Some(SplitSpelling::Identifier)
        );
        assert_eq!(
            split_spelling(&rules.cargo_split[0], "README.md"),
            Some(SplitSpelling::Package)
        );
        assert_eq!(
            split_spelling(&rules.cargo_split[0], "docs/a.md"),
            Some(SplitSpelling::Identifier)
        );
        assert_eq!(
            split_spelling(&rules.cargo_split[0], "docs/unlisted.txt"),
            None
        );

        let split_problems =
            cargo_split_target_problems(&repo, &src, &dst, &rules).expect("split problems");
        assert!(
            split_problems
                .iter()
                .any(|p| p.contains("inside a Rust string literal"))
        );
        assert!(split_problems.iter().any(|p| p.contains("stringify!")));
        assert!(
            split_problems
                .iter()
                .any(|p| p.contains("docs/unlisted.txt"))
        );
        assert!(split_problems.iter().any(|p| p.contains("README.md")));

        let path_problems =
            cargo_path_splits(&repo, &src, &dst, &rules).expect("cargo path splits");
        assert!(path_problems.is_empty());

        let keep_chk = check_target_keep_names(
            &repo,
            &src,
            &dst,
            &rules,
            &BTreeSet::new(),
            &[Language::Rust],
        )
        .expect("keep check");
        assert!(
            keep_chk
                .undeclared
                .iter()
                .any(|u| u.token == "oldcore-extra")
        );

        // Cargo owner stale output & regenerated Cargo.lock leak refusals.
        let mut bad_dst = dst.clone();
        bad_dst
            .cargo_names
            .insert("core".to_owned(), "oldcore-v2".to_owned());
        let snap = capture_surface_snapshot(&repo).expect("snap");
        assert!(
            compile_substitution_table(&src, &bad_dst, &rules, &snap, Some(&repo))
                .unwrap_err()
                .to_string()
                .contains("stale-source emission")
        );
    }

    #[test]
    fn cargo_path_splits_covers_manifest_paths_bin_env_and_compiled_rust_sources() {
        let (_td, base) = canonical_tempdir();
        let repo = base.join("cargopaths");
        init_repo(&repo);
        write(
            &repo.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/*\"]\n\
             [package]\nname = \"rootpkg\"\nversion = \"0.1.0\"\n\
             [lib]\npath = \"src/lib.rs\"\n",
        );
        // Member crate whose declared build path, bin env, mod, #[path], and include_str! split.
        write(
            &repo.join("crates/demo_widget/Cargo.toml"),
            "[package]\nname = \"demo_widget\"\nversion = \"0.1.0\"\n\
             build = \"unmoved_demo_widget_build.rs\"\n\
             [[bin]]\nname = \"demo_widget_cli\"\n",
        );
        write(
            &repo.join("crates/demo_widget/unmoved_demo_widget_build.rs"),
            "fn main() {}\n",
        );
        write(
            &repo.join("crates/demo_widget/src/bin/demo_widget_cli.rs"),
            "fn main() {}\n",
        );
        write(
            &repo.join("crates/demo_widget/src/bin/demo_widget_auto.rs"),
            "fn main() {}\n",
        );
        write(
            &repo.join("crates/demo_widget/src/lib.rs"),
            "mod demo_widget;\n\
             #[path = \"fixed_demo_widget.rs\"]\n\
             mod custom;\n\
             pub mod demo_widget_inline {\n\
                 #[path = \"inner_data.rs\"]\n\
                 pub mod leaf;\n\
                 pub mod nested {\n\
                     pub mod sub;\n\
                 }\n\
             }\n\
             pub const DATA: &str = include_str!(\"fixed_demo_widget.txt\");\n\
             pub const CODE: () = include!(\"included_demo_widget.rs\");\n",
        );
        write(
            &repo.join("crates/demo_widget/src/demo_widget.rs"),
            "pub fn a() {}\n",
        );
        write(
            &repo.join("crates/demo_widget/src/fixed_demo_widget.rs"),
            "pub fn b() {}\n",
        );
        write(
            &repo.join("crates/demo_widget/src/demo_widget_inline/inner_data.rs"),
            "pub fn c() {}\n",
        );
        write(
            &repo.join("crates/demo_widget/src/demo_widget_inline/nested/sub.rs"),
            "pub fn d() {}\n",
        );
        write(
            &repo.join("crates/demo_widget/src/fixed_demo_widget.txt"),
            "hi\n",
        );
        write(
            &repo.join("crates/demo_widget/src/included_demo_widget.rs"),
            "()\n",
        );
        write(
            &repo.join("crates/demo_widget/tests/it.rs"),
            "const B: &str = env!(\"CARGO_BIN_EXE_demo_widget_auto\");\n",
        );
        // Uncompiled fixture file should not be reported!
        write(
            &repo.join("fixtures/uncompiled.rs"),
            "pub const X: &str = include_str!(\"missing_demo_widget.txt\");\n",
        );
        write(&repo.join("src/lib.rs"), "pub fn root() {}\n");
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "init"]);

        // Use a rules config with substring_rewrite_fields = ["package_name"] or keep files unmoved
        // by excluding the target files from path renames via rules.exclude_files!
        let mut rules = Rules::default();
        rules
            .exclude_files
            .insert("crates/demo_widget/src/fixed_demo_widget.rs".to_owned());
        rules
            .exclude_files
            .insert("crates/demo_widget/src/fixed_demo_widget.txt".to_owned());
        rules
            .exclude_files
            .insert("crates/demo_widget/src/demo_widget.rs".to_owned());
        rules
            .exclude_files
            .insert("crates/demo_widget/src/demo_widget_inline/inner_data.rs".to_owned());
        rules
            .exclude_files
            .insert("crates/demo_widget/src/demo_widget_inline/nested/sub.rs".to_owned());
        rules
            .exclude_files
            .insert("crates/demo_widget/unmoved_demo_widget_build.rs".to_owned());
        rules
            .exclude_files
            .insert("crates/demo_widget/src/bin/demo_widget_cli.rs".to_owned());
        rules
            .exclude_files
            .insert("crates/demo_widget/tests/it.rs".to_owned());
        rules
            .substring_rewrite_fields
            .insert("package_name".to_owned());

        let problems = cargo_path_splits(&repo, &src_id(), &dst_id(), &rules).expect("path splits");
        assert!(
            problems
                .iter()
                .any(|p| p.contains("CARGO_BIN_EXE_demo_widget_auto"))
        );
        assert!(
            problems
                .iter()
                .any(|p| p.contains("unmoved_demo_widget_build.rs"))
        );
        assert!(problems.iter().any(|p| p.contains("fixed_demo_widget.txt")));
        assert!(problems.iter().any(|p| p.contains("mod demo_widget;")));
        assert!(
            !problems
                .iter()
                .any(|p| p.contains("fixtures/uncompiled.rs"))
        );
    }

    #[test]
    fn cargo_split_target_problems_covers_doc_include_rules_lib_and_module_renames() {
        let (_td, base) = canonical_tempdir();
        let repo = base.join("splitfull");
        init_repo(&repo);
        write(
            &repo.join("Cargo.toml"),
            "[package]\nname = \"oldcore\"\nversion = \"0.1.0\"\n[lib]\nname = \"oldcore\"\n",
        );
        write(
            &repo.join("src/lib.rs"),
            "#![doc = include_str!(\"../README.md\")]\n\
             pub fn sep() {}\n\
             /// ```rust\n\
             /// let _open = \"unterminated\n\
             mod cut_mod;\n\
             use core::stringify as s;\n\
             #[doc = include_str!(\"extra.md\")]\n\
             /// \"oldcore\"\n\
             pub fn u() {}\n\
             /// ```rust\n\
             /// let _doc_str = \"oldcore\";\n\
             /// ```\n\
             pub fn d() {}\n\
             pub const P: &str = include_str!(\"missing/oldcore.txt\");\n\
             pub const M: &str = \"RULE_oldcore\";\n",
        );
        write(&repo.join("src/cut_mod.rs"), "");
        write(&repo.join("src/oldcore.rs"), "pub fn inner() {}\n");
        write(&repo.join("src/bin/oldcore.rs"), "fn main() {}\n");
        write(
            &repo.join("README.md"),
            "cargo add oldcore\n```rust\nextern crate oldcore;\nuse oldcore::d;\n```\nRUST_LOG=oldcore=debug\n",
        );
        write(
            &repo.join("docs/guide.md"),
            "RUST_LOG=oldcore::mod=trace\noldcore=info\nuse oldcore;\n",
        );
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "init"]);

        let mut src = src_id();
        src.cargo_names
            .insert("core".to_owned(), "oldcore".to_owned());
        let mut dst = dst_id();
        dst.cargo_names
            .insert("core".to_owned(), "new-core".to_owned());

        // Overlap in both package_files and identifier_files returns immediately.
        let overlap_rules = Rules {
            cargo_split: vec![CargoSplit {
                role: "core".to_owned(),
                package_files: vec!["docs/*.md".to_owned()],
                identifier_files: vec!["docs/guide.md".to_owned()],
            }],
            ..Rules::default()
        };
        let overlap =
            cargo_split_target_problems(&repo, &src, &dst, &overlap_rules).expect("overlap");
        assert!(
            overlap
                .iter()
                .any(|p| p.contains("both package_files and identifier_files"))
        );

        // Full split problems: cut_module_docs, quoting_renames, unread doc, doc literal,
        // rule hyphen in .rs, unprovable rust path, doc-included README, package_files ident context,
        // explicit [lib] name, and module path rename (`src/oldcore.rs` refused, `src/bin/oldcore.rs` ok).
        let rules = Rules {
            cargo_split: vec![CargoSplit {
                role: "core".to_owned(),
                package_files: vec!["README.md".to_owned(), "docs/*.md".to_owned()],
                identifier_files: Vec::new(),
            }],
            replace: vec![ReplaceRule {
                pattern: "RULE_{cargo_exact_core}".to_owned(),
                reason: "test".to_owned(),
                files: Vec::new(),
                paths: false,
                content: true,
            }],
            ..Rules::default()
        };
        let problems = cargo_split_target_problems(&repo, &src, &dst, &rules).expect("problems");
        assert!(
            problems
                .iter()
                .any(|p| p.contains("documentation above this `mod`"))
        );
        assert!(problems.iter().any(|p| p.contains("renames `stringify!`")));
        assert!(problems.iter().any(|p| p.contains("cannot read")));
        assert!(problems.iter().any(|p| p.contains("doctest")));
        assert!(
            problems
                .iter()
                .any(|p| p.contains("hyphenated name of [[cargo_split]]"))
        );
        assert!(problems.iter().any(|p| p.contains("missing/oldcore.txt")));
        assert!(
            problems
                .iter()
                .any(|p| p.contains("README.md") && p.contains("include_str!"))
        );
        assert!(problems.iter().any(|p| p.contains("docs/guide.md")));
        assert!(problems.iter().any(|p| p.contains("[lib] name")));
        assert!(problems.iter().any(|p| p.contains("src/oldcore.rs")));
        assert!(!problems.iter().any(|p| p.contains("src/bin/oldcore.rs")));

        // Direct check of `module_rename_problem` when `mod <old>;` is declared.
        let step = super::RenameStep {
            step_id: "rename:1:1".to_owned(),
            old_prefix: "src/bin/oldcore.rs".to_owned(),
            new_prefix: "src/bin/new-core.rs".to_owned(),
            pass_number: 1,
            row_ids: vec!["cargo:core".to_owned()],
            source_entries: vec!["src/bin/oldcore.rs".to_owned()],
            expected_kind: super::WorktreeKind::File,
            predecessor_step_ids: Vec::new(),
            closure: vec![("src/bin/oldcore.rs".to_owned(), super::WorktreeKind::File)],
            destination_kind: None,
        };
        let mod_hit = super::module_rename_problem(&step, "oldcore", "new-core", true);
        assert!(mod_hit.is_some());
    }

    #[test]
    fn revalidation_drift_hunts_keep_names_and_regenerated_cargo_leak() {
        let (_td, base) = canonical_tempdir();
        let repo = base.join("reval");
        init_repo(&repo);
        write(&repo.join(".gitignore"), "ignored/\n");
        write(
            &repo.join("package.json"),
            "{\"name\": \"@demo/pkg\", \"dependencies\": {\"@demo/pkg.plugin\": \"1.0.0\"}}\n",
        );
        write(&repo.join("src/demo_widget/a.txt"), "demo_widget\n");
        create_symlink_auto("src/demo_widget/a.txt", &repo.join("rel_link"), false)
            .expect("symlink");
        create_symlink_auto("/abs/outside", &repo.join("abs_link"), false).expect("abs symlink");
        create_symlink_auto("../outside", &repo.join("esc_link"), false).expect("esc symlink");
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "init"]);

        let mut src = src_id();
        src.npm_name = Some("@demo/pkg".to_owned());
        let mut dst = dst_id();
        dst.npm_name = Some("@acme/pkg".to_owned());
        let mut rules = Rules::default();
        rules.substring_rewrite_fields.insert("app_name".to_owned());
        rules.replace.push(ReplaceRule {
            pattern: "X_{app_name}_X".to_owned(),
            reason: "r".to_owned(),
            files: Vec::new(),
            paths: true,
            content: true,
        });

        let snap = capture_surface_snapshot(&repo).expect("snap");
        let table =
            compile_substitution_table(&src, &dst, &rules, &snap, Some(&repo)).expect("table");

        // Exercise hunt_occurs across Literal, Paranoid Substring, Conservative Substring/Boundary with kept.
        let lit_row = table
            .rows
            .iter()
            .find(|r| r.row_id == "replace:1")
            .expect("replace row");
        assert!(super::hunt_occurs(lit_row, &lit_row.hunts[0], "X_dw_X", &[]).expect("lit"));
        assert!(
            !super::hunt_occurs(lit_row, &lit_row.hunts[0], "X_dw_X", &[(0, 6)]).expect("lit kept")
        );

        let app_row = table
            .rows
            .iter()
            .find(|r| r.row_id == "identity:app_name")
            .expect("app row");
        let doc_pol = app_row
            .hunts
            .iter()
            .find(|h| h.consumer == HuntConsumer::Doctor)
            .expect("doc pol");
        let reg_pol = app_row
            .hunts
            .iter()
            .find(|h| h.consumer == HuntConsumer::Regeneration)
            .expect("reg pol");
        assert!(super::hunt_occurs(app_row, doc_pol, "xdwx", &[]).expect("sub doc"));
        assert!(!super::hunt_occurs(app_row, doc_pol, "xdwx", &[(0, 4)]).expect("sub doc kept"));
        assert!(super::hunt_occurs(app_row, reg_pol, "xDWx", &[]).expect("sub reg"));
        assert!(!super::hunt_occurs(app_row, reg_pol, "xDWx", &[(0, 4)]).expect("sub reg kept"));

        // check_target_keep_names detects package.json extended dependency and handles symlinks.
        let keep_chk = check_target_keep_names(
            &repo,
            &src,
            &dst,
            &rules,
            &BTreeSet::new(),
            &[Language::Node],
        )
        .expect("keep check");
        assert!(
            keep_chk
                .undeclared
                .iter()
                .any(|u| u.token == "@demo/pkg.plugin")
        );

        // Symlink target drift refused by revalidate_substitution_table.
        fs::remove_file(repo.join("rel_link")).expect("unlink");
        create_symlink_auto("src/demo_widget/other.txt", &repo.join("rel_link"), false)
            .expect("relink");
        assert!(revalidate_substitution_table(&repo, &table).is_err());
        fs::remove_file(repo.join("rel_link")).expect("unlink");
        create_symlink_auto("src/demo_widget/a.txt", &repo.join("rel_link"), false)
            .expect("restore");

        // Destination drift (occupying new_prefix) refused by revalidate_rename_plan.
        fs::create_dir_all(repo.join("src/acme_tool")).expect("occupy dest");
        assert!(super::revalidate_rename_plan(&repo, &table.rename_plan).is_err());
        fs::remove_dir(repo.join("src/acme_tool")).expect("clean dest");

        // Visibility drift (.gitignore mutated) refused by revalidate_visibility_inputs.
        write(&repo.join(".gitignore"), "ignored/\nmore/\n");
        assert!(super::revalidate_visibility_inputs(&repo, &table.rename_plan).is_err());

        // Regenerated Cargo.lock leak refusal: "demowidget" evades conservative
        // "demo-widget" stability sinks but trips the paranoid regeneration hunt.
        let mut src_c = src_id();
        src_c
            .cargo_names
            .insert("core".to_owned(), "old-c".to_owned());
        let mut dst_c = dst_id();
        dst_c
            .cargo_names
            .insert("core".to_owned(), "demowidget".to_owned());
        let empty_snap = SurfaceSnapshot {
            entries: Vec::new(),
            visibility_inputs: Vec::new(),
            git_config_inputs: Vec::new(),
            git_config_effective_sha256: String::new(),
            git_config_include_paths: Vec::new(),
        };
        assert!(
            compile_substitution_table(&src_c, &dst_c, &Rules::default(), &empty_snap, None)
                .unwrap_err()
                .to_string()
                .contains("stale-source emission")
        );

        // Empty-dir closure refusal and gitlink closure refusal.
        let repo_empty = base.join("empty_closure");
        init_repo(&repo_empty);
        write(&repo_empty.join("src/demo_widget/a.txt"), "hi");
        git(&repo_empty, &["add", "-A"]);
        git(&repo_empty, &["commit", "-q", "-m", "init"]);
        fs::create_dir_all(repo_empty.join("src/demo_widget/empty_sub")).expect("empty sub");
        let snap_empty = capture_surface_snapshot(&repo_empty).expect("snap empty");
        assert!(matches!(
            compile_substitution_table(
                &src_id(),
                &dst_id(),
                &Rules::default(),
                &snap_empty,
                Some(&repo_empty)
            ),
            Err(super::SubstitutionError::Safety(
                SafetyError::RenameClosureUnauthorized { .. }
            ))
        ));
    }

    #[test]
    fn edge_cases_kept_rewrites_virtual_symlinks_visibility_and_rust_paths() {
        use super::{
            HuntPolicy, MatcherKind, MatcherSpec, ProvenanceKind, RenamePlan, hunt_occurs,
            rewrite_with_row,
        };
        let (_td, base) = canonical_tempdir();

        // 1. rewrite_file with keep_names on cargo_split (.rs), ManifestName, Literal/substring,
        //    plus defensive matcher/provenance validation errors.
        let mut src_split = src_id();
        src_split
            .cargo_names
            .insert("core".to_owned(), "oldcore".to_owned());
        let mut dst_split = dst_id();
        dst_split
            .cargo_names
            .insert("core".to_owned(), "new-core".to_owned());
        let split_repo = base.join("split_kept_repo");
        init_repo(&split_repo);
        write(
            &split_repo.join("Cargo.toml"),
            "[package]\nname = \"oldcore\"\nversion = \"0.1.0\"\n",
        );
        write(&split_repo.join("src/lib.rs"), "pub fn f() {}\n");
        git(&split_repo, &["add", "-A"]);
        git(&split_repo, &["commit", "-q", "-m", "init"]);
        let split_snap = capture_surface_snapshot(&split_repo).expect("split snap");
        let empty_snap = SurfaceSnapshot {
            entries: Vec::new(),
            visibility_inputs: Vec::new(),
            git_config_inputs: Vec::new(),
            git_config_effective_sha256: String::new(),
            git_config_include_paths: Vec::new(),
        };
        let split_rules = Rules {
            cargo_split: vec![CargoSplit {
                role: "core".to_owned(),
                package_files: Vec::new(),
                identifier_files: Vec::new(),
            }],
            keep_names: vec![
                "oldcore_kept".to_owned(),
                "demo-widget-kept".to_owned(),
                "X_dw_kept".to_owned(),
            ],
            replace: vec![ReplaceRule {
                pattern: "X_{app_name}".to_owned(),
                reason: "lit".to_owned(),
                files: Vec::new(),
                paths: false,
                content: true,
            }],
            ..Rules::default()
        };
        let split_table = compile_substitution_table(
            &src_split,
            &dst_split,
            &split_rules,
            &split_snap,
            Some(&split_repo),
        )
        .expect("split table");
        let rs_row = split_table
            .rows
            .iter()
            .find(|r| r.package_value.is_some())
            .expect("rs split row");
        let (out_rs, changed_rs) = rewrite_file(
            [rs_row],
            "use oldcore::x;\nconst K: &str = \"oldcore_kept\";\nconst P: &str = \"oldcore\";\n",
            &split_rules.keep_names,
        )
        .expect("rewrite split with kept");
        assert_eq!(changed_rs.len(), 1);
        assert!(out_rs.contains("use new_core::x;"));
        assert!(out_rs.contains("\"oldcore_kept\""));

        let lit_row = split_table
            .rows
            .iter()
            .find(|r| r.row_id == "replace:1")
            .expect("lit row");
        let (out_lit, _) = rewrite_file([lit_row], "X_dw_kept and X_dw", &split_rules.keep_names)
            .expect("lit kept");
        assert_eq!(out_lit, "X_dw_kept and X_at");

        // ManifestName row with keep_names: preserved when kept, rewritten otherwise.
        let py_repo = base.join("py_manifest_kept");
        init_repo(&py_repo);
        write(
            &py_repo.join("pyproject.toml"),
            "[project]\nname = \"demo-widget\"\n",
        );
        git(&py_repo, &["add", "-A"]);
        git(&py_repo, &["commit", "-q", "-m", "init"]);
        let py_snap = capture_surface_snapshot(&py_repo).expect("py snap");
        let py_src = src_id();
        let mut py_dst = dst_id();
        py_dst.repo_name = "acme-repo".to_owned();
        let py_table = compile_substitution_table(
            &py_src,
            &py_dst,
            &Rules {
                keep_names: vec!["name = \"demo-widget\"".to_owned()],
                ..Rules::default()
            },
            &py_snap,
            Some(&py_repo),
        )
        .expect("py table");
        let mf_row = py_table
            .rows
            .iter()
            .find(|r| r.provenance[0].kind == ProvenanceKind::ManifestName)
            .expect("manifest row");
        let (mf_kept, _) = rewrite_file(
            [mf_row],
            "[project]\nname = \"demo-widget\"\n",
            &["demo-widget".to_owned()],
        )
        .expect("mf kept");
        assert!(mf_kept.contains("demo-widget"));
        let (mf_rewritten, _) = rewrite_file(
            [mf_row],
            "[project]\nname = \"demo-widget\"\n",
            &["other-kept".to_owned()],
        )
        .expect("mf rewritten");
        assert!(mf_rewritten.contains("acme-tool"));

        // Defensive errors in rewrite_with_row / rewrite_outside_kept / hunt_occurs / declared_rule_triples / rewrite_component.
        let mut bad_row = lit_row.clone();
        bad_row.matcher = MatcherSpec {
            algorithm: MatcherKind::Paranoid,
            identity_field: None,
            substring: false,
        };
        assert!(rewrite_with_row(&bad_row, "x").is_err());
        assert!(rewrite_file([&bad_row], "X_dw_kept", &split_rules.keep_names).is_err());
        assert!(super::rewrite_component(&bad_row, "x").is_err());
        let bad_policy = HuntPolicy {
            consumer: HuntConsumer::Doctor,
            surfaces: BTreeSet::from([Surface::Content]),
            matcher: MatcherSpec {
                algorithm: MatcherKind::Paranoid,
                identity_field: None,
                substring: false,
            },
            scope_coordinates: super::ScopeCoordinates::Source,
        };
        assert!(hunt_occurs(&bad_row, &bad_policy, "x", &[]).is_err());
        bad_row.matcher.algorithm = MatcherKind::Conservative;
        assert!(rewrite_with_row(&bad_row, "x").is_err());
        assert!(rewrite_file([&bad_row], "X_dw_kept", &split_rules.keep_names).is_err());
        assert!(super::rewrite_component(&bad_row, "x").is_err());
        let mut bad_table = split_table.clone();
        bad_table.rows[0].provenance[0].pattern = None;
        assert!(declared_rule_triples(&bad_table).is_err());

        // matching_hunts with boundary_identity = true on a Paranoid+substring hunt.
        let mut sub_rules = Rules::default();
        sub_rules
            .substring_rewrite_fields
            .insert("app_name".to_owned());
        let sub_table =
            compile_substitution_table(&src_id(), &dst_id(), &sub_rules, &empty_snap, None)
                .expect("sub table");
        let glued_boundary = matching_hunts(
            &sub_table,
            HuntConsumer::Regeneration,
            Surface::Content,
            "xdwy",
            "a.txt",
            true,
        )
        .expect("boundary hunt");
        assert!(glued_boundary.is_empty());
        let whole_boundary = matching_hunts(
            &sub_table,
            HuntConsumer::Regeneration,
            Surface::Content,
            "dw",
            "a.txt",
            true,
        )
        .expect("whole boundary hunt");
        assert!(!whole_boundary.is_empty());

        // 2. Virtual symlink translations (dangling link -> translated target)
        //    and visibility projection refusals (moving .gitignore + symlink .gitignore retarget).
        let vis_repo = base.join("vis_virt");
        init_repo(&vis_repo);
        write(&vis_repo.join("src/demo_widget/a.txt"), "hi");
        create_symlink_auto(
            "src/demo_widget/does_not_exist.txt",
            &vis_repo.join("dangling_link"),
            false,
        )
        .expect("dangling link");
        git(&vis_repo, &["add", "-A"]);
        git(&vis_repo, &["commit", "-q", "-m", "init"]);
        let vis_snap = capture_surface_snapshot(&vis_repo).expect("vis snap");
        let vis_table = compile_substitution_table(
            &src_id(),
            &dst_id(),
            &Rules::default(),
            &vis_snap,
            Some(&vis_repo),
        )
        .expect("vis table");
        assert!(
            vis_table
                .rename_plan
                .virtual_translations
                .iter()
                .any(|(l, s, d)| {
                    l == "dangling_link"
                        && s == "src/demo_widget/does_not_exist.txt"
                        && d == "src/acme_tool/does_not_exist.txt"
                })
        );
        // Closure drift: add an ignored/untracked file inside rename prefix after planning.
        write(
            &vis_repo.join("src/demo_widget/extra_untracked.txt"),
            "drift",
        );
        assert!(super::revalidate_rename_plan(&vis_repo, &vis_table.rename_plan).is_err());

        // Visibility input moving: src/demo_widget/.gitignore moves to src/acme_tool/.gitignore.
        let move_ig = base.join("move_gitignore");
        init_repo(&move_ig);
        write(&move_ig.join("src/demo_widget/.gitignore"), "*.tmp\n");
        write(&move_ig.join("src/demo_widget/a.txt"), "hi");
        git(&move_ig, &["add", "-A"]);
        git(&move_ig, &["commit", "-q", "-m", "init"]);
        let move_snap = capture_surface_snapshot(&move_ig).expect("move snap");
        assert!(
            compile_substitution_table(
                &src_id(),
                &dst_id(),
                &Rules::default(),
                &move_snap,
                Some(&move_ig)
            )
            .unwrap_err()
            .to_string()
            .contains("Git visibility input")
        );

        // Visibility input symlink retarget: .gitignore -> src/demo_widget/ignore_list.
        let link_ig = base.join("link_gitignore");
        init_repo(&link_ig);
        write(&link_ig.join("src/demo_widget/ignore_list"), "*.tmp\n");
        create_symlink_auto(
            "src/demo_widget/ignore_list",
            &link_ig.join(".gitignore"),
            false,
        )
        .expect("ig symlink");
        git(&link_ig, &["add", "-A"]);
        git(&link_ig, &["commit", "-q", "-m", "init"]);
        let link_snap = capture_surface_snapshot(&link_ig).expect("link snap");
        assert!(
            compile_substitution_table(
                &src_id(),
                &dst_id(),
                &Rules::default(),
                &link_snap,
                Some(&link_ig)
            )
            .unwrap_err()
            .to_string()
            .contains("symlink retarget would change Git visibility input")
        );

        // 3. rust_path_problems / rust_source_path_splits edge branches:
        //    - existing file whose rename follows vs doesn't follow,
        //    - InlineDir #[path = "..."] mod inline { ... },
        //    - mod.rs directory module that follows,
        //    - Cargo.toml rewrite breaking TOML.
        let rust_edge = base.join("rust_edge");
        init_repo(&rust_edge);
        write(
            &rust_edge.join("Cargo.toml"),
            "[package]\nname = \"oldcore\"\nversion = \"0.1.0\"\n",
        );
        write(
            &rust_edge.join("src/lib.rs"),
            "#[path = \"oldcore\"]\n\
             pub mod inline_m {\n\
                 pub const A: &str = include_str!(\"../data/oldcore/ok.txt\");\n\
                 pub const B: &str = include_str!(\"../data/keep/oldcore.txt\");\n\
             }\n\
             pub mod sub;\n",
        );
        write(&rust_edge.join("src/sub/mod.rs"), "pub fn f() {}\n");
        write(&rust_edge.join("data/oldcore/ok.txt"), "ok\n");
        write(&rust_edge.join("data/keep/oldcore.txt"), "stay\n");
        git(&rust_edge, &["add", "-A"]);
        git(&rust_edge, &["commit", "-q", "-m", "init"]);
        let split_only = Rules {
            cargo_split: vec![CargoSplit {
                role: "core".to_owned(),
                package_files: Vec::new(),
                identifier_files: Vec::new(),
            }],
            keep_names: vec!["keep/oldcore.txt".to_owned()],
            ..Rules::default()
        };
        let split_probs =
            cargo_split_target_problems(&rust_edge, &src_split, &dst_split, &split_only)
                .expect("rust edge split probs");
        assert!(
            split_probs
                .iter()
                .any(|p| p.contains("oldcore") && p.contains("cannot prove its spelling"))
        );

        // Cargo.toml whose rewrite breaks TOML (replace rule injects unescaped quote).
        let bad_toml = base.join("bad_toml");
        init_repo(&bad_toml);
        write(
            &bad_toml.join("Cargo.toml"),
            "[package]\nname = \"demo_widget\"\nversion = \"0.1.0\"\ndescription = \"BAD_demo\"\n",
        );
        write(&bad_toml.join("src/lib.rs"), "pub fn f() {}\n");
        git(&bad_toml, &["add", "-A"]);
        git(&bad_toml, &["commit", "-q", "-m", "init"]);
        let quote_rules = Rules {
            replace: vec![ReplaceRule {
                pattern: "BAD_{app_name}".to_owned(),
                reason: "test".to_owned(),
                files: Vec::new(),
                paths: false,
                content: true,
            }],
            ..Rules::default()
        };
        let mut dst_q = dst_id();
        dst_q.author = "Alice".to_owned();
        assert!(
            cargo_path_splits(&bad_toml, &src_id(), &dst_q, &quote_rules)
                .expect("valid split")
                .is_empty()
        );
        // cargo_path_splits returns empty cleanly when compiled_rows fails validation
        // (e.g. a replace rule referencing an absent optional field `display_name`).
        let invalid_rule = Rules {
            replace: vec![ReplaceRule {
                pattern: "{npm_name}".to_owned(),
                reason: "missing".to_owned(),
                files: Vec::new(),
                paths: false,
                content: true,
            }],
            ..Rules::default()
        };
        assert!(
            cargo_path_splits(&bad_toml, &src_id(), &dst_q, &invalid_rule)
                .expect("validation error returns empty")
                .is_empty()
        );
        // Directly cover rust_source_path_splits structural mismatch & mod.rs follow.
        let plan_empty = RenamePlan::default();
        let mismatch = super::rust_source_path_splits(
            "src/lib.rs",
            "const A: &str = include_str!(\"a.txt\");",
            "const A: &str = \"a.txt\";",
            &plan_empty,
            &BTreeSet::new(),
            &BTreeSet::new(),
            &[],
        );
        assert!(mismatch[0].contains("changes which Rust paths"));
        let path_mismatch = super::rust_path_problems(
            "src/lib.rs",
            "const A: &str = include_str!(\"oldcore.txt\");",
            "const A: &str = \"new.txt\";",
            "oldcore",
            &plan_empty,
            &BTreeSet::new(),
            &BTreeSet::new(),
        );
        assert!(path_mismatch[0].contains("changes which Rust paths"));
        let line_diff = super::doc_included_problems(
            "README.md",
            "line1\n",
            "line1\nline2\n",
            "new-core",
            "core",
            "src/lib.rs:1",
        );
        assert!(line_diff[0].contains("changes its line count"));
    }

    #[test]
    fn check_target_keep_names_with_snapshot_handles_symlinks() {
        let (_td, base) = canonical_tempdir();
        let repo = base.join("repo");
        fs::create_dir_all(repo.join("src")).expect("src");
        fs::write(repo.join("src/app.py"), "x = 'demo_widget'\n").expect("app");
        create_symlink_auto(
            "../demo_widget_outside",
            &repo.join("src/escaping_link"),
            false,
        )
        .expect("escaping link");
        create_symlink_auto("/abs/demo_widget_out", &repo.join("src/abs_link"), false)
            .expect("abs link");
        create_symlink_auto("demo_widget_local.py", &repo.join("src/local_link"), false)
            .expect("local link");
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "t@example.com"]);
        git(&repo, &["config", "user.name", "Test"]);
        git(
            &repo,
            &[
                "add",
                "src/app.py",
                "src/escaping_link",
                "src/abs_link",
                "src/local_link",
            ],
        );
        git(&repo, &["commit", "-q", "-m", "init"]);

        let snap = capture_surface_snapshot(&repo).expect("snap");
        let res = super::check_target_keep_names_with_snapshot(
            &repo,
            &src_id(),
            &dst_id(),
            &Rules::default(),
            &BTreeSet::new(),
            &[],
            Some(&snap),
        )
        .expect("keep check with snapshot");
        assert!(res.undeclared.is_empty());
        assert!(res.stale.is_empty());
    }

    #[test]
    fn normalize_rows_preserves_substring_row_for_equal_identity() {
        let source = Identity {
            package_name: "coldwire".to_owned(),
            repo_name: "coldwire".to_owned(),
            app_name: "coldwire".to_owned(),
            display_name: Some("Coldwire".to_owned()),
            ..src_id()
        };
        let dest = Identity {
            package_name: "nexttool".to_owned(),
            repo_name: "nexttool".to_owned(),
            app_name: "nexttool".to_owned(),
            display_name: Some("Nexttool".to_owned()),
            ..dst_id()
        };
        let rules = Rules {
            substring_rewrite_fields: BTreeSet::from([
                "app_name".to_owned(),
                "app_name_upper".to_owned(),
                "repo_name".to_owned(),
            ]),
            ..Rules::default()
        };
        let snap = SurfaceSnapshot {
            entries: Vec::new(),
            visibility_inputs: Vec::new(),
            git_config_inputs: Vec::new(),
            git_config_effective_sha256: String::new(),
            git_config_include_paths: Vec::new(),
        };
        let table = super::compile_substitution_table(&source, &dest, &rules, &snap, None)
            .expect("compile");
        let has_substring_row = table.rows.iter().any(|row| {
            row.from_value == "coldwire"
                && row.to_value == "nexttool"
                && row.matcher.substring
                && row.rewrite_surfaces.contains(&Surface::Content)
        });
        assert!(
            has_substring_row,
            "expected substring content row for coldwire -> nexttool"
        );
    }
}
