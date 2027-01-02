//! `press rebrand` — point the press at a target repository.
//!
//! Ported from `template_press.rebrand.cli`. Pipeline: preconditions -> rules/languages ->
//! answers -> source identity (config-first, discovery validates) -> plan -> `[--dry-run stops]`
//! -> resets -> apply -> removals -> edits -> regenerations -> final validation -> inline doctor
//! -> post-press language guard -> private-sandbox `verify` gate -> source-config + receipt.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Result, bail};
use serde::Serialize;
use template_press::{
    ApplyOptions, DestOrigin, DirectoryRemoval, Discovered, EditPlan, FsyncPolicy, Identity,
    Language, LanguageDecision, NodeManifest, OriginDecision, OwnedSandbox, PressHistoryState,
    RECEIPT_REL, RULES_REL, ReceiptData, RegenerationPlan, RemovalPlan, RemoveMode,
    RenamePreflight, ReplaceRule, ResetRule, RuleCheckMode, Rules, SOURCE_CONFIG_REL, SafeRelPath,
    SafetyError, ScanContext, SelectedRules, SelfRemoveRecord, SubstitutionError,
    SubstitutionTable, SurfaceSnapshot, ValidationError, apply_block_cuts, apply_removal_plan,
    apply_resets, apply_with_options, build_plan_with_snapshot, capture_surface_snapshot,
    cargo_ident, cargo_identity_problem, cargo_problems_with_snapshot, cargo_proposal,
    cargo_role_table, cargo_split_problems, cargo_split_roles,
    cargo_split_target_problems_with_snapshot, cargo_warnings, changed_press_files, check_rules,
    check_target_keep_names_with_snapshot, check_target_languages, closure_remedy_argv,
    crates_still_needed, discover, execute_edits, execute_regenerations, final_validation_pass,
    frozen_remove_command_conflicts, git_hardening_args, invalidate_receipt,
    listed_command_warnings, load_answers, load_selected_rules, load_source_config,
    make_sandbox_with_sync, manifest_warnings, mismatches, node_proposal,
    plan_removals_with_snapshot, preflight_receipt, preflight_rename_noreplace,
    preflight_self_removal, py_repr, read_press_files, receipt_binding_problem, receipt_present,
    removal_receipt_metadata, removal_receipt_text, removal_rules_view, removed_crate_problems,
    removed_files_from_receipt, render_edit_plan, render_frozen_remove_plan,
    render_ignored_languages, render_leak_report, render_regenerate_plan, render_reset_plan,
    render_source_config, render_stale, render_undeclared, resolve_target_path,
    restore_control_files, revalidate_substitution_table, scrubbed_git_env,
    self_remove_from_receipt, self_removed_problem, shell_join, snapshot_control_files,
    snapshot_visibility_state, translate_removal_plan, validate_control_files, validate_keep_names,
    validate_removal_conflicts, validate_removal_plan, validate_reset_visibility,
    validate_visibility_state_with_snapshot, write_control, write_receipt,
};

use crate::exit::Exit;
use crate::old_names::{OldNameSearch, find_unreplaced, stale_generated_folders};
use crate::rehearsal::Rehearsal;
use crate::self_removal;
use crate::verify_cmd::{ignored_paths, run_verify, write_ignored_paths};

const EXISTING_RECEIPT_PROBLEM: &str =
    "target already has a press receipt (press/press-receipt.toml); re-press with --force";

/// Arguments for `press rebrand`.
#[expect(
    clippy::struct_excessive_bools,
    reason = "models independent CLI boolean flags for `press rebrand`"
)]
#[derive(Debug, Clone)]
pub(crate) struct RebrandOptions<'a> {
    pub target: &'a Path,
    pub answers_config: Option<&'a Path>,
    pub source_config: Option<&'a Path>,
    pub accept_discovery: bool,
    pub accept_origin_mismatch: bool,
    pub dry_run: bool,
    pub force: bool,
    pub allow_dirty: bool,
    pub diagnostics_json: bool,
    /// Do not remove `press` from the new project.
    pub keep_press: bool,
    /// Remove `press` even if the template keeps it.
    pub remove_press: bool,
    pub verbose: bool,
    /// Send warnings to `stderr`, because `stdout` is hidden.
    pub quiet: bool,
    /// How strictly to check the rules. A real press needs [`RuleCheckMode::Press`].
    pub rule_mode: RuleCheckMode,
}

fn resolve_path(cwd: &Path, raw: &Path) -> PathBuf {
    resolve_target_path(cwd, raw)
}

fn fail(stderr: &mut dyn Write, msg: &str) -> Exit {
    let _ = writeln!(stderr, "error: {msg}");
    Exit::Usage
}

fn partial_rewrite_restore_hint(target: &Path) -> String {
    let t = target.to_string_lossy().into_owned();
    let checkout = vec![
        "git".to_owned(),
        "-C".to_owned(),
        t.clone(),
        "checkout".to_owned(),
        "--".to_owned(),
        ".".to_owned(),
    ];
    let clean = vec![
        "git".to_owned(),
        "-C".to_owned(),
        t,
        "clean".to_owned(),
        "-fd".to_owned(),
    ];
    format!(
        "target may be PARTIALLY rewritten; restore with `{} && {}`",
        shell_join(&checkout),
        shell_join(&clean)
    )
}

fn report_control_restore_problems(problems: &[String], stderr: &mut dyn Write) {
    if problems.is_empty() {
        return;
    }
    let _ = writeln!(
        stderr,
        "error: press-owned control-file restoration incomplete:"
    );
    for problem in problems {
        let _ = writeln!(stderr, "  {problem}");
    }
}

/// What [`restore_controls`] did.
#[derive(Default)]
struct RestoredControls {
    /// The files that had changed and have their old content again.
    discarded: Vec<String>,
    problems: Vec<String>,
}

fn restore_controls(
    target: &Path,
    snapshot: &BTreeMap<String, Option<Vec<u8>>>,
) -> RestoredControls {
    let is_changed =
        |(rel, old): &(&String, &Option<Vec<u8>>)| std::fs::read(target.join(rel)).ok() != **old;
    let changed: Vec<_> = snapshot.iter().filter(is_changed).collect();
    let problems = restore_control_files(target, snapshot);
    let discarded = changed.into_iter().filter(|entry| !is_changed(entry));
    RestoredControls {
        discarded: discarded.map(|(rel, _)| rel.clone()).collect(),
        problems,
    }
}

fn report_restored_controls(restored: &RestoredControls, stderr: &mut dyn Write) {
    if !restored.discarded.is_empty() {
        let _ = writeln!(
            stderr,
            "press put these files back as they were before the commands. Changes to them during \
             the run are lost:\n  {}",
            restored.discarded.join("\n  ")
        );
    }
    report_control_restore_problems(&restored.problems, stderr);
}

fn empty_dir_paths(findings: &[(String, String)]) -> Vec<String> {
    let mut dirs: Vec<String> = findings
        .iter()
        .filter(|(kind, _)| kind == "empty-dir")
        .map(|(_, path)| path.clone())
        .collect();
    dirs.sort();
    dirs
}

fn print_closure_refusal_prose(
    source_prefix: &str,
    findings: &[(String, String)],
    display_msg: &str,
    target: &Path,
    rules: &Rules,
    stdout: &mut dyn Write,
) {
    let (preview, remove) = closure_remedy_argv(target, source_prefix);
    let _ = writeln!(stdout, "{display_msg}");
    let _ = writeln!(stdout, "preview: {}", shell_join(&preview));
    let _ = writeln!(stdout, "remove:  {}", shell_join(&remove));
    let _ = writeln!(
        stdout,
        "(destructive, and broader than the paths listed \u{2014} run only if \
         the preview shows nothing you keep)"
    );
    let empty_dirs = empty_dir_paths(findings);
    if !empty_dirs.is_empty() {
        let cap = 20usize;
        let prefix_abs = target.join(source_prefix);
        for path in empty_dirs.iter().take(cap) {
            let leaf = target.join(path);
            let argv = vec![
                "rmdir".to_owned(),
                "--".to_owned(),
                leaf.to_string_lossy().into_owned(),
            ];
            let _ = writeln!(stdout, "{}", shell_join(&argv));
            let _ = writeln!(
                stdout,
                "  # then rmdir each newly-empty parent up to {}",
                prefix_abs.display()
            );
        }
        if empty_dirs.len() > cap {
            let _ = writeln!(stdout, "  \u{2026} ({} more)", empty_dirs.len() - cap);
        }
    }
    if !rules.clean.is_empty() {
        let argv = vec![
            "press".to_owned(),
            "clean".to_owned(),
            "--target".to_owned(),
            target.to_string_lossy().into_owned(),
        ];
        let _ = writeln!(
            stdout,
            "declared clean rules exist \u{2014} run: {}",
            shell_join(&argv)
        );
    }
}

#[derive(Serialize)]
struct ClosureFindingJson<'a> {
    kind: &'a str,
    path: &'a str,
}

#[derive(Serialize)]
struct ClosureDiagnosticJson<'a> {
    schema: u32,
    code: &'a str,
    source_prefix: &'a str,
    findings: Vec<ClosureFindingJson<'a>>,
    total: usize,
    truncated: bool,
    phase: &'a str,
    preview_argv: Vec<String>,
    remove_argv: Vec<String>,
    rmdir_paths: Vec<String>,
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal diagnostic emitter forwarding structured closure refusal fields"
)]
fn report_closure_refusal(
    source_prefix: &str,
    findings: &[(String, String)],
    phase: &str,
    display_msg: &str,
    target: &Path,
    rules: &Rules,
    diagnostics_json: bool,
    stdout: &mut dyn Write,
) -> Exit {
    if diagnostics_json {
        let (preview_argv, remove_argv) = closure_remedy_argv(target, source_prefix);
        let payload = ClosureDiagnosticJson {
            schema: 1,
            code: "rename_closure_unauthorized",
            source_prefix,
            findings: findings
                .iter()
                .map(|(k, p)| ClosureFindingJson { kind: k, path: p })
                .collect(),
            total: findings.len(),
            truncated: false,
            phase,
            preview_argv,
            remove_argv,
            rmdir_paths: empty_dir_paths(findings),
        };
        if let Ok(rendered) = serde_json::to_string(&payload) {
            let _ = writeln!(stdout, "{rendered}");
        }
        return Exit::Usage;
    }
    print_closure_refusal_prose(source_prefix, findings, display_msg, target, rules, stdout);
    Exit::Usage
}

