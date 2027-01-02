//! Removal of `press` from a new project.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use super::identity::ValidationError;
use super::inventory::{
    SurfaceSnapshot, VisibilityInput, WorktreeKind, capture_surface_snapshot, rule_file_paths,
    select_content_rewrite_entries,
};
use super::listed_commands::listed_command_problems;
use super::pathing::{REGENERATE_EXEMPTIBLE, ROOT_CONTROL, posix_basename, translate_path};
use super::press_config::SOURCE_CONFIG_REL;
use super::receipt::RECEIPT_REL;
use super::regen::is_clean_tracked_file;
use super::removal_types::RemovalPlan;
use super::rules::{RULES_REL, Rules, STUBS_DIR, control_alias_key};
use super::safety::{
    FsyncPolicy, HardlinkPolicy, SafeRelPath, SafetyError, assert_ancestors_real,
    assert_under_root, chmod_nofollow, file_identity_follow, file_identity_nofollow,
    file_mode_for_restore, is_regular_lstat, lstat_io, read_regular_nofollow, remove_file_io,
    safe_write_with_sync,
};
use super::substitutions::{
    SubstitutionError, SubstitutionTable, Surface, rewrite_file, row_matches_scope,
};
use super::verifier::decode_text;

const START: &str = "press:template-only start";
const END: &str = "press:template-only end";

/// A text with its template-only blocks cut out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CutText {
    /// The remaining text, byte for byte.
    pub text: String,
    /// The number of blocks cut.
    pub blocks: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum Marker {
    Start,
    End,
}

/// The marker on a line, if it is alone in a `#`, `//`, or `<!-- -->` comment.
fn marker(line: &str) -> Option<Marker> {
    let line = line.trim();
    let comment = line
        .strip_prefix('#')
        .or_else(|| line.strip_prefix("//"))
        .or_else(|| line.strip_prefix("<!--")?.strip_suffix("-->"))?;
    match comment.trim() {
        START => Some(Marker::Start),
        END => Some(Marker::End),
        _ => None,
    }
}

/// Lines with their numbers, counted from 1.
type NumberedLines<'a> = Vec<(usize, &'a str)>;

/// The lines outside template-only blocks, with their line numbers, and the number of blocks.
fn lines_outside_blocks(text: &str) -> Result<(NumberedLines<'_>, usize), ValidationError> {
    let first = text
        .strip_prefix('\u{feff}')
        .and_then(|rest| rest.lines().next());
    if first.is_some_and(|line| marker(line).is_some()) {
        return Err(ValidationError::new(
            "line 1: a marker cannot follow a byte order mark. Put the marker on line 2, or save \
             the file without the byte order mark",
        ));
    }
    let mut kept = Vec::new();
    let mut blocks = 0;
    let mut open = None;
    for (number, line) in numbered_lines(text) {
        match (marker(line), open) {
            (Some(Marker::Start), None) => open = Some(number),
            (Some(Marker::Start), Some(start)) => {
                return Err(ValidationError::new(format!(
                    "line {number}: `{START}` inside the block opened at line {start}"
                )));
            }
            (Some(Marker::End), Some(_)) => {
                open = None;
                blocks += 1;
            }
            (Some(Marker::End), None) => {
                return Err(ValidationError::new(format!(
                    "line {number}: `{END}` has no `{START}`"
                )));
            }
            (None, None) => kept.push((number, line)),
            (None, Some(_)) => {}
        }
    }
    if let Some(start) = open {
        return Err(ValidationError::new(format!(
            "line {start}: `{START}` has no `{END}`"
        )));
    }
    Ok((kept, blocks))
}

/// Each line with its ending and its number, counted from 1.
fn numbered_lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    (1_usize..).zip(text.split_inclusive('\n'))
}

/// Cut each template-only block, with its two marker lines, out of `text`.
///
/// # Errors
///
/// Returns [`ValidationError`] for a nested, unclosed, or unopened marker. The message names the
/// marker's line, counted from 1.
pub fn cut_blocks(text: &str) -> Result<CutText, ValidationError> {
    let (kept, blocks) = lines_outside_blocks(text)?;
    Ok(CutText {
        text: kept.into_iter().map(|(_, line)| line).collect(),
        blocks,
    })
}

/// How a leftover call affects a run that removes `press`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeftoverKind {
    /// The new project would break, so the run must stop.
    Blocking,
    /// Outdated text that breaks nothing.
    Warning,
    /// A match in an `[[edit]]` target. The edit may still remove it.
    MayRemain,
}

/// One line that still refers to `press` or to a file deleted with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftoverCall {
    /// Target-relative POSIX path of the file.
    pub path: String,
    /// Line number, counted from 1.
    pub line: usize,
    /// The line without surrounding whitespace.
    pub text: String,
    /// What the match means for the run.
    pub kind: LeftoverKind,
}

/// What may come before a name: the start of the line, or a character that cannot be part of a name.
const NAME_START: &str = r"(?:^|[^\p{L}\p{N}_-])";

/// A pattern for `press` or `template-press` running one of `commands`. The global options are the
/// ones in `GlobalArgs`, in `crates/cli/src/args.rs`.
fn run_pattern(commands: &str) -> String {
    const VERSION: &str = r"(?:@\S+)?";
    const FLAG: &str = r"-[Vqv]+|--(?:version|quiet|verbose|debug|no-color)|--log-file(?:=\S*)?";
    const OPTION: &str = r"--(?:log-level|log-format|color)(?:=|\s+)\S+";
    const NAME_END: &str = r"(?:$|[^\p{L}\p{N}_-])";
    format!(
        r"{NAME_START}(?:press|template-press)(?i:\.exe)?{VERSION}(?:\s+(?:--|{FLAG}|{OPTION}))*\s+(?:{commands}){NAME_END}"
    )
}

static BROKEN_CALL_RE: LazyLock<Regex> = LazyLock::new(|| {
    let run = run_pattern("verify|clean|check-tools");
    let names = r"press-verify|press-rules\.toml|press/stubs";
    Regex::new(&format!("{run}|{NAME_START}(?:{names})")).expect("valid broken call regex")
});
static SETUP_CALL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&run_pattern("rebrand")).expect("valid setup call regex"));

fn is_dependency_file(path: &str) -> bool {
    const FLOX: &str = ".flox/env/manifest.toml";
    let name = posix_basename(path);
    matches!(
        name,
        "pyproject.toml" | "package.json" | "Cargo.toml" | "mise.toml"
    ) || REGENERATE_EXEMPTIBLE.contains(&name)
        || path
            .strip_suffix(FLOX)
            .is_some_and(|parent| parent.is_empty() || parent.ends_with('/'))
        || (name.starts_with("requirements") && has_extension(name, &["txt", "in"]))
}

fn has_extension(path: &str, extensions: &[&str]) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|found| extensions.iter().any(|e| found.eq_ignore_ascii_case(e)))
}

/// Find the lines of one file that call `press` or name a path in `deleted`.
fn leftover_lines<'a>(
    path: &str,
    lines: impl IntoIterator<Item = (usize, &'a str)>,
    deleted: &[String],
) -> Vec<LeftoverCall> {
    let dependencies = is_dependency_file(path);
    let markdown = has_extension(path, &["md", "markdown", "mdx"]);
    let mut calls = Vec::new();
    for (number, line) in lines {
        let text = line.trim();
        // `press\stubs`, or `press\\stubs` in a quoted string
        let with_slashes = text.replace("\\\\", "/").replace('\\', "/");
        let names_press = |text: &str| {
            BROKEN_CALL_RE.is_match(text) || deleted.iter().any(|file| text.contains(file.as_str()))
        };
        let broken = names_press(text)
            || names_press(&with_slashes)
            || (dependencies && !text.starts_with('#') && text.contains("template-press"));
        let kind = if broken && !markdown {
            LeftoverKind::Blocking
        } else if broken || SETUP_CALL_RE.is_match(text) {
            LeftoverKind::Warning
        } else {
            continue;
        };
        calls.push(LeftoverCall {
            path: path.to_owned(),
            line: number,
            text: text.to_owned(),
            kind,
        });
    }
    calls
}

/// The text of a regular file, or `None` if it is not UTF-8.
fn read_text(target: &Path, rel: &str) -> Result<Option<String>, SubstitutionError> {
    let bytes = read_regular_nofollow(&target.join(rel))?;
    Ok(String::from_utf8(bytes).ok())
}

/// The text of a regular file to search, or `None` if it is neither UTF-8 nor UTF-16.
fn read_searched_text(target: &Path, rel: &Path) -> Result<Option<String>, SubstitutionError> {
    Ok(decode_text(read_regular_nofollow(&target.join(rel))?))
}

