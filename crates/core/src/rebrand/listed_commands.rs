//! Find the commands of `[[edit]]` and `[[regenerate]]` rules that use a file of
//! `[self_remove] files` or `[[remove]]`. These files are deleted before the commands run.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde::Serialize;

use super::clean::py_repr;
use super::identity::ValidationError;
use super::pathing::{posix_basename, posix_dirname, posix_normpath, translate_path};
use super::removal_types::RemovalPlan;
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

/// How a script uses a path. Only `[[remove]]` needs this, because its files may come back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Use {
    /// The script needs the path, or it is not clear what it does.
    Needed,
    /// The script checks whether the path exists, or deletes it.
    Checked,
    /// The script writes the file, and its folder must exist.
    Written,
    /// The script makes the path, or has made it before.
    Made,
}

/// A word of an argument that may be a path in the repository.
#[derive(Debug)]
struct Word {
    /// The path from the root of the repository, as far as the text shows it.
    path: String,
    /// The path as written, seen from `folder`.
    written: String,
    /// The folder that an earlier `cd` in the same text went to. Empty for the root.
    folder: String,
    /// Whether the word is the folder of a `cd`.
    is_cd: bool,
    used: Use,
}

impl Word {
    /// The full path of the word in the folder where it is used.
    fn in_folder(&self) -> String {
        posix_normpath(&format!("./{}/{}", self.folder, self.written))
    }
}

/// What a script does with the operands of `command`.
fn use_by(command: &str) -> Use {
    match command {
        "mkdir" | "md" => Use::Made,
        "touch" | "tee" => Use::Written,
        "test" | "[" | "rm" | "del" => Use::Checked,
        _ => Use::Needed,
    }
}

/// The state of [`words_in`] between two words.
#[derive(Default)]
struct Script {
    words: Vec<Word>,
    folder: String,
    command: String,
    previous: String,
    /// The operands of the current command, as indexes of `words`.
    operands: Vec<usize>,
    redirected: bool,
    /// The open brackets and quotes, with the folder before each and the number of words in it.
    open: Vec<(char, String, usize)>,
}

impl Script {
    /// The last operand of a copy is the file that it writes.
    fn end_command(&mut self) {
        if matches!(&*self.command, "cp" | "mv" | "copy" | "move")
            && let [_, .., last] = self.operands[..]
        {
            self.words[last].used = Use::Written;
        }
        self.command.clear();
        self.previous.clear();
        self.operands.clear();
    }

    /// A `cd` in brackets or in a quoted script has no effect after it.
    fn close(&mut self, bracket: char) {
        if let Some((_, folder, words)) = self.open.pop_if(|(open, ..)| *open == bracket)
            && (bracket == '(' || words > 1)
        {
            self.folder = folder;
        }
    }

    fn separator(&mut self, c: char, after_word: bool) {
        match c {
            '>' => self.redirected = true,
            ';' | '|' | '\n' => self.end_command(),
            '&' if !self.redirected => self.end_command(),
            '[' if !after_word => "[".clone_into(&mut self.command),
            '(' => {
                self.end_command();
                self.open.push((c, self.folder.clone(), 0));
            }
            ')' => {
                self.end_command();
                self.close('(');
            }
            '\'' | '"' if self.open.last().is_some_and(|(open, ..)| *open == c) => self.close(c),
            '\'' | '"' => {
                // `sh -c "cp a b"`
                if self.previous == "-c" {
                    self.end_command();
                }
                self.open.push((c, self.folder.clone(), 0));
            }
            _ => {}
        }
    }

