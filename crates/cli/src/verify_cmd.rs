//! `press verify` — the hermetic sandbox self-press leak check.
//!
//! Ported from `template_press.rebrand.verify_cli`. Presses a faithful copy of
//! the target inside an owned, torn-down sandbox toward a synthetic equality-preserving
//! destination identity, re-stages the sandbox index, scans for surviving source
//! identity values and rule literals, and applies source-anchored ignores.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context as _, Result, bail};
use serde::Serialize;
use template_press::{
    ApplyOptions, CommandWarning, DestOrigin, Discovered, EqualFieldsPolicy, Finding, FsyncPolicy,
    HardlinkPolicy, Identity, Ignore, KNOWN_FIELDS, Language, LanguageDecision, OwnedSandbox,
    RULES_REL, RemoveMode, ResetRule, ResetStub, RuleCheckMode, Rules, SOURCE_CONFIG_REL,
    SafeRelPath, ScanContext, ScanOptions, SurfaceSnapshot, UndeclaredName, VerifyConfig,
    WorktreeKind, accepted_origin_from_receipt, apply_ignores, apply_removal_plan,
    apply_with_options, attach_ignore_hints, build_forward_map, build_plan_with_snapshot,
    capture_surface_snapshot, cargo_ident, cargo_identity_problem, cargo_problems_with_snapshot,
    cargo_warnings, check_rules, check_target_keep_names_with_snapshot, check_target_languages,
    core_excludes_from_snapshot, decode_text, discover, exempt_regenerated_paths,
    find_absent_values_with_snapshot, git_hardening_args, gitlink_path_strings, is_regular_lstat,
    load_selected_rules, load_source_config, load_stub_content, load_verify_config,
    make_sandbox_with_options, manifest_warnings, mismatches, plan_removals_with_snapshot, py_repr,
    receipt_binding_problem, receipt_present, removal_receipt_text, removal_rules_view,
    removed_crate_problems, removed_files_from_receipt, render_ignored_languages, render_stale,
    render_undeclared, resolve_target_path, safe_write_with_sync, scan, scrubbed_git_env,
    self_removed_problem, sibling_guidance, synthesize_dest, synthesize_shapes, translate_path,
    validate_keep_names, validate_removal_conflicts,
};
use tracing::subscriber::{NoSubscriber, with_default};

use crate::exit::Exit;
use crate::generated_names::{self, FindError, LostName, LostNames, NameWarning};
use crate::old_names::{
    OldNames, files_that_commands_change, find_moved_submodules, find_unreplaced, is_unfinished,
    stale_generated_folders,
};
use crate::rebrand_cmd::preflight_directory_receipt;
use crate::rehearsal::dry_run_problem;
use crate::self_removal::{LeftoverJson, RemovalCheck, warn_about_commands};

/// Start of the message for a file that cannot be read, such as a manifest.
pub(crate) const PREFLIGHT_FAILED: &str = "preflight failed: ";

/// Part of the message for a name that is nowhere in the target.
pub(crate) const ABSENT: &str = "(undiscoverable and absent)";
pub(crate) const DISPLAY_NAME_ABSENT: &str = "not found in target \u{2014} stale or mistyped?";

fn resolve_target(cwd: &Path, raw: &Path) -> PathBuf {
    resolve_target_path(cwd, raw)
}

fn fail(stderr: &mut dyn Write, msg: &str) -> Exit {
    let _ = writeln!(stderr, "error: {msg}");
    Exit::Usage
}

fn discovered_map(found: &Discovered) -> BTreeMap<&'static str, Option<String>> {
    BTreeMap::from([
        ("package_name", found.package_name.clone()),
        ("repo_name", found.repo_name.clone()),
        ("app_name", found.app_name.clone()),
        ("author", found.author.clone()),
        ("email", found.email.clone()),
        ("owner", found.owner.clone()),
    ])
}

fn effective_scan_fields(
    fields: &[String],
    substring_rewrite_fields: &BTreeSet<String>,
) -> Vec<String> {
    let mut out = fields.to_vec();
    for field in substring_rewrite_fields {
        if KNOWN_FIELDS.contains(&field.as_str()) && !out.contains(field) {
            out.push(field.clone());
        }
    }
    out
}

/// The fields to search for, and which of them also count inside longer words.
pub(crate) fn scan_scope(
    cfg: &VerifyConfig,
    source: &Identity,
    rules: &Rules,
) -> (Vec<String>, BTreeSet<String>) {
    let mut fields = cfg.fields.clone();
    for (field, value) in [
        ("display_name", &source.display_name),
        ("npm_name", &source.npm_name),
        ("cli_name", &source.cli_name),
    ] {
        if value.is_some() && !fields.iter().any(|f| f == field) {
            fields.push(field.to_owned());
        }
    }
    let substring = cfg
        .substring_fields
        .union(&rules.substring_rewrite_fields)
        .cloned()
        .collect();
    (
        effective_scan_fields(&fields, &rules.substring_rewrite_fields),
        substring,
    )
}

fn honor_accepted_origin(
    mut problems: Vec<String>,
    found: &Discovered,
    accepted: &BTreeMap<String, String>,
) -> (Vec<String>, BTreeMap<String, String>) {
    let mut honored = BTreeMap::new();
    for field_name in ["owner", "repo_name"] {
        let Some(recorded) = accepted.get(field_name) else {
            continue;
        };
        let discovered = if field_name == "owner" {
            found.owner.as_deref()
        } else {
            found.repo_name.as_deref()
        };
        if discovered != Some(recorded.as_str()) {
            continue;
        }
        let prefix = format!("{field_name}: ");
        let before = problems.len();
        problems.retain(|p| !p.starts_with(&prefix));
        if problems.len() != before {
            honored.insert(field_name.to_owned(), recorded.clone());
        }
    }
    (problems, honored)
}

/// The problems with the names, the names that the receipt accepts, and the fields whose name is
/// nowhere.
type NameCheck = (Vec<String>, BTreeMap<String, String>, Vec<String>);

