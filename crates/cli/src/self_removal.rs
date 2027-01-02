//! The steps of `press rebrand` that remove `press` from the new project, and the checks of them in
//! `press verify`.
//!
//! After [`choose`], `rules.self_remove.enabled` says whether this run removes `press`. Every other
//! step does nothing if it is `false`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::Path;

use anyhow::{Context as _, Result};
use serde::Serialize;
use template_press::{
    CommandWarning, FsyncPolicy, HardlinkPolicy, Identity, LeftoverCall, LeftoverKind,
    OwnedSandbox, RECEIPT_REL, RULES_REL, RemovalPlan, RemoveMode, ResetPreview, ResetRule, Rules,
    SOURCE_CONFIG_REL, SafeRelPath, SelfRemoveRecord, SubstitutionTable, SurfaceSnapshot,
    apply_block_cuts, apply_removal_plan, apply_resets, check_remove_targets, delete_press_files,
    find_planned_leftovers, find_written_leftovers, listed_command_warnings,
    make_sandbox_with_options, plan_removals_with_snapshot, preflight_self_removal,
    remove_empty_crate_folders, removed_crate_problems, render_leftover_counts, render_leftovers,
    safe_write_with_sync, translate_path, validate_removal_conflicts,
};

use crate::exit::Exit;
use crate::rebrand_cmd::add_origin;
use crate::verify_cmd::{identity_problems, restage_sandbox, verify_after_removal};

/// Decide whether this run removes `press`, and if so, add the listed files to the removal rules.
pub(crate) fn choose(mut rules: Rules, keep_press: bool, remove_press: bool) -> Rules {
    let own = &mut rules.self_remove;
    own.enabled = remove_press || (own.enabled && !keep_press);
    if own.enabled {
        rules.with_self_removal()
    } else {
        rules
    }
}

/// Leave out each `blocks` file that an earlier press cut and that is no longer at its listed path.
/// The rules keep the template's paths, so this happens when that press renamed the file.
pub(crate) fn skip_earlier_cuts(target: &Path, rules: &mut Rules, earlier: &SelfRemoveRecord) {
    rules.self_remove.blocks.retain(|file| {
        !earlier.blocks.contains(file) || std::fs::symlink_metadata(target.join(file)).is_ok()
    });
}

/// What the receipt says about this run and earlier ones, or `None` if `press` removed nothing.
pub(crate) fn record(rules: &Rules, earlier: &SelfRemoveRecord) -> Option<SelfRemoveRecord> {
    let own = &rules.self_remove;
    let mut record = SelfRemoveRecord::default();
    if own.enabled {
        record.removed = own.rules_file;
        if own.rules_file {
            record.press_files.push(RULES_REL.to_owned());
        }
        record.press_files.extend(own.stubs.iter().cloned());
        record.blocks.clone_from(&own.blocks);
    }
    record.removed |= earlier.removed;
    for (list, old) in [
        (&mut record.press_files, &earlier.press_files),
        (&mut record.blocks, &earlier.blocks),
    ] {
        for file in old {
            if !list.contains(file) {
                list.push(file.clone());
            }
        }
    }
    (record != SelfRemoveRecord::default()).then_some(record)
}

/// Find calls to `press` that would stay in the new project. Warn about the harmless ones, and
/// return the others.
pub(crate) fn planned_leftovers(
    target: &Path,
    rules: &Rules,
    plan: &RemovalPlan,
    resets: &[ResetPreview],
    snapshot: &SurfaceSnapshot,
    verbose: bool,
    stderr: &mut dyn Write,
) -> Result<Vec<LeftoverCall>> {
    if !rules.self_remove.enabled {
        return Ok(Vec::new());
    }
    let calls = all_leftovers(target, rules, plan, resets, snapshot)?;
    warn_about_leftovers(&calls, rules.self_remove.rules_file, verbose, stderr);
    Ok(of_kind(&calls, LeftoverKind::Blocking))
}

fn all_leftovers(
    target: &Path,
    rules: &Rules,
    plan: &RemovalPlan,
    resets: &[ResetPreview],
    snapshot: &SurfaceSnapshot,
) -> Result<Vec<LeftoverCall>> {
    let resets: Vec<(String, String)> = resets
        .iter()
        .map(|p| (p.rule.file.clone(), p.stub_text.clone()))
        .collect();
    Ok(find_planned_leftovers(
        target, rules, plan, &resets, snapshot,
    )?)
}