    fn word(&mut self, text: &str, path: Option<&str>, from: &str) {
        let is_cd = matches!(&*self.previous, "cd" | "pushd");
        if let Some(path) = path {
            if !text.starts_with('-') && !self.command.is_empty() && !self.redirected {
                self.operands.push(self.words.len());
            }
            self.words.push(Word {
                path: from.to_owned(),
                written: path.to_owned(),
                folder: self.folder.clone(),
                is_cd,
                used: if self.redirected {
                    Use::Written
                } else {
                    use_by(&self.command)
                },
            });
        }
        if is_cd {
            let folder = posix_normpath(&format!("./{}/{text}", self.folder));
            // `cd "$HOME"`, `cd -`, and folders outside the repository are unknown.
            let known = !text.starts_with(['/', '$', '%', '~', '-']) && !folder.starts_with("..");
            self.folder = if known && folder != "." {
                folder
            } else {
                String::new()
            };
        }
        if self.command.is_empty() {
            text.clone_into(&mut self.command);
        }
        text.clone_into(&mut self.previous);
        self.redirected = false;
        for (_, _, words) in &mut self.open {
            *words += 1;
        }
    }
}

/// The words of `text` that may be paths in the repository.
fn words_in(text: &str) -> Vec<Word> {
    let mut script = Script::default();
    let mut before = None;
    for piece in text.split_inclusive(is_separator) {
        let end = piece.chars().next_back().filter(|c| is_separator(*c));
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
        if !word.is_empty() {
            let mut from_root = path.unwrap_or_default();
            // Part of a script may run in another folder.
            while word.len() < text.len()
                && let Some(rest) = from_root.strip_prefix("../")
            {
                from_root = rest;
            }
            script.word(word, path, from_root);
        }
        if let Some(end) = end {
            script.separator(end, !word.is_empty());
        }
        before = piece.chars().next_back();
    }
    script.end_command();
    resolve_uses(&mut script.words);
    script.words
}

/// A path that the script has made or checked before is not needed in the same way later.
fn resolve_uses(words: &mut [Word]) {
    let mut made: BTreeSet<String> = BTreeSet::new();
    let mut checked: BTreeSet<String> = BTreeSet::new();
    for word in words {
        let path = control_alias_key(&word.in_folder());
        let folder = posix_dirname(&path);
        if word.used == Use::Made {
            // `mkdir -p` makes the folders above too.
            made.extend(
                path.match_indices('/')
                    .map(|(end, _)| path[..end].to_owned()),
            );
        }
        let in_new_folder = made.iter().any(|made| is_below(folder, made));
        match word.used {
            Use::Needed if made.contains(&path) => word.used = Use::Made,
            Use::Needed if in_new_folder || checked.contains(&path) => word.used = Use::Checked,
            Use::Written if in_new_folder => word.used = Use::Made,
            _ => {}
        }
        match word.used {
            Use::Written | Use::Made => {
                made.insert(path);
            }
            Use::Checked => {
                checked.insert(path);
            }
            Use::Needed => {}
        }
    }
}

/// Whether `path` is `folder` or a path in it.
fn is_below(path: &str, folder: &str) -> bool {
    path.strip_prefix(folder)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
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

/// The files that `path` names, directly or through links, as alias keys.
fn reached_files(
    target: &Path,
    path: &str,
    is_program: bool,
    original: &BTreeMap<String, String>,
) -> BTreeSet<String> {
    let normal = posix_normpath(path);
    let mut reached = BTreeSet::from([control_alias_key(&normal)]);
    // A program without a folder is looked up in `PATH`, not in the repository.
    if is_program && !path.contains('/') {
        return reached;
    }
    // The links are still at their paths from before the renames.
    let before_rename = translate_path(&normal, original).ok();
    for path in [Some(path), before_rename.as_deref()].into_iter().flatten() {
        reached.extend(follow_links(target, path).map(|file| control_alias_key(&file)));
    }
    reached
}

/// The table that deletes a file before the commands run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemovedBy {
    SelfRemove,
    Remove,
}

/// A file, or a folder with all its files, that a press deletes.
struct Removed<'a> {
    path: &'a str,
    /// The path before and after the renames.
    keys: [String; 2],
    is_folder: bool,
    by: RemovedBy,
}

impl<'a> Removed<'a> {
    fn new(
        path: &'a str,
        is_folder: bool,
        by: RemovedBy,
        renamed: &BTreeMap<String, String>,
    ) -> Result<Self, ValidationError> {
        let current = translate_path(path, renamed)?;
        Ok(Self {
            path,
            keys: [control_alias_key(path), control_alias_key(&current)],
            is_folder,
            by,
        })
    }

