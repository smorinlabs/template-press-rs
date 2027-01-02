//! Try a press in a private copy before the project is written.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context as _, Result};
use template_press::{
    ApplyOptions, FsyncPolicy, Identity, OriginDecision, OwnedSandbox, RULES_REL, ReceiptData,
    RemovalPlan, ResetRule, RuleCheckMode, Rules, SelfRemoveRecord, SurfaceSnapshot,
    apply_block_cuts, apply_resets, apply_with_options, build_plan_with_snapshot,
    capture_surface_snapshot, exempt_regenerated_paths, load_verify_config,
    make_sandbox_with_options, removal_receipt_metadata, remove_empty_crate_folders,
    render_leak_report, toml_string, translate_removal_plan, write_receipt,
};

use crate::exit::Exit;
use crate::old_names::{
    OldNameSearch, files_that_commands_change, find_moved_submodules, find_unreplaced,
    is_unfinished,
};
use crate::rebrand_cmd::{RebrandOptions, prepare_pressed_copy, run_rebrand};
use crate::verify_cmd::{
    ABSENT, DISPLAY_NAME_ABSENT, PREFLIGHT_FAILED, restage_sandbox, run_verify,
};

/// A planned press.
pub(crate) struct Rehearsal<'a> {
    pub(crate) target: &'a Path,
    pub(crate) snapshot: &'a SurfaceSnapshot,
    pub(crate) source: &'a Identity,
    pub(crate) dest: &'a Identity,
    pub(crate) rules: &'a Rules,
    pub(crate) effective_rules: &'a Rules,
    pub(crate) removal_plan: &'a RemovalPlan,
    pub(crate) previously_removed: &'a BTreeMap<String, String>,
    pub(crate) resets: &'a [(ResetRule, String)],
    pub(crate) origin: &'a OriginDecision,
    /// What the receipt will say about self-removal.
    pub(crate) self_remove: Option<&'a SelfRemoveRecord>,
}

/// Why the last checks would refuse the pressed project.
pub(crate) struct Problem {
    pub(crate) message: String,
    /// The commands in the rules did not run, and one of them may fix this.
    pub(crate) may_be_fixed: bool,
}

