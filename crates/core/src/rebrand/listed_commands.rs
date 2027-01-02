//! Find the commands of `[[edit]]` and `[[regenerate]]` rules that use a file of
//! `[self_remove] files`. These files are deleted before the commands run.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use super::clean::py_repr;
use super::identity::ValidationError;
use super::pathing::{posix_normpath, translate_path};
use super::rules::{Rules, control_alias_key};

/// More links than this in one path are a loop.
const MAX_LINKS: usize = 40;

/// The kind, the target file, and the command of each rule that runs one.
fn commands(rules: &Rules) -> impl Iterator<Item = (&'static str, &str, &[String])> {
    let edits = rules.edit.iter().map(|r| ("edit", &*r.file, &*r.command));
    let outputs = rules
        .regenerate
        .iter()
        .map(|r| ("regenerate", &*r.file, &*r.command));
    edits.chain(outputs)
}

/// Whether `c` ends a path inside a longer argument, such as a shell script.
fn is_separator(c: char) -> bool {
    c.is_whitespace() || "'\"`;|&<>()[]{},:=".contains(c)
}

/// Every text in `argument` that may be a path in the repository, including all of it.
fn paths_in(argument: &str) -> Vec<String> {
    let text = argument.replace('\\', "/");
    // A quoted path may contain spaces.
    let mut paths: Vec<String> = text.split(['\'', '"']).map(str::to_owned).collect();
    let mut before = None;
    for piece in text.split_inclusive(is_separator) {
        let word = piece.strip_suffix(is_separator).unwrap_or(piece);
        let word = word.strip_prefix('@').unwrap_or(word);
        let path = if word.starts_with(['$', '%']) {
            // `$PWD/file`
            word.split_once('/').map(|(_, path)| path)
        } else if let Some(path) = word.strip_prefix('/') {
            // `$(pwd)/file`, but not `/usr/bin/file`
            matches!(before, Some(')' | '}' | '`' | '"' | '\'')).then_some(path)
        } else {
            Some(word)
        };
        if let Some(mut path) = path {
            // Part of a script may run in another folder.
            while word.len() < text.len()
                && let Some(rest) = path.strip_prefix("../")
            {
                path = rest;
            }
            paths.push(path.to_owned());
        }
        before = piece.chars().next_back();
    }
    paths.push(text);
    paths
}

/// Where `path` leads if it exists in `target`, without leaving `target`.
fn follow_links(target: &Path, path: &str) -> Option<String> {
    if path.starts_with('/') {
        return None;
    }
    let mut todo: Vec<String> = path.split('/').rev().map(str::to_owned).collect();
    let mut current: Vec<String> = Vec::new();
    let mut links = 0;
    while let Some(part) = todo.pop() {
        match part.as_str() {
            "" | "." => continue,
            ".." => {
                current.pop()?;
                continue;
            }
            _ => current.push(part),
        }
        let full = target.join(current.join("/"));
        if !fs::symlink_metadata(&full).ok()?.is_symlink() {
            continue;
        }
        links += 1;
        if links > MAX_LINKS {
            return None;
        }
        let mut to = fs::read_link(&full).ok()?;
        if to.is_absolute() {
            to = to.strip_prefix(target).ok()?.to_path_buf();
            current.clear();
        } else {
            current.pop();
        }
        let to = to.to_str()?;
        let to = if cfg!(windows) {
            to.replace('\\', "/")
        } else {
            to.to_owned()
        };
        todo.extend(to.split('/').rev().map(str::to_owned));
    }
    Some(current.join("/"))
}

/// The files that the paths in an argument name, directly or through links, as alias keys.
fn reached_files(
    target: &Path,
    argument: &str,
    is_program: bool,
    original: &BTreeMap<String, String>,
) -> BTreeSet<String> {
    let mut reached = BTreeSet::new();
    for path in paths_in(argument) {
        let normal = posix_normpath(&path);
        reached.insert(control_alias_key(&normal));
        // A program without a folder is looked up in `PATH`, not in the repository.
        if is_program && !path.contains('/') {
            continue;
        }
        // The links are still at their paths from before the renames.
        let before_rename = translate_path(&normal, original).ok();
        for path in [Some(path), before_rename].into_iter().flatten() {
            reached.extend(follow_links(target, &path).map(|file| control_alias_key(&file)));
        }
    }
    reached
}

/// One message for each argument that names a listed file, at its path before or after `renamed`,
/// or a link to it. Only the text of an argument is searched, not what the command does.
///
/// # Errors
///
/// Returns [`ValidationError`] if `renamed` has a cycle.
pub(super) fn listed_command_problems(
    target: &Path,
    rules: &Rules,
    renamed: &BTreeMap<String, String>,
) -> Result<Vec<String>, ValidationError> {
    let original = renamed.iter().map(|(a, b)| (b.clone(), a.clone()));
    let original: BTreeMap<String, String> = original.collect();
    let mut listed = Vec::new();
    for file in &rules.self_remove.files {
        let current = translate_path(file, renamed)?;
        listed.push((file, [control_alias_key(file), control_alias_key(&current)]));
    }
    let mut problems = Vec::new();
    for (kind, output, command) in commands(rules) {
        for (index, argument) in command.iter().enumerate() {
            let reached = reached_files(target, argument, index == 0, &original);
            for (file, keys) in &listed {
                if !keys.iter().any(|key| reached.contains(key)) {
                    continue;
                }
                let problem = format!(
                    "[[{kind}]] command for {}: argument {} uses {file}, which [self_remove] files \
                     deletes before the command runs \u{2014} change the command, or keep the file \
                     out of the list",
                    py_repr(output),
                    py_repr(argument)
                );
                if !problems.contains(&problem) {
                    problems.push(problem);
                }
            }
        }
    }
    Ok(problems)
}