/// Search the project as it will be without `press`, before any write.
///
/// `resets` holds each `[[reset]]` target with the stub text that replaces it. Paths are source
/// paths. Line numbers refer to the original file, or to the stub for a reset file. Files that are
/// neither UTF-8 nor UTF-16, symlinks, and `[[regenerate]]` targets are not searched. A `blocks`
/// file with bad markers is searched as if it had none.
///
/// # Errors
///
/// Returns [`SubstitutionError`] if a file in `snapshot` cannot be read.
pub fn find_planned_leftovers(
    target: &Path,
    rules: &Rules,
    plan: &RemovalPlan,
    resets: &[(String, String)],
    snapshot: &SurfaceSnapshot,
) -> Result<Vec<LeftoverCall>, SubstitutionError> {
    let own = &rules.self_remove;
    let deleted: Vec<String> = own.files.iter().chain(&own.stubs).cloned().collect();
    let mut skipped = BTreeSet::from([SOURCE_CONFIG_REL, RULES_REL, RECEIPT_REL]);
    skipped.extend(own.stubs.iter().map(String::as_str));
    skipped.extend(plan.members().iter().map(|m| m.current_file.as_str()));
    let regenerated = |path: &str| {
        rules.regenerate.iter().any(|rule| {
            path.strip_prefix(rule.file.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
    };

    let mut calls = Vec::new();
    for entry in &snapshot.entries {
        let path = entry.rel_posix();
        if entry.worktree_kind != WorktreeKind::File
            || skipped.contains(path.as_str())
            || regenerated(&path)
        {
            continue;
        }
        let mut found = if let Some((_, stub)) = resets.iter().find(|(file, _)| *file == path) {
            leftover_lines(&path, numbered_lines(stub), &deleted)
        } else {
            let Some(text) = read_searched_text(target, &entry.rel)? else {
                continue;
            };
            match lines_outside_blocks(&text) {
                Ok((kept, _)) if own.blocks.contains(&path) => {
                    leftover_lines(&path, kept, &deleted)
                }
                // With bad markers, search every line, so that no call is hidden.
                _ => leftover_lines(&path, numbered_lines(&text), &deleted),
            }
        };
        if rules.edit.iter().any(|rule| rule.file == path) {
            for call in &mut found {
                call.kind = LeftoverKind::MayRemain;
            }
        }
        calls.append(&mut found);
    }
    Ok(calls)
}

/// Search files that commands wrote.
///
/// `paths` are the current paths of regular files. Files that are neither UTF-8 nor UTF-16 are not
/// searched.
///
/// # Errors
///
/// Returns [`SubstitutionError`] if a path in `paths` is not a readable regular file, or if
/// `renamed` has a cycle.
pub fn find_written_leftovers(
    target: &Path,
    rules: &Rules,
    renamed: &BTreeMap<String, String>,
    paths: &[String],
) -> Result<Vec<LeftoverCall>, SubstitutionError> {
    let mut deleted = Vec::new();
    for file in rules
        .self_remove
        .files
        .iter()
        .chain(&rules.self_remove.stubs)
    {
        deleted.push(translate_path(file, renamed)?);
        deleted.push(file.clone());
    }
    let mut calls = Vec::new();
    for path in paths {
        if let Some(text) = read_searched_text(target, Path::new(path))? {
            calls.extend(leftover_lines(path, numbered_lines(&text), &deleted));
        }
    }
    Ok(calls)
}

/// Render each call as `path:line: text`.
#[must_use]
pub fn render_leftovers(calls: &[LeftoverCall]) -> String {
    let lines: Vec<String> = calls
        .iter()
        .map(|call| format!("  {}:{}: {}", call.path, call.line, call.text))
        .collect();
    lines.join("\n")
}

/// Render the number of matching lines in each file.
#[must_use]
pub fn render_leftover_counts(calls: &[LeftoverCall]) -> String {
    let mut counts = BTreeMap::new();
    for call in calls {
        *counts.entry(call.path.as_str()).or_insert(0_usize) += 1;
    }
    let lines: Vec<String> = counts
        .iter()
        .map(|(path, count)| format!("  {path}: {count} lines"))
        .collect();
    lines.join("\n")
}

/// The Git visibility input that is the same file as `path`, if any.
fn visibility_input<'a>(snapshot: &'a SurfaceSnapshot, path: &Path) -> Option<&'a VisibilityInput> {
    let file = file_identity_nofollow(path).ok()?;
    snapshot.visibility_inputs.iter().find(|input| {
        input.path == path
            || file_identity_follow(&input.path)
                .is_ok_and(|id| id.ino != 0 && (id.dev, id.ino) == (file.dev, file.ino))
    })
}

/// Why `press` may not delete or cut the file at `rel`, if there is a reason.
fn file_problem(
    target: &Path,
    rel: &str,
    listed_by_git: &BTreeSet<String>,
    require_clean: bool,
) -> Result<Option<String>, SafetyError> {
    let path = target.join(rel);
    if let Err(err) =
        assert_under_root(&path, target).and_then(|()| assert_ancestors_real(&path, target))
    {
        return Ok(Some(err.to_string()));
    }
    let problem = if fs::symlink_metadata(&path).is_err() {
        "does not exist"
    } else if !is_regular_lstat(&path) {
        "not a regular file"
    } else if !listed_by_git.contains(rel) {
        if require_clean {
            "not git-tracked (commit it, so that Git can restore it)"
        } else {
            "ignored by Git, or its name differs in letter case"
        }
    } else if require_clean && !is_clean_tracked_file(target, rel)? {
        "has uncommitted changes \u{2014} refused even under --allow-dirty \
         (git restores only committed content)"
    } else {
        return Ok(None);
    };
    Ok(Some(problem.to_owned()))
}

/// What is wrong with the markers in `text`, or with what a rewrite to `rewritten` does to them.
fn marker_problem(text: &str, rewritten: &str, already_removed: bool) -> Option<String> {
    match cut_blocks(text) {
        Err(err) => return Some(err.to_string()),
        Ok(cut) if cut.blocks == 0 && !already_removed => {
            return Some(format!("has no `{START}` marker"));
        }
        Ok(_) => {}
    }
    // Names and patterns have no line breaks, so a rewrite keeps the line numbers.
    let changed: Vec<String> = numbered_lines(text)
        .zip(numbered_lines(rewritten))
        .filter(|((_, old), (_, new))| marker(old) != marker(new))
        .map(|((number, old), (_, new))| {
            format!("line {number}: `{}` becomes `{}`", old.trim(), new.trim())
        })
        .collect();
    (!changed.is_empty()).then(|| {
        format!(
            "the new names would change which lines are markers: {}",
            changed.join("; ")
        )
    })
}

/// Check the `blocks` files, the rules file, and the stubs before any write, and that no command
/// uses a listed file.
///
/// Returns one message for each problem. `already_removed` allows `blocks` files without markers.
/// `require_clean` requires files that are tracked and have no uncommitted changes. Without it,
/// Git must only not ignore them. Listed `files` are otherwise checked here only for being an input
/// to Git's ignore rules; [`check_remove_targets`](super::remove::check_remove_targets) does the rest.
///
/// # Errors
///
/// Returns [`SubstitutionError`] if Git or a file cannot be read, or if a row in `table` is invalid.
pub fn preflight_self_removal(
    target: &Path,
    rules: &Rules,
    table: &SubstitutionTable,
    already_removed: bool,
    require_clean: bool,
) -> Result<Vec<String>, SubstitutionError> {
    let own = &rules.self_remove;
    let snapshot = capture_surface_snapshot(target)?;
    let listed_by_git = rule_file_paths(target, Some(&snapshot), require_clean)?;
    let root_control = ROOT_CONTROL.iter().map(|s| (*s).to_owned()).collect();
    let rewritten_files: BTreeSet<String> = select_content_rewrite_entries(
        &snapshot,
        &rules.exclude_files,
        &rules.exclude_dirs,
        &root_control,
    )
    .iter()
    .map(|entry| entry.rel_posix())
    .collect();

    let mut problems = listed_command_problems(target, rules, &table.rename_plan.as_mapping())?;
    for rel in &own.blocks {
        let prefix = format!("[self_remove] blocks file {rel}: ");
        if let Some(problem) = file_problem(target, rel, &listed_by_git, require_clean)? {
            problems.push(format!("{prefix}{problem}"));
            continue;
        }
        let Some(text) = read_text(target, rel)? else {
            problems.push(format!("{prefix}not UTF-8 text"));
            continue;
        };
        let rewritten = if rewritten_files.contains(rel) {
            let rows = table.rows.iter().filter(|row| {
                row.rewrite_surfaces.contains(&Surface::Content) && row_matches_scope(row, rel)
            });
            rewrite_file(rows, &text, &table.keep_names)?.0
        } else {
            text.clone()
        };
        if let Some(problem) = marker_problem(&text, &rewritten, already_removed) {
            problems.push(format!("{prefix}{problem}"));
        }
    }

    let rules_file = own.rules_file.then_some(RULES_REL);
    let stubs = own.stubs.iter().filter(|stub| !own.blocks.contains(stub));
    for rel in rules_file.into_iter().chain(stubs.map(String::as_str)) {
        if let Some(problem) = file_problem(target, rel, &listed_by_git, require_clean)? {
            problems.push(format!("self-removal of {rel}: {problem}"));
        }
    }

    let removed: BTreeSet<&String> = own
        .files
        .iter()
        .chain(&own.blocks)
        .chain(&own.stubs)
        .collect();
    for rel in removed {
        if let Some(input) = visibility_input(&snapshot, &target.join(rel)) {
            problems.push(format!(
                "self-removal of {rel}: active Git visibility input ({}) \u{2014} \
                 change and commit ignore policy separately",
                input.origin.as_str()
            ));
        }
    }
    Ok(problems)
}

/// Cut the template-only blocks out of every `blocks` file, at its path after `renamed`.
///
/// Returns the current paths of the files that changed. File modes are kept.
///
/// # Errors
///
/// Returns [`SubstitutionError`] if a file is missing, not a regular file, not UTF-8, or has a bad
/// marker, if a symlink is in its path, or if `renamed` has a cycle. Earlier files stay cut.
pub fn apply_block_cuts(
    target: &Path,
    rules: &Rules,
    renamed: &BTreeMap<String, String>,
    fsync: FsyncPolicy,
) -> Result<Vec<String>, SubstitutionError> {
    let mut changed = Vec::new();
    for file in &rules.self_remove.blocks {
        let rel = translate_path(file, renamed)?;
        let path = target.join(&rel);
        assert_under_root(&path, target)?;
        assert_ancestors_real(&path, target)?;
        let text = read_text(target, &rel)?
            .ok_or_else(|| ValidationError::new(format!("{rel} is not UTF-8 text")))?;
        let cut = cut_blocks(&text).map_err(|err| ValidationError::new(format!("{rel}: {err}")))?;
        if cut.blocks == 0 {
            continue;
        }
        let mode = file_mode_for_restore(&lstat_io(&path, "lstat blocks file")?);
        safe_write_with_sync(
            target,
            &SafeRelPath::new(&rel)?,
            cut.text.as_bytes(),
            HardlinkPolicy::AllowHardlinks,
            fsync,
        )?;
        chmod_nofollow(&path, mode)?;
        changed.push(rel);
    }
    Ok(changed)
}

/// What [`delete_press_files`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlRemoval {
    /// Current paths of the deleted files.
    pub deleted: Vec<String>,
    /// Current paths that could not be deleted, each with the reason.
    pub failed: Vec<(String, String)>,
}