impl Rehearsal<'_> {
    /// Press a private copy, and return why the last checks would refuse the result.
    ///
    /// The commands of the rules do not run, so a name in a file that they change is not a reason.
    pub(crate) fn problem(&self) -> Result<Option<Problem>> {
        // A template can remove most of its files, so first try without them. The missing files can
        // also cause a problem of their own, so only a full copy can show a real one.
        let removed: BTreeSet<&str> = self
            .removal_plan
            .members()
            .into_iter()
            .map(|m| &*m.file)
            .collect();
        if !removed.is_empty() {
            let mut kept = self.snapshot.clone();
            kept.entries
                .retain(|entry| !removed.contains(&*entry.rel_posix()));
            if let Ok(None) = self.problem_in_copy(&kept) {
                return Ok(None);
            }
        }
        self.problem_in_copy(self.snapshot)
    }

    fn problem_in_copy(&self, files: &SurfaceSnapshot) -> Result<Option<Problem>> {
        let owned = OwnedSandbox::new(Some(self.target))?;
        let fsync = FsyncPolicy::SkipSync;
        let copy = make_sandbox_with_options(self.target, owned.path(), fsync, Some(files))?.path;
        let plan = build_plan_with_snapshot(
            &copy,
            self.source,
            self.dest,
            self.effective_rules,
            Some(&capture_surface_snapshot(&copy)?),
        )?;
        let _ = apply_resets(&copy, self.resets)?;
        let report = apply_with_options(
            &copy,
            self.source,
            self.dest,
            self.rules,
            ApplyOptions {
                // Nothing else writes to the private copy.
                allow_unsafe_rename: true,
                rename_preflight: None,
                table: plan.table.as_ref(),
                fsync,
            },
        )?;
        let renamed: BTreeMap<String, String> = report.renamed.iter().cloned().collect();
        let removals = translate_removal_plan(self.removal_plan, &renamed)?;
        let removed: Vec<&str> = removals
            .members()
            .iter()
            .map(|m| &*m.current_file)
            .collect();
        for file in &removed {
            let path = copy.join(file);
            if std::fs::symlink_metadata(&path).is_ok() {
                std::fs::remove_file(path)?;
            }
        }
        remove_empty_crate_folders(&copy, removed)?;
        if self.rules.self_remove.enabled {
            let _ = apply_block_cuts(&copy, self.rules, &renamed, fsync)?;
        }
        restage_sandbox(&copy)?;
        let unfinished = files_that_commands_change(self.rules, &renamed)?;

        let mut found = OldNameSearch::prepare(self.target)?.run(
            &copy,
            self.source,
            self.dest,
            self.rules,
            &report.renamed,
        )?;
        found
            .leftovers
            .retain(|finding| !is_unfinished(&finding.path, &unfinished));
        found
            .leftovers
            .extend(find_moved_submodules(self.target, &copy, self.snapshot)?);
        let mut message = Vec::new();
        if !found.leftovers.is_empty() {
            found.write(self.source, &mut message);
            return Ok(Some(Problem {
                message: String::from_utf8_lossy(&message).into_owned(),
                may_be_fixed: false,
            }));
        }

        let table = plan
            .table
            .as_ref()
            .context("the trial press has no substitution table")?;
        let mut leaks = find_unreplaced(
            &copy,
            self.source,
            self.rules,
            table,
            &report.renamed,
            &found,
            None,
        )?;
        leaks.retain(|leak| !is_unfinished(&leak.path, &unfinished));
        if !leaks.is_empty() {
            return Ok(Some(Problem {
                message: render_leak_report(&leaks, 20),
                may_be_fixed: false,
            }));
        }

        let removals = translate_removal_plan(self.removal_plan, &renamed)?;
        let removed = removals
            .members()
            .into_iter()
            .map(|m| m.current_file.clone())
            .collect();
        let (removals, remove_dirs) =
            removal_receipt_metadata(&removals, self.previously_removed, Some(&removed))?;
        prepare_pressed_copy(&copy, self.dest, &|root| {
            let data = ReceiptData {
                regenerations: &[],
                regenerate_dirs: &[],
                resets: &[],
                removals: &removals,
                exempt: &[],
                edits: &[],
                platform: None,
                origin: Some(self.origin),
                clean: &[],
                remove_dirs: &remove_dirs,
                keep_names: &self.rules.keep_names,
                self_remove: self.self_remove,
            };
            write_receipt(root, self.source, self.dest, &report, &data)
        })?;
        let mut json = Vec::new();
        if run_verify(&copy, &copy, true, false, &mut json, &mut message) == Exit::Success
            || only_unfinished(&json, &unfinished)
        {
            return Ok(None);
        }
        // The JSON run leaves out the list of findings.
        message.clear();
        let _ = run_verify(&copy, &copy, false, false, &mut Vec::new(), &mut message);
        let message = String::from_utf8_lossy(&message).into_owned();
        Ok(Some(Problem {
            may_be_fixed: a_command_may_fix(
                &json,
                &message,
                &unfinished,
                self.a_command_may_write_a_name()?,
            ),
            message,
        }))
    }

    /// Whether a command may write a new name where both the search for names and the last check accept it.
    ///
    /// The last check refuses a name in the output of `[[regenerate]]`, except with a `[[verify.ignore]]` entry.
    fn a_command_may_write_a_name(&self) -> Result<bool> {
        if !self.rules.edit.is_empty() {
            return Ok(true);
        }
        let not_searched: BTreeSet<String> =
            exempt_regenerated_paths(self.rules, &BTreeMap::new())?
                .into_iter()
                .map(|(path, _)| path)
                .collect();
        let accepted = load_verify_config(self.target)?.ignores;
        Ok(self.rules.regenerate.iter().any(|rule| {
            let folder = format!("{}/", rule.file);
            let output = if rule.raw_dir.is_some() {
                &folder
            } else {
                &rule.file
            };
            !not_searched.contains(output)
                && accepted.iter().any(|entry| {
                    entry.file == rule.file
                        || (rule.raw_dir.is_some() && entry.file.starts_with(&folder))
                })
        }))
    }
}