/// Warn about the calls that do not stop a press.
fn warn_about_leftovers(
    calls: &[LeftoverCall],
    rules_file: bool,
    verbose: bool,
    stderr: &mut dyn Write,
) {
    let mentions = format!(
        "the new project would still mention press{}:",
        because_removed(rules_file)
    );
    for (kind, heading) in [
        (LeftoverKind::Warning, &*mentions),
        (
            LeftoverKind::MayRemain,
            "these calls to press may remain after [[edit]]:",
        ),
    ] {
        let found = of_kind(calls, kind);
        if !found.is_empty() {
            let lines = if verbose {
                render_leftovers(&found)
            } else {
                render_leftover_counts(&found)
            };
            let _ = writeln!(stderr, "warning: {heading}\n{lines}");
        }
    }
}

/// Warn about the commands that may need a file which `press` removes with itself.
pub(crate) fn warn_about_commands(warnings: &[CommandWarning], stderr: &mut dyn Write) {
    for warning in warnings {
        let _ = writeln!(stderr, "warning: {warning}");
    }
}

fn of_kind(calls: &[LeftoverCall], kind: LeftoverKind) -> Vec<LeftoverCall> {
    calls.iter().filter(|c| c.kind == kind).cloned().collect()
}

/// Why the new project cannot call `press`. Without a rules file, `press` has nothing to remove.
fn because_removed(rules_file: bool) -> &'static str {
    if rules_file {
        ", which removes itself"
    } else {
        ""
    }
}

/// Refuse to press, because `calls` would break the new project.
pub(crate) fn refuse(calls: &[LeftoverCall], rules_file: bool, stderr: &mut dyn Write) -> Exit {
    let create = if rules_file {
        String::new()
    } else {
        format!("{RULES_REL} does not exist. Create it with a [self_remove] table.\n")
    };
    let _ = writeln!(
        stderr,
        "error: the new project would still call press{} \u{2014} nothing written:\n{}\n{create}\
         List these files or mark these lines under [self_remove] in {RULES_REL}. If the new \
         project needs press, set enabled = false there, or use --keep-press for this run.",
        because_removed(rules_file),
        render_leftovers(calls)
    );
    Exit::Usage
}

/// Describe the cuts and the last deletions. The listed files are in the removal plan.
pub(crate) fn render_plan(rules: &Rules) -> Option<String> {
    let own = &rules.self_remove;
    if !own.enabled {
        return None;
    }
    let cuts = own
        .blocks
        .iter()
        .map(|file| format!("  [cut    ] {file}  \u{2014}  template-only blocks"));
    let rules_file = own.rules_file.then_some(RULES_REL);
    let last = rules_file
        .into_iter()
        .chain(own.stubs.iter().map(String::as_str))
        .map(|file| format!("  [remove ] {file}  \u{2014}  after the receipt is written"));
    let lines: Vec<String> = cuts.chain(last).collect();
    (!lines.is_empty()).then(|| {
        format!(
            "Self-removal (press removes itself from the new project):\n{}",
            lines.join("\n")
        )
    })
}

/// Find what the commands of the rules brought back: a listed file, or a call to `press`.
///
/// A command may write a file of an ordinary `[[remove]]` rule again. `files` are source paths, and
/// `folders` are current paths.
pub(crate) fn problems_after_commands(
    target: &Path,
    rules: &Rules,
    renamed: &BTreeMap<String, String>,
    files: &[&String],
    folders: &[&String],
) -> Result<Vec<String>> {
    if !rules.self_remove.enabled {
        return Ok(Vec::new());
    }
    let mut listed = BTreeSet::new();
    for file in &rules.self_remove.files {
        listed.insert(file.clone());
        listed.insert(translate_path(file, renamed)?);
    }
    let mut problems: Vec<String> = listed
        .iter()
        .filter(|file| std::fs::symlink_metadata(target.join(file)).is_ok())
        .map(|file| format!("  {file}: was removed, but exists again"))
        .collect();
    let mut written = Vec::new();
    for file in files {
        written.push(translate_path(file, renamed)?);
    }
    for folder in folders {
        add_files_below(target, folder, &mut written)?;
    }
    let calls = of_kind(
        &find_written_leftovers(target, rules, renamed, &written)?,
        LeftoverKind::Blocking,
    );
    if !calls.is_empty() {
        problems.push(render_leftovers(&calls));
    }
    Ok(problems)
}