#[expect(
    clippy::too_many_arguments,
    reason = "mirrors Python verify_cli._preflight parameters directly"
)]
fn preflight(
    target: &Path,
    source: &Identity,
    rules: &Rules,
    scan_fields: &[String],
    substring_fields: &BTreeSet<String>,
    accepted_origin: &BTreeMap<String, String>,
    languages: &LanguageDecision,
    target_snapshot: Option<&SurfaceSnapshot>,
    stderr: &mut dyn Write,
) -> Result<NameCheck> {
    let ignored: BTreeSet<Language> = languages.ignored.iter().map(|d| d.language).collect();
    let found = discover(target, Some(&languages.checked), &ignored)?;
    for warning in manifest_warnings(source, &found) {
        let _ = writeln!(stderr, "{warning}");
    }
    let (mut problems, honored) =
        honor_accepted_origin(mismatches(source, &found), &found, accepted_origin);
    if !source.cargo_names.is_empty() {
        let synth = synthesize_dest(source)?;
        if let Some(table_problem) = cargo_identity_problem(source, &synth, &BTreeSet::new()) {
            problems.push(table_problem);
        }
    }
    let mut discovered = discovered_map(&found);
    if let Some(ref cargo) = found.cargo {
        if !source.cargo_names.is_empty() {
            problems.extend(cargo_problems_with_snapshot(
                target,
                source,
                None,
                rules,
                target_snapshot,
            )?);
        }
        for warning in cargo_warnings(target, source, rules, None)? {
            let _ = writeln!(stderr, "{warning}");
        }
        let idents: BTreeSet<String> = cargo.names.iter().map(|n| cargo_ident(n)).collect();
        if idents.contains(&source.package_name) {
            discovered.insert("package_name", Some(source.package_name.clone()));
        }
        if idents.contains(&source.app_name) {
            discovered.insert("app_name", Some(source.app_name.clone()));
        }
    }
    let declared: BTreeMap<&str, String> = source.as_ordered_fields().into_iter().collect();
    let scanned: Vec<&str> = scan_fields
        .iter()
        .map(String::as_str)
        .filter(|f| discovered.contains_key(f))
        .collect();
    let undiscoverable: Vec<&str> = scanned
        .iter()
        .copied()
        .filter(|f| discovered.get(f).and_then(|v| v.as_ref()).is_none())
        .collect();
    let check_display_name =
        source.display_name.is_some() && scan_fields.iter().any(|f| f == "display_name");
    let mut missing = Vec::new();
    if undiscoverable.is_empty() && !check_display_name {
        return Ok((problems, honored, missing));
    }
    let mut needles: Vec<(&str, &str)> = Vec::new();
    let pascal = source.field_value("display_name_pascal");
    if substring_fields.contains("display_name_pascal")
        && let Some(ref name) = pascal
    {
        needles.push(("display_name_pascal", name));
    }
    if check_display_name && let Some(ref display) = source.display_name {
        needles.push(("display_name", display.as_str()));
    }
    for &field in &undiscoverable {
        if let Some(val) = declared.get(field) {
            needles.push((field, val.as_str()));
        }
    }
    let absent_set: BTreeSet<String> = find_absent_values_with_snapshot(
        target,
        rules,
        &needles,
        substring_fields,
        target_snapshot,
    )?
    .into_iter()
    .collect();
    if check_display_name
        && let Some(ref display) = source.display_name
        && absent_set.contains("display_name")
        && (!substring_fields.contains("display_name_pascal")
            || absent_set.contains("display_name_pascal"))
    {
        problems.push(format!(
            "declared display_name {} {DISPLAY_NAME_ABSENT}",
            py_repr(display)
        ));
        missing.push("display_name".to_owned());
    }
    if undiscoverable.is_empty() {
        return Ok((problems, honored, missing));
    }
    let absent: Vec<&str> = undiscoverable
        .iter()
        .copied()
        .filter(|f| !declared.contains_key(f) || absent_set.contains(*f))
        .collect();
    missing.extend(absent.iter().map(|&field| field.to_owned()));
    if undiscoverable.len() == scanned.len() && absent.len() == undiscoverable.len() {
        problems.push(
            "unverifiable: the declared identity is WHOLLY undiscoverable and \
             absent from the target \u{2014} refusing to pass on historical prose"
                .to_owned(),
        );
    } else {
        for field in absent {
            let val = declared.get(field).map_or("", String::as_str);
            problems.push(format!(
                "{field}: declared {} is neither discoverable nor present \
                 anywhere in the target {ABSENT}",
                py_repr(val)
            ));
        }
    }
    Ok((problems, honored, missing))
}

/// Rules whose path the press changes, although the new project needs the same rules to work.
fn outdated_rule_paths(
    written: &Rules,
    rules: &Rules,
    source: &Identity,
    synth: &Identity,
    renames: &BTreeMap<String, String>,
) -> Result<Vec<String>> {
    fn paths(rules: &Rules) -> impl Iterator<Item = (&'static str, &String)> {
        let edits = rules.edit.iter().map(|r| ("edit", &r.file));
        let resets = rules.reset.iter().map(|r| ("reset", &r.file));
        let stubs = rules.reset.iter().filter_map(|r| match &r.stub_source {
            ResetStub::File(path) => Some(("reset stub_file", path)),
            ResetStub::Inline(_) => None,
        });
        // The outputs come last.
        let outputs = rules.regenerate.iter().map(|r| ("regenerate", &r.file));
        edits.chain(resets).chain(stubs).chain(outputs)
    }
    const PACKAGE: &str = "{package_name}";
    let mut new_paths = Vec::new();
    for (_, path) in paths(rules) {
        new_paths.push(translate_path(path, renames)?);
    }
    // A press writes the new package name into the folder of a rule, even if no file moves.
    let outputs = new_paths.len() - rules.regenerate.len();
    for (rule, path) in rules.regenerate.iter().zip(&mut new_paths[outputs..]) {
        *path = rule.destination(path, synth)?;
    }
    let mut problems = Vec::new();
    for ((kind, written), new_path) in paths(written).zip(new_paths) {
        if written.replace(PACKAGE, &synth.package_name) == new_path {
            continue;
        }
        let fixed = written.replace(&source.package_name, PACKAGE);
        let advice = if fixed.replace(PACKAGE, &synth.package_name) == new_path {
            format!("write {fixed} instead")
        } else {
            "use a path without the old name".to_owned()
        };
        problems.push(format!(
            "{kind} {written}: a new package or repository name changes this path, but not the \
             rule, so the rule would fail in the new project \u{2014} {advice}"
        ));
    }
    Ok(problems)
}