/// Whether the check failed on something that a command can still write: a new name that is nowhere
/// yet, or a manifest. Nothing else can be fixed, because commands may change only declared files.
///
/// `names` is whether a command may write a missing name.
fn a_command_may_fix(
    json: &[u8],
    message: &str,
    unfinished: &BTreeSet<String>,
    names: bool,
) -> bool {
    // Python and Node names are read only from the root. A Cargo workspace has more manifests.
    let manifests: Vec<&String> = unfinished
        .iter()
        .filter(|path| {
            matches!(path.as_str(), "pyproject.toml" | "package.json")
                || path.rsplit('/').next() == Some("Cargo.toml")
        })
        .collect();
    let identity_problem = serde_json::from_slice::<serde_json::Value>(json)
        .is_ok_and(|data| !data["identity_problems"].is_null());
    if identity_problem {
        let missing_name = message.contains(ABSENT) || message.contains(DISPLAY_NAME_ABSENT);
        return !manifests.is_empty() || (missing_name && names);
    }
    message.contains(PREFLIGHT_FAILED)
        && !message.contains(&format!("{PREFLIGHT_FAILED}{RULES_REL}"))
        && manifests.iter().any(|path| message.contains(*path))
}

/// Whether `press verify --json` failed because the template does not allow equal names.
fn names_collide(json: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(json)
        .is_ok_and(|data| !data["equal_fields_collision"].is_null())
}

/// Whether the findings of a failed `press verify --json` are all in `unfinished` files.
fn only_unfinished(json: &[u8], unfinished: &BTreeSet<String>) -> bool {
    let Ok(data) = serde_json::from_slice::<serde_json::Value>(json) else {
        return false;
    };
    let list = |key: &str| data[key].as_array().cloned().unwrap_or_default();
    let findings = [list("surviving"), list("undeclared_names")].concat();
    !findings.is_empty()
        && !names_collide(json)
        && findings.iter().all(|f| {
            f["path"]
                .as_str()
                .is_some_and(|p| is_unfinished(p, unfinished))
        })
}

/// Run `press rebrand --dry-run` with made-up names, and return the error if it refuses them.
pub(crate) fn dry_run_problem(target: &Path, names: &Identity) -> Result<Option<String>> {
    let dir = OwnedSandbox::new(Some(target))?;
    let answers = dir.path().join("answers.toml");
    let lines: Vec<String> = names
        .as_prompted_fields()
        .into_iter()
        .map(|(key, value)| format!("{key} = {}\n", toml_string(&value)))
        .collect();
    std::fs::write(&answers, format!("[answers]\n{}", lines.concat()))?;
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let exit = run_rebrand(
        target,
        &RebrandOptions {
            target,
            answers_config: Some(&answers),
            source_config: None,
            accept_discovery: false,
            accept_origin_mismatch: true,
            dry_run: true,
            force: false,
            allow_dirty: true,
            diagnostics_json: false,
            keep_press: false,
            remove_press: false,
            verbose: false,
            quiet: true,
            rule_mode: RuleCheckMode::Verify,
        },
        &mut stdout,
        &mut stderr,
    );
    if exit == Exit::Success {
        return Ok(None);
    }
    let text = String::from_utf8_lossy(&stderr);
    // Files that block a folder rename are listed on stdout, without an error line.
    let error = text.find("error: ").map_or_else(
        || String::from_utf8_lossy(&stdout).into_owned(),
        |start| text[start..].to_owned(),
    );
    Ok(Some(error.trim_end().to_owned()))
}