/// Add every regular file below `folder` to `files`, without following links.
fn add_files_below(target: &Path, folder: &str, files: &mut Vec<String>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(target.join(folder))? {
        let entry = entry?;
        let path = format!("{folder}/{}", entry.file_name().to_string_lossy());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            add_files_below(target, &path, files)?;
        } else if kind.is_file() {
            files.push(path);
        }
    }
    Ok(())
}

/// Name the files in `changed`, which `press` keeps because their content is not what it read.
pub(crate) fn write_changed_files(changed: &[String], stderr: &mut dyn Write) {
    let _ = writeln!(
        stderr,
        "error: press would delete these files last, but they are not the files that it read. It \
         kept them:"
    );
    for file in changed {
        let _ = writeln!(stderr, "  {file}: changed while press was running");
    }
}

/// Delete the rules file and the stubs of a finished project, and say what is left of `press`.
///
/// `press_files` has the content that these files had before the commands ran. The project is
/// complete, so a failure here is never a reason to restore it.
#[expect(clippy::too_many_arguments, reason = "the state of one press")]
pub(crate) fn finish(
    target: &Path,
    rules: &Rules,
    renamed: &BTreeMap<String, String>,
    press_files: &BTreeMap<String, Vec<u8>>,
    snapshot: &SurfaceSnapshot,
    quiet: bool,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Exit {
    // Without a rules file, nothing is listed, and `press` still works in the project.
    if !rules.self_remove.enabled || !rules.self_remove.rules_file {
        return Exit::Success;
    }
    let failed = match delete_press_files(target, rules, renamed, press_files) {
        Ok(removal) => removal.failed,
        Err(err) => vec![(RULES_REL.to_owned(), err.to_string())],
    };
    if !failed.is_empty() {
        let _ = writeln!(
            stderr,
            "error: the rebrand is complete, but these press files could not be deleted:"
        );
        for (file, reason) in failed {
            let _ = writeln!(stderr, "  {file}: {reason}");
        }
        let _ = writeln!(stderr, "Delete them by hand.");
        return Exit::Runtime;
    }
    let _ = writeln!(stdout, "press removed itself from this project");

    let review: &mut dyn Write = if quiet { stderr } else { stdout };
    let mut others = Vec::new();
    // The files are only named for information, so an unreadable folder is not an error.
    let _ = add_files_below(target, "press", &mut others);
    others.retain(|file| file != SOURCE_CONFIG_REL && file != RECEIPT_REL);
    others.sort();
    if !others.is_empty() {
        let _ = writeln!(review, "other files still in press/:");
        for file in others {
            let _ = writeln!(review, "  {file}");
        }
    }
    let mentions: Vec<String> = snapshot
        .entries
        .iter()
        .filter(|entry| mentions_check(target, &entry.rel))
        .map(template_press::SurfaceEntry::rel_posix)
        .collect();
    if !mentions.is_empty() {
        let _ = writeln!(
            review,
            "Do not make press-verify a required check: this project has no such check, so GitHub \
             would wait for it forever. These files mention it:"
        );
        for file in mentions {
            let _ = writeln!(review, "  {file}");
        }
    }
    Exit::Success
}

/// Whether `file` is a Markdown file that mentions the `press-verify` check.
fn mentions_check(target: &Path, file: &Path) -> bool {
    let markdown = file.extension().is_some_and(|found| {
        ["md", "markdown", "mdx"]
            .iter()
            .any(|e| found.eq_ignore_ascii_case(e))
    });
    markdown
        && std::fs::read_to_string(target.join(file))
            .is_ok_and(|text| text.contains("press-verify"))
}

/// Delete the files and blocks of `[self_remove]` from a private copy that is not pressed yet.
pub(crate) fn remove_listed_text(copy: &Path, rules: &Rules, fsync: FsyncPolicy) -> Result<()> {
    let files = &rules.self_remove.files;
    for file in files {
        std::fs::remove_file(copy.join(file))?;
    }
    remove_empty_crate_folders(copy, files.iter().map(String::as_str))?;
    let _ = apply_block_cuts(copy, rules, &BTreeMap::new(), fsync)?;
    Ok(())
}

/// What `press verify` found out about removing `press` from a template.
#[derive(Default)]
pub(crate) struct RemovalCheck {
    /// Why `press rebrand` would refuse the rules.
    pub(crate) problems: Vec<String>,
    calls: Vec<LeftoverCall>,
    /// Whether the template has a rules file.
    rules_file: bool,
    pub(crate) commands: Vec<CommandWarning>,
    /// What in the Cargo manifests needs a deleted crate, unless a command changes that.
    pub(crate) crate_warnings: Vec<String>,
    resets: Vec<(ResetRule, String)>,
    /// What the check of the template without `press` printed, if it failed.
    pub(crate) after_removal: Option<String>,
}

/// Write a small manifest for each crate that the rules deleted from a private copy. A workspace can
/// then be read although it still names the crate.
pub(crate) fn stand_in_for_removed_crates<'a>(
    copy: &Path,
    removed: impl Iterator<Item = &'a String>,
) -> Result<()> {
    for (number, file) in removed.enumerate() {
        if file.ends_with("/Cargo.toml") && fs::symlink_metadata(copy.join(file)).is_err() {
            let text = format!("[package]\nname = \"removed-{number}\"\nversion = \"0.0.0\"\n");
            let _ = safe_write_with_sync(
                copy,
                &SafeRelPath::new(file)?,
                text.as_bytes(),
                HardlinkPolicy::RefuseHardlinks,
                FsyncPolicy::SkipSync,
            )?;
        }
    }
    Ok(())
}

