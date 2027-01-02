//! The steps of `press rebrand` that remove `press` from the new project.
//!
//! After [`choose`], `rules.self_remove.enabled` says whether this run removes `press`. Every other
//! step does nothing if it is `false`.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;

use anyhow::Result;
use template_press::{
    LeftoverCall, LeftoverKind, RECEIPT_REL, RULES_REL, RemovalPlan, ResetPreview, Rules,
    SOURCE_CONFIG_REL, SelfRemoveRecord, SurfaceSnapshot, delete_press_files,
    find_planned_leftovers, find_written_leftovers, render_leftover_counts, render_leftovers,
    translate_path,
};

use crate::exit::Exit;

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
    let resets: Vec<(String, String)> = resets
        .iter()
        .map(|p| (p.rule.file.clone(), p.stub_text.clone()))
        .collect();
    let calls = find_planned_leftovers(target, rules, plan, &resets, snapshot)?;
    for (kind, heading) in [
        (
            LeftoverKind::Warning,
            "the new project would still mention press, which removes itself:",
        ),
        (
            LeftoverKind::MayRemain,
            "these calls to press may remain after [[edit]]:",
        ),
    ] {
        let found = of_kind(&calls, kind);
        if !found.is_empty() {
            let lines = if verbose {
                render_leftovers(&found)
            } else {
                render_leftover_counts(&found)
            };
            let _ = writeln!(stderr, "warning: {heading}\n{lines}");
        }
    }
    Ok(of_kind(&calls, LeftoverKind::Blocking))
}

fn of_kind(calls: &[LeftoverCall], kind: LeftoverKind) -> Vec<LeftoverCall> {
    calls.iter().filter(|c| c.kind == kind).cloned().collect()
}

/// Refuse to press, because `calls` would break the new project.
pub(crate) fn refuse(calls: &[LeftoverCall], stderr: &mut dyn Write) -> Exit {
    let _ = writeln!(
        stderr,
        "error: the new project would still call press, which removes itself \u{2014} nothing \
         written:\n{}\n\
         List these files or mark these lines under [self_remove] in {RULES_REL}. If the new \
         project needs press, set enabled = false there, or use --keep-press for this run.",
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

/// Delete the rules file and the stubs of a finished project, and say what is left of `press`.
///
/// The project is complete, so a failure here is never a reason to restore it.
pub(crate) fn finish(
    target: &Path,
    rules: &Rules,
    renamed: &BTreeMap<String, String>,
    snapshot: &SurfaceSnapshot,
    quiet: bool,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Exit {
    // Without a rules file, nothing is listed, and `press` still works in the project.
    if !rules.self_remove.enabled || !rules.self_remove.rules_file {
        return Exit::Success;
    }
    let failed = match delete_press_files(target, rules, renamed) {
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
        .map(template_press::SurfaceEntry::rel_posix)
        .filter(|file| mentions_check(target, file))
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
fn mentions_check(target: &Path, file: &str) -> bool {
    let markdown = Path::new(file).extension().is_some_and(|found| {
        ["md", "markdown", "mdx"]
            .iter()
            .any(|e| found.eq_ignore_ascii_case(e))
    });
    markdown
        && std::fs::read_to_string(target.join(file))
            .is_ok_and(|text| text.contains("press-verify"))
}