fn check_preconditions(
    target: &Path,
    force: bool,
    allow_dirty: bool,
) -> Result<Option<String>, String> {
    if !target.is_dir() {
        return Ok(Some(format!(
            "target does not exist or is not a directory: {}",
            target.display()
        )));
    }
    if !target.join(".git").exists() {
        return Ok(Some(format!(
            "target is not a git repository: {}",
            target.display()
        )));
    }
    if let Some(problem) = self_removed_problem(target).map_err(|err| err.to_string())? {
        return Ok(Some(problem));
    }
    if receipt_present(target) && !force {
        return Ok(Some(EXISTING_RECEIPT_PROBLEM.to_owned()));
    }
    if !allow_dirty {
        let output = Command::new("git")
            .arg("-C")
            .arg(target)
            .args(git_hardening_args())
            .args(["status", "--porcelain"])
            .env_clear()
            .envs(scrubbed_git_env(None, None))
            .output()
            .map_err(|err| format!("spawn git status: {err}"))?;
        if !output.status.success() {
            return Err(format!(
                "git status failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        if !String::from_utf8_lossy(&output.stdout).trim().is_empty() {
            return Ok(Some(
                "target working tree is dirty; commit/stash or --allow-dirty".to_owned(),
            ));
        }
    }
    Ok(None)
}

fn relax_origin_guard(
    source: &Identity,
    found: &Discovered,
    dest: Option<&Identity>,
    mut problems: Vec<String>,
    accept_origin_mismatch: bool,
) -> (Vec<String>, OriginDecision) {
    let Some(dest) = dest else {
        return (problems, OriginDecision::default());
    };
    if problems.is_empty() {
        return (problems, OriginDecision::default());
    }
    let mut relaxed = Vec::new();
    let mut accepted = Vec::new();
    for field_name in ["owner", "repo_name"] {
        let (discovered_value, declared_value, dest_value) = if field_name == "owner" {
            (
                found.owner.as_deref(),
                source.owner.as_str(),
                dest.owner.as_str(),
            )
        } else {
            (
                found.repo_name.as_deref(),
                source.repo_name.as_str(),
                dest.repo_name.as_str(),
            )
        };
        let Some(disc) = discovered_value else {
            continue;
        };
        if disc == declared_value {
            continue;
        }
        if disc == dest_value {
            relaxed.push(field_name.to_owned());
        } else if accept_origin_mismatch {
            accepted.push((field_name.to_owned(), disc.to_owned()));
        } else {
            continue;
        }
        let prefix = format!("{field_name}: ");
        problems.retain(|p| !p.starts_with(&prefix));
    }
    relaxed.sort();
    accepted.sort();
    (
        problems,
        OriginDecision {
            named_destination: relaxed,
            mismatch_accepted: accepted,
        },
    )
}

fn render_origin_notices(
    origin: &OriginDecision,
    source: &Identity,
    dest: &Identity,
) -> Vec<String> {
    origin
        .named_destination
        .iter()
        .map(|field_name| {
            let (s_val, d_val) = if field_name == "owner" {
                (source.owner.as_str(), dest.owner.as_str())
            } else {
                (source.repo_name.as_str(), dest.repo_name.as_str())
            };
            format!(
                "notice: {field_name}: origin already names the destination ({}); \
                 source-config says {} \u{2014} accepted",
                py_repr(d_val),
                py_repr(s_val)
            )
        })
        .collect()
}

fn render_origin_mismatch_warnings(
    origin: &OriginDecision,
    source: &Identity,
    dest: &Identity,
    found: &Discovered,
) -> Vec<String> {
    origin
        .mismatch_accepted
        .iter()
        .map(|(field_name, _)| {
            let (s_val, f_val, d_val) = if field_name == "owner" {
                (
                    source.owner.as_str(),
                    found.owner.as_deref().unwrap_or(""),
                    dest.owner.as_str(),
                )
            } else {
                (
                    source.repo_name.as_str(),
                    found.repo_name.as_deref().unwrap_or(""),
                    dest.repo_name.as_str(),
                )
            };
            format!(
                "warning: {field_name}: source-config {}, repository {}, destination {} \
                 \u{2014} proceeding on --accept-origin-mismatch",
                py_repr(s_val),
                py_repr(f_val),
                py_repr(d_val)
            )
        })
        .collect()
}

fn distinct_bins(found: &Discovered, claimed: &[Option<&str>]) -> Vec<String> {
    found
        .named_cli_names
        .iter()
        .filter(|name| {
            !claimed.contains(&Some(name.as_str()))
                && found.npm_name.as_deref() != Some(name.as_str())
        })
        .cloned()
        .collect()
}

fn several_bins_refusal(bins: &[String], stderr: &mut dyn Write) -> Exit {
    fail(
        stderr,
        &format!(
            "no source-config at {SOURCE_CONFIG_REL} and package.json bin declares \
             several distinct commands ({}); identity holds one cli_name, so the press \
             will not guess. Write the source-config by hand, and list each independent \
             CLI in [rules] keep_names.",
            bins.join(", ")
        ),
    )
}

struct ResolvedSource {
    source: Identity,
    write_pending: bool,
    origin: OriginDecision,
    found: Discovered,
}

enum ResolveOutcome {
    Resolved(Box<ResolvedSource>),
    EarlyExit(Exit),
}

struct ClosureRefusal<'a> {
    source_prefix: &'a str,
    findings: &'a [(String, String)],
    phase: &'a str,
}

fn extract_closure_refusal(err: &anyhow::Error) -> Option<ClosureRefusal<'_>> {
    if let Some(SubstitutionError::Safety(SafetyError::RenameClosureUnauthorized {
        source_prefix,
        findings,
        phase,
    })) = err.downcast_ref::<SubstitutionError>()
    {
        return Some(ClosureRefusal {
            source_prefix,
            findings,
            phase,
        });
    }
    if let Some(SafetyError::RenameClosureUnauthorized {
        source_prefix,
        findings,
        phase,
    }) = err.downcast_ref::<SafetyError>()
    {
        return Some(ClosureRefusal {
            source_prefix,
            findings,
            phase,
        });
    }
    None
}