/// Delete the file at `rel` if it still has the content `before`.
fn delete_regular_file(
    target: &Path,
    rel: &str,
    before: Option<&Vec<u8>>,
) -> Result<(), SafetyError> {
    let path = target.join(rel);
    assert_under_root(&path, target)?;
    assert_ancestors_real(&path, target)?;
    let problem = if fs::symlink_metadata(&path).is_err() {
        "does not exist"
    } else if !is_regular_lstat(&path) {
        "not a regular file"
    } else if Some(&read_regular_nofollow(&path)?) != before {
        "changed while press was running"
    } else {
        return remove_file_io(&path, "unlink");
    };
    Err(SafetyError::Violation {
        detail: problem.to_owned(),
    })
}

/// Delete a folder only if it is a real folder and empty.
fn delete_empty_folder(target: &Path, rel: &str) -> Result<(), SafetyError> {
    let path = target.join(rel);
    if !fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir()) {
        return Ok(());
    }
    assert_under_root(&path, target)?;
    assert_ancestors_real(&path, target)?;
    match fs::remove_dir(&path) {
        Err(err)
            if !matches!(
                err.kind(),
                ErrorKind::NotFound | ErrorKind::DirectoryNotEmpty | ErrorKind::AlreadyExists
            ) =>
        {
            Err(SafetyError::Io {
                context: format!("rmdir {}", path.display()),
                source: err,
            })
        }
        _ => Ok(()),
    }
}

/// The current paths of the rules file and the stubs.
fn press_file_paths(
    rules: &Rules,
    renamed: &BTreeMap<String, String>,
) -> Result<Vec<String>, ValidationError> {
    let own = &rules.self_remove;
    let mut paths = Vec::new();
    if own.rules_file {
        paths.push(RULES_REL.to_owned());
    }
    for stub in &own.stubs {
        paths.push(translate_path(stub, renamed)?);
    }
    Ok(paths)
}