/// One entry of `leftover_calls` in the JSON output of `press verify`.
#[derive(Serialize)]
pub(crate) struct LeftoverJson<'a> {
    path: &'a str,
    line: usize,
    text: &'a str,
    kind: &'static str,
}

impl RemovalCheck {
    /// Check the `[self_remove]` table as `press rebrand` does, and search for leftover calls.
    ///
    /// `rules` are the rules of the template as it is, without the listed files as removals.
    pub(crate) fn run(
        target: &Path,
        source: &Identity,
        rules: &Rules,
        renames: &BTreeMap<String, String>,
        table: Option<&SubstitutionTable>,
        resets: &[ResetPreview],
        snapshot: &SurfaceSnapshot,
    ) -> Result<Self> {
        let removing = rules.with_self_removal();
        // The caller already checked the ordinary `[[remove]]` rules.
        let listed = Rules {
            remove: removing.remove[rules.remove.len()..].to_vec(),
            ..rules.clone()
        };
        let mut problems =
            check_remove_targets(target, &listed, &BTreeSet::new(), Some(snapshot), false)?;
        let table = table.context("the trial press has no substitution table")?;
        problems.extend(preflight_self_removal(target, rules, table, false, false)?);
        let plan = plan_removals_with_snapshot(
            target,
            &removing,
            source,
            None,
            RemoveMode::Verify,
            None,
            Some(snapshot),
        )?;
        if let Err(err) = validate_removal_conflicts(&removing, &plan, renames) {
            problems.push(err.to_string());
        }
        let crates = removed_crate_problems(target, rules, &plan, true)?;
        problems.extend(crates.problems);
        Ok(Self {
            problems,
            rules_file: rules.self_remove.rules_file,
            calls: all_leftovers(target, &removing, &plan, resets, snapshot)?,
            commands: listed_command_warnings(target, rules, renames)?,
            resets: resets
                .iter()
                .map(|p| (p.rule.clone(), p.stub_text.clone()))
                .collect(),
            after_removal: None,
            crate_warnings: crates.warnings,
        })
    }