#[expect(
    clippy::too_many_arguments,
    reason = "mirrors Python cli._resolve_source parameters directly"
)]
fn resolve_source(
    target: &Path,
    override_path: Option<&Path>,
    dest: Option<&Identity>,
    accept_origin_mismatch: bool,
    languages: &LanguageDecision,
    rules: &Rules,
    cached_snapshot: &mut Option<SurfaceSnapshot>,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Result<ResolveOutcome> {
    let mut write_pending = false;
    let loaded = load_source_config(target, override_path)?;
    let ignored: BTreeSet<Language> = languages.ignored.iter().map(|d| d.language).collect();
    let found = discover(target, Some(&languages.checked), &ignored)?;
    let source = if let Some(src) = loaded {
        src
    } else {
        let mut proposal: BTreeMap<&str, Option<String>>;
        if found.source_kind.as_deref() == Some("node") {
            let manifest = NodeManifest {
                name: found.npm_name.clone(),
                author: found.manifest_author.clone(),
                email: found.manifest_email.clone(),
                bins: found.cli_names.clone(),
                named_bins: found.named_cli_names.clone(),
                owner: found.manifest_owner.clone(),
                repo_name: found.manifest_repo_name.clone(),
                dependency_names: Vec::new(),
            };
            proposal = if found.owner.is_some() {
                node_proposal(
                    &manifest,
                    found.owner.as_deref(),
                    found.repo_name.as_deref(),
                )
            } else {
                node_proposal(
                    &manifest,
                    manifest.owner.as_deref(),
                    manifest.repo_name.as_deref(),
                )
            };
            let mut covered: BTreeSet<&str> = BTreeSet::new();
            if let Some(ref n) = found.npm_name {
                covered.insert(n.as_str());
            }
            for key in ["app_name", "cli_name", "repo_name", "package_name"] {
                if let Some(Some(val)) = proposal.get(key) {
                    covered.insert(val.as_str());
                }
            }
            if found
                .named_cli_names
                .iter()
                .any(|name| !covered.contains(name.as_str()))
            {
                return Ok(ResolveOutcome::EarlyExit(several_bins_refusal(
                    &found.named_cli_names,
                    stderr,
                )));
            }
            const NODE_KEYS: [(&str, &str); 6] = [
                ("package_name", "name"),
                ("app_name", "bin"),
                ("author", "author"),
                ("email", "author (with an <email>)"),
                ("owner", "repository (or a git origin)"),
                ("repo_name", "repository (or a git origin)"),
            ];
            let mut unresolved = Vec::new();
            for (k, desc) in NODE_KEYS {
                if proposal.get(k).and_then(|v| v.as_ref()).is_none() && !unresolved.contains(&desc)
                {
                    unresolved.push(desc);
                }
            }
            if !unresolved.is_empty() {
                return Ok(ResolveOutcome::EarlyExit(fail(
                    stderr,
                    &format!(
                        "no source-config at {SOURCE_CONFIG_REL} and package.json could not \
                         resolve: {}. Add the missing keys to package.json or write the \
                         source-config by hand.",
                        unresolved.join(", ")
                    ),
                )));
            }
        } else if found.source_kind.as_deref() == Some("cargo")
            && let Some(ref cargo) = found.cargo
        {
            if cargo.primary.is_none() {
                return Ok(ResolveOutcome::EarlyExit(fail(
                    stderr,
                    &format!(
                        "no source-config at {SOURCE_CONFIG_REL} and the root Cargo.toml is a \
                         virtual workspace with no primary crate. Write the source-config by hand, \
                         naming one member as package_name and every crate in [identity.cargo_names]."
                    ),
                )));
            }
            proposal = cargo_proposal(cargo, found.owner.as_deref(), found.repo_name.as_deref());
            let unresolved: Vec<&str> = [
                "package_name",
                "repo_name",
                "app_name",
                "author",
                "email",
                "owner",
            ]
            .into_iter()
            .filter(|k| proposal.get(k).and_then(|v| v.as_ref()).is_none())
            .collect();
            if !unresolved.is_empty() {
                return Ok(ResolveOutcome::EarlyExit(fail(
                    stderr,
                    &format!(
                        "no source-config at {SOURCE_CONFIG_REL} and Cargo.toml could not \
                         resolve: {}. Add the missing keys to Cargo.toml or write the \
                         source-config by hand.",
                        unresolved.join(", ")
                    ),
                )));
            }
        } else {
            proposal = BTreeMap::from([
                ("package_name", found.package_name.clone()),
                ("repo_name", found.repo_name.clone()),
                ("app_name", found.app_name.clone()),
                ("author", found.author.clone()),
                ("email", found.email.clone()),
                ("owner", found.owner.clone()),
            ]);
            let unresolved: Vec<&str> = [
                "package_name",
                "repo_name",
                "app_name",
                "author",
                "email",
                "owner",
            ]
            .into_iter()
            .filter(|k| proposal.get(k).and_then(|v| v.as_ref()).is_none())
            .collect();
            if !unresolved.is_empty() {
                return Ok(ResolveOutcome::EarlyExit(fail(
                    stderr,
                    &format!(
                        "no source-config at {SOURCE_CONFIG_REL} and discovery could not \
                         resolve: {}. Write the source-config by hand.",
                        unresolved.join(", ")
                    ),
                )));
            }
            if found.node_checked
                && let Some(ref npm) = found.npm_name
                && found.repo_name.as_deref() != Some(npm.as_str())
                && found.package_name.as_deref() != Some(npm.as_str())
            {
                proposal.insert("npm_name", Some(npm.clone()));
            }
            if found.node_checked {
                let bins = distinct_bins(
                    &found,
                    &[
                        found.app_name.as_deref(),
                        found.repo_name.as_deref(),
                        found.package_name.as_deref(),
                    ],
                );
                if bins.len() > 1 {
                    return Ok(ResolveOutcome::EarlyExit(several_bins_refusal(
                        &bins, stderr,
                    )));
                }
                if let Some(first) = bins.into_iter().next() {
                    proposal.insert("cli_name", Some(first));
                }
            }
        }
        let mapping: BTreeMap<String, String> = proposal
            .into_iter()
            .filter_map(|(k, v)| v.map(|val| (k.to_owned(), val)))
            .collect();
        let cargo_table = found.cargo.as_ref().map(cargo_role_table);
        let candidate = match Identity::from_mapping(&mapping, cargo_table.as_ref())
            .and_then(|id| id.validate().map(|()| id))
        {
            Ok(id) => id,
            Err(err) => {
                return Ok(ResolveOutcome::EarlyExit(fail(
                    stderr,
                    &format!("discovered identity is invalid: {err}"),
                )));
            }
        };
        write_pending = true;
        candidate
    };

    let (mut problems, origin) = relax_origin_guard(
        &source,
        &found,
        dest,
        mismatches(&source, &found),
        accept_origin_mismatch,
    );
    if found.cargo.is_some() {
        if cached_snapshot.is_none() {
            *cached_snapshot = Some(capture_surface_snapshot(target)?);
        }
        problems.extend(cargo_problems_with_snapshot(
            target,
            &source,
            dest,
            rules,
            cached_snapshot.as_ref(),
        )?);
    }
    if !problems.is_empty() {
        let _ = writeln!(
            stdout,
            "error: source-config does not match the target \
             (refusing to press \u{2014} this is the silent-half-rebrand guard):"
        );
        for problem in problems {
            let _ = writeln!(stdout, "  {problem}");
        }
        return Ok(ResolveOutcome::EarlyExit(Exit::Usage));
    }
    if found.cargo.is_some() {
        for warning in cargo_warnings(target, &source, rules, dest)? {
            let _ = writeln!(stderr, "{warning}");
        }
    }
    Ok(ResolveOutcome::Resolved(Box::new(ResolvedSource {
        source,
        write_pending,
        origin,
        found,
    })))
}

/// Half-specified optional identity and cross-field equality guard matching Python `display_name_problem`.
pub(crate) fn display_name_problem(source: &Identity, dest: &Identity) -> Option<String> {
    if let Some(ref src_disp) = source.display_name
        && dest.display_name.is_none()
    {
        return Some(format!(
            "source-config declares display_name ({}) but the answers file does not \u{2014} \
             add display_name to [answers]; press cannot know the new display name",
            py_repr(src_disp)
        ));
    }
    let source_values: BTreeMap<&str, String> = source.as_ordered_fields().into_iter().collect();
    let dest_values: BTreeMap<&str, String> = dest.as_ordered_fields().into_iter().collect();
    for field_name in ["npm_name", "cli_name"] {
        let in_source = source_values.get(field_name);
        let in_dest = dest_values.get(field_name);
        if let Some(sv) = in_source
            && in_dest.is_none()
        {
            return Some(format!(
                "source-config declares {field_name} ({}) but the answers file does not \
                 \u{2014} add {field_name} to [answers]; press cannot know the new value",
                py_repr(sv)
            ));
        }
        if let Some(dv) = in_dest
            && in_source.is_none()
        {
            return Some(format!(
                "the answers file declares {field_name} ({}) but the source-config does not \
                 \u{2014} add {field_name} to [identity] in the source-config; press cannot \
                 know the value to replace",
                py_repr(dv)
            ));
        }
    }
    for field_name in ["npm_name", "cli_name"] {
        let Some(src_val) = source_values.get(field_name) else {
            continue;
        };
        let dst_val = &dest_values[field_name];
        for (&other, value) in &source_values {
            if other == field_name || other == "app_name_upper" || value != src_val {
                continue;
            }
            let other_dst = &dest_values[other];
            if dst_val != other_dst {
                return Some(format!(
                    "source {field_name} equals source {other} ({}) but the answers give them \
                     different values ({} vs {}) \u{2014} keep them equal in [answers]",
                    py_repr(value),
                    py_repr(dst_val),
                    py_repr(other_dst)
                ));
            }
        }
    }
    for (role, name) in &source.cargo_names {
        let Some(new) = dest.cargo_names.get(role) else {
            continue;
        };
        let name_ident = cargo_ident(name);
        let new_ident = cargo_ident(new);
        for (&other, value) in &source_values {
            if other == "app_name_upper" {
                continue;
            }
            if value != name && value != &name_ident {
                continue;
            }
            let expected = if value == name {
                new.as_str()
            } else {
                new_ident.as_str()
            };
            let dest_other = dest_values.get(other).map(String::as_str);
            let allowed = if name == &name_ident {
                dest_other == Some(new.as_str()) || dest_other == Some(new_ident.as_str())
            } else {
                dest_other == Some(expected)
            };
            if !allowed {
                let got = dest_other.map_or_else(|| "None".to_owned(), py_repr);
                return Some(format!(
                    "source cargo_names role {} ({}) matches source {other} ({}), but the \
                     answers give {got} where {} is required \u{2014} keep them equal in [answers]",
                    py_repr(role),
                    py_repr(name),
                    py_repr(value),
                    py_repr(expected)
                ));
            }
        }
    }
    None
}

fn load_rules_and_removal_receipt(target: &Path) -> Result<(SelectedRules, Option<String>)> {
    let selected = load_selected_rules(target, None)?;
    let receipt_text = removal_receipt_text(target, &selected.rules)?;
    Ok((selected, receipt_text))
}

struct ReceiptPhases {
    edits: Vec<(String, Vec<String>, String)>,
    regenerations: Vec<(String, Vec<String>)>,
    regenerate_dirs: Vec<(String, String, Vec<String>, String)>,
    resets: Vec<String>,
    exempt: Vec<(String, String)>,
}

fn build_receipt_phases(
    edit_plans: &[EditPlan],
    regen_plans: &[RegenerationPlan],
    resets: &[String],
    regenerated: &[String],
    dest: &Identity,
    renames: &BTreeMap<String, String>,
) -> Result<ReceiptPhases, ValidationError> {
    let edits = edit_plans
        .iter()
        .map(|plan| {
            let mut argv = vec![plan.executable.clone()];
            argv.extend(plan.rule.command.iter().skip(1).cloned());
            (plan.rule.file.clone(), argv, plan.rule.expect.clone())
        })
        .collect();
    let regenerations = regen_plans
        .iter()
        .filter(|plan| {
            plan.rule.raw_dir.is_none() && regenerated.iter().any(|r| r == &plan.rule.file)
        })
        .map(|plan| {
            let mut argv = vec![plan.executable.clone()];
            argv.extend(plan.rule.command.iter().skip(1).cloned());
            (plan.rule.file.clone(), argv)
        })
        .collect();
    let mut exempt = Vec::new();
    let mut regenerate_dirs = Vec::new();
    for rel in regenerated {
        if let Some(plan) = regen_plans
            .iter()
            .find(|p| p.rule.file == *rel && p.rule.raw_dir.is_some())
        {
            let mut argv = plan.rule.command.clone();
            argv[0].clone_from(&plan.executable);
            let translated = template_press::translate_path(rel, renames)?;
            let output = plan.rule.destination(&translated, dest)?;
            regenerate_dirs.push((output, rel.clone(), argv, plan.rule.reason.clone()));
            continue;
        }
        let reason = regen_plans
            .iter()
            .find(|p| p.rule.file == *rel && p.rule.verify_exempt)
            .map_or_else(
                || {
                    "regenerated by declared command; validated by the press's post-command \
                     scan (hermetic verify skips it)"
                        .to_owned()
                },
                |p| p.rule.reason.clone(),
            );
        exempt.push((rel.clone(), reason));
    }
    for rel in resets {
        exempt.push((
            rel.clone(),
            "reset to the declared stub (scanned at plan time)".to_owned(),
        ));
    }
    Ok(ReceiptPhases {
        edits,
        regenerations,
        regenerate_dirs,
        resets: resets.to_vec(),
        exempt,
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "mirrors Python cli._preflight_directory_receipt parameters directly"
)]
pub(crate) fn preflight_directory_receipt(
    source: &Identity,
    dest: &Identity,
    rules: &Rules,
    removal_plan: &RemovalPlan,
    previously_removed: &BTreeMap<String, String>,
    renames: &BTreeMap<String, String>,
    edit_plans: &[EditPlan],
    regen_plans: &[RegenerationPlan],
    resets: &[String],
    platform: Option<&str>,
    origin: Option<&OriginDecision>,
    self_remove: Option<&SelfRemoveRecord>,
) -> Result<()> {
    if removal_plan.directories.is_empty() && removal_plan.retained_history.is_empty() {
        return Ok(());
    }
    let (removals, directories) = removal_receipt_metadata(removal_plan, previously_removed, None)?;
    let all_regen_files: Vec<String> = regen_plans.iter().map(|p| p.rule.file.clone()).collect();
    let phases = build_receipt_phases(
        edit_plans,
        regen_plans,
        resets,
        &all_regen_files,
        dest,
        renames,
    )?;
    let clean_paths: Vec<Vec<String>> = rules.clean.iter().map(|r| r.paths.clone()).collect();
    let data = ReceiptData {
        regenerations: &phases.regenerations,
        regenerate_dirs: &phases.regenerate_dirs,
        resets: &phases.resets,
        removals: &removals,
        exempt: &phases.exempt,
        edits: &phases.edits,
        platform,
        origin,
        clean: &clean_paths,
        remove_dirs: &directories,
        keep_names: &rules.keep_names,
        self_remove,
    };
    let _ = preflight_receipt(source, dest, &data, Some(renames))?;
    Ok(())
}

fn write_skipped_review(writer: &mut dyn Write, skipped: &[String]) {
    if !skipped.is_empty() {
        let _ = writeln!(writer, "skipped (review):");
        for entry in skipped {
            let _ = writeln!(writer, "  {entry}");
        }
    }
}

/// Give a private copy of a pressed project the files and the remote that `press verify` reads.
pub(crate) fn prepare_pressed_copy(
    copy: &Path,
    dest: &Identity,
    write_press_receipt: &dyn Fn(&Path) -> Result<PathBuf, SubstitutionError>,
) -> Result<()> {
    let src_rel = SafeRelPath::new(SOURCE_CONFIG_REL)?;
    let _ = write_control(copy, &src_rel, &render_source_config(dest))?;
    let _ = write_press_receipt(copy)?;
    add_origin(copy, dest)
}

/// Give a private copy the remote of the project that `names` describes.
pub(crate) fn add_origin(copy: &Path, names: &Identity) -> Result<()> {
    let output = Command::new("git")
        .arg("-C")
        .arg(copy)
        .args(git_hardening_args())
        .args([
            "remote",
            "add",
            "origin",
            &format!("https://github.com/{}/{}.git", names.owner, names.repo_name),
        ])
        .env_clear()
        .envs(scrubbed_git_env(None, None))
        .output()?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(())
}

fn pressed_tree_fails_verify(
    target: &Path,
    dest: &Identity,
    write_press_receipt: &dyn Fn(&Path) -> Result<PathBuf, SubstitutionError>,
    stderr: &mut dyn Write,
) -> bool {
    let mut captured = Vec::new();

    let run_res: anyhow::Result<Exit> = (|| {
        let owned = OwnedSandbox::new(Some(target))?;
        // Files may have become visible since the leak scan.
        let sandbox = make_sandbox_with_sync(target, owned.path(), FsyncPolicy::SkipSync)?;
        prepare_pressed_copy(&sandbox.path, dest, write_press_receipt)?;
        let mut out_buf = Vec::new();
        let mut err_buf = Vec::new();
        let code = run_verify(
            &sandbox.path,
            &sandbox.path,
            false,
            false,
            &mut out_buf,
            &mut err_buf,
        );
        captured.extend_from_slice(&out_buf);
        captured.extend_from_slice(&err_buf);
        Ok(code)
    })();

    match run_res {
        Ok(Exit::Success) => return false,
        Ok(_) => {
            // "Nothing written" is true of the private copy, not of the project.
            let text = String::from_utf8_lossy(&captured)
                .replace("; nothing written, no receipt.", ".")
                .replace(" Nothing written, no receipt.", "");
            let _ = stderr.write_all(text.as_bytes());
        }
        Err(err) => {
            let _ = writeln!(
                stderr,
                "error: could not prepare verification sandbox: {err}"
            );
        }
    }
    let _ = writeln!(
        stderr,
        "error: press verify would fail \u{2014} no receipt written"
    );
    let _ = writeln!(stderr, "{}", partial_rewrite_restore_hint(target));
    true
}

#[expect(
    clippy::too_many_arguments,
    reason = "mirrors Python cli._press orchestration boundary directly"
)]
fn run_press_apply(
    target: &Path,
    source: &Identity,
    dest: &Identity,
    rules: &Rules,
    regen_plans: &[RegenerationPlan],
    resets: &[(ResetRule, String)],
    edit_plans: &[EditPlan],
    previously_removed: &BTreeMap<String, String>,
    removal_plan: &RemovalPlan,
    platform: &str,
    rename_preflight: &RenamePreflight,
    allow_unsafe_rename: bool,
    rendered_rules: &[(ReplaceRule, String, String)],
    active_table: &SubstitutionTable,
    origin: &OriginDecision,
    self_remove: Option<&SelfRemoveRecord>,
    quiet: bool,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Exit {
    let pre_err: Result<()> = (|| {
        validate_removal_plan(removal_plan)?;
        let projected = active_table.rename_plan.as_mapping();
        validate_removal_conflicts(rules, removal_plan, &projected)?;
        let translated = translate_removal_plan(removal_plan, &projected)?;
        let _ = removal_receipt_metadata(&translated, previously_removed, None)?;
        let conflicts = frozen_remove_command_conflicts(rules, removal_plan, &projected)?;
        if !conflicts.is_empty() {
            bail!("{}", conflicts.join("; "));
        }
        let reset_files: Vec<String> = resets.iter().map(|(r, _)| r.file.clone()).collect();
        preflight_directory_receipt(
            source,
            dest,
            rules,
            removal_plan,
            previously_removed,
            &projected,
            edit_plans,
            regen_plans,
            &reset_files,
            Some(platform),
            Some(origin),
            self_remove,
        )?;
        Ok(())
    })();
    if let Err(err) = pre_err {
        let _ = writeln!(stderr, "error: {err} \u{2014} nothing applied");
        return Exit::Runtime;
    }

    let mut control_snapshot: BTreeMap<String, Option<Vec<u8>>> = BTreeMap::new();
    let mut restore_controls_on_error = false;
    let mut mutation_incomplete = false;

    let mut run_body = || -> Result<Exit> {
        let reset_pairs: Vec<(String, String)> = resets
            .iter()
            .map(|(r, stub)| (r.file.clone(), stub.clone()))
            .collect();
        if !resets.is_empty() {
            revalidate_substitution_table(target, active_table)?;
            validate_reset_visibility(target, &active_table.rename_plan, &reset_pairs)?;
        }

        let old_names = OldNameSearch::prepare(target)?;

        mutation_incomplete = true;
        let reset_done = apply_resets(target, resets)?;
        let mut report = apply_with_options(
            target,
            source,
            dest,
            rules,
            ApplyOptions {
                allow_unsafe_rename,
                rename_preflight: Some(rename_preflight),
                table: Some(active_table),
                fsync: FsyncPolicy::Sync,
            },
        )?;
        report.reset.extend(reset_done);

        let renamed_map: BTreeMap<String, String> = report.renamed.iter().cloned().collect();
        let removed_rels = apply_removal_plan(target, removal_plan, &renamed_map)?;
        report.removed.extend(removed_rels);
        if rules.self_remove.enabled {
            let _ = apply_block_cuts(target, rules, &renamed_map, FsyncPolicy::Sync)?;
        }
        let press_files = read_press_files(target, rules, &renamed_map)?;

        let any_command = !edit_plans.is_empty() || !regen_plans.is_empty();
        if any_command {
            control_snapshot = snapshot_control_files(target)?;
        }
        let visibility_snapshot = if any_command {
            Some(snapshot_visibility_state(target)?)
        } else {
            None
        };
        restore_controls_on_error = any_command;

        let scan_ctx = ScanContext {
            source,
            dest,
            rules,
            renames: &renamed_map,
            rendered_rules: Some(rendered_rules),
            table: Some(active_table),
        };

        let failed_edits = execute_edits(target, edit_plans, &scan_ctx, &mut report)?;
        if !failed_edits.is_empty() {
            let restored = restore_controls(target, &control_snapshot);
            let _ = writeln!(
                stderr,
                "error: declared edit failed for {} \u{2014} the file did not reach the state its \
                 [[edit]] declaration promised, so this rebrand is INCOMPLETE; no receipt written. \
                 {}. Fix the command or the declaration, then re-run with --force.",
                failed_edits.join(", "),
                partial_rewrite_restore_hint(target)
            );
            report_restored_controls(&restored, stderr);
            if !report.skipped.is_empty() {
                let _ = writeln!(stderr, "skipped (review):");
                for entry in &report.skipped {
                    let _ = writeln!(stderr, "  {entry}");
                }
            }
            let _ = writeln!(stderr, "{}", report.render());
            return Ok(Exit::Runtime);
        }

        let failed_locks = execute_regenerations(target, regen_plans, &scan_ctx, &mut report)?;
        if !failed_locks.is_empty() {
            let restored = restore_controls(target, &control_snapshot);
            let _ = writeln!(
                stderr,
                "error: regeneration of {} failed. No receipt written. Review the output before retrying.",
                failed_locks.join(", ")
            );
            report_restored_controls(&restored, stderr);
            if !report.skipped.is_empty() {
                let _ = writeln!(stderr, "skipped (review):");
                for entry in &report.skipped {
                    let _ = writeln!(stderr, "  {entry}");
                }
            }
            let _ = writeln!(stderr, "{}", partial_rewrite_restore_hint(target));
            let _ = writeln!(stderr, "{}", report.render());
            return Ok(Exit::Runtime);
        }

        let mut post_snapshot: Option<SurfaceSnapshot> = None;
        if any_command {
            let mut post_problems =
                final_validation_pass(target, regen_plans, resets, edit_plans, &scan_ctx)?;
            post_problems.extend(validate_control_files(target, &control_snapshot));
            if let Some(ref vis_snap) = visibility_snapshot {
                match capture_surface_snapshot(target) {
                    Ok(snap) => {
                        post_problems.extend(validate_visibility_state_with_snapshot(
                            target, vis_snap, &snap,
                        ));
                        post_snapshot = Some(snap);
                    }
                    Err(err) => {
                        post_problems.push(format!(
                            "effective Git visibility could not be revalidated after declared commands: {err}"
                        ));
                    }
                }
            }
            if !post_problems.is_empty() {
                let restored = restore_controls(target, &control_snapshot);
                let _ = writeln!(
                    stderr,
                    "error: post-regeneration validation failed \u{2014} no receipt written:"
                );
                for problem in &post_problems {
                    let _ = writeln!(stderr, "  {problem}");
                }
                report_restored_controls(&restored, stderr);
                let _ = writeln!(stderr, "{}", partial_rewrite_restore_hint(target));
                let _ = writeln!(stderr, "{}", report.render());
                return Ok(Exit::Runtime);
            }
            restore_controls_on_error = false;
        }
        let post_snapshot = match post_snapshot {
            Some(snap) => snap,
            None => capture_surface_snapshot(target)?,
        };

        let found = old_names.run(target, source, dest, rules, &report.renamed)?;
        let leaks = find_unreplaced(
            target,
            source,
            rules,
            active_table,
            &report.renamed,
            &found,
            Some(&post_snapshot),
        )?;
        if !leaks.is_empty() {
            let _ = writeln!(stderr, "{}", render_leak_report(&leaks, 20));
            let _ = writeln!(stderr, "{}", partial_rewrite_restore_hint(target));
            let _ = writeln!(stderr, "{}", report.render());
            return Ok(Exit::Runtime);
        }

        if !found.leftovers.is_empty() {
            found.write(source, stderr);
            let _ = writeln!(stderr, "{}", partial_rewrite_restore_hint(target));
            let _ = writeln!(stderr, "{}", report.render());
            write_skipped_review(stderr, &report.skipped);
            return Ok(Exit::Runtime);
        }

        let _ = check_target_languages(target, rules.languages.as_deref(), &[])?;

        let translated_rem = translate_removal_plan(removal_plan, &renamed_map)?;
        let removed_set: BTreeSet<String> = report.removed.iter().cloned().collect();
        let (removals, all_directories): (Vec<(String, String)>, Vec<DirectoryRemoval>) =
            removal_receipt_metadata(&translated_rem, previously_removed, Some(&removed_set))?;
        let phases = build_receipt_phases(
            edit_plans,
            regen_plans,
            &report.reset,
            &report.regenerated,
            dest,
            &renamed_map,
        )?;
        let clean_paths: Vec<Vec<String>> = rules.clean.iter().map(|r| r.paths.clone()).collect();

        let write_press_receipt = |root: &Path| -> Result<PathBuf, SubstitutionError> {
            let data = ReceiptData {
                regenerations: &phases.regenerations,
                regenerate_dirs: &phases.regenerate_dirs,
                resets: &phases.resets,
                removals: &removals,
                exempt: &phases.exempt,
                edits: &phases.edits,
                platform: Some(platform),
                origin: Some(origin),
                clean: &clean_paths,
                remove_dirs: &all_directories,
                keep_names: &rules.keep_names,
                self_remove,
            };
            write_receipt(root, source, dest, &report, &data)
        };

        if pressed_tree_fails_verify(target, dest, &write_press_receipt, stderr) {
            let _ = writeln!(stderr, "{}", report.render());
            write_skipped_review(stderr, &report.skipped);
            return Ok(Exit::Runtime);
        }

        let final_snapshot = capture_surface_snapshot(target)?;
        let not_searched = ignored_paths(target, rules, &final_snapshot, &renamed_map)?;

        let files: Vec<&String> = phases
            .edits
            .iter()
            .map(|(file, ..)| file)
            .chain(phases.regenerations.iter().map(|(file, _)| file))
            .collect();
        let folders: Vec<&String> = phases.regenerate_dirs.iter().map(|d| &d.0).collect();
        let problems =
            self_removal::problems_after_commands(target, rules, &renamed_map, &files, &folders)?;
        if !problems.is_empty() {
            let _ = writeln!(
                stderr,
                "error: a command in {RULES_REL} brought press back \u{2014} no receipt written:\n{}",
                problems.join("\n")
            );
            let _ = writeln!(stderr, "{}", partial_rewrite_restore_hint(target));
            let _ = writeln!(stderr, "{}", report.render());
            return Ok(Exit::Runtime);
        }

        let needed = if any_command {
            crates_still_needed(target, rules, &translated_rem)?
        } else {
            Vec::new()
        };
        if !needed.is_empty() {
            let _ = writeln!(
                stderr,
                "error: Cargo cannot load the new project, because it needs a deleted crate, and \
                 no command changed that \u{2014} no receipt written:\n  {}",
                needed.join("\n  ")
            );
            let _ = writeln!(stderr, "{}", partial_rewrite_restore_hint(target));
            let _ = writeln!(stderr, "{}", report.render());
            return Ok(Exit::Runtime);
        }

        if rules.self_remove.enabled {
            let changed = changed_press_files(target, &press_files);
            if !changed.is_empty() {
                self_removal::write_changed_files(&changed, stderr);
                let _ = writeln!(
                    stderr,
                    "No receipt written. If a command of the template changes them, change that \
                     command: it may not change a stub, and the next run would fail too. \
                     Otherwise, press again. Save them first if you need them, because the next \
                     command replaces them. {}",
                    partial_rewrite_restore_hint(target)
                );
                let _ = writeln!(stderr, "{}", report.render());
                return Ok(Exit::Runtime);
            }
        }

        let src_rel = SafeRelPath::new(SOURCE_CONFIG_REL)?;
        let _ = write_control(target, &src_rel, &render_source_config(dest))?;
        let receipt_path = write_press_receipt(target)?;
        mutation_incomplete = false;

        let _ = writeln!(stdout, "{}", report.render());
        let review: &mut dyn Write = if quiet { &mut *stderr } else { &mut *stdout };
        write_skipped_review(review, &report.skipped);
        write_ignored_paths(&not_searched, review);
        let _ = writeln!(
            stdout,
            "verified: no identity leftovers. receipt: {}",
            receipt_path.display()
        );
        let _ = writeln!(stdout, "updated {SOURCE_CONFIG_REL} to the new identity");
        Ok(self_removal::finish(
            target,
            rules,
            &renamed_map,
            &press_files,
            &final_snapshot,
            quiet,
            stdout,
            stderr,
        ))
    };

    match run_body() {
        Ok(exit) => exit,
        Err(err) => {
            let restored = if restore_controls_on_error {
                restore_controls(target, &control_snapshot)
            } else {
                RestoredControls::default()
            };
            if let Some(closure) = extract_closure_refusal(&err) {
                let msg = err.to_string();
                print_closure_refusal_prose(
                    closure.source_prefix,
                    closure.findings,
                    &msg,
                    target,
                    rules,
                    stdout,
                );
                let _ = writeln!(stderr, "{}", partial_rewrite_restore_hint(target));
            } else {
                let mut message = format!("error: {err}");
                if mutation_incomplete {
                    message.push_str(" \u{2014} ");
                    message.push_str(&partial_rewrite_restore_hint(target));
                }
                let _ = writeln!(stderr, "{message}");
            }
            report_restored_controls(&restored, stderr);
            Exit::Runtime
        }
    }
}

/// Execute `press rebrand`.
pub(crate) fn run_rebrand(
    cwd: &Path,
    opts: &RebrandOptions<'_>,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Exit {
    let target = resolve_path(cwd, opts.target);
    let answers_path = opts.answers_config.map(|p| resolve_path(cwd, p));
    let source_override = opts.source_config.map(|p| resolve_path(cwd, p));

    let mut active_rules = Rules::default();
    let plan_phase = (|| -> Result<Exit> {
        match check_preconditions(&target, opts.force, opts.allow_dirty) {
            Ok(Some(problem)) => {
                if problem == EXISTING_RECEIPT_PROBLEM {
                    let _ = load_rules_and_removal_receipt(&target)?;
                }
                return Ok(fail(stderr, &problem));
            }
            Ok(None) => {}
            Err(msg) => return Ok(fail(stderr, &msg)),
        }

        let (selected, receipt_text) = load_rules_and_removal_receipt(&target)?;
        let rules = self_removal::choose(selected.rules, opts.keep_press, opts.remove_press);

        let remove_files: Vec<&str> = rules.remove.iter().map(|r| r.file.as_str()).collect();
        let languages = check_target_languages(&target, rules.languages.as_deref(), &remove_files)?;

        let dest = match answers_path.as_deref() {
            Some(path) => Some(load_answers(path)?),
            None => None,
        };

        let mut cached_plan_snapshot: Option<SurfaceSnapshot> = None;
        let (source, write_pending, origin, found) = match resolve_source(
            &target,
            source_override.as_deref(),
            dest.as_ref(),
            opts.accept_origin_mismatch,
            &languages,
            &rules,
            &mut cached_plan_snapshot,
            stdout,
            stderr,
        )? {
            ResolveOutcome::Resolved(resolved) => (
                resolved.source,
                resolved.write_pending,
                resolved.origin,
                resolved.found,
            ),
            ResolveOutcome::EarlyExit(code) => return Ok(code),
        };

        let written_rules = rules.clone();
        let mut rules = rules.render_package_paths(&source)?;
        // Final verification reads these same declarations with the new package
        // name. Reject destination-only writer conflicts before making edits.
        if let Some(dest) = &dest
            && dest.package_name != source.package_name
            && !rules.regenerate.is_empty()
            && let Err(err) = written_rules.render_package_paths(dest)
        {
            return Err(ValidationError::new(format!(
                "{err}\n  The rules do not work with the new package name {}, which \
                 replaces {{package_name}} \u{2014} nothing written. To fix this, choose another \
                 package name, or change one of these paths in {RULES_REL}.",
                dest.package_name
            ))
            .into());
        }
        let earlier = self_remove_from_receipt(receipt_text.as_deref());
        let already_removed =
            earlier.removed && receipt_binding_problem(receipt_text.as_deref(), &source).is_none();
        if already_removed {
            self_removal::skip_earlier_cuts(&target, &mut rules, &earlier);
        }
        let self_remove = self_removal::record(&rules, &earlier);
        active_rules = rules.clone();
        for warning in manifest_warnings(&source, &found) {
            let _ = writeln!(stderr, "{warning}");
        }
        if write_pending && !opts.accept_discovery {
            let _ = writeln!(
                stdout,
                "no source-config found at {SOURCE_CONFIG_REL}.\n\
                 Discovery proposes:\n\n{}\n\
                 Save it there (and commit), or re-run with --accept-discovery to write + use it.",
                render_source_config(&source)
            );
            return Ok(Exit::Usage);
        }

        let Some(dest) = dest else {
            return Ok(fail(stderr, "--config ANSWERS.toml is required"));
        };

        let split_declared: Vec<String> =
            rules.cargo_split.iter().map(|s| s.role.clone()).collect();
        let split_roles =
            cargo_split_roles(&source, &dest, split_declared.iter().map(String::as_str));
        if let Some(problem) = display_name_problem(&source, &dest) {
            return Ok(fail(stderr, &problem));
        }
        let history = if receipt_present(&target) {
            PressHistoryState::AlreadyPressed
        } else {
            PressHistoryState::Unpressed
        };
        let (mut split_problems, split_warnings) =
            cargo_split_problems(&source, &dest, &split_declared, history);
        let mut other_langs: Vec<String> = languages
            .checked
            .iter()
            .filter(|l| matches!(l, Language::Python | Language::Node))
            .map(|l| l.as_str().to_owned())
            .collect();
        other_langs.sort();
        if !split_declared.is_empty() && !other_langs.is_empty() {
            let formatted: Vec<String> = other_langs.iter().map(|s| py_repr(s)).collect();
            split_problems.push(format!(
                "[[cargo_split]] supports Rust-only targets, but this press also checks [{}], \
                 whose names would take the package spelling",
                formatted.join(", ")
            ));
        }
        if !split_problems.is_empty() {
            return Ok(fail(stderr, &split_problems.join("\n  ")));
        }
        if let Some(cargo_problem) = cargo_identity_problem(&source, &dest, &split_roles) {
            return Ok(fail(stderr, &cargo_problem));
        }

        if source == dest {
            let mut message =
                "source and destination identities are identical \u{2014} nothing to press"
                    .to_owned();
            if !receipt_present(&target) {
                message.push_str(&format!(
                    "\nno receipt either: an interrupted press may have left this state \u{2014} \
                     {}, then press again",
                    partial_rewrite_restore_hint(&target)
                ));
            }
            return Ok(fail(stderr, &message));
        }

        validate_keep_names(&rules.keep_names, &source, &dest, DestOrigin::Real)?;
        let plan_snapshot = match cached_plan_snapshot {
            Some(snap) => snap,
            None => capture_surface_snapshot(&target)?,
        };
        let baml = rules.baml_problems(&source, &plan_snapshot);
        if !baml.is_empty() {
            return Ok(fail(stderr, &baml.join("\n")));
        }
        let split_target = cargo_split_target_problems_with_snapshot(
            &target,
            &source,
            &dest,
            &rules,
            Some(&plan_snapshot),
        )?;
        if !split_target.is_empty() {
            let _ = writeln!(
                stderr,
                "error: [[cargo_split]] cannot choose every spelling \u{2014} nothing written:"
            );
            for problem in split_target {
                let _ = writeln!(stderr, "  {problem}");
            }
            return Ok(Exit::Usage);
        }

        let prior_removed = removed_files_from_receipt(receipt_text.as_deref());
        let removal_plan = plan_removals_with_snapshot(
            &target,
            &rules,
            &source,
            receipt_text.as_deref(),
            RemoveMode::Press,
            Some(&prior_removed),
            Some(&plan_snapshot),
        )?;
        let _ = removal_receipt_metadata(&removal_plan, &prior_removed, None)?;
        let effective_rules = removal_rules_view(&rules, &removal_plan);
        let removed_set: BTreeSet<String> = removal_plan
            .members()
            .into_iter()
            .map(|m| m.current_file.clone())
            .collect();
        let keep_check = check_target_keep_names_with_snapshot(
            &target,
            &source,
            &dest,
            &rules,
            &removed_set,
            &languages.checked,
            Some(&plan_snapshot),
        )?;
        if !keep_check.undeclared.is_empty() {
            let _ = writeln!(
                stderr,
                "{}",
                render_undeclared(&keep_check.undeclared, &source)
            );
            return Ok(Exit::Runtime);
        }

        let plan = build_plan_with_snapshot(
            &target,
            &source,
            &dest,
            &effective_rules,
            Some(&plan_snapshot),
        )?;
        let Some(ref active_table) = plan.table else {
            bail!("substitution table is unavailable");
        };
        validate_removal_conflicts(&rules, &removal_plan, &plan.renames)?;
        let translated_rem = translate_removal_plan(&removal_plan, &plan.renames)?;
        let _ = removal_receipt_metadata(&translated_rem, &prior_removed, None)?;

        let scan_ctx = ScanContext {
            source: &source,
            dest: &dest,
            rules: &rules,
            renames: &plan.renames,
            rendered_rules: Some(&plan.rendered_rules),
            table: plan.table.as_ref(),
        };
        let checks = check_rules(
            &target,
            &scan_ctx,
            &effective_rules,
            &removal_plan,
            &prior_removed.keys().cloned().collect(),
            &plan_snapshot,
            opts.rule_mode,
        )?;
        let (edit_plans, regen_plans, reset_previews) =
            (checks.edits, checks.regenerations, checks.resets);
        let mut gate_problems = checks.problems;
        gate_problems.extend(stale_generated_folders(&scan_ctx)?);
        let crates =
            removed_crate_problems(&target, &rules, &removal_plan, rules.self_remove.enabled)?;
        gate_problems.extend(crates.problems);
        let press_files = read_press_files(&target, &rules, &BTreeMap::new())?;
        if rules.self_remove.enabled {
            gate_problems.extend(preflight_self_removal(
                &target,
                &rules,
                active_table,
                already_removed,
                opts.rule_mode == RuleCheckMode::Press,
            )?);
        }
        if !gate_problems.is_empty() {
            let _ = writeln!(
                stderr,
                "error: declared edit/regeneration/reset/removal cannot run \u{2014} nothing written:"
            );
            for problem in gate_problems {
                let _ = writeln!(stderr, "  {problem}");
            }
            return Ok(Exit::Usage);
        }

        self_removal::warn_about_commands(&checks.command_warnings, stderr);
        for warning in &crates.warnings {
            let _ = writeln!(stderr, "warning: {warning}");
        }
        if rules.self_remove.enabled {
            let warnings = listed_command_warnings(&target, &rules, &plan.renames)?;
            self_removal::warn_about_commands(&warnings, stderr);
        }
        let leftovers = self_removal::planned_leftovers(
            &target,
            &rules,
            &removal_plan,
            &reset_previews,
            &plan_snapshot,
            opts.verbose,
            stderr,
        )?;
        if !leftovers.is_empty() && !opts.dry_run {
            return Ok(self_removal::refuse(
                &leftovers,
                rules.self_remove.rules_file,
                stderr,
            ));
        }

        let rename_preflight =
            preflight_rename_noreplace(&target, &active_table.rename_plan, true, !opts.dry_run)?;
        if !rename_preflight.atomic() {
            let _ = writeln!(
                stderr,
                "warning: planned path renames cannot use atomic no-replacement protection"
            );
            for problem in &rename_preflight.problems {
                let _ = writeln!(stderr, "  {problem}");
            }
            if opts.dry_run {
                let _ = writeln!(
                    stderr,
                    "warning: dry-run remains read-only; a real apply requires --force to \
                     accept the overwrite risk"
                );
            } else if opts.force {
                let _ = writeln!(
                    stderr,
                    "warning: proceeding because --force permits a guarded non-atomic fallback; \
                     a destination created during the final race window may be overwritten"
                );
            } else {
                return Ok(fail(
                    stderr,
                    "refusing a non-atomic rename; re-run with --force only if you accept the \
                     risk that a concurrently created destination may be overwritten",
                ));
            }
        }

        let reset_files: Vec<String> = reset_previews.iter().map(|p| p.rule.file.clone()).collect();
        preflight_directory_receipt(
            &source,
            &dest,
            &rules,
            &removal_plan,
            &prior_removed,
            &plan.renames,
            &edit_plans,
            &regen_plans,
            &reset_files,
            Some(selected.platform.as_str()),
            Some(&origin),
            self_remove.as_ref(),
        )?;

        let resets: Vec<(ResetRule, String)> = reset_previews
            .iter()
            .map(|p| (p.rule.clone(), p.stub_text.clone()))
            .collect();
        let rehearsal = Rehearsal {
            target: &target,
            snapshot: &plan_snapshot,
            source: &source,
            dest: &dest,
            rules: &rules,
            effective_rules: &effective_rules,
            removal_plan: &removal_plan,
            previously_removed: &prior_removed,
            resets: &resets,
            origin: &origin,
            self_remove: self_remove.as_ref(),
        };
        // With leftover calls, this dry run ends in a refusal, like the real run.
        if leftovers.is_empty()
            && let Some(problem) = rehearsal.problem()?
        {
            let message = problem.message.trim_end();
            if !problem.may_be_fixed {
                let _ = writeln!(
                    stderr,
                    "error: this template cannot take these names \u{2014} nothing written. \
                     A trial press in a private copy failed:\n{message}"
                );
                return Ok(Exit::Runtime);
            }
            let _ = writeln!(
                stderr,
                "warning: a trial press in a private copy failed, but a command in {RULES_REL} \
                 may still fix this:\n{message}"
            );
        }

        for line in render_ignored_languages(&languages) {
            let _ = writeln!(stderr, "{line}");
        }
        for warning in split_warnings {
            let _ = writeln!(stderr, "{warning}");
        }
        for line in render_stale(&keep_check.stale) {
            let _ = writeln!(stderr, "{line}");
        }
        for notice in render_origin_notices(&origin, &source, &dest) {
            let _ = writeln!(stdout, "{notice}");
        }
        for warning in render_origin_mismatch_warnings(&origin, &source, &dest, &found) {
            let out: &mut dyn Write = if opts.quiet {
                &mut *stderr
            } else {
                &mut *stdout
            };
            let _ = writeln!(out, "{warning}");
        }
        let _ = writeln!(stdout, "Platform: {}", selected.platform.as_str());
        let _ = writeln!(stdout, "{}", plan.render());
        if !rules.keep_names.is_empty() {
            let _ = writeln!(
                stdout,
                "Kept names (keep_names): {}",
                rules.keep_names.join(", ")
            );
        }
        if !edit_plans.is_empty() {
            let _ = writeln!(stdout, "{}", render_edit_plan(&edit_plans));
        }
        if !regen_plans.is_empty() {
            let _ = writeln!(stdout, "{}", render_regenerate_plan(&regen_plans));
        }
        if !reset_previews.is_empty() {
            let _ = writeln!(
                stdout,
                "{}",
                render_reset_plan(&reset_previews, opts.verbose)
            );
        }
        if !removal_plan.members().is_empty() || !removal_plan.directories.is_empty() {
            let _ = writeln!(stdout, "{}", render_frozen_remove_plan(&removal_plan));
        }
        if let Some(text) = self_removal::render_plan(&rules) {
            let _ = writeln!(stdout, "{text}");
        }
        for warning in &plan.removal_warnings {
            let out: &mut dyn Write = if opts.quiet {
                &mut *stderr
            } else {
                &mut *stdout
            };
            let _ = writeln!(out, "{warning}");
        }
        for warning in &plan.prefix_warnings {
            let out: &mut dyn Write = if opts.quiet {
                &mut *stderr
            } else {
                &mut *stdout
            };
            let _ = writeln!(out, "{warning}");
        }
        if plan.stray_press_dirs.iter().any(|d| d == "press") {
            let action = if opts.dry_run { "would" } else { "will" };
            let _ = writeln!(
                stderr,
                "warning: existing press/ {action} also hold Template Press configuration and \
                 receipts. Other files follow the normal rewrite and leak-scan rules. \
                 Git-ignored untracked files are excluded."
            );
        }
        let strays: Vec<&String> = plan
            .stray_press_dirs
            .iter()
            .filter(|d| d.as_str() != "press")
            .collect();
        if !strays.is_empty() {
            let _ = writeln!(
                stderr,
                "warning: these press/ director(ies) are NOT this tool's control dir \
                 (no press-*.toml marker); their contents are rewritten and leak-scanned as \
                 ordinary content \u{2014} review:"
            );
            for stray in strays {
                let _ = writeln!(stderr, "  {stray}");
            }
        }

        if opts.dry_run {
            if write_pending {
                let _ = writeln!(
                    stdout,
                    "(dry run) would write {SOURCE_CONFIG_REL} from discovery"
                );
            }
            let _ = writeln!(stdout, "(dry run \u{2014} nothing applied)");
            if !leftovers.is_empty() {
                return Ok(self_removal::refuse(
                    &leftovers,
                    rules.self_remove.rules_file,
                    stderr,
                ));
            }
            return Ok(Exit::Success);
        }

        // The trial press above takes time.
        if rules.self_remove.enabled {
            let changed = changed_press_files(&target, &press_files);
            if !changed.is_empty() {
                self_removal::write_changed_files(&changed, stderr);
                let _ = writeln!(stderr, "Nothing written.");
                return Ok(Exit::Usage);
            }
        }
        if opts.force && invalidate_receipt(&target)? {
            let _ = writeln!(stdout, "prior receipt invalidated ({RECEIPT_REL})");
        }
        if write_pending {
            let src_rel = SafeRelPath::new(SOURCE_CONFIG_REL)?;
            let _ = write_control(&target, &src_rel, &render_source_config(&source))?;
            let _ = writeln!(stdout, "wrote {SOURCE_CONFIG_REL} from discovery");
        }

        Ok(run_press_apply(
            &target,
            &source,
            &dest,
            &rules,
            &regen_plans,
            &resets,
            &edit_plans,
            &prior_removed,
            &removal_plan,
            selected.platform.as_str(),
            &rename_preflight,
            opts.force,
            &plan.rendered_rules,
            active_table,
            &origin,
            self_remove.as_ref(),
            opts.quiet,
            stdout,
            stderr,
        ))
    })();

    match plan_phase {
        Ok(exit) => exit,
        Err(err) => {
            if let Some(closure) = extract_closure_refusal(&err) {
                let msg = err.to_string();
                return report_closure_refusal(
                    closure.source_prefix,
                    closure.findings,
                    closure.phase,
                    &msg,
                    &target,
                    &active_rules,
                    opts.diagnostics_json,
                    stdout,
                );
            }
            fail(stderr, &err.to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use template_press::{
        Identity, OriginDecision, RuleCheckMode, Rules, SafetyError, git_hardening_args,
        scrubbed_git_env,
    };

    use super::{
        RebrandOptions, display_name_problem, extract_closure_refusal, print_closure_refusal_prose,
        render_origin_notices, report_control_restore_problems, run_rebrand,
    };
    use crate::Exit;

    fn base_id(prefix: &str) -> Identity {
        Identity {
            package_name: format!("{prefix}_pkg"),
            repo_name: format!("{prefix}-pkg"),
            app_name: format!("{prefix}cli"),
            author: format!("{prefix} Author"),
            email: format!("{prefix}@example.com"),
            owner: format!("{prefix}labs"),
            display_name: None,
            npm_name: None,
            cli_name: None,
            cargo_names: BTreeMap::new(),
        }
    }

    #[test]
    fn final_verification_refreshes_inventory_and_refuses_setup_failure() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = super::resolve_path(Path::new("."), tmp.path());
        assert!(
            std::process::Command::new("git")
                .env_clear()
                .envs(scrubbed_git_env(None, None))
                .args(git_hardening_args())
                .args(["init", "-q"])
                .current_dir(&repo)
                .status()
                .expect("git init")
                .success()
        );
        std::fs::write(repo.join("first.txt"), "visible").expect("write");
        let _ = super::capture_surface_snapshot(&repo).expect("leak scan");
        std::fs::write(repo.join("late.txt"), "new").expect("late file");
        let mut err = Vec::new();
        let saw_late_file = std::cell::Cell::new(false);
        let failed = super::pressed_tree_fails_verify(
            &repo,
            &base_id("acme"),
            &|sandbox| {
                saw_late_file.set(sandbox.join("late.txt").is_file());
                Err(SafetyError::Violation {
                    detail: "receipt setup failed".to_owned(),
                }
                .into())
            },
            &mut err,
        );
        assert!(saw_late_file.get(), "sandbox missed the new file");
        assert!(failed, "setup error must block the receipt");
        let msg = String::from_utf8(err).expect("utf8");
        assert!(msg.contains("receipt setup failed") && msg.contains("no receipt written"));
    }

    #[test]
    fn display_name_problem_catches_half_specified_and_diverging_identities() {
        let mut s = base_id("demo");
        let mut d = base_id("acme");
        s.display_name = Some("Demo".to_owned());
        assert!(display_name_problem(&s, &d).is_some_and(|m| m.contains("declares display_name")));
        d.display_name = Some("Acme".to_owned());
        assert!(display_name_problem(&s, &d).is_none());

        // npm_name & cli_name missing in either direction.
        s.npm_name = Some("demo-pkg".to_owned());
        assert!(display_name_problem(&s, &d).is_some_and(|m| m.contains("declares npm_name")));
        s.npm_name = None;
        d.cli_name = Some("acme-cli".to_owned());
        assert!(
            display_name_problem(&s, &d)
                .is_some_and(|m| m.contains("answers file declares cli_name"))
        );

        // npm_name equals repo_name in source, but diverges in dest.
        s.npm_name = Some("demo-pkg".to_owned());
        d.npm_name = Some("other-npm".to_owned());
        d.cli_name = None;
        assert!(display_name_problem(&s, &d).is_some_and(|m| m.contains("keep them equal")));

        // cargo_names matching source package_name/repo_name must agree in dest.
        s.npm_name = None;
        d.npm_name = None;
        s.cargo_names
            .insert("root".to_owned(), "demo-pkg".to_owned());
        d.cargo_names
            .insert("root".to_owned(), "unrelated-crate".to_owned());
        assert!(
            display_name_problem(&s, &d).is_some_and(|m| m.contains("source cargo_names role"))
        );

        // Notice rendering + empty-dir prose cap + control restore problem rendering.
        let origin = OriginDecision {
            named_destination: vec!["owner".to_owned(), "repo_name".to_owned()],
            mismatch_accepted: Vec::new(),
        };
        let notices = render_origin_notices(&origin, &s, &d);
        assert_eq!(notices.len(), 2);

        let mut out = Vec::new();
        let mut rules = Rules::default();
        rules.clean.push(template_press::CleanRule {
            paths: vec!["tmp".to_owned()],
        });
        let findings: Vec<(String, String)> = (0..22)
            .map(|i| ("empty-dir".to_owned(), format!("src/demo_pkg/e{i}")))
            .collect();
        print_closure_refusal_prose(
            "src/demo_pkg",
            &findings,
            "closure refused",
            Path::new("/tmp/r"),
            &rules,
            &mut out,
        );
        let prose = String::from_utf8(out).expect("utf8");
        assert!(prose.contains("rmdir"));
        assert!(prose.contains("2 more"));
        assert!(prose.contains("declared clean rules exist"));

        let mut err = Vec::new();
        report_control_restore_problems(&["p1".to_owned()], &mut err);
        assert!(
            String::from_utf8(err)
                .expect("utf8")
                .contains("restoration incomplete")
        );

        // Cover extract_closure_refusal directly for SafetyError and non-closure errors.
        let direct_safety: anyhow::Error = SafetyError::RenameClosureUnauthorized {
            source_prefix: "src/demo".to_owned(),
            findings: vec![("untracked".to_owned(), "src/demo/x".to_owned())],
            phase: "apply".to_owned(),
        }
        .into();
        let extracted = extract_closure_refusal(&direct_safety).expect("direct safety");
        assert_eq!(extracted.source_prefix, "src/demo");
        assert!(extract_closure_refusal(&anyhow::anyhow!("plain error")).is_none());

        // Exercise execute_apply error rollback path via a failing [[regenerate]] command.
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = super::resolve_path(Path::new("."), tmp.path()).join("repo");
        std::fs::create_dir_all(repo.join("press")).expect("press dir");
        std::fs::write(
            repo.join("press/press-source.toml"),
            concat!(
                "[identity]\n",
                "owner = \"demolabs\"\n",
                "repo_name = \"demo-pkg\"\n",
                "package_name = \"demo_pkg\"\n",
                "app_name = \"dp\"\n",
                "author = \"Demo Labs\"\n",
                "email = \"demo@example.com\"\n",
            ),
        )
        .expect("source");
        let fail_cmd = if cfg!(windows) {
            "[\"cmd\", \"/C\", \"exit /b 7\"]"
        } else {
            "[\"sh\", \"-c\", \"exit 7\"]"
        };
        std::fs::write(
            repo.join("press/press-rules.toml"),
            format!(
                "[rules]\nextra_exclude_files = [\"gen.txt\"]\n\n[[regenerate]]\nfile = \"gen.txt\"\ncommand = {fail_cmd}\n"
            ),
        )
        .expect("rules");
        std::fs::write(repo.join("gen.txt"), "demo-pkg\n").expect("gen");
        std::fs::write(repo.join("hello.txt"), "demo-pkg dp\n").expect("hello");
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.email", "t@example.com"],
            vec!["config", "user.name", "Test"],
            vec!["add", "."],
            vec!["commit", "-q", "-m", "init"],
        ] {
            let st = std::process::Command::new("git")
                .env_clear()
                .envs(scrubbed_git_env(None, None))
                .args(git_hardening_args())
                .args(&args)
                .current_dir(&repo)
                .status()
                .expect("git");
            assert!(st.success(), "git {args:?}");
        }
        let parent_dir = repo.parent().expect("parent");
        let answers_path = parent_dir.join("answers.toml");
        std::fs::write(
            &answers_path,
            concat!(
                "[answers]\n",
                "owner = \"acmelabs\"\n",
                "repo_name = \"acme-tool\"\n",
                "package_name = \"acme_tool\"\n",
                "app_name = \"at\"\n",
                "author = \"Acme Labs\"\n",
                "email = \"acme@example.com\"\n",
            ),
        )
        .expect("answers");
        let mut run_out = Vec::new();
        let mut run_err = Vec::new();
        let exit = run_rebrand(
            parent_dir,
            &RebrandOptions {
                target: Path::new("repo"),
                answers_config: Some(Path::new("answers.toml")),
                source_config: None,
                accept_discovery: false,
                accept_origin_mismatch: false,
                dry_run: false,
                force: false,
                allow_dirty: false,
                diagnostics_json: false,
                keep_press: false,
                remove_press: false,
                verbose: false,
                quiet: false,
                rule_mode: RuleCheckMode::Press,
            },
            &mut run_out,
            &mut run_err,
        );
        let err_text = String::from_utf8(run_err).expect("utf8 err");
        assert_eq!(exit, Exit::Runtime, "stderr: {err_text}");
        assert!(
            err_text.contains("regeneration of gen.txt failed"),
            "got: {err_text}"
        );

        // Exercise execute_apply Err(...) rollback path (restoring control files + incomplete hint)
        // by having [[regenerate]] drop an undeclared manifest that triggers check_target_languages.
        let tmp2 = tempfile::tempdir().expect("tempdir 2");
        let repo2 = super::resolve_path(Path::new("."), tmp2.path()).join("repo2");
        std::fs::create_dir_all(repo2.join("press")).expect("press dir");
        std::fs::write(
            repo2.join("press/press-source.toml"),
            concat!(
                "[identity]\n",
                "owner = \"demolabs\"\n",
                "repo_name = \"demo-pkg\"\n",
                "package_name = \"demo_pkg\"\n",
                "app_name = \"dp\"\n",
                "author = \"Demo Labs\"\n",
                "email = \"demo@example.com\"\n",
            ),
        )
        .expect("source");
        let drop_pkg_cmd = if cfg!(windows) {
            "[\"cmd\", \"/C\", \"echo not-json > package.json\"]"
        } else {
            "[\"sh\", \"-c\", \"echo not-json > package.json\"]"
        };
        std::fs::write(
            repo2.join("press/press-rules.toml"),
            format!(
                "[rules]\nlanguages = [\"python\"]\nextra_exclude_files = [\"gen.txt\"]\n\n[[regenerate]]\nfile = \"gen.txt\"\ncommand = {drop_pkg_cmd}\n"
            ),
        )
        .expect("rules");
        std::fs::write(
            repo2.join("pyproject.toml"),
            "[project]\nname = \"demo-pkg\"\n",
        )
        .expect("pyproject");
        std::fs::create_dir_all(repo2.join("src/demo_pkg")).expect("pkg dir");
        std::fs::write(repo2.join("src/demo_pkg/__init__.py"), "# demo_pkg dp\n").expect("init py");
        std::fs::write(repo2.join("gen.txt"), "acme-tool\n").expect("gen");
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.email", "t@example.com"],
            vec!["config", "user.name", "Test"],
            vec!["add", "."],
            vec!["commit", "-q", "-m", "init"],
        ] {
            let st = std::process::Command::new("git")
                .env_clear()
                .envs(scrubbed_git_env(None, None))
                .args(git_hardening_args())
                .args(&args)
                .current_dir(&repo2)
                .status()
                .expect("git");
            assert!(st.success(), "git {args:?}");
        }
        let parent2 = repo2.parent().expect("parent2");
        let answers2 = parent2.join("answers.toml");
        std::fs::write(
            &answers2,
            concat!(
                "[answers]\n",
                "owner = \"acmelabs\"\n",
                "repo_name = \"acme-tool\"\n",
                "package_name = \"acme_tool\"\n",
                "app_name = \"at\"\n",
                "author = \"Acme Labs\"\n",
                "email = \"acme@example.com\"\n",
            ),
        )
        .expect("answers2");
        let mut out2 = Vec::new();
        let mut err2 = Vec::new();
        let exit2 = run_rebrand(
            parent2,
            &RebrandOptions {
                target: Path::new("repo2"),
                answers_config: Some(Path::new("answers.toml")),
                source_config: None,
                accept_discovery: false,
                accept_origin_mismatch: false,
                dry_run: false,
                force: false,
                allow_dirty: false,
                diagnostics_json: false,
                keep_press: false,
                remove_press: false,
                verbose: false,
                quiet: false,
                rule_mode: RuleCheckMode::Press,
            },
            &mut out2,
            &mut err2,
        );
        let out2_text = String::from_utf8(out2).expect("utf8 out2");
        let err2_text = String::from_utf8(err2).expect("utf8 err2");
        assert_eq!(
            exit2,
            Exit::Runtime,
            "stdout2: {out2_text}\nstderr2: {err2_text}"
        );
        assert!(
            err2_text.contains("PARTIALLY rewritten"),
            "expected partial rewrite hint, got: {err2_text}"
        );
    }

    #[test]
    fn write_skipped_review_lists_entries_only_when_nonempty() {
        let mut empty = Vec::new();
        super::write_skipped_review(&mut empty, &[]);
        assert!(empty.is_empty());

        let mut buf = Vec::new();
        super::write_skipped_review(&mut buf, &["notes/skipped.bin: binary content".to_owned()]);
        assert_eq!(
            String::from_utf8(buf).expect("utf8"),
            "skipped (review):\n  notes/skipped.bin: binary content\n"
        );
    }
}