/// The content of each file that [`delete_press_files`] deletes. A file that cannot be read is left
/// out.
///
/// # Errors
///
/// Returns [`SubstitutionError`] if `renamed` has a cycle.
pub fn read_press_files(
    target: &Path,
    rules: &Rules,
    renamed: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, Vec<u8>>, SubstitutionError> {
    let paths = press_file_paths(rules, renamed)?.into_iter();
    let read = |rel: String| Some((rel.clone(), read_regular_nofollow(&target.join(rel)).ok()?));
    Ok(paths.filter_map(read).collect())
}

/// The files in `before`, from [`read_press_files`], that have other content now or are gone.
#[must_use]
pub fn changed_press_files(target: &Path, before: &BTreeMap<String, Vec<u8>>) -> Vec<String> {
    let is_same = |rel: &str, bytes: &Vec<u8>| {
        read_regular_nofollow(&target.join(rel)).is_ok_and(|now| now == *bytes)
    };
    let changed = before.iter().filter(|(rel, bytes)| !is_same(rel, bytes));
    changed.map(|(rel, _)| rel.clone()).collect()
}

/// Delete the rules file, then the stubs, then `press/stubs` and its subfolders if they are empty.
///
/// Stubs are deleted at their paths after `renamed`. A failure does not stop the other deletions.
/// A file whose content is not the one in `before`, from [`read_press_files`], stays and is in
/// [`ControlRemoval::failed`].
///
/// # Errors
///
/// Returns [`SubstitutionError`] if `renamed` has a cycle. Nothing is deleted then.
pub fn delete_press_files(
    target: &Path,
    rules: &Rules,
    renamed: &BTreeMap<String, String>,
    before: &BTreeMap<String, Vec<u8>>,
) -> Result<ControlRemoval, SubstitutionError> {
    let paths = press_file_paths(rules, renamed)?;
    let exists = |rel: &str| fs::symlink_metadata(target.join(rel)).is_ok();
    let present: BTreeSet<String> = paths.iter().filter(|rel| exists(rel)).cloned().collect();

    let mut removal = ControlRemoval {
        deleted: Vec::new(),
        failed: Vec::new(),
    };
    for rel in paths {
        // On macOS and Windows, two spellings can be one file, which is then already deleted.
        let key = control_alias_key(&rel);
        if present.contains(&rel)
            && !exists(&rel)
            && removal.deleted.iter().any(|d| control_alias_key(d) == key)
        {
            continue;
        }
        match delete_regular_file(target, &rel, before.get(&rel)) {
            Ok(()) => removal.deleted.push(rel),
            Err(err) => removal.failed.push((rel, err.to_string())),
        }
    }

    let stubs_dir = STUBS_DIR.trim_end_matches('/');
    let mut folders = BTreeSet::from([stubs_dir]);
    for rel in removal.deleted.iter().filter(|d| d.starts_with(STUBS_DIR)) {
        let parents = rel.match_indices('/').map(|(end, _)| &rel[..end]);
        folders.extend(parents.filter(|folder| folder.starts_with(STUBS_DIR)));
    }
    // A subfolder sorts after its parent, so the reverse order deletes it first.
    for folder in folders.into_iter().rev() {
        if let Err(err) = delete_empty_folder(target, folder) {
            removal.failed.push((folder.to_owned(), err.to_string()));
        }
    }
    Ok(removal)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use tempfile::TempDir;

    use super::LeftoverKind::{Blocking, MayRemain, Warning};
    use super::{
        ControlRemoval, LeftoverCall, LeftoverKind, apply_block_cuts, changed_press_files,
        cut_blocks, delete_press_files, find_planned_leftovers, find_written_leftovers,
        leftover_lines, preflight_self_removal, read_press_files, render_leftover_counts,
        render_leftovers,
    };
    use crate::rebrand::identity::Identity;
    use crate::rebrand::inventory::capture_surface_snapshot;
    use crate::rebrand::remove::{RemoveMode, plan_removals};
    use crate::rebrand::reset::load_stub_content;
    use crate::rebrand::rules::{RULES_REL, load_rules};
    use crate::rebrand::safety::{
        FsyncPolicy, create_symlink_auto, git_hardening_args, resolve_target_path, scrubbed_git_env,
    };
    use crate::rebrand::substitutions::compile_substitution_table;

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

    fn write(repo: &Path, rel: &str, text: &str) {
        let path = repo.join(rel);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, text).expect("write");
    }

    /// A Git repository with one commit of `files` and a rules file.
    fn template(rules: &str, files: &[(&str, &str)]) -> (TempDir, PathBuf) {
        let td = TempDir::new().expect("tempdir");
        let repo = resolve_target_path(Path::new("."), td.path());
        git(&repo, &["init", "-q", "-b", "main"]);
        write(&repo, "press/press-rules.toml", rules);
        for (rel, text) in files {
            write(&repo, rel, text);
        }
        git(&repo, &["add", "-A"]);
        git(&repo, &["config", "user.name", "Test"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        (td, repo)
    }

    fn source() -> Identity {
        Identity {
            package_name: "demo_widget".to_owned(),
            repo_name: "demo-widget".to_owned(),
            app_name: "dw".to_owned(),
            author: "Demo Author".to_owned(),
            email: "demo@example.com".to_owned(),
            owner: "demolabs".to_owned(),
            display_name: None,
            npm_name: None,
            cli_name: None,
            cargo_names: BTreeMap::new(),
        }
    }

    fn planned(repo: &Path) -> Vec<LeftoverCall> {
        let rules = load_rules(repo).expect("rules").with_self_removal();
        let plan = plan_removals(repo, &rules, &source(), None, RemoveMode::Press, None);
        let resets: Vec<(String, String)> = rules
            .reset
            .iter()
            .map(|r| (r.file.clone(), load_stub_content(repo, r).expect("stub")))
            .collect();
        let snapshot = capture_surface_snapshot(repo).expect("snapshot");
        find_planned_leftovers(repo, &rules, &plan.expect("plan"), &resets, &snapshot)
            .expect("search")
    }

    fn found(calls: &[LeftoverCall]) -> Vec<(&str, usize, LeftoverKind)> {
        calls
            .iter()
            .map(|c| (c.path.as_str(), c.line, c.kind))
            .collect()
    }

    fn kinds(line: &str) -> Vec<LeftoverKind> {
        let calls = leftover_lines("ci.sh", [(1, line)], &[]);
        calls.iter().map(|call| call.kind).collect()
    }

    #[test]
    fn leftovers_found_in_each_kind_of_file() {
        let (_td, repo) = template(
            "",
            &[
                (
                    ".github/workflows/ci.yml",
                    "jobs:\n  a:\n    run: press verify\n",
                ),
                ("Justfile", "check:\n    just press-verify\n"),
                ("README.md", "# Demo\n\nRun `press verify`.\n"),
                (
                    "cspell.json",
                    "{\n  \"ignorePaths\": [\"press/stubs\"]\n}\n",
                ),
                ("lefthook.yml", "pre-push:\n  run: uvx press  verify\n"),
                (
                    "pyproject.toml",
                    "[project]\ndev = [\"template-press==7.1.0\"]\n",
                ),
                (
                    "tests/test_rules.py",
                    "RULES = \"press/press-rules.toml\"\n",
                ),
            ],
        );
        let calls = planned(&repo);
        assert_eq!(
            found(&calls),
            [
                (".github/workflows/ci.yml", 3, Blocking),
                ("Justfile", 2, Blocking),
                ("README.md", 3, Warning),
                ("cspell.json", 2, Blocking),
                ("lefthook.yml", 2, Blocking),
                ("pyproject.toml", 2, Blocking),
                ("tests/test_rules.py", 1, Blocking),
            ]
        );
        assert_eq!(calls[0].text, "run: press verify");
    }

    #[test]
    fn leftovers_cover_each_command() {
        let makefile = "a:\n\tpress verify\n\tpress clean\n\tpress check-tools\n\tpress rebrand\n\
                        \tpress rebrand && press verify\n\tpress --help\n";
        let (_td, repo) = template("", &[("Makefile", makefile)]);
        assert_eq!(
            found(&planned(&repo)),
            [
                ("Makefile", 2, Blocking),
                ("Makefile", 3, Blocking),
                ("Makefile", 4, Blocking),
                ("Makefile", 5, Warning),
                ("Makefile", 6, Blocking),
            ]
        );
    }

    #[test]
    fn leftovers_ignore_dependency_comments() {
        let manifest = "# lint config in template-press\n  # template-press\n\
                        dev = [\"template-press\"] # pinned\n# press verify\n";
        let (_td, repo) = template("", &[("pyproject.toml", manifest)]);
        assert_eq!(
            found(&planned(&repo)),
            [
                ("pyproject.toml", 3, Blocking),
                ("pyproject.toml", 4, Blocking),
            ]
        );
    }

    #[test]
    fn leftovers_find_the_dependency_only_in_dependency_files() {
        let text = "template-press\n";
        let dependency_files = [
            ".flox/env/manifest.toml",
            "Cargo.lock",
            "Cargo.toml",
            "mise.toml",
            "package.json",
            "sub/pyproject.toml",
            "tools/requirements-dev.in",
            "tools/requirements.txt",
        ];
        let others = ["env/manifest.toml", "notes.txt", "requirements.yml"];
        let files: Vec<(&str, &str)> = dependency_files
            .iter()
            .chain(&others)
            .map(|rel| (*rel, text))
            .collect();
        let (_td, repo) = template("", &files);
        let expected = dependency_files.map(|rel| (rel, 1, Blocking));
        assert_eq!(found(&planned(&repo)), expected);
    }

    #[test]
    fn leftovers_ignore_what_will_be_gone() {
        let call = "press verify\n";
        let rules = "[rules]\nextra_exclude_files = [\"NOTES\"]\n\
                     [self_remove]\n\
                     files = [\"tools/gate.sh\"]\n\
                     blocks = [\"Justfile\"]\n\
                     [[remove]]\nfile = \"old.sh\"\nreason = \"old\"\n\
                     [[remove]]\ndir = \"legacy\"\nreason = \"old\"\n\
                     [[reset]]\nfile = \"NOTES\"\nstub_file = \"press/stubs/notes\"\n";
        let (_td, repo) = template(
            rules,
            &[
                (
                    "Justfile",
                    "# press:template-only start\npress verify\n# press:template-only end\n",
                ),
                ("NOTES", "notes\n"),
                ("legacy/gate.sh", call),
                ("old.sh", call),
                ("tools/gate.sh", call),
                ("press/press-receipt.toml", "# press verify\n"),
                ("press/press-source.toml", "# press verify\n"),
                ("press/press-answers.toml", "# press verify\n"),
                ("press/stubs/notes", call),
            ],
        );
        // `NOTES` gets other text here, so that only the stub file has the call.
        let rules = load_rules(&repo).expect("rules").with_self_removal();
        let plan = plan_removals(&repo, &rules, &source(), None, RemoveMode::Press, None);
        let snapshot = capture_surface_snapshot(&repo).expect("snapshot");
        let resets = [("NOTES".to_owned(), "clean\n".to_owned())];
        let calls = find_planned_leftovers(&repo, &rules, &plan.expect("plan"), &resets, &snapshot)
            .expect("search");
        assert_eq!(found(&calls), [("press/press-answers.toml", 1, Blocking)]);
    }

    #[test]
    fn leftovers_find_deleted_paths() {
        let rules = "[rules]\nextra_exclude_files = [\"NOTES\"]\n\
                     [self_remove]\nfiles = [\"tools/gate.sh\", \"shared/notes\"]\n\
                     [[reset]]\nfile = \"NOTES\"\nstub_file = \"shared/notes\"\n";
        let (_td, repo) = template(
            rules,
            &[
                ("NOTES", "notes\n"),
                ("ci.sh", "ls\n./tools/gate.sh\ncat shared/notes\n"),
                ("shared/notes", "clean\n"),
                ("tools/gate.sh", "true\n"),
            ],
        );
        assert_eq!(
            found(&planned(&repo)),
            [("ci.sh", 2, Blocking), ("ci.sh", 3, Blocking)]
        );
    }

    #[test]
    fn leftovers_find_windows_spellings() {
        let text = "press.exe verify\n.\\bin\\press.EXE --quiet verify\n.\\tools\\check.ps1\n\
                    \"path\": \"tools\\\\check.ps1\"\ntype press\\press-rules.toml\n\
                    dir press\\stubs\npress.exercise verify\ntools\\check.ps2\n";
        let (_td, repo) = template(
            "[self_remove]\nfiles = [\"tools/check.ps1\"]\n",
            &[("ci.ps1", text), ("tools/check.ps1", "x\n")],
        );
        let lines: Vec<usize> = planned(&repo).iter().map(|call| call.line).collect();
        assert_eq!(lines, [1, 2, 3, 4, 5, 6]);

        // The same for text that a command wrote.
        let rules = load_rules(&repo).expect("rules");
        let calls = find_written_leftovers(&repo, &rules, &BTreeMap::new(), &["ci.ps1".into()]);
        assert_eq!(calls.expect("search").len(), 6);
    }

    /// On Unix, `\` is an ordinary character in a file name.
    #[cfg(unix)]
    #[test]
    fn leftovers_open_a_file_with_a_backslash_in_its_name() {
        let (_td, repo) = template("", &[("docs/a\\b.sh", "press verify\n")]);
        assert_eq!(found(&planned(&repo)), [("docs/a/b.sh", 1, Blocking)]);
    }

    #[test]
    fn leftovers_read_reset_output() {
        let rules = "[rules]\nextra_exclude_files = [\"A\", \"B\", \"C\"]\n\
                     [self_remove]\nblocks = [\"shared.txt\"]\n\
                     [[reset]]\nfile = \"A\"\nstub = \"one\\npress verify\\n\"\n\
                     [[reset]]\nfile = \"B\"\nstub = \"clean\"\n\
                     [[reset]]\nfile = \"C\"\nstub_file = \"shared.txt\"\n";
        let marked = "# press:template-only start\npress verify\n# press:template-only end\n";
        let (_td, repo) = template(
            rules,
            &[
                ("A", "clean\n"),
                ("B", "press verify\n"),
                ("C", "clean\n"),
                ("shared.txt", marked),
            ],
        );
        // A reset writes the uncut stub, so `C` keeps the call that `shared.txt` loses.
        assert_eq!(
            found(&planned(&repo)),
            [("A", 2, Blocking), ("C", 2, Blocking)]
        );
    }

    #[test]
    fn leftovers_mark_edit_targets_as_may_remain() {
        let rules = "[[edit]]\nfile = \"ci.sh\"\ncommand = [\"true\"]\nexpect = \"x\"\n";
        let (_td, repo) = template(
            rules,
            &[
                ("ci.sh", "x\npress verify\n"),
                ("other.sh", "press verify\n"),
            ],
        );
        assert_eq!(
            found(&planned(&repo)),
            [("ci.sh", 2, MayRemain), ("other.sh", 1, Blocking)]
        );
    }

    #[test]
    fn leftovers_mark_warnings_in_edit_targets_as_may_remain() {
        let rules = "[[edit]]\nfile = \"GUIDE.md\"\ncommand = [\"true\"]\nexpect = \"x\"\n\
                     [[edit]]\nfile = \"setup.sh\"\ncommand = [\"true\"]\nexpect = \"x\"\n";
        let (_td, repo) = template(
            rules,
            &[
                ("GUIDE.md", "x\npress verify\n"),
                ("setup.sh", "x\npress rebrand\n"),
            ],
        );
        assert_eq!(
            found(&planned(&repo)),
            [("GUIDE.md", 2, MayRemain), ("setup.sh", 2, MayRemain)]
        );
    }

    #[test]
    fn leftovers_skip_regenerate_targets() {
        let rules = "[rules]\nextra_exclude_files = [\"uv.lock\"]\n\
                     [[regenerate]]\nfile = \"uv.lock\"\ncommand = [\"uv\", \"lock\"]\n\
                     [[regenerate]]\ndir = \"gen\"\ncommand = [\"gen\"]\n";
        let (_td, repo) = template(
            rules,
            &[
                ("gen/a/ci.sh", "press verify\n"),
                ("generic.sh", "press verify\n"),
                ("sub/uv.lock", "name = \"template-press\"\n"),
                ("uv.lock", "name = \"template-press\"\n"),
            ],
        );
        assert_eq!(
            found(&planned(&repo)),
            [("generic.sh", 1, Blocking), ("sub/uv.lock", 1, Blocking)]
        );
    }

    #[test]
    fn leftovers_include_untracked_files() {
        let (_td, repo) = template("", &[("a.sh", "true\n")]);
        write(&repo, "new.sh", "press verify\n");
        assert_eq!(found(&planned(&repo)), [("new.sh", 1, Blocking)]);
    }

    #[test]
    fn leftovers_skip_symlinks_and_binary_files() {
        let (_td, repo) = template("", &[("a.sh", "press verify\n")]);
        create_symlink_auto("a.sh", &repo.join("link.sh"), false).expect("symlink");
        fs::write(repo.join("data.bin"), b"press verify\n\xff").expect("write");
        assert_eq!(found(&planned(&repo)), [("a.sh", 1, Blocking)]);
    }

    #[test]
    fn leftovers_allow_lookalikes() {
        let script = "# https://github.com/smorinlabs/template-press\n\
                      ./bin/compress verify out.zip\n\
                      npx wordpress-verify\n\
                      my_press clean\n\
                      x-press rebrand\n\
                      9press/stubs\n\
                      \u{e9}press verify\n";
        let (_td, repo) = template("", &[("ci.sh", script)]);
        assert_eq!(found(&planned(&repo)), []);
    }

    #[test]
    fn leftovers_match_commands_as_whole_words() {
        let other_words = "the press cleans up\npress verifying\npress clean-up\n\
                           press verify_all\npress check-tools2\npress rebranding\n";
        let calls = "press verify\nrun: \"press verify\"\npress verify;\npress clean.\n\
                     press check-tools)\npress-verify.yml\npress-verify:\npress-verify-job\n";
        let (_td, repo) = template(
            "",
            &[
                ("calls.sh", calls),
                ("other.sh", other_words),
                ("setup.sh", "press rebrand\npress rebrand.\n"),
            ],
        );
        let mut expected: Vec<_> = (1..=8).map(|line| ("calls.sh", line, Blocking)).collect();
        expected.extend([("setup.sh", 1, Warning), ("setup.sh", 2, Warning)]);
        assert_eq!(found(&planned(&repo)), expected);
    }

    #[test]
    fn leftovers_find_every_way_to_run_press() {
        let blocking = [
            "npx template-press verify",
            "npx template-press@7.1.0 clean",
            "uvx press@latest check-tools",
            "cargo run --bin press -- verify",
            "cargo run --bin press -- --quiet verify",
            "press --quiet verify",
            "press -q clean",
            "press -vv --debug --no-color verify",
            "press --log-level debug verify",
            "press --log-format=json verify",
            "press --color never verify",
            "press --log-file=x verify",
            "press --log-file verify",
            "template-press@7.1.0 --color never -q verify;",
        ];
        for line in blocking {
            assert_eq!(kinds(line), [Blocking], "{line}");
        }
        for line in [
            "npx template-press rebrand",
            "npx template-press@7.1.0 rebrand",
            "cargo run --bin press -- rebrand",
            "press --log-level debug rebrand",
        ] {
            assert_eq!(kinds(line), [Warning], "{line}");
        }
        for line in [
            "compress verify",
            "my-template-press verify",
            "wordpress-verify",
            "template-press verifying",
            "template-press rebranding",
            "https://github.com/smorinlabs/template-press-rs",
            "npx template-press",
            "press the verify button",
            "press --quiet the verify button",
            "press --color verify",
            "press --other verify",
        ] {
            assert_eq!(kinds(line), [], "{line}");
        }
    }

    #[test]
    fn leftovers_find_npx_calls_in_a_workflow() {
        let workflow = "steps:\n  - run: npx template-press verify\n\
                        \x20 - run: npx template-press@7.1.0 clean\n\
                        \x20 - run: npx template-press rebrand\n";
        let (_td, repo) = template("", &[(".github/workflows/ci.yml", workflow)]);
        assert_eq!(
            found(&planned(&repo)),
            [
                (".github/workflows/ci.yml", 2, Blocking),
                (".github/workflows/ci.yml", 3, Blocking),
                (".github/workflows/ci.yml", 4, Warning),
            ]
        );
    }

    #[test]
    fn leftover_lines_match_the_original_file() {
        let text = "press verify\n# press:template-only start\npress verify\n\
                    # press:template-only end\nx\npress verify\n";
        let (_td, repo) = template(
            "[self_remove]\nblocks = [\"ci.sh\"]\n",
            &[("ci.sh", text), ("unlisted.sh", text)],
        );
        assert_eq!(
            found(&planned(&repo)),
            [
                ("ci.sh", 1, Blocking),
                ("ci.sh", 6, Blocking),
                ("unlisted.sh", 1, Blocking),
                ("unlisted.sh", 3, Blocking),
                ("unlisted.sh", 6, Blocking)
            ]
        );
    }

    #[test]
    fn leftovers_search_all_of_a_file_with_bad_markers() {
        let text = "# press:template-only start\npress verify\n";
        let (_td, repo) = template("[self_remove]\nblocks = [\"ci.sh\"]\n", &[("ci.sh", text)]);
        assert_eq!(found(&planned(&repo)), [("ci.sh", 2, Blocking)]);
    }

    #[test]
    fn written_leftovers_find_them() {
        let (_td, repo) = template(
            "[self_remove]\nfiles = [\"tools/demo/gate.sh\"]\n",
            &[
                ("README.md", "press-verify\n"),
                (
                    "edited.sh",
                    "tools/demo/gate.sh\ntools/acme/gate.sh\ntrue\n",
                ),
                ("ignored.sh", "press verify\n"),
                ("uv.lock", "version = 1\nname = \"template-press\"\n"),
            ],
        );
        fs::write(repo.join("data.bin"), b"press verify\n\xff").expect("write");
        let rules = load_rules(&repo).expect("rules");
        let renamed = BTreeMap::from([("tools/demo".to_owned(), "tools/acme".to_owned())]);
        let paths = ["README.md", "data.bin", "edited.sh", "uv.lock"].map(str::to_owned);
        let calls = find_written_leftovers(&repo, &rules, &renamed, &paths).expect("search");
        assert_eq!(
            found(&calls),
            [
                ("README.md", 1, Warning),
                ("edited.sh", 1, Blocking),
                ("edited.sh", 2, Blocking),
                ("uv.lock", 2, Blocking),
            ]
        );

        let missing = ["gone.sh".to_owned()];
        find_written_leftovers(&repo, &rules, &renamed, &missing).expect_err("missing file");
        let cycle = BTreeMap::from([
            ("tools".to_owned(), "bin".to_owned()),
            ("bin".to_owned(), "tools".to_owned()),
        ]);
        find_written_leftovers(&repo, &rules, &cycle, &paths).expect_err("rename cycle");
    }

    #[test]
    fn leftovers_render_as_lines_and_counts() {
        let call = |path: &str, line| LeftoverCall {
            path: path.to_owned(),
            line,
            text: "press verify".to_owned(),
            kind: Warning,
        };
        let calls = [call("a.md", 2), call("a.md", 5), call("b/c.md", 1)];
        assert_eq!(
            render_leftovers(&calls),
            "  a.md:2: press verify\n  a.md:5: press verify\n  b/c.md:1: press verify"
        );
        assert_eq!(
            render_leftover_counts(&calls),
            "  a.md: 2 lines\n  b/c.md: 1 lines"
        );
    }

    #[test]
    fn cut_blocks_removes_markers_and_content() {
        let text = "a\n  # press:template-only start\n  x\n  # press:template-only end\nb\n";
        let cut = cut_blocks(text).expect("cut");
        assert_eq!((cut.text.as_str(), cut.blocks), ("a\nb\n", 1));
    }

    #[test]
    fn cut_blocks_keeps_remaining_bytes() {
        let crlf = "a\r\n// press:template-only start\r\nx\r\n// press:template-only end\r\nb";
        assert_eq!(cut_blocks(crlf).expect("crlf").text, "a\r\nb");
        let prose = "Write `press:template-only start` above it. # press:template-only end\n";
        let cut = cut_blocks(prose).expect("prose");
        assert_eq!((cut.text.as_str(), cut.blocks), (prose, 0));
    }

    #[test]
    fn cut_blocks_removes_html_comment_blocks() {
        let text =
            "a\n<!-- press:template-only start -->\nx\n<!-- press:template-only end -->\nb\n";
        let cut = cut_blocks(text).expect("cut");
        assert_eq!((cut.text.as_str(), cut.blocks), ("a\nb\n", 1));
    }

    #[test]
    fn cut_blocks_explains_a_marker_after_a_byte_order_mark() {
        let text = "\u{feff}# press:template-only start\nx\n# press:template-only end\n";
        let err = cut_blocks(text).expect_err("marker").to_string();
        assert!(
            err.contains("line 1") && err.contains("byte order mark"),
            "{err}"
        );
        let text = "\u{feff}a\n# press:template-only start\nx\n# press:template-only end\n";
        assert_eq!(cut_blocks(text).expect("cut").text, "\u{feff}a\n");
    }

    #[test]
    fn cut_blocks_removes_every_block() {
        let text = "# press:template-only start\nx\n# press:template-only end\nkeep\n\
                    // press:template-only start\ny\n// press:template-only end\n";
        let cut = cut_blocks(text).expect("cut");
        assert_eq!((cut.text.as_str(), cut.blocks), ("keep\n", 2));
    }

    #[test]
    fn cut_blocks_can_empty_a_file() {
        let text = "# press:template-only start\nx\n# press:template-only end";
        let cut = cut_blocks(text).expect("cut");
        assert_eq!((cut.text.as_str(), cut.blocks), ("", 1));
    }

    #[test]
    fn cut_blocks_ignores_text_that_is_not_exactly_a_marker() {
        let text = "press:template-only start\n\
                    ## press:template-only start\n\
                    # press:template-only start here\n\
                    # Press:template-only start\n\
                    <!-- press:template-only start\n\
                    x = 1 # press:template-only start\n";
        let cut = cut_blocks(text).expect("cut");
        assert_eq!((cut.text.as_str(), cut.blocks), (text, 0));
    }

    #[test]
    fn cut_blocks_names_the_line_of_a_bad_marker() {
        for (text, expected) in [
            (
                "a\n# press:template-only start\nx\n# press:template-only start\n",
                "line 4: `press:template-only start` inside the block opened at line 2",
            ),
            (
                "a\n# press:template-only start\nx\n",
                "line 2: `press:template-only start` has no `press:template-only end`",
            ),
            (
                "a\nb\n# press:template-only end\n",
                "line 3: `press:template-only end` has no `press:template-only start`",
            ),
        ] {
            let error = cut_blocks(text).expect_err(expected);
            assert_eq!(error.0, expected);
        }
    }

    const BLOCK: &str =
        "a\n# press:template-only start\npress verify\n# press:template-only end\nb\n";
    const STUB_RULES: &str = "[rules]\nextra_exclude_files = [\"NOTES\"]\n\
                              [self_remove]\nblocks = [\"Justfile\"]\n\
                              [[reset]]\nfile = \"NOTES\"\nstub_file = \"press/stubs/notes\"\n";

    /// Preflight a rebrand of `repo` from `source` to the package `acme_tool` and app `new_app`.
    fn preflight(
        repo: &Path,
        source: &Identity,
        new_app: &str,
        already_removed: bool,
        require_clean: bool,
    ) -> Vec<String> {
        let dest = Identity {
            package_name: "acme_tool".to_owned(),
            repo_name: "acme-tool".to_owned(),
            app_name: new_app.to_owned(),
            author: "Acme Author".to_owned(),
            email: "acme@example.com".to_owned(),
            owner: "acmelabs".to_owned(),
            ..source.clone()
        };
        let rules = load_rules(repo).expect("rules");
        let snapshot = capture_surface_snapshot(repo).expect("snapshot");
        let table = compile_substitution_table(source, &dest, &rules, &snapshot, Some(repo))
            .expect("table");
        preflight_self_removal(repo, &rules, &table, already_removed, require_clean)
            .expect("preflight")
    }

    fn assert_problems(problems: &[String], expected: &[&[&str]]) {
        assert_eq!(problems.len(), expected.len(), "{problems:#?}");
        for (problem, needles) in problems.iter().zip(expected) {
            for needle in *needles {
                assert!(problem.contains(needle), "{needle:?} not in {problem:?}");
            }
        }
    }

    /// A template whose rules file and block file are modified, and whose stub is untracked.
    fn edited_template() -> (TempDir, PathBuf) {
        let (td, repo) = template("", &[("Justfile", BLOCK), ("NOTES", "notes\n")]);
        write(&repo, RULES_REL, STUB_RULES);
        write(&repo, "Justfile", &format!("{BLOCK}c\n"));
        write(&repo, "press/stubs/notes", "clean\n");
        (td, repo)
    }

    #[test]
    fn preflight_reports_dirty_and_untracked_press_files() {
        let (_td, repo) = edited_template();
        assert_problems(
            &preflight(&repo, &source(), "at", false, true),
            &[
                &["Justfile", "uncommitted changes"],
                &[RULES_REL, "uncommitted changes"],
                &["press/stubs/notes", "not git-tracked"],
            ],
        );
    }

    #[test]
    fn preflight_without_require_clean_allows_local_edits() {
        let (_td, repo) = edited_template();
        assert_problems(&preflight(&repo, &source(), "at", false, false), &[]);
    }

    #[test]
    fn preflight_accepts_a_complete_template() {
        let (_td, repo) = template(
            STUB_RULES,
            &[
                ("Justfile", BLOCK),
                ("NOTES", "notes\n"),
                ("press/stubs/notes", "clean\n"),
            ],
        );
        assert_problems(&preflight(&repo, &source(), "at", false, true), &[]);
    }

    #[test]
    fn preflight_without_require_clean_reports_ignored_files() {
        let (_td, repo) = template(
            "[self_remove]\nblocks = [\"local.sh\"]\n",
            &[(".gitignore", "local.sh\n")],
        );
        write(&repo, "local.sh", BLOCK);
        assert_problems(
            &preflight(&repo, &source(), "at", false, false),
            &[&["local.sh", "ignored"]],
        );
    }

    #[test]
    fn preflight_reports_missing_and_irregular_files() {
        let (_td, repo) = template(
            "[self_remove]\nblocks = [\"data.bin\", \"gone.sh\", \"link.sh\", \"out/a.sh\", \"sub\"]\n",
            &[("gone.sh", BLOCK), ("real/a.sh", BLOCK), ("sub", BLOCK)],
        );
        fs::write(repo.join("data.bin"), b"\xff").expect("write");
        create_symlink_auto("real/a.sh", &repo.join("link.sh"), false).expect("symlink");
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "more"]);
        create_symlink_auto("real", &repo.join("out"), true).expect("symlink");
        for rel in ["gone.sh", "sub"] {
            fs::remove_file(repo.join(rel)).expect("remove");
        }
        fs::create_dir(repo.join("sub")).expect("mkdir");
        let rules = load_rules(&repo).expect("rules");
        fs::remove_file(repo.join(RULES_REL)).expect("remove");
        let snapshot = capture_surface_snapshot(&repo).expect("snapshot");
        let table =
            compile_substitution_table(&source(), &source(), &rules, &snapshot, Some(&repo))
                .expect("table");
        for require_clean in [true, false] {
            assert_problems(
                &preflight_self_removal(&repo, &rules, &table, true, require_clean)
                    .expect("preflight"),
                &[
                    &["data.bin", "UTF-8"],
                    &["gone.sh", "does not exist"],
                    &["link.sh", "symlink"],
                    &["out/a.sh", "symlink"],
                    &["sub", "not a regular file"],
                    &[RULES_REL, "does not exist"],
                ],
            );
        }
    }

    #[test]
    fn preflight_reports_missing_markers_unless_already_removed() {
        let (_td, repo) = template(
            "[self_remove]\nblocks = [\"Justfile\"]\n",
            &[("Justfile", "a\n")],
        );
        assert_problems(
            &preflight(&repo, &source(), "at", false, true),
            &[&["Justfile", "no `press:template-only start`"]],
        );
        assert_problems(&preflight(&repo, &source(), "at", true, true), &[]);
    }

    #[test]
    fn preflight_reports_bad_markers() {
        let (_td, repo) = template(
            "[self_remove]\nblocks = [\"Justfile\"]\n",
            &[("Justfile", "a\n# press:template-only start\n")],
        );
        for already_removed in [false, true] {
            assert_problems(
                &preflight(&repo, &source(), "at", already_removed, true),
                &[&["Justfile", "line 2", "has no `press:template-only end`"]],
            );
        }
    }

    #[test]
    fn preflight_reports_names_that_rewrite_markers() {
        let named = |app: &str| Identity {
            app_name: app.to_owned(),
            ..source()
        };
        let rules = "[self_remove]\nblocks = [\"Justfile\"]\n";
        let (_td, repo) = template(rules, &[("Justfile", BLOCK)]);
        for require_clean in [true, false] {
            assert_problems(
                &preflight(&repo, &named("press"), "at", false, require_clean),
                &[&["Justfile", "line 2", "`# press:template-only start`"]],
            );
            assert_problems(
                &preflight(&repo, &named("acmectl"), "at", false, require_clean),
                &[],
            );
        }

        // Nothing is rewritten in an excluded file, or where `keep_names` protects the marker.
        for exception in [
            "extra_exclude_files = [\"Justfile\"]",
            "keep_names = [\"press:template-only\"]",
        ] {
            write(&repo, RULES_REL, &format!("[rules]\n{exception}\n{rules}"));
            assert_problems(&preflight(&repo, &named("press"), "at", false, false), &[]);
        }
    }

    #[test]
    fn preflight_reports_names_that_create_markers() {
        let text = format!("# dw:template-only start\nkeep\n# dw:template-only end\n{BLOCK}");
        let (_td, repo) = template(
            "[self_remove]\nblocks = [\"Justfile\"]\n",
            &[("Justfile", &text)],
        );
        assert_problems(
            &preflight(&repo, &source(), "press", false, true),
            &[&["Justfile", "line 1", "`# dw:template-only start`"]],
        );
        assert_problems(&preflight(&repo, &source(), "at", false, true), &[]);
    }

    #[test]
    fn preflight_reports_visibility_inputs() {
        let (_td, repo) = template(
            "[rules]\nextra_exclude_files = [\"NOTES\"]\n\
             [self_remove]\nfiles = [\"tools/a\", \"tools/b\"]\nblocks = [\"tools/c\"]\n\
             [[reset]]\nfile = \"NOTES\"\nstub_file = \"press/stubs/notes\"\n",
            &[
                ("NOTES", "notes\n"),
                ("press/stubs/notes", "*.log\n"),
                ("tools/a", "*.log\n"),
                ("tools/b", "*.log\n"),
                ("tools/c", BLOCK),
            ],
        );
        for rel in ["tools/a", "tools/c", "press/stubs/notes"] {
            git(&repo, &["config", "core.excludesFile", rel]);
            for require_clean in [true, false] {
                assert_problems(
                    &preflight(&repo, &source(), "at", false, require_clean),
                    &[&[rel, "core_excludes_file"]],
                );
            }
        }
    }

    #[test]
    fn apply_block_cuts_follows_renames_and_keeps_mode() {
        let (_td, repo) = template(
            "[self_remove]\nblocks = [\"plain.sh\", \"src/demo_widget/run.sh\"]\n",
            &[("plain.sh", "a\n"), ("src/acme_tool/run.sh", BLOCK)],
        );
        let path = repo.join("src/acme_tool/run.sh");
        #[cfg(unix)]
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod");
        let rules = load_rules(&repo).expect("rules");
        let renamed = BTreeMap::from([("src/demo_widget".to_owned(), "src/acme_tool".to_owned())]);
        let changed =
            apply_block_cuts(&repo, &rules, &renamed, FsyncPolicy::SkipSync).expect("cut");
        assert_eq!(changed, ["src/acme_tool/run.sh"]);
        assert_eq!(fs::read_to_string(&path).expect("read"), "a\nb\n");
        assert_eq!(
            fs::read_to_string(repo.join("plain.sh")).expect("read"),
            "a\n"
        );
        #[cfg(unix)]
        assert_eq!(
            fs::metadata(&path).expect("stat").permissions().mode() & 0o7777,
            0o755
        );
    }

    #[test]
    fn apply_block_cuts_refuses_unsafe_files() {
        let (_td, repo) = template("", &[("real/a.sh", BLOCK), ("bad.sh", BLOCK)]);
        create_symlink_auto("real", &repo.join("out"), true).expect("symlink");
        create_symlink_auto("real/a.sh", &repo.join("link.sh"), false).expect("symlink");
        fs::write(repo.join("data.bin"), b"\xff").expect("write");
        write(&repo, "bad.sh", "# press:template-only end\n");
        let mut rules = load_rules(&repo).expect("rules");
        for (rel, expected) in [
            ("out/a.sh", "symlink"),
            ("link.sh", "symlink"),
            ("gone.sh", "gone.sh"),
            ("data.bin", "data.bin is not UTF-8 text"),
            ("bad.sh", "bad.sh: line 1"),
        ] {
            rules.self_remove.blocks = vec![rel.to_owned()];
            let error = apply_block_cuts(&repo, &rules, &BTreeMap::new(), FsyncPolicy::SkipSync)
                .expect_err(rel);
            assert!(error.to_string().contains(expected), "{error}");
        }
        assert_eq!(
            fs::read_to_string(repo.join("real/a.sh")).expect("read"),
            BLOCK
        );
    }

    /// Delete the press files as they are now.
    fn delete_unchanged(
        repo: &Path,
        rules: &super::Rules,
        renamed: &BTreeMap<String, String>,
    ) -> Result<ControlRemoval, super::SubstitutionError> {
        let before = read_press_files(repo, rules, renamed)?;
        delete_press_files(repo, rules, renamed, &before)
    }

    fn delete(repo: &Path) -> ControlRemoval {
        let rules = load_rules(repo).expect("rules");
        delete_unchanged(repo, &rules, &BTreeMap::new()).expect("delete")
    }

    #[test]
    fn delete_press_files_keeps_source_and_receipt() {
        let rules = "[rules]\nextra_exclude_files = [\"A\", \"B\"]\n\
                     [[reset]]\nfile = \"A\"\nstub_file = \"press/stubs/a\"\n\
                     [[reset]]\nfile = \"B\"\nstub_file = \"press/stubs/docs/b\"\n";
        let files = [
            ("A", "a\n"),
            ("B", "b\n"),
            ("press/press-receipt.toml", "x = 1\n"),
            ("press/press-source.toml", "x = 1\n"),
            ("press/stubs/a", "a\n"),
            ("press/stubs/docs/b", "b\n"),
        ];
        let (_td, repo) = template(rules, &files);
        let removal = delete(&repo);
        assert_eq!(
            removal.deleted,
            [RULES_REL, "press/stubs/a", "press/stubs/docs/b"]
        );
        assert_eq!(removal.failed, []);
        let mut left: Vec<_> = fs::read_dir(repo.join("press"))
            .expect("read dir")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        left.sort();
        assert_eq!(left, ["press-receipt.toml", "press-source.toml"]);

        let (_td, repo) = template(rules, &files);
        write(&repo, "press/stubs/mine", "mine\n");
        assert_eq!(delete(&repo).failed, []);
        assert!(repo.join("press/stubs/mine").is_file());
        assert!(!repo.join("press/stubs/a").exists());
    }

    #[test]
    fn delete_press_files_keeps_a_file_that_changed() {
        let (_td, repo) = template(
            STUB_RULES,
            &[("NOTES", "notes\n"), ("press/stubs/notes", "clean\n")],
        );
        let (rules, renamed) = (load_rules(&repo).expect("rules"), BTreeMap::new());
        let before = read_press_files(&repo, &rules, &renamed).expect("read");
        assert!(changed_press_files(&repo, &before).is_empty());
        write(&repo, "press/stubs/notes", "mine\n");
        assert_eq!(changed_press_files(&repo, &before), ["press/stubs/notes"]);
        let removal = delete_press_files(&repo, &rules, &renamed, &before).expect("delete");
        assert_eq!(removal.deleted, [RULES_REL]);
        let why = "changed while press was running";
        assert_eq!(removal.failed.len(), 1);
        assert_eq!(removal.failed[0].0, "press/stubs/notes");
        assert!(removal.failed[0].1.contains(why), "{:?}", removal.failed);
        assert!(repo.join("press/stubs/notes").is_file());
        // The rules file is gone now.
        assert_eq!(changed_press_files(&repo, &before).len(), 2);
    }

    #[test]
    fn delete_press_files_without_rules_deletes_nothing() {
        let (_td, repo) = template("", &[("a.sh", "a\n")]);
        fs::remove_file(repo.join(RULES_REL)).expect("remove");
        let removal = delete(&repo);
        assert_eq!((removal.deleted, removal.failed), (vec![], vec![]));
    }

    #[test]
    fn delete_press_files_deletes_a_stub_that_was_cut() {
        let (_td, repo) = template(
            "[rules]\nextra_exclude_files = [\"NOTES\"]\n\
             [self_remove]\nfiles = [\"src/demo_widget/notes\"]\n\
             [[reset]]\nfile = \"NOTES\"\nstub_file = \"src/demo_widget/notes\"\n",
            &[("NOTES", "notes\n"), ("src/acme_tool/notes", BLOCK)],
        );
        let mut rules = load_rules(&repo).expect("rules");
        rules.self_remove.blocks = rules.self_remove.stubs.clone();
        let renamed = BTreeMap::from([("src/demo_widget".to_owned(), "src/acme_tool".to_owned())]);
        apply_block_cuts(&repo, &rules, &renamed, FsyncPolicy::SkipSync).expect("cut");
        let removal = delete_unchanged(&repo, &rules, &renamed).expect("delete");
        assert_eq!(removal.deleted, [RULES_REL, "src/acme_tool/notes"]);
        assert_eq!(removal.failed, []);
        assert!(repo.join("src/acme_tool").is_dir());
    }

    #[test]
    fn delete_press_files_accepts_two_spellings_of_one_stub() {
        let (_td, repo) = template("", &[("press/stubs/a", "a\n")]);
        let one_file = repo.join("press/stubs/A").exists();
        let mut rules = load_rules(&repo).expect("rules");
        rules.self_remove.stubs = ["press/stubs/a", "press/stubs/A"].map(str::to_owned).into();
        let removal = delete_unchanged(&repo, &rules, &BTreeMap::new()).expect("delete");
        assert_eq!(removal.deleted, [RULES_REL, "press/stubs/a"]);
        // Where case matters, the second spelling is a missing file.
        assert_eq!(removal.failed.is_empty(), one_file, "{:?}", removal.failed);
        assert!(!repo.join("press/stubs").exists());
    }

    #[test]
    fn delete_press_files_refuses_symlinks_and_reports_missing_files() {
        let (_td, repo) = template("", &[("a.sh", "a\n")]);
        let outside = TempDir::new().expect("tempdir");
        write(outside.path(), "notes", "keep\n");
        fs::create_dir(repo.join("press/stubs")).expect("mkdir");
        create_symlink_auto(outside.path(), &repo.join("press/stubs/out"), true).expect("symlink");
        fs::create_dir(repo.join("press/stubs/dir")).expect("mkdir");
        let mut rules = load_rules(&repo).expect("rules");
        rules.self_remove.stubs = ["out/notes", "gone", "dir"]
            .map(|name| format!("press/stubs/{name}"))
            .into();
        let removal = delete_unchanged(&repo, &rules, &BTreeMap::new()).expect("delete");
        assert_eq!(removal.deleted, [RULES_REL]);
        for ((path, reason), (expected, why)) in removal.failed.iter().zip([
            ("press/stubs/out/notes", "outside root"),
            ("press/stubs/gone", "does not exist"),
            ("press/stubs/dir", "not a regular file"),
        ]) {
            assert_eq!(path, expected);
            assert!(reason.contains(why), "{reason}");
        }
        assert_eq!(removal.failed.len(), 3);
        assert!(outside.path().join("notes").is_file());
        assert!(repo.join("press/stubs/dir").is_dir());
    }

    #[test]
    fn a_rename_cycle_changes_nothing() {
        let (_td, repo) = template(STUB_RULES, &[("Justfile", BLOCK), ("NOTES", "notes\n")]);
        let mut rules = load_rules(&repo).expect("rules");
        rules.self_remove.stubs = vec!["Justfile".to_owned()];
        let cycle = BTreeMap::from([
            ("Justfile".to_owned(), "NOTES".to_owned()),
            ("NOTES".to_owned(), "Justfile".to_owned()),
        ]);
        apply_block_cuts(&repo, &rules, &cycle, FsyncPolicy::SkipSync).expect_err("cycle");
        delete_unchanged(&repo, &rules, &cycle).expect_err("cycle");
        assert!(repo.join(RULES_REL).is_file());
        assert!(repo.join("Justfile").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn delete_press_files_continues_after_failure() {
        let (_td, repo) = template(
            STUB_RULES,
            &[("NOTES", "notes\n"), ("press/stubs/notes", "clean\n")],
        );
        let stubs = repo.join("press/stubs");
        fs::set_permissions(&stubs, fs::Permissions::from_mode(0o555)).expect("chmod");
        let removal = delete(&repo);
        fs::set_permissions(&stubs, fs::Permissions::from_mode(0o755)).expect("chmod");
        assert_eq!(removal.deleted, [RULES_REL]);
        assert_eq!(removal.failed.len(), 1);
        assert_eq!(removal.failed[0].0, "press/stubs/notes");
        assert!(stubs.join("notes").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn delete_press_files_reports_an_empty_folder_it_cannot_delete() {
        let (_td, repo) = template("", &[("a.sh", "a\n")]);
        fs::create_dir(repo.join("press/stubs")).expect("mkdir");
        let press = repo.join("press");
        fs::set_permissions(&press, fs::Permissions::from_mode(0o555)).expect("chmod");
        let removal = delete(&repo);
        fs::set_permissions(&press, fs::Permissions::from_mode(0o755)).expect("chmod");
        let failed: Vec<&str> = removal
            .failed
            .iter()
            .map(|(path, _)| path.as_str())
            .collect();
        assert_eq!(failed, [RULES_REL, "press/stubs"]);
    }
}