/// What is wrong with the names in a private copy, such as a name that is nowhere.
pub(crate) fn identity_problems(
    copy: &Path,
    source: &Identity,
    rules: &Rules,
) -> Result<Vec<String>> {
    Ok(check_names(copy, source, rules)?.0)
}

/// The fields whose name is nowhere in a private copy.
pub(crate) fn absent_names(copy: &Path, source: &Identity, rules: &Rules) -> Result<Vec<String>> {
    Ok(check_names(copy, source, rules)?.1)
}

/// The problems with the names, and the fields whose name is nowhere.
fn check_names(
    copy: &Path,
    source: &Identity,
    rules: &Rules,
) -> Result<(Vec<String>, Vec<String>)> {
    let languages = check_target_languages(copy, rules.languages.as_deref(), &[])?;
    let (fields, substring) = scan_scope(&load_verify_config(copy)?, source, rules);
    let snapshot = capture_surface_snapshot(copy)?;
    let (problems, _, missing) = preflight(
        copy,
        source,
        rules,
        &fields,
        &substring,
        &BTreeMap::new(),
        &languages,
        Some(&snapshot),
        &mut std::io::sink(),
    )?;
    Ok((problems, missing))
}

fn equal_pair(source: &Identity) -> Option<(String, String)> {
    let items = source.as_prompted_fields();
    for i in 0..items.len() {
        for j in (i + 1)..items.len() {
            if items[i].1 == items[j].1 {
                return Some((items[i].0.to_owned(), items[j].0.to_owned()));
            }
        }
    }
    None
}

pub(crate) fn splitlines_py(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            out.push(text[start..i].to_owned());
            i += 1;
            start = i;
        } else if bytes[i] == b'\r' {
            out.push(text[start..i].to_owned());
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
        out.push(text[start..].to_owned());
    }
    out
}

pub(crate) fn restage_sandbox(sandbox: &Path) -> Result<()> {
    let extra = BTreeMap::from([
        ("GIT_AUTHOR_NAME".to_owned(), "press-verify".to_owned()),
        ("GIT_AUTHOR_EMAIL".to_owned(), "verify@localhost".to_owned()),
        ("GIT_COMMITTER_NAME".to_owned(), "press-verify".to_owned()),
        (
            "GIT_COMMITTER_EMAIL".to_owned(),
            "verify@localhost".to_owned(),
        ),
    ]);
    let output = Command::new("git")
        .arg("-C")
        .arg(sandbox)
        .args(git_hardening_args())
        .args(["add", "-A", "-f"])
        .env_clear()
        .envs(scrubbed_git_env(None, Some(&extra)))
        .output()?;
    if !output.status.success() {
        bail!(
            "git add -A -f failed in sandbox: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

#[derive(Serialize)]
struct ExemptEntry<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    file: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dir: Option<&'a str>,
    reason: &'a str,
}

/// A rule whose command `press verify` does not run.
#[derive(Serialize)]
struct CommandNotRun<'a> {
    rule: &'static str,
    file: &'a str,
}

/// A `verify_ignore` name, and how many files it keeps out of the search.
#[derive(Serialize)]
pub(crate) struct IgnoredPath<'a> {
    name: &'a str,
    files: usize,
}

/// The `verify_ignore` names that match at least one file of `target`.
///
/// After a press, Git still lists the old path of each file in `renamed`.
pub(crate) fn ignored_paths<'a>(
    target: &Path,
    rules: &'a Rules,
    snapshot: &SurfaceSnapshot,
    renamed: &BTreeMap<String, String>,
) -> Result<Vec<IgnoredPath<'a>>> {
    let mut files = BTreeSet::new();
    for entry in &snapshot.entries {
        let path = entry.rel_posix();
        if entry.worktree_kind != WorktreeKind::Missing {
            files.insert(path);
            continue;
        }
        let path = translate_path(&path, renamed)?;
        if std::fs::symlink_metadata(target.join(&path)).is_ok() {
            files.insert(path);
        }
    }
    let matches = |name: &str| {
        files
            .iter()
            .filter(|path| path.split('/').any(|part| part == name))
            .count()
    };
    Ok(rules
        .verify_ignore
        .iter()
        .map(|name| IgnoredPath {
            name,
            files: matches(name),
        })
        .filter(|ignored| ignored.files > 0)
        .collect())
}

pub(crate) fn write_ignored_paths(ignored: &[IgnoredPath<'_>], out: &mut dyn Write) {
    for IgnoredPath { name, files } in ignored {
        let unit = if *files == 1 { "file" } else { "files" };
        let _ = writeln!(
            out,
            "not verified (verify_ignore): {name} \u{2014} {files} {unit}"
        );
    }
}

/// Whether `press rebrand` accepts new names that relate to each other in a given way.
#[derive(Serialize)]
struct NameShape {
    shape: &'static str,
    supported: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    problem: Option<String>,
}

fn try_name_shapes(target: &Path, source: &Identity) -> Result<Vec<NameShape>> {
    let shapes = synthesize_shapes(source)?;
    std::thread::scope(|scope| {
        let trials: Vec<_> = shapes
            .iter()
            .map(|(shape, names)| {
                // This thread holds the lock on stderr while it waits, so a trial must not log.
                let trial = || with_default(NoSubscriber::new(), || dry_run_problem(target, names));
                (*shape, scope.spawn(trial))
            })
            .collect();
        trials
            .into_iter()
            .map(|(shape, trial)| {
                let Ok(problem) = trial.join() else {
                    bail!("the trial press with {shape} names stopped unexpectedly");
                };
                let problem = problem?;
                Ok(NameShape {
                    shape,
                    supported: problem.is_none(),
                    problem,
                })
            })
            .collect()
    })
}

#[derive(Serialize)]
struct VerifyRuleProblemsJson<'a> {
    verified: bool,
    surviving: &'a [Finding],
    stale_ignores: &'a [Ignore],
    unavailable_submodules: &'a [String],
    equal_fields_collision: Option<[&'a str; 2]>,
    exempt: &'a [ExemptEntry<'a>],
    rules_checked: bool,
    rule_problems: &'a [String],
}