    /// Check a private copy of the template without the listed files and blocks.
    ///
    /// The full check needs the rules, the stubs, and the `[[remove]]` files, so these stay. Names
    /// are then checked again without the text that the other rules delete or replace. `plan` has
    /// only the `[[remove]]` rules.
    pub(crate) fn rehearse(
        &mut self,
        target: &Path,
        source: &Identity,
        rules: &Rules,
        plan: &RemovalPlan,
        snapshot: &SurfaceSnapshot,
        fsync: FsyncPolicy,
    ) -> Result<()> {
        let own = &rules.self_remove;
        if self.failed() || (own.files.is_empty() && own.blocks.is_empty()) {
            return Ok(());
        }
        let owned = OwnedSandbox::new(Some(target))?;
        let copy = make_sandbox_with_options(target, owned.path(), fsync, Some(snapshot))?.path;
        remove_listed_text(&copy, rules, fsync)?;
        if !self.crate_warnings.is_empty() {
            stand_in_for_removed_crates(&copy, own.files.iter())?;
        }
        restage_sandbox(&copy)?;
        add_origin(&copy, source)?;
        let mut text = Vec::new();
        if verify_after_removal(&copy, fsync, &mut text) != Exit::Success {
            let mut text = String::from_utf8_lossy(&text).trim_end().to_owned();
            if !rules.self_remove.blocks.is_empty() {
                text.push_str("\n(The line numbers do not count the blocks that press cuts.)");
            }
            self.after_removal = Some(text);
            return Ok(());
        }

        if plan.members().is_empty() && self.resets.is_empty() {
            return Ok(());
        }
        let mut problems = self.problems_after_rules(&copy, source, rules, plan)?;
        if !problems.is_empty() {
            // Leave out the problems that the new project also has if it keeps `press`.
            let owned = OwnedSandbox::new(Some(target))?;
            let kept = make_sandbox_with_options(target, owned.path(), fsync, Some(snapshot))?.path;
            add_origin(&kept, source)?;
            let before = self.problems_after_rules(&kept, source, rules, plan)?;
            problems.retain(|problem| !before.contains(problem));
        }
        if !problems.is_empty() {
            self.after_removal = Some(format!("error: {}", problems.join("\nerror: ")));
        }
        Ok(())
    }

    /// Apply the `[[remove]]` and `[[reset]]` rules to a private copy, and check its names.
    fn problems_after_rules(
        &self,
        copy: &Path,
        source: &Identity,
        rules: &Rules,
        plan: &RemovalPlan,
    ) -> Result<Vec<String>> {
        let _ = apply_resets(copy, &self.resets)?;
        let _ = apply_removal_plan(copy, plan, &BTreeMap::new())?;
        if !self.crate_warnings.is_empty() {
            let removed = plan.members().into_iter().map(|file| &file.current_file);
            stand_in_for_removed_crates(copy, removed)?;
        }
        restage_sandbox(copy)?;
        identity_problems(copy, source, rules)
    }

    /// Whether `press rebrand` would refuse the template because of what was found.
    pub(crate) fn failed(&self) -> bool {
        self.after_removal.is_some() || self.calls.iter().any(|c| c.kind == LeftoverKind::Blocking)
    }

    pub(crate) fn calls_json(&self) -> Vec<LeftoverJson<'_>> {
        self.calls
            .iter()
            .map(|call| LeftoverJson {
                path: &call.path,
                line: call.line,
                text: &call.text,
                kind: match call.kind {
                    LeftoverKind::Blocking => "blocking",
                    LeftoverKind::Warning => "warning",
                    LeftoverKind::MayRemain => "may_remain",
                },
            })
            .collect()
    }

    pub(crate) fn warn(&self, stderr: &mut dyn Write) {
        warn_about_leftovers(&self.calls, self.rules_file, false, stderr);
    }

    /// Print why the check failed, if it did.
    pub(crate) fn write_failure(&self, stderr: &mut dyn Write) {
        if let Some(text) = &self.after_removal {
            let _ = writeln!(stderr, "after removing press:\n{text}");
        }
        let blocking = of_kind(&self.calls, LeftoverKind::Blocking);
        if !blocking.is_empty() {
            let create = if self.rules_file {
                String::new()
            } else {
                format!("{RULES_REL} does not exist. Create it with a [self_remove] table.\n")
            };
            let _ = writeln!(
                stderr,
                "verify FAILED \u{2014} the new project would still call press{}:\n{}\n{create}\
                 press rebrand will refuse this template until [self_remove] is complete, or \
                 enabled = false is set.",
                because_removed(self.rules_file),
                render_leftovers(&blocking)
            );
        }
    }
}
