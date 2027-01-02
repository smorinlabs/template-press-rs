//! Find the commands of `[[edit]]` and `[[regenerate]]` rules that use a file of
//! `[self_remove] files`. These files are deleted before the commands run.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde::Serialize;

use super::clean::py_repr;
use super::identity::ValidationError;
use super::pathing::{posix_basename, posix_normpath, translate_path};
use super::rules::{Rules, alias_component, control_alias_key};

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
    let mut paths = words_in(&text);
    // A quoted path may contain spaces.
    paths.extend(text.split(['\'', '"']).map(str::to_owned));
    paths.push(text);
    paths
}

/// The words of `text` that may be paths in the repository.
fn words_in(text: &str) -> Vec<String> {
    let mut words = Vec::new();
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
            words.push(path.to_owned());
        }
        before = piece.chars().next_back();
    }
    words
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

/// The renames from the new path to the old one.
fn reversed(renamed: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    renamed
        .iter()
        .map(|(old, new)| (new.clone(), old.clone()))
        .collect()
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
    let original = reversed(renamed);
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

/// A command that probably needs a file of `[self_remove] files`, although no path shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CommandWarning {
    /// The kind of the rule: `edit` or `regenerate`.
    pub rule: &'static str,
    /// The file or folder that the rule writes.
    pub file: String,
    /// The argument of the command.
    pub argument: String,
    /// The listed file.
    pub listed_file: String,
}

impl std::fmt::Display for CommandWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            rule, listed_file, ..
        } = self;
        write!(
            f,
            "[[{rule}]] command for {}: argument {} may need {listed_file}, which [self_remove] \
             files deletes before the command runs. press rebrand may then fail after it has \
             changed files. Keep {listed_file} out of [self_remove] files, or change the command.",
            py_repr(&self.file),
            py_repr(&self.argument)
        )
    }
}

/// The file at `path`, before or after the renames, if it exists in `target`.
fn existing_file(target: &Path, path: &str, original: &BTreeMap<String, String>) -> Option<String> {
    let before_rename = translate_path(&posix_normpath(path), original).ok()?;
    [path, &before_rename]
        .into_iter()
        .filter_map(|path| follow_links(target, path))
        .find(|file| target.join(file).is_file())
}

/// Whether `text` has the name of `listed` as a word that does not name another existing file.
fn has_file_name(
    target: &Path,
    text: &str,
    listed: &[String; 2],
    original: &BTreeMap<String, String>,
) -> bool {
    let words = words_in(&text.replace('\\', "/"));
    let names = listed
        .each_ref()
        .map(|file| alias_component(posix_basename(file)));
    words
        .iter()
        .filter(|word| names.contains(&alias_component(posix_basename(word))))
        .any(|word| {
            // `cd folder && ./file` names `folder/file`.
            let folders = words.iter().map(|folder| format!("{folder}/{word}"));
            let found: Vec<String> = std::iter::once(word.clone())
                .chain(folders)
                .filter_map(|path| existing_file(target, &path, original))
                .collect();
            found.is_empty() || found.contains(&listed[0])
        })
}

/// The names under which Python runs the file at `path` with `-m`.
fn module_names(path: &str) -> Vec<String> {
    let Some(path) = path.strip_suffix(".py") else {
        return Vec::new();
    };
    let path = path.strip_suffix("/__main__").unwrap_or(path);
    [Some(path), path.strip_prefix("src/")]
        .into_iter()
        .flatten()
        .map(|path| path.replace('/', "."))
        .collect()
}

/// The module that `python -m` runs in the argument at `index` of `command`.
fn modules_in(command: &[String], index: usize) -> Vec<&str> {
    let argument = command[index].as_str();
    let mut modules = Vec::new();
    if index > 0 && command[index - 1] == "-m" {
        modules.push(argument);
    }
    let mut after_flag = false;
    for piece in argument.split_inclusive(is_separator) {
        let word = piece.strip_suffix(is_separator).unwrap_or(piece);
        // A quote may open between `-m ` and the name.
        if word.is_empty() {
            continue;
        }
        if after_flag {
            modules.push(word);
        }
        after_flag = word == "-m" && piece.ends_with(char::is_whitespace);
    }
    modules
}

/// Find the commands that probably need a listed file, although [`listed_command_problems`] accepts
/// them. `renamed` holds the planned renames.
///
/// An argument counts if it has the name of a listed file, or if it runs a listed Python module with
/// `-m`.
///
/// # Errors
///
/// Returns [`ValidationError`] if `renamed` has a cycle.
pub fn listed_command_warnings(
    target: &Path,
    rules: &Rules,
    renamed: &BTreeMap<String, String>,
) -> Result<Vec<CommandWarning>, ValidationError> {
    let original = reversed(renamed);
    let mut warnings = Vec::new();
    for listed_file in &rules.self_remove.files {
        let paths = [listed_file.clone(), translate_path(listed_file, renamed)?];
        let modules: Vec<String> = paths.iter().flat_map(|path| module_names(path)).collect();
        for (rule, file, command) in commands(rules) {
            for (index, argument) in command.iter().enumerate() {
                // A program without a folder is looked up in `PATH`, not in the repository.
                let in_path = index == 0 && !argument.contains(['/', '\\']);
                let runs_module = || {
                    let found = modules_in(command, index);
                    found.iter().any(|m| modules.iter().any(|name| name == m))
                };
                if in_path || !(has_file_name(target, argument, &paths, &original) || runs_module())
                {
                    continue;
                }
                let warning = CommandWarning {
                    rule,
                    file: file.to_owned(),
                    argument: argument.clone(),
                    listed_file: listed_file.clone(),
                };
                if !warnings.contains(&warning) {
                    warnings.push(warning);
                }
            }
        }
    }
    Ok(warnings)
}