#[derive(Serialize)]
struct VerifyUndeclaredJson<'a> {
    verified: bool,
    surviving: &'a [Finding],
    stale_ignores: &'a [Ignore],
    unavailable_submodules: &'a [String],
    equal_fields_collision: Option<[&'a str; 2]>,
    exempt: &'a [ExemptEntry<'a>],
    undeclared_names: &'a [UndeclaredName],
}

#[derive(Serialize)]
struct VerifyJson<'a> {
    verified: bool,
    surviving: &'a [Finding],
    stale_ignores: &'a [Ignore],
    unavailable_submodules: &'a [String],
    equal_fields_collision: Option<[&'a str; 2]>,
    exempt: Vec<ExemptEntry<'a>>,
    commands_not_run: &'a [CommandNotRun<'a>],
    ignored_paths: &'a [IgnoredPath<'a>],
    missing_programs: &'a BTreeSet<String>,
    rules_checked: bool,
    name_shapes: &'a [NameShape],
    #[serde(skip_serializing_if = "Vec::is_empty")]
    leftover_calls: Vec<LeftoverJson<'a>>,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    command_warnings: &'a [CommandWarning],
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    name_warnings: &'a [NameWarning],
    #[serde(skip_serializing_if = "BTreeSet::is_empty")]
    warnings: &'a BTreeSet<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    after_removal: Option<&'a str>,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    lost_names: &'a [LostName],
}

fn char_span_to_byte_span(text: &str, col: usize, val_char_len: usize) -> Option<(usize, usize)> {
    let byte_start = text.char_indices().nth(col).map(|(idx, _)| idx)?;
    let byte_end = text
        .char_indices()
        .nth(col + val_char_len)
        .map_or(text.len(), |(idx, _)| idx);
    (byte_start <= byte_end && text.is_char_boundary(byte_start) && text.is_char_boundary(byte_end))
        .then_some((byte_start, byte_end))
}

fn write_lost_names(names: &[LostName], stderr: &mut dyn Write) {
    let names: Vec<String> = names.iter().map(ToString::to_string).collect();
    let _ = writeln!(
        stderr,
        "verify FAILED \u{2014} press rebrand refuses new names, because these rules take names \
         away:\n  {}\n\
         Keep each name in a file that stays, or correct it in {SOURCE_CONFIG_REL}.",
        names.join("\n  ")
    );
}

/// Say which new names `press rebrand` refuses because of a lost name.
fn warn_about_lost_name(name: &LostName, may_come_back: bool, stderr: &mut dyn Write) {
    let effect = if may_come_back {
        "If no command writes the new name, press rebrand can fail after it has changed files"
            .to_owned()
    } else {
        format!(
            "press rebrand refuses a new {} that is not like another new name. 'Acme Tool' is \
             like 'acme-tool'",
            name.field
        )
    };
    let _ = writeln!(
        stderr,
        "warning: {name} {effect}. Keep the name in a file that stays, or correct it in \
         {SOURCE_CONFIG_REL}."
    );
}

fn write_report(
    surviving: &[Finding],
    stale: &[Ignore],
    equal_collision: Option<&(String, String)>,
    source: &Identity,
    stderr: &mut dyn Write,
) {
    let _ = writeln!(
        stderr,
        "verify FAILED \u{2014} source identity survived the hermetic self-press:"
    );
    write_findings(surviving, source, stderr);
    for ignore in stale {
        let _ = writeln!(
            stderr,
            "  stale ignore (suppressed nothing): file={} anchor={}",
            py_repr(&ignore.file),
            py_repr(&ignore.anchor)
        );
    }
    if let Some((left, right)) = equal_collision {
        let _ = writeln!(
            stderr,
            "  equal_fields=error: {left} and {right} share a value"
        );
    }
}

/// List findings by file.
pub(crate) fn write_findings(findings: &[Finding], source: &Identity, stderr: &mut dyn Write) {
    let mut by_file: BTreeMap<&str, Vec<&Finding>> = BTreeMap::new();
    for finding in findings {
        by_file
            .entry(finding.path.as_str())
            .or_default()
            .push(finding);
    }
    for (path, group) in by_file {
        let _ = writeln!(stderr, "  {path}");
        for finding in group {
            let where_desc = match (finding.line, finding.col) {
                (Some(line), Some(col)) => format!("{} L{line}:C{col}", finding.where_kind),
                (Some(line), None) => format!("{} L{line}:CNone", finding.where_kind),
                (None, _) => finding.where_kind.clone(),
            };
            let _ = writeln!(
                stderr,
                "    [{where_desc}] {}={}",
                finding.field,
                py_repr(&finding.value)
            );
            if finding.where_kind == "content"
                && let Some(col) = finding.col
                && let Some(span) =
                    char_span_to_byte_span(&finding.context, col, finding.value.chars().count())
                && let Some(guidance) = sibling_guidance(&finding.context, span, Some(source))
            {
                let _ = writeln!(stderr, "      if independent: {guidance}");
            }
            if let Some(ref note) = finding.note {
                let _ = writeln!(stderr, "      note: {note}");
            }
        }
    }
}