    fn contains(&self, key: &str) -> bool {
        self.keys
            .iter()
            .any(|own| own == key || (self.is_folder && is_below(key, own)))
    }

    /// Whether the command fails without this file, if `word` names it.
    fn is_needed_by(&self, word: &Word, is_whole: bool) -> bool {
        if self.by == RemovedBy::SelfRemove || is_whole {
            return true;
        }
        match word.used {
            // The name of a folder can be any other word in a script.
            Use::Needed => !self.is_folder || word.is_cd || word.written.contains('/'),
            // The folder of the file is gone too.
            Use::Written => {
                self.is_folder && !self.keys.contains(&control_alias_key(&word.in_folder()))
            }
            Use::Checked | Use::Made => false,
        }
    }
}

/// The entries of `removed` that an argument needs.
fn needed_files<'a>(
    target: &Path,
    argument: &str,
    is_program: bool,
    removed: &'a [Removed<'a>],
    original: &BTreeMap<String, String>,
) -> Vec<&'a Removed<'a>> {
    let text = argument.replace('\\', "/");
    let mut needed = vec![false; removed.len()];
    let mut mark = |path: &str, is_needed: &dyn Fn(&Removed<'_>) -> bool| {
        let reached = reached_files(target, path, is_program, original);
        for (entry, needed) in removed.iter().zip(&mut needed) {
            *needed |= is_needed(entry) && reached.iter().any(|key| entry.contains(key));
        }
    };
    for word in words_in(&text) {
        let is_whole = word.written == text;
        // After `cd folder`, the path names `folder/path` if that file exists and stays.
        let stays = !word.folder.is_empty()
            && existing_file(target, &word.in_folder(), original).is_some_and(|file| {
                let key = control_alias_key(&file);
                !removed.iter().any(|entry| entry.contains(&key))
            });
        if !stays {
            mark(&word.path, &|entry| entry.is_needed_by(&word, is_whole));
        }
    }
    // A quoted path may contain spaces.
    let quoted = text.split(['\'', '"']).filter(|t| t.contains(is_separator));
    for path in quoted.chain([&*text]) {
        mark(path, &|_| true);
    }
    removed
        .iter()
        .zip(needed)
        .filter_map(|(entry, needed)| needed.then_some(entry))
        .collect()
}

/// One message for each argument that needs an entry of `removed`, or a link to it. Only the text
/// of an argument is searched, not what the command does.
fn command_problems(
    target: &Path,
    rules: &Rules,
    removed: &[Removed<'_>],
    renamed: &BTreeMap<String, String>,
) -> Vec<String> {
    let original = reversed(renamed);
    let mut problems = Vec::new();
    for (kind, output, command) in commands(rules) {
        for (index, argument) in command.iter().enumerate() {
            for entry in needed_files(target, argument, index == 0, removed, &original) {
                let file = entry.path;
                let (output, argument) = (py_repr(output), py_repr(argument));
                let (slash, table, fix) = match (entry.by, entry.is_folder) {
                    (RemovedBy::SelfRemove, _) => {
                        ("", "[self_remove] files", "keep the file out of the list")
                    }
                    (RemovedBy::Remove, false) => ("", "[[remove]]", "keep the file"),
                    (RemovedBy::Remove, true) => ("/", "[[remove]]", "keep the folder"),
                };
                let problem = format!(
                    "[[{kind}]] command for {output}: argument {argument} uses {file}{slash}, which \
                     {table} deletes before the command runs \u{2014} change the command, or {fix}"
                );
                if !problems.contains(&problem) {
                    problems.push(problem);
                }
            }
        }
    }
    problems
}

/// One message for each argument that names a file of `[self_remove] files`, at its path before or
/// after `renamed`, or a link to it.
///
/// # Errors
///
/// Returns [`ValidationError`] if `renamed` has a cycle.
pub(super) fn listed_command_problems(
    target: &Path,
    rules: &Rules,
    renamed: &BTreeMap<String, String>,
) -> Result<Vec<String>, ValidationError> {
    let files = rules.self_remove.files.iter();
    let removed = files
        .map(|file| Removed::new(file, false, RemovedBy::SelfRemove, renamed))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(command_problems(target, rules, &removed, renamed))
}

/// One message for each argument that needs a file or folder of `plan`, which has only `[[remove]]`
/// rules.
///
/// # Errors
///
/// Returns [`ValidationError`] if `renamed` has a cycle.
pub(super) fn removed_command_problems(
    target: &Path,
    rules: &Rules,
    plan: &RemovalPlan,
    renamed: &BTreeMap<String, String>,
) -> Result<Vec<String>, ValidationError> {
    let files = plan.files.iter().map(|file| (&file.current_file, false));
    let folders = plan.directories.iter().map(|dir| (&dir.current_dir, true));
    let removed = files
        .chain(folders)
        .map(|(path, is_folder)| Removed::new(path, is_folder, RemovedBy::Remove, renamed))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(command_problems(target, rules, &removed, renamed))
}

/// A command that probably needs a file that a press deletes, although no path shows it.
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
    /// The table that deletes the file, if it is not `[self_remove]`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub table: Option<&'static str>,
}

