//! The checks that every declared rule must pass before a press writes anything.

use std::collections::BTreeSet;
use std::path::Path;

use super::inventory::{SurfaceSnapshot, core_excludes_from_snapshot, ignored_directories};
use super::listed_commands::{CommandWarning, removed_command_problems, removed_command_warnings};
use super::regen::{
    EditPlan, RegenerationPlan, ScanContext, check_edit_targets, check_regenerate_outputs,
    command_env, plan_edits, plan_regenerate_commands, preflight_excluded_files_with_snapshot,
    resolve_executable, stale_argv_elements,
};
use super::removal_types::RemovalPlan;
use super::remove::check_remove_targets;
use super::reset::{ResetPreview, check_reset_targets};
use super::rules::Rules;
use super::safety::SafetyError;
use super::substitutions::{RenamePlan, SubstitutionError, validate_reset_visibility};

/// Who runs [`check_rules`], which decides what counts as a problem.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleCheckMode {
    /// A real press: files that rules write must be committed, and every program must be installed.
    Press,
    /// `press verify`: uncommitted changes are allowed, and missing programs are only listed.
    Verify,
}

/// Result of [`check_rules`].
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct RuleChecks {
    /// Commands of the `[[edit]]` rules.
    pub edits: Vec<EditPlan>,
    /// Commands of the `[[regenerate]]` rules.
    pub regenerations: Vec<RegenerationPlan>,
    /// Planned `[[reset]]` changes.
    pub resets: Vec<ResetPreview>,
    /// Reasons why a press would refuse these rules.
    pub problems: Vec<String>,
    /// Programs that are not installed here. Always empty for [`RuleCheckMode::Press`].
    pub missing_programs: BTreeSet<String>,
    /// Commands that may need a file that `[[remove]]` deletes.
    pub command_warnings: Vec<CommandWarning>,
}

/// Check the declared rules against `target` without changing it.
///
/// `ctx` holds the planned renames, and `effective_rules` the rules after
/// [`removal_rules_view`](super::remove::removal_rules_view).
pub fn check_rules(
    target: &Path,
    ctx: &ScanContext<'_>,
    effective_rules: &Rules,
    removal_plan: &RemovalPlan,
    previously_removed: &BTreeSet<String>,
    snapshot: &SurfaceSnapshot,
    mode: RuleCheckMode,
) -> Result<RuleChecks, SubstitutionError> {
    let rules = ctx.rules;
    let committed = mode == RuleCheckMode::Press;
    let renamed: BTreeSet<String> = ctx.renames.keys().cloned().collect();
    let mut checks = RuleChecks::default();
    let (mut edits, mut regenerations) = (rules.edit.clone(), rules.regenerate.clone());
    if mode == RuleCheckMode::Verify {
        let missing = &mut checks.missing_programs;
        let mut error = None;
        let mut available = |command: &[String], env: &[String]| match missing_program(
            target, command, env, &renamed, snapshot,
        ) {
            Ok(Some(program)) => {
                missing.insert(program);
                false
            }
            Ok(None) => true,
            Err(err) => {
                error.get_or_insert(err);
                true
            }
        };
        edits.retain(|rule| available(&rule.command, &rule.env));
        regenerations.retain(|rule| available(&rule.command, &rule.env));
        if let Some(err) = error {
            return Err(err.into());
        }
    }

    let problems = &mut checks.problems;
    problems.extend(preflight_excluded_files_with_snapshot(
        target,
        effective_rules,
        Some(snapshot),
    )?);
    problems.extend(check_edit_targets(
        target,
        rules,
        Some(snapshot),
        committed,
    )?);
    let (plans, found) = plan_edits(target, &edits, &renamed, None);
    checks.edits = plans;
    problems.extend(found);
    problems.extend(check_regenerate_outputs(
        target,
        rules,
        Some(snapshot),
        committed,
    )?);
    for rule in &rules.regenerate {
        rule.check_destination(target, ctx.renames, ctx.dest)?;
    }
    let (plans, found) = plan_regenerate_commands(target, &regenerations, &renamed, None);
    checks.regenerations = plans;
    problems.extend(found);
    let (previews, found) = check_reset_targets(target, ctx, Some(snapshot), committed)?;
    checks.resets = previews;
    problems.extend(found);
    problems.extend(check_remove_targets(
        target,
        rules,
        previously_removed,
        Some(snapshot),
        committed,
    )?);
    // `preflight_self_removal` checks the commands that use a file of `[self_remove] files`.
    let mut ordinary = removal_plan.clone();
    if rules.self_remove.enabled {
        ordinary
            .files
            .retain(|member| !rules.self_remove.files.contains(&member.file));
    }
    problems.extend(removed_command_problems(
        target,
        rules,
        &ordinary,
        ctx.renames,
    )?);
    checks.command_warnings = removed_command_warnings(target, rules, &ordinary, ctx.renames)?;
    if let Some(table) = ctx.table {
        let stubs: Vec<(String, String)> = checks
            .resets
            .iter()
            .map(|p| (p.rule.file.clone(), p.stub_text.clone()))
            .collect();
        // `press verify` builds the table from a private copy, whose paths are not in `target`.
        let plan = RenamePlan {
            visibility_inputs: snapshot.visibility_inputs.clone(),
            ..table.rename_plan.clone()
        };
        if let Err(err) = validate_reset_visibility(target, &plan, &stubs) {
            problems.push(err.to_string());
        }
    }
    Ok(checks)
}

/// The program of `command`, when it is absent because this machine has not installed it.
///
/// A path inside the target counts only if Git ignores it, such as `.venv/bin/tool`. Any other
/// missing path is a mistake in the rule.
fn missing_program(
    target: &Path,
    command: &[String],
    declared_env: &[String],
    renamed: &BTreeSet<String>,
    snapshot: &SurfaceSnapshot,
) -> Result<Option<String>, SafetyError> {
    let Some(program) = command.first() else {
        return Ok(None);
    };
    if !stale_argv_elements(command, renamed).is_empty()
        || resolve_executable(target, program, &command_env(declared_env, None)).is_some()
    {
        return Ok(None);
    }
    let path = Path::new(program);
    let in_target = program.replace('\\', "/").contains('/') && !path.is_absolute();
    let installed_separately = !in_target
        || !ignored_directories(
            target,
            &[path.to_path_buf()],
            core_excludes_from_snapshot(snapshot),
        )?
        .is_empty();
    Ok(installed_separately.then(|| program.clone()))
}