/// Execute `press verify [--target <PATH>] [--json]` using [`FsyncPolicy::SkipSync`] inside
/// its ephemeral throwaway sandbox (deleted on return; real `rebrand` always uses `Sync`).
pub(crate) fn run_verify(
    cwd: &Path,
    target_arg: &Path,
    as_json: bool,
    quiet: bool,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Exit {
    let fsync = FsyncPolicy::SkipSync;
    verify(cwd, target_arg, as_json, quiet, fsync, stdout, stderr)
}

/// Execute `press verify` with an explicit [`FsyncPolicy`] for the throwaway sandbox.
pub fn run_verify_with_sync(
    cwd: &Path,
    target_arg: &Path,
    as_json: bool,
    fsync: FsyncPolicy,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Exit {
    verify(cwd, target_arg, as_json, false, fsync, stdout, stderr)
}

/// Check a private copy of a template from which `press` is already removed.
pub(crate) fn verify_after_removal(
    copy: &Path,
    fsync: FsyncPolicy,
    stderr: &mut dyn Write,
) -> Exit {
    let stdout = &mut std::io::sink();
    check(copy, copy, false, false, true, fsync, stdout, stderr)
}

/// Run the check, and print an error as JSON when `as_json` asks for it.
fn verify(
    cwd: &Path,
    target_arg: &Path,
    as_json: bool,
    quiet: bool,
    fsync: FsyncPolicy,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Exit {
    if !as_json {
        return check(
            cwd, target_arg, as_json, quiet, false, fsync, stdout, stderr,
        );
    }
    let (mut json, mut text) = (Vec::new(), Vec::new());
    let exit = check(
        cwd, target_arg, as_json, quiet, false, fsync, &mut json, &mut text,
    );
    if json.is_empty() {
        let text = String::from_utf8_lossy(&text);
        let start = text.find("error: ").unwrap_or_default();
        let message = text[start..].trim_end();
        let message = message.strip_prefix("error: ").unwrap_or(message);
        let payload = serde_json::json!({ "verified": false, "error": { "message": message } });
        let _ = writeln!(json, "{payload}");
    }
    let _ = stdout.write_all(&json);
    let _ = stderr.write_all(&text);
    exit
}

/// `quiet` sends the list of unchecked files to `stderr`, because the caller drops `stdout`.
///
/// `after_removal` turns off the checks that only the whole template needs: its self-removal and the
/// name shapes. The rules are checked again, because `press rebrand` also checks them in the new
/// project before it deletes them.
#[expect(
    clippy::too_many_arguments,
    reason = "one flag more than the public entry points"
)]
fn check(
    cwd: &Path,
    target_arg: &Path,
    as_json: bool,
    quiet: bool,
    after_removal: bool,
    fsync: FsyncPolicy,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Exit {
    let target = resolve_target(cwd, target_arg);
    match self_removed_problem(&target) {
        Ok(None) => {}
        Ok(Some(problem)) => return fail(stderr, &problem),
        Err(err) => return fail(stderr, &format!("{PREFLIGHT_FAILED}{err}")),
    }

    let source = match load_source_config(&target, None) {
        Ok(Some(id)) => id,
        Ok(None) => {
            return fail(
                stderr,
                &format!(
                    "no source-config at {SOURCE_CONFIG_REL}; verify needs the \
                     target's committed FROM identity"
                ),
            );
        }
        Err(err) => return fail(stderr, &format!("cannot load source-config: {err}")),
    };

    let preflight_out = (|| -> Result<_> {
        let selected = load_selected_rules(&target, None)?;
        let rules = selected.rules.render_package_paths(&source)?;
        let remove_files: Vec<&str> = rules.remove.iter().map(|r| r.file.as_str()).collect();
        let languages = check_target_languages(&target, rules.languages.as_deref(), &remove_files)?;
        let cfg = load_verify_config(&target)?;

        let (scan_fields, scan_substring) = scan_scope(&cfg, &source, &rules);

        let target_snapshot = capture_surface_snapshot(&target)?;
        let receipt_text = removal_receipt_text(&target, &rules)?;
        let recorded = accepted_origin_from_receipt(receipt_text.as_deref());
        let unbound = receipt_binding_problem(receipt_text.as_deref(), &source);
        let removal_plan = plan_removals_with_snapshot(
            &target,
            &rules,
            &source,
            receipt_text.as_deref(),
            RemoveMode::Verify,
            None,
            Some(&target_snapshot),
        )?;
        let effective_rules = removal_rules_view(&rules, &removal_plan);
        let accepted_origin = if unbound.is_some() {
            BTreeMap::new()
        } else {
            recorded.clone()
        };
        let recorded_but_unbound = unbound.is_some() && !recorded.is_empty();
        let (problems, honored_origin, _) = preflight(
            &target,
            &source,
            &rules,
            &scan_fields,
            &scan_substring,
            &accepted_origin,
            &languages,
            Some(&target_snapshot),
            stderr,
        )?;
        Ok((
            target_snapshot,
            rules,
            effective_rules,
            languages,
            cfg,
            scan_fields,
            scan_substring,
            removal_plan,
            removed_files_from_receipt(receipt_text.as_deref()),
            unbound,
            recorded_but_unbound,
            problems,
            honored_origin,
        ))
    })();

    let (
        target_snapshot,
        rules,
        effective_rules,
        languages,
        cfg,
        scan_fields,
        scan_substring,
        removal_plan,
        prior_removed,
        unbound,
        recorded_but_unbound,
        problems,
        honored_origin,
    ) = match preflight_out {
        Ok(tuple) => tuple,
        Err(err) => return fail(stderr, &format!("{PREFLIGHT_FAILED}{err}")),
    };

    if !problems.is_empty() {
        if recorded_but_unbound && let Some(ref reason) = unbound {
            let _ = writeln!(stderr, "error: press receipt not honored: {reason}");
        }
        for problem in &problems {
            let _ = writeln!(stderr, "error: {problem}");
        }
        if as_json {
            let payload = serde_json::json!({
                "verified": false,
                "error": { "message": problems.join("\n") },
                "identity_problems": problems,
            });
            let _ = writeln!(stdout, "{payload}");
        }
        return Exit::Usage;
    }

    for line in render_ignored_languages(&languages) {
        let _ = writeln!(stderr, "{line}");
    }
    if !as_json {
        for (field_name, value) in &honored_origin {
            let _ = writeln!(
                stdout,
                "note: {field_name}: origin {} accepted by the press receipt \
                 (--accept-origin-mismatch)",
                py_repr(value)
            );
        }
    }

    let eq_pair = equal_pair(&source);
    if let Some((ref left, ref right)) = eq_pair {
        let _ = writeln!(
            stderr,
            "warning: source fields {left} and {right} are equal \u{2014} \
             the press preserves the equality (not itself a failure)"
        );
    }
    let equal_collision = if cfg.equal_fields == EqualFieldsPolicy::Error {
        eq_pair
    } else {
        None
    };

    let setup_res = (|| -> Result<_> {
        let synth = synthesize_dest(&source)?;
        validate_keep_names(&rules.keep_names, &source, &synth, DestOrigin::Synthetic)?;
        let removed_set: BTreeSet<String> = removal_plan
            .members()
            .into_iter()
            .map(|m| m.current_file.clone())
            .collect();
        let keep_check = check_target_keep_names_with_snapshot(
            &target,
            &source,
            &synth,
            &rules,
            &removed_set,
            &languages.checked,
            Some(&target_snapshot),
        )?;
        Ok((synth, keep_check))
    })();
    let (synth, keep_check) = match setup_res {
        Ok(pair) => pair,
        Err(err) => return fail(stderr, &format!("sandbox verify failed: {err}")),
    };
    let submodules: Vec<String> = gitlink_path_strings(&target_snapshot).into_iter().collect();
    if !keep_check.undeclared.is_empty() {
        if as_json {
            let payload = VerifyUndeclaredJson {
                verified: false,
                surviving: &[],
                stale_ignores: &[],
                unavailable_submodules: &submodules,
                equal_fields_collision: None,
                exempt: &[],
                undeclared_names: &keep_check.undeclared,
            };
            if let Ok(rendered) = serde_json::to_string(&payload) {
                let _ = writeln!(stdout, "{rendered}");
            }
        }
        let _ = writeln!(
            stderr,
            "{}",
            render_undeclared(&keep_check.undeclared, &source)
        );
        return Exit::Runtime;
    }
    for line in render_stale(&keep_check.stale) {
        let _ = writeln!(stderr, "{line}");
    }

    let sandbox_res = (|| -> Result<_> {
        let owned = OwnedSandbox::new(Some(&target))?;
        let sandbox =
            make_sandbox_with_options(&target, owned.path(), fsync, Some(&target_snapshot))?;
        Ok((owned, sandbox))
    })();
    let (_owned, sandbox) = match sandbox_res {
        Ok(pair) => pair,
        Err(err) => return fail(stderr, &format!("sandbox verify failed: {err}")),
    };

    let pressed = unbound.is_none();
    let mut rule_problems = Vec::new();
    let mut missing_programs = BTreeSet::new();
    let mut command_warnings = Vec::new();
    let mut warnings = BTreeSet::new();
    let removes_press = !after_removal && rules.self_remove.enabled && !receipt_present(&target);
    let mut removal = RemovalCheck::default();
    let mut resets: Vec<(ResetRule, String)> = Vec::new();

    let press_result = (|| -> Result<_> {
        let mut reset_stubs = Vec::with_capacity(rules.reset.len());
        for rule in &rules.reset {
            let stub = load_stub_content(&sandbox.path, rule)?;
            reset_stubs.push((rule, stub));
        }
        let source_snapshot = capture_surface_snapshot(&sandbox.path)?;
        let sandbox_plan = build_plan_with_snapshot(
            &sandbox.path,
            &source,
            &synth,
            &effective_rules,
            Some(&source_snapshot),
        )?;
        validate_removal_conflicts(&rules, &removal_plan, &sandbox_plan.renames)?;
        let scan_ctx = ScanContext {
            source: &source,
            dest: &synth,
            rules: &rules,
            renames: &sandbox_plan.renames,
            rendered_rules: Some(&sandbox_plan.rendered_rules),
            table: sandbox_plan.table.as_ref(),
        };
        let checks = check_rules(
            &target,
            &scan_ctx,
            &effective_rules,
            &removal_plan,
            &prior_removed.keys().cloned().collect(),
            &target_snapshot,
            RuleCheckMode::Verify,
        )?;
        rule_problems = rules.baml_problems(&source, &target_snapshot);
        rule_problems.extend(checks.problems);
        let crates = removed_crate_problems(&target, &rules, &removal_plan, false)?;
        rule_problems.extend(crates.problems);
        warnings.extend(crates.warnings);
        // A project that `press` made keeps its names, and a press that keeps them works.
        // The check of the template covers the copy without `press`, which has the same rules.
        if !pressed && !after_removal {
            rule_problems.extend(stale_generated_folders(&scan_ctx)?);
            rule_problems.extend(outdated_rule_paths(
                &load_selected_rules(&target, None)?.rules,
                &rules,
                &source,
                &synth,
                &sandbox_plan.renames,
            )?);
        }
        if removes_press {
            removal = RemovalCheck::run(
                &target,
                &source,
                &rules,
                &sandbox_plan.renames,
                sandbox_plan.table.as_ref(),
                &checks.resets,
                &target_snapshot,
            )?;
            removal.problems.retain(|p| !rule_problems.contains(p));
            rule_problems.append(&mut removal.problems);
            warnings.extend(removal.crate_warnings.iter().cloned());
        }
        if !rule_problems.is_empty() {
            bail!("press rebrand would refuse these rules");
        }
        resets = checks
            .resets
            .iter()
            .map(|p| (p.rule.clone(), p.stub_text.clone()))
            .collect();
        let reset_files: Vec<String> = rules.reset.iter().map(|r| r.file.clone()).collect();
        preflight_directory_receipt(
            &source,
            &synth,
            &rules,
            &removal_plan,
            &prior_removed,
            &sandbox_plan.renames,
            &checks.edits,
            &checks.regenerations,
            &reset_files,
            None,
            None,
            None,
        )?;
        missing_programs = checks.missing_programs;
        command_warnings = checks.command_warnings;
        command_warnings.append(&mut removal.commands);
        let report = apply_with_options(
            &sandbox.path,
            &source,
            &synth,
            &rules,
            ApplyOptions {
                // Nothing else writes to the sandbox.
                allow_unsafe_rename: true,
                rename_preflight: None,
                table: sandbox_plan.table.as_ref(),
                fsync,
            },
        )?;
        let renamed_map: BTreeMap<String, String> = report.renamed.iter().cloned().collect();
        for (reset_rule, stub) in reset_stubs {
            let rel = translate_path(&reset_rule.file, &renamed_map)?;
            let safe_rel = SafeRelPath::new(&rel)?;
            let _ = safe_write_with_sync(
                &sandbox.path,
                &safe_rel,
                stub.as_bytes(),
                HardlinkPolicy::AllowHardlinks,
                fsync,
            )?;
        }
        for member in &removal_plan.files {
            let current = translate_path(&member.current_file, &renamed_map)?;
            if !member.missing_ok && fs::symlink_metadata(sandbox.path.join(&current)).is_err() {
                bail!(
                    "STALE_REMOVAL:[[remove]] target {} does not exist and no receipt records its \
                     removal \u{2014} a stale declaration is config drift; delete it or restore the file",
                    member.file
                );
            }
        }
        let _ = apply_removal_plan(&sandbox.path, &removal_plan, &renamed_map)?;
        restage_sandbox(&sandbox.path)?;
        Ok((source_snapshot, sandbox_plan, report, renamed_map))
    })();

    let (source_snapshot, sandbox_plan, report, renamed_map) = match press_result {
        Ok(tuple) => tuple,
        Err(_) if !rule_problems.is_empty() => {
            if as_json {
                let payload = VerifyRuleProblemsJson {
                    verified: false,
                    surviving: &[],
                    stale_ignores: &[],
                    unavailable_submodules: &submodules,
                    equal_fields_collision: None,
                    exempt: &[],
                    rules_checked: true,
                    rule_problems: &rule_problems,
                };
                if let Ok(rendered) = serde_json::to_string(&payload) {
                    let _ = writeln!(stdout, "{rendered}");
                }
            }
            let _ = writeln!(
                stderr,
                "error: press rebrand would refuse the rules in {RULES_REL}:"
            );
            for problem in &rule_problems {
                let _ = writeln!(stderr, "  {problem}");
            }
            return Exit::Usage;
        }
        Err(err) => {
            let msg = err.to_string();
            if let Some(clean) = msg.strip_prefix("STALE_REMOVAL:") {
                return fail(stderr, clean);
            }
            return fail(
                stderr,
                &format!("press failed in the sandbox (env/tool error, not a leak): {msg}"),
            );
        }
    };

    let scan_result = (|| -> Result<_> {
        let findings = scan(
            &sandbox.path,
            &source,
            &synth,
            &ScanOptions {
                fields: &scan_fields,
                substring_fields: &scan_substring,
                rules: &rules,
                renamed: &report.renamed,
                source_snapshot: Some(&source_snapshot),
            },
        )?;
        let raw_exempt = exempt_regenerated_paths(&rules, &renamed_map)?;
        let forward_map = build_forward_map(&report.renamed);
        let mut exempt = Vec::with_capacity(raw_exempt.len());
        for (file, reason) in raw_exempt {
            let src_file = if let Some(dir) = file.strip_suffix('/') {
                format!("{}/", forward_map(dir)?)
            } else {
                forward_map(&file)?
            };
            exempt.push((src_file, reason));
        }

        let mut line_cache: BTreeMap<String, Option<Vec<String>>> = BTreeMap::new();
        let source_line = |src_path: &str, line: usize| -> Option<String> {
            let cached = line_cache.entry(src_path.to_owned()).or_insert_with(|| {
                let path = target.join(src_path);
                if !is_regular_lstat(&path) {
                    return None;
                }
                let bytes = fs::read(&path).ok()?;
                decode_text(bytes).map(|text| splitlines_py(&text))
            });
            let lines = cached.as_ref()?;
            if line < 1 || line > lines.len() {
                return None;
            }
            Some(lines[line - 1].clone())
        };

        let (leftovers, stale) = apply_ignores(&findings, &cfg.ignores, &forward_map, source_line)?;
        let found = OldNames::new(&findings, leftovers);
        let table = sandbox_plan
            .table
            .as_ref()
            .context("the press has no substitution table")?;
        let leaks = find_unreplaced(
            &sandbox.path,
            &source,
            &rules,
            table,
            &report.renamed,
            &found,
            None,
        )?;
        let unfinished = files_that_commands_change(&rules, &renamed_map)?;
        let mut surviving = found.leftovers;
        for leak in leaks {
            let reported = surviving
                .iter()
                .any(|f| f.path == leak.path && (f.field == leak.field || f.value == leak.value));
            if !reported && !is_unfinished(&leak.path, &unfinished) {
                surviving.push(Finding {
                    path: leak.path,
                    field: leak.field,
                    value: leak.value,
                    where_kind: leak.where_kind,
                    line: None,
                    col: None,
                    context: String::new(),
                    note: leak.note,
                });
            }
        }
        for finding in &mut surviving {
            finding.path = forward_map(&finding.path)?;
        }
        surviving.extend(find_moved_submodules(
            &target,
            &sandbox.path,
            &target_snapshot,
        )?);
        if !surviving.is_empty() {
            let real_untracked: BTreeSet<String> = target_snapshot
                .entries
                .iter()
                .filter(|e| !e.tracked)
                .map(|e| e.rel_posix())
                .collect();
            let real_excludes = core_excludes_from_snapshot(&target_snapshot);
            surviving = attach_ignore_hints(&target, surviving, &real_untracked, real_excludes);
        }
        Ok((surviving, stale, exempt))
    })();

    let (surviving, stale, exempt) = match scan_result {
        Ok(tuple) => tuple,
        Err(err) => return fail(stderr, &format!("sandbox verify failed: {err}")),
    };

    let commands_not_run: Vec<CommandNotRun<'_>> = rules
        .edit
        .iter()
        .map(|r| ("edit", &r.file))
        .chain(rules.regenerate.iter().map(|r| ("regenerate", &r.file)))
        .map(|(rule, file)| CommandNotRun { rule, file })
        .collect();
    let not_searched = match ignored_paths(&target, &rules, &target_snapshot, &BTreeMap::new()) {
        Ok(ignored) => ignored,
        Err(err) => return fail(stderr, &err.to_string()),
    };

    // The template's ignores accept names that the press replaced, so in a pressed project they
    // are expected to match nothing.
    let failed =
        !surviving.is_empty() || (!pressed && !stale.is_empty()) || equal_collision.is_some();

    if removes_press
        && !failed
        && let Err(err) = removal.rehearse(
            &target,
            &source,
            &rules,
            &removal_plan,
            &target_snapshot,
            fsync,
        )
    {
        return fail(stderr, &format!("cannot check without press: {err}"));
    }

    let mut lost = LostNames::default();
    if !failed && !after_removal && !receipt_present(&target) {
        lost = match generated_names::find_lost(
            &target,
            &source,
            &rules,
            &removal_plan,
            &resets,
            &target_snapshot,
        ) {
            Ok(found) => found,
            Err(err) => return fail(stderr, &format!("cannot check the names: {err}")),
        };
    }

    let mut name_warnings = Vec::new();
    if !failed && !removal.failed() && !after_removal && !receipt_present(&target) {
        match generated_names::find(
            &target,
            &source,
            &rules,
            &removal_plan,
            &resets,
            removes_press,
            // So far, each warning is about a manifest that a command may change.
            !warnings.is_empty(),
            &target_snapshot,
        ) {
            Ok(found) => name_warnings = found,
            Err(FindError::Unreadable(err)) => {
                warnings.insert(format!(
                    "cannot check the names in generated files, because a command may still \
                     change a Cargo.toml: {err}"
                ));
            }
            Err(FindError::Other(err)) => {
                return fail(stderr, &format!("cannot check generated names: {err}"));
            }
        }
    }

    // `press` refuses a target that has a receipt, whatever the new names are.
    let mut name_shapes = Vec::new();
    if !failed && !removal.failed() && !after_removal && !receipt_present(&target) {
        match try_name_shapes(&target, &source) {
            Ok(shapes) => name_shapes = shapes,
            Err(err) => return fail(stderr, &format!("cannot try other names: {err}")),
        }
    }
    // If names that are all alike are refused too, no ordinary name is accepted.
    let loses_every_name = !lost.names.is_empty()
        && !lost.may_come_back
        && name_shapes.iter().any(|shape| {
            let problem = shape.problem.as_deref().unwrap_or_default();
            shape.shape == "one word"
                && (problem.contains(ABSENT) || problem.contains(DISPLAY_NAME_ABSENT))
        });
    let removal_failed = removal.failed() || loses_every_name;
    // The shapes have no name in common, so one message for all of them is not about the names.
    let folder_problem = match name_shapes.as_slice() {
        [first, rest @ ..] if rest.iter().all(|s| s.problem == first.problem) => {
            first.problem.clone()
        }
        _ => None,
    };
    if folder_problem.is_some() {
        name_shapes.clear();
    }

    if as_json {
        let payload = VerifyJson {
            verified: !failed && !removal_failed,
            surviving: &surviving,
            stale_ignores: &stale,
            unavailable_submodules: &submodules,
            equal_fields_collision: equal_collision
                .as_ref()
                .map(|(l, r)| [l.as_str(), r.as_str()]),
            exempt: exempt
                .iter()
                .map(|(file, reason)| ExemptEntry {
                    file: (!file.ends_with('/')).then_some(file.as_str()),
                    dir: file.strip_suffix('/'),
                    reason,
                })
                .collect(),
            commands_not_run: &commands_not_run,
            ignored_paths: &not_searched,
            missing_programs: &missing_programs,
            rules_checked: true,
            name_shapes: &name_shapes,
            leftover_calls: removal.calls_json(),
            command_warnings: &command_warnings,
            name_warnings: &name_warnings,
            warnings: &warnings,
            after_removal: removal.after_removal.as_deref(),
            lost_names: &lost.names,
        };
        if let Ok(rendered) = serde_json::to_string(&payload) {
            let _ = writeln!(stdout, "{rendered}");
        }
    } else {
        let review: &mut dyn Write = if quiet { &mut *stderr } else { &mut *stdout };
        for (file, reason) in &exempt {
            let _ = writeln!(review, "not verified (exempt): {file} \u{2014} {reason}");
        }
        for CommandNotRun { rule, file } in &commands_not_run {
            if *rule == "regenerate" && exempt.iter().any(|(e, _)| e.trim_end_matches('/') == *file)
            {
                continue;
            }
            let _ = writeln!(
                review,
                "not verified (command not run): {file} \u{2014} [[{rule}]] rule"
            );
        }
        write_ignored_paths(&not_searched, review);
        for submodule in &submodules {
            let _ = writeln!(review, "not verified (submodule): {submodule}");
        }
    }
    let mut warn = |text: &str, problem: &str| {
        let _ = writeln!(stderr, "warning: {text}");
        for line in problem.lines().take(6) {
            let _ = writeln!(stderr, "  {line}");
        }
    };
    if let Some(problem) = &folder_problem {
        warn(
            "press rebrand would refuse this folder, whatever the new names are:",
            problem,
        );
    }
    for NameShape { shape, problem, .. } in &name_shapes {
        if let Some(problem) = problem {
            let text = format!("press rebrand refuses new names of this shape: {shape}");
            warn(&text, problem);
        }
    }
    removal.warn(stderr);
    warn_about_commands(&command_warnings, stderr);
    for warning in &name_warnings {
        let _ = writeln!(stderr, "warning: {warning}");
    }
    if !loses_every_name {
        for name in &lost.names {
            warn_about_lost_name(name, lost.may_come_back, stderr);
        }
    }
    for warning in &warnings {
        let _ = writeln!(stderr, "warning: {warning}");
    }
    for program in &missing_programs {
        let _ = writeln!(
            stderr,
            "warning: program {program} is not installed here; press rebrand needs it"
        );
    }

    if pressed && !stale.is_empty() {
        let _ = writeln!(
            stderr,
            "note: {} [[verify.ignore]] entry(ies) from the template matched nothing in this \
             pressed project",
            stale.len()
        );
    }

    if failed {
        if !as_json {
            write_report(
                &surviving,
                &stale,
                equal_collision.as_ref(),
                &source,
                stderr,
            );
            removal.write_failure(stderr);
        }
        return Exit::Runtime;
    }
    if removal_failed {
        if !as_json {
            removal.write_failure(stderr);
            if loses_every_name {
                write_lost_names(&lost.names, stderr);
            }
        }
        return Exit::Runtime;
    }

    if !as_json {
        let suffix = if exempt.is_empty()
            && commands_not_run.is_empty()
            && not_searched.is_empty()
            && submodules.is_empty()
        {
            ")."
        } else {
            ", exemptions listed above)."
        };
        let _ = writeln!(
            stdout,
            "verified: no identity leftovers survived the hermetic self-press (clean over the \
             scanned set{suffix}"
        );
    }
    Exit::Success
}