impl std::fmt::Display for CommandWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            rule, listed_file, ..
        } = self;
        let table = self.table.unwrap_or("[self_remove] files");
        write!(
            f,
            "[[{rule}]] command for {}: argument {} may need {listed_file}, which {table} deletes \
             before the command runs. press rebrand may then fail after it has changed files. Keep \
             {listed_file} out of {table}, or change the command.",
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

/// Whether `words` has the name of `listed` as a word that does not name another existing file.
fn has_file_name(
    target: &Path,
    words: &[Word],
    listed: &[String; 2],
    original: &BTreeMap<String, String>,
    by: RemovedBy,
) -> bool {
    let names = listed
        .each_ref()
        .map(|file| alias_component(posix_basename(file)));
    words
        .iter()
        .filter(|word| names.contains(&alias_component(posix_basename(&word.path))))
        .filter(|word| {
            by == RemovedBy::SelfRemove || matches!(word.used, Use::Needed | Use::Checked)
        })
        .filter(|word| {
            // After `cd folder`, the path names `folder/path` if that file exists.
            let file = existing_file(target, &word.in_folder(), original);
            word.folder.is_empty() || file.is_none_or(|file| file == listed[0])
        })
        .any(|Word { path: word, .. }| {
            // `cd folder && ./file` names `folder/file`.
            let folders = words.iter().map(|folder| format!("{}/{word}", folder.path));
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

/// Find the commands that probably need a listed file, although `listed_command_problems` accepts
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
    let files = rules.self_remove.files.iter().map(String::as_str);
    command_warnings(target, rules, files, RemovedBy::SelfRemove, renamed)
}

/// Like [`listed_command_warnings`], for the files of `plan`, which has only `[[remove]]` rules.
pub(super) fn removed_command_warnings(
    target: &Path,
    rules: &Rules,
    plan: &RemovalPlan,
    renamed: &BTreeMap<String, String>,
) -> Result<Vec<CommandWarning>, ValidationError> {
    // A file that an earlier press removed is not needed any more.
    let files = plan.members().into_iter().filter(|file| !file.missing_ok);
    let files = files.map(|file| &*file.current_file);
    let mut warnings = command_warnings(target, rules, files, RemovedBy::Remove, renamed)?;
    for folder in plan
        .directories
        .iter()
        .filter(|dir| !dir.members.is_empty())
    {
        let entry = Removed::new(&folder.current_dir, true, RemovedBy::Remove, renamed)?;
        for (rule, file, command) in commands(rules) {
            for argument in command {
                let words = words_in(&argument.replace('\\', "/"));
                if words.iter().any(|word| {
                    word.used == Use::Needed && entry.keys.contains(&control_alias_key(&word.path))
                }) {
                    warnings.push(CommandWarning {
                        rule,
                        file: file.to_owned(),
                        argument: argument.clone(),
                        listed_file: folder.current_dir.clone(),
                        table: Some("[[remove]]"),
                    });
                }
            }
        }
    }
    Ok(warnings)
}

fn command_warnings<'a>(
    target: &Path,
    rules: &Rules,
    files: impl Iterator<Item = &'a str>,
    by: RemovedBy,
    renamed: &BTreeMap<String, String>,
) -> Result<Vec<CommandWarning>, ValidationError> {
    let original = reversed(renamed);
    let commands: Vec<_> = commands(rules)
        .map(|(rule, file, command)| {
            let words = command.iter().map(|arg| words_in(&arg.replace('\\', "/")));
            (rule, file, command, words.collect::<Vec<_>>())
        })
        .collect();
    let mut warnings = Vec::new();
    for listed_file in files {
        let paths = [
            listed_file.to_owned(),
            translate_path(listed_file, renamed)?,
        ];
        let modules: Vec<String> = paths.iter().flat_map(|path| module_names(path)).collect();
        for &(rule, file, command, ref words) in &commands {
            for (index, argument) in command.iter().enumerate() {
                // A program without a folder is looked up in `PATH`, not in the repository.
                let in_path = index == 0 && !argument.contains(['/', '\\']);
                let runs_module = || {
                    let found = modules_in(command, index);
                    found.iter().any(|m| modules.iter().any(|name| name == m))
                };
                let has_name = || has_file_name(target, &words[index], &paths, &original, by);
                if in_path || !(has_name() || runs_module()) {
                    continue;
                }
                let warning = CommandWarning {
                    rule,
                    file: file.to_owned(),
                    argument: argument.clone(),
                    listed_file: listed_file.to_owned(),
                    table: (by == RemovedBy::Remove).then_some("[[remove]]"),
                };
                if !warnings.contains(&warning) {
                    warnings.push(warning);
                }
            }
        }
    }
    Ok(warnings)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::Path;

    use tempfile::TempDir;

    use super::{
        Rules, listed_command_problems, listed_command_warnings, removed_command_problems,
        removed_command_warnings,
    };
    use crate::rebrand::removal_types::{DirectoryRemoval, RemovalMember, RemovalPlan};
    use crate::rebrand::rules::EditRule;

    const FILES: [&str; 5] = [
        "scripts/gen.sh",
        "packages/web/scripts/gen.sh",
        "notes.txt",
        "old/a.txt",
        "old/run.py",
    ];

    fn project() -> TempDir {
        let dir = TempDir::new().expect("tempdir");
        for file in FILES {
            let path = dir.path().join(file);
            fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            fs::write(path, "x\n").expect("write");
        }
        dir
    }

    fn rules(command: &[&str]) -> Rules {
        let mut rules = Rules::default();
        rules.edit.push(EditRule {
            file: "out.txt".to_owned(),
            command: command.iter().map(|arg| (*arg).to_owned()).collect(),
            env: Vec::new(),
            expect: "x".to_owned(),
        });
        rules
    }

    fn member(file: &str) -> RemovalMember {
        RemovalMember {
            file: file.to_owned(),
            current_file: file.to_owned(),
            reason: "template only".to_owned(),
            source_dir: None,
            missing_ok: false,
        }
    }

    /// A plan that removes the script in the root, `notes.txt`, and the folder `old`.
    fn plan() -> RemovalPlan {
        RemovalPlan {
            files: vec![member("scripts/gen.sh"), member("notes.txt")],
            directories: vec![DirectoryRemoval {
                dir: "old".to_owned(),
                current_dir: "old".to_owned(),
                reason: "template only".to_owned(),
                members: vec![member("old/a.txt"), member("old/run.py")],
            }],
            retained_history: Vec::new(),
        }
    }

    /// The number of problems and warnings for `[[remove]]`.
    fn found(target: &Path, command: &[&str]) -> (usize, usize) {
        let (rules, plan, renamed) = (rules(command), plan(), BTreeMap::new());
        let problems = removed_command_problems(target, &rules, &plan, &renamed).expect("problems");
        let warnings = removed_command_warnings(target, &rules, &plan, &renamed).expect("warnings");
        (problems.len(), warnings.len())
    }

    #[test]
    fn scripts_that_need_a_removed_file_are_problems() {
        let dir = project();
        for script in [
            "sh scripts/gen.sh",
            "cat < notes.txt",
            "cp notes.txt other.txt",
            "cp -r old/a.txt other",
            "python3 old/run.py",
            "ls ./old",
            "cd old && ls",
            "echo new > old/a.txt",
            "mkdir -p old && cd old && cat ../scripts/gen.sh",
            "cat notes.txt && echo new > notes.txt",
            "FILE=notes.txt make",
            "tool --config=notes.txt",
            // The command runs in the root before or after the other folder.
            "sh scripts/gen.sh && cd packages/web && sh scripts/gen.sh",
            "(cd packages/web && ls) && sh scripts/gen.sh",
            "sh -c 'cd packages/web && ls'; sh scripts/gen.sh",
            "ls packages/web; sh scripts/gen.sh",
            "cd packages/web && sh ../../scripts/gen.sh",
            "cd packages/web && cd ../.. && sh scripts/gen.sh",
            "cd $HOME && sh scripts/gen.sh",
            "cd packages && sh scripts/gen.sh",
        ] {
            let (problems, _) = found(dir.path(), &["sh", "-c", script]);
            assert_eq!(problems, 1, "{script}");
        }
        for command in [["sh", "notes.txt"], ["ls", "old"], ["touch", "notes.txt"]] {
            assert_eq!(found(dir.path(), &command).0, 1, "{command:?}");
        }
    }

    #[test]
    fn scripts_that_do_not_need_a_removed_file_are_accepted() {
        let dir = project();
        for script in [
            "echo new > notes.txt",
            "echo new >notes.txt 2>&1 && cat notes.txt",
            "sh -c 'cp other.txt notes.txt' && cat notes.txt",
            "touch notes.txt && cat notes.txt",
            "mkdir -p old/sub && echo new > old/a.txt && cat old/a.txt",
            "cd packages/web && sh scripts/gen.sh",
            "cd 'packages/web' && sh \"scripts/gen.sh\"",
            "(cd packages && cd web && sh ./scripts/gen.sh)",
            "cat scripts/gen.sh.bak packages/web/scripts/gen.sh",
        ] {
            assert_eq!(found(dir.path(), &["sh", "-c", script]), (0, 0), "{script}");
        }
    }

    #[test]
    fn scripts_that_may_need_a_removed_file_are_warnings() {
        let dir = project();
        for script in [
            "cd scripts && sh gen.sh",
            "test -f notes.txt && cat notes.txt",
            "[ -f notes.txt ] && cat notes.txt",
            "rm notes.txt",
            "python3 -m old.run",
            "echo old",
        ] {
            assert_eq!(found(dir.path(), &["sh", "-c", script]), (0, 1), "{script}");
        }
    }

    /// A file of `[self_remove] files` may not come back, so every path to it is a problem.
    #[test]
    fn listed_files_follow_a_cd_too() {
        let dir = project();
        let renamed = BTreeMap::new();
        for (script, problems) in [
            ("cd packages/web && sh scripts/gen.sh", 0),
            (
                "cd packages/web && sh scripts/gen.sh; sh ../../scripts/gen.sh",
                1,
            ),
            ("echo new > scripts/gen.sh", 1),
        ] {
            let mut rules = rules(&["sh", "-c", script]);
            rules.self_remove.files = vec!["scripts/gen.sh".to_owned()];
            let found = listed_command_problems(dir.path(), &rules, &renamed).expect("problems");
            assert_eq!(found.len(), problems, "{script}: {found:?}");
            if problems == 0 {
                let found = listed_command_warnings(dir.path(), &rules, &renamed).expect("warn");
                assert!(found.is_empty(), "{script}: {found:?}");
            }
        }
    }
}
