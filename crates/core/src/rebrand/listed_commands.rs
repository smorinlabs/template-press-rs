//! Find the commands of `[[edit]]` and `[[regenerate]]` rules that use a file of
//! `[self_remove] files` or `[[remove]]`. These files are deleted before the commands run.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde::Serialize;

use super::clean::py_repr;
use super::identity::ValidationError;
use super::pathing::{
    fnmatch_case, posix_basename, posix_dirname, posix_full_match, posix_normpath, translate_path,
};
use super::removal_types::RemovalPlan;
use super::rules::{Rules, alias_component, control_alias_key};
use super::shell_script::{readable_script, script_uses, shell_of_script, with_hidden};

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

/// How a script uses a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Use {
    /// The script may need the path.
    Needed,
    /// The script writes the file, and its folder must exist.
    Written,
    /// The script makes the path, or has made it before.
    Made,
    /// The command works without the path, and does not make it.
    Optional,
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
        "touch -c" | "rm -f" => Use::Optional,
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
    /// How `<` or `>` uses the next word.
    redirected: Option<Use>,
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

    fn separator(&mut self, c: char) {
        match c {
            '<' => self.redirected = Some(Use::Needed),
            '>' => self.redirected = Some(Use::Written),
            ';' | '|' | '\n' => self.end_command(),
            '&' if self.redirected.is_none() => self.end_command(),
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
            if !text.starts_with('-') && !self.command.is_empty() && self.redirected.is_none() {
                self.operands.push(self.words.len());
            }
            self.words.push(Word {
                path: from.to_owned(),
                written: path.to_owned(),
                folder: self.folder.clone(),
                used: self.redirected.unwrap_or_else(|| use_by(&self.command)),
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
        if let Some(options) = text.strip_prefix('-') {
            let has = |option| !options.starts_with('-') && options.contains(option);
            match &*self.command {
                "touch" if has('c') || text == "--no-create" => self.command.push_str(" -c"),
                "rm" if has('f') || text == "--force" => self.command.push_str(" -f"),
                _ => {}
            }
        }
        text.clone_into(&mut self.previous);
        self.redirected = None;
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
        let word = &*with_hidden(word.strip_prefix('@').unwrap_or(word));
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
            script.separator(end);
        }
        before = piece.chars().next_back();
    }
    script.end_command();
    resolve_uses(&mut script.words);
    script.words
}

/// A path that the script has made before may be there again.
fn resolve_uses(words: &mut [Word]) {
    let mut made: BTreeSet<String> = BTreeSet::new();
    for word in words {
        let path = control_alias_key(&word.in_folder());
        if word.used == Use::Made {
            // `mkdir -p` makes the folders above too.
            made.extend(
                path.match_indices('/')
                    .map(|(end, _)| path[..end].to_owned()),
            );
        }
        let folder = posix_dirname(&path);
        let in_new_folder = made.iter().any(|made| is_below(folder, made));
        if made.contains(&path) || (word.used == Use::Written && in_new_folder) {
            word.used = Use::Made;
        }
        if !matches!(word.used, Use::Needed | Use::Optional) {
            made.insert(path);
        }
    }
}

/// Whether `path` is `folder` or a path in it. The root is `.`, and [`control_alias_key`] makes it
/// empty.
pub(super) fn is_below(path: &str, folder: &str) -> bool {
    let rest = path.strip_prefix(folder);
    matches!(folder, "" | ".") || rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Where `path` leads if it exists in `target`. A path may leave `target` and come back.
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
                if current.pop().is_none() {
                    let real = fs::canonicalize(target.join(path)).ok()?;
                    let inside = real.strip_prefix(fs::canonicalize(target).ok()?).ok()?;
                    let inside = inside.to_str()?;
                    return Some(if cfg!(windows) {
                        inside.replace('\\', "/")
                    } else {
                        inside.to_owned()
                    });
                }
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

impl RemovedBy {
    /// The value of [`CommandWarning::table`].
    fn table(self) -> Option<&'static str> {
        (self == Self::Remove).then_some("[[remove]]")
    }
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

    /// Whether the command may fail without this file, if `word` names it.
    fn may_be_needed_by(&self, word: &Word) -> bool {
        match word.used {
            Use::Optional => false,
            // A listed file may not come back.
            _ if self.by == RemovedBy::SelfRemove => true,
            Use::Needed => true,
            // The folder of the file is gone too.
            Use::Written => {
                self.is_folder && !self.keys.contains(&control_alias_key(&word.in_folder()))
            }
            Use::Made => false,
        }
    }

    fn is_reached(&self, reached: &BTreeSet<String>) -> bool {
        reached.iter().any(|key| self.contains(key))
    }
}

/// The entries of `removed` that the argument at `index` needs: the whole argument names the entry,
/// or a shell script surely needs it. A file of `[self_remove] files` may not come back, so a script
/// may not write it either.
fn needed_files<'a>(
    target: &Path,
    command: &[String],
    index: usize,
    removed: &'a [Removed<'a>],
    original: &BTreeMap<String, String>,
) -> Vec<&'a Removed<'a>> {
    let reach = |path: &String| reached_files(target, path, index == 0, original);
    let whole = reach(&command[index].replace('\\', "/"));
    let uses = script_uses(command, index).unwrap_or_default();
    let needed: Vec<_> = uses.needed.iter().map(reach).collect();
    let written: Vec<_> = uses.written.iter().map(reach).collect();
    let is_used = |entry: &&Removed<'_>| {
        let is_in =
            |paths: &[BTreeSet<String>]| paths.iter().any(|reached| entry.is_reached(reached));
        entry.is_reached(&whole)
            || is_in(&needed)
            || (entry.by == RemovedBy::SelfRemove && is_in(&written))
    };
    removed.iter().filter(is_used).collect()
}

/// The argument at `index` as the search for possible mentions reads it.
fn searched_text(command: &[String], index: usize) -> String {
    if shell_of_script(command, index).is_some() {
        readable_script(&command[index])
    } else {
        command[index].replace('\\', "/")
    }
}

/// The texts between quotes that are more than one word.
fn quoted_texts(text: &str) -> impl Iterator<Item = &str> {
    let parts = text.split(['\'', '"']);
    parts.filter(|part| part.contains(is_separator))
}

/// After `cd folder`, a path names `folder/path` if that file exists and stays.
fn names_other_file(
    target: &Path,
    word: &Word,
    removed: &Removed<'_>,
    original: &BTreeMap<String, String>,
) -> bool {
    !word.folder.is_empty()
        && existing_file(target, &word.in_folder(), original)
            .is_some_and(|file| !removed.contains(&control_alias_key(&file)))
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
            for entry in needed_files(target, command, index, removed, &original) {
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
        .filter(|word| match by {
            RemovedBy::SelfRemove => word.used != Use::Optional,
            RemovedBy::Remove => word.used == Use::Needed,
        })
        .filter(|word| {
            // `other/file` is not `folder/file`, but `..` can be any folder.
            let path = posix_normpath(&word.path);
            !path.contains('/')
                || word.written.starts_with("..")
                || listed.iter().any(|file| {
                    let (file, path) = (control_alias_key(file), control_alias_key(&path));
                    file == path || file.ends_with(&format!("/{path}"))
                })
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
    let files = &rules.self_remove.files;
    let names = files.iter().map(String::as_str);
    let mut warnings = command_warnings(target, rules, names, RemovedBy::SelfRemove, renamed)?;
    for file in files {
        let entry = Removed::new(file, false, RemovedBy::SelfRemove, renamed)?;
        add_mentions(target, rules, &entry, &entry.keys, renamed, &mut warnings);
    }
    Ok(warnings)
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
    let files = plan.files.iter().filter(|file| !file.missing_ok);
    let files = files.map(|file| (&file.current_file, false, std::slice::from_ref(file)));
    let folders = plan
        .directories
        .iter()
        .filter(|dir| !dir.members.is_empty());
    let folders = folders.map(|dir| (&dir.current_dir, true, &*dir.members));
    for (path, is_folder, members) in files.chain(folders) {
        let entry = Removed::new(path, is_folder, RemovedBy::Remove, renamed)?;
        let mut paths = entry.keys.to_vec();
        for member in members {
            paths.push(control_alias_key(&member.current_file));
            paths.push(control_alias_key(&translate_path(
                &member.current_file,
                renamed,
            )?));
        }
        add_mentions(target, rules, &entry, &paths, renamed, &mut warnings);
    }
    Ok(warnings)
}

/// Add a warning for each argument that [`mentions`] `entry`, unless `warnings` has one already.
fn add_mentions(
    target: &Path,
    rules: &Rules,
    entry: &Removed<'_>,
    paths: &[String],
    renamed: &BTreeMap<String, String>,
    warnings: &mut Vec<CommandWarning>,
) {
    let original = reversed(renamed);
    for (rule, file, command) in commands(rules) {
        for (index, argument) in command.iter().enumerate() {
            let is_known = warnings.iter().any(|known| {
                (known.rule, &*known.file, &known.argument) == (rule, file, argument)
                    && entry.contains(&control_alias_key(&known.listed_file))
            });
            if !is_known && mentions(target, command, index, entry, paths, &original) {
                warnings.push(CommandWarning {
                    rule,
                    file: file.to_owned(),
                    argument: argument.clone(),
                    listed_file: entry.path.to_owned(),
                    table: entry.by.table(),
                });
            }
        }
    }
}

/// Whether the argument at `index` names `entry` or matches one of `paths`, which are in it.
fn mentions(
    target: &Path,
    command: &[String],
    index: usize,
    entry: &Removed<'_>,
    paths: &[String],
    original: &BTreeMap<String, String>,
) -> bool {
    let text = searched_text(command, index);
    let script = script_uses(command, index);
    // A simple script shows where it writes a file, and where a `cd` goes.
    let is_simple = script.as_ref().is_some_and(|uses| uses.is_simple);
    let is_reached =
        |path: &str| entry.is_reached(&reached_files(target, path, index == 0, original));
    let may_need = |word: &Word| !is_simple || entry.may_be_needed_by(word);
    let is_elsewhere = |word: &Word| {
        (is_simple || script.is_none()) && names_other_file(target, word, entry, original)
    };
    let has_path = |text: &str| {
        let words = words_in(text);
        words.iter().any(|word| {
            may_need(word)
                && !is_elsewhere(word)
                && (is_reached(&word.path) || is_reached(&word.in_folder()))
        }) || (entry.by == RemovedBy::SelfRemove && is_copied_to_folder(&words, entry))
    };
    let has_pattern = |text: &str| {
        words_in(text).iter().any(|word| {
            let pattern = control_alias_key(&word.in_folder());
            may_need(word)
                && pattern.contains(['*', '?'])
                && pattern.contains(char::is_alphanumeric)
                && paths.iter().any(|path| {
                    // A variable may contain `/`.
                    posix_full_match(path, &pattern)
                        || (pattern.contains("**") && fnmatch_case(path, &pattern))
                })
        })
    };
    // `"$folder"/*.sh` and `"folder"/file` are one word.
    let joined = without_inner_quotes(&text);
    has_path(&text)
        || has_path(&joined)
        || quoted_texts(&text).any(|text| is_reached(&with_hidden(text)))
        || has_pattern(&simple_patterns(&text))
        || has_pattern(&without_inner_quotes(&simple_patterns(&joined)))
}

/// `text` without the quotes around parts that have no space. Other quotes may hold a script.
fn without_inner_quotes(text: &str) -> String {
    let Some(start) = text.find(['\'', '"']) else {
        return text.to_owned();
    };
    let (before, quoted) = text.split_at(start);
    let (quote, rest) = quoted.split_at(1);
    let Some((inner, after)) = rest.split_once(quote) else {
        return format!("{before}{quote}{}", without_inner_quotes(rest));
    };
    let after = without_inner_quotes(after);
    if inner.contains(char::is_whitespace) {
        let inner = without_inner_quotes(inner);
        format!("{before}{quote}{inner}{quote}{after}")
    } else {
        format!("{before}{inner}{after}")
    }
}

/// `cp other/file folder` may write `folder/file`.
fn is_copied_to_folder(words: &[Word], entry: &Removed<'_>) -> bool {
    entry.keys.iter().any(|key| {
        let has_name = |word: &Word| {
            word.used != Use::Optional
                && posix_basename(&control_alias_key(&word.path)) == posix_basename(key)
        };
        let is_folder = |word: &Word| {
            word.used == Use::Written && is_below(key, &control_alias_key(&word.in_folder()))
        };
        words.iter().any(has_name) && words.iter().any(is_folder)
    })
}

/// `text` with `?` for each `[a-z]`, `*` for each `{a,b}`, and `**` for each variable and `$(...)`.
fn simple_patterns(text: &str) -> String {
    let mut simple = String::new();
    let mut rest = text;
    while let Some(start) = rest.find(['[', '{', '$', '`']) {
        let (before, group) = rest.split_at(start);
        simple.push_str(before);
        let name = group[1..].find(|c: char| c != '_' && !c.is_ascii_alphanumeric());
        let is_end = |c: char| c.is_whitespace() || "'\"".contains(c);
        let (wildcard, end) = match (&group[..1], group[1..].chars().next()) {
            ("[", _) => ("?", group.find(|c| c == ']' || is_end(c))),
            ("{", _) => ("*", group.find(|c| c == '}' || is_end(c))),
            ("$", Some('{')) => ("**", group.find('}')),
            ("$", Some('(')) => ("**", group.find(')')),
            ("`", _) => ("**", group[1..].find('`').map(|end| end + 1)),
            ("$", Some(c)) if "@*#?".contains(c) => ("**", Some(1)),
            // The last character of the name
            _ => (
                "**",
                Some(name.unwrap_or(group.len() - 1)).filter(|end| *end > 0),
            ),
        };
        // A space ends a pattern, but not a command.
        let end = end.filter(|end| !group[*end..].starts_with(is_end));
        simple.push_str(if end.is_some() { wildcard } else { &group[..1] });
        rest = &group[end.unwrap_or(0) + 1..];
    }
    simple.push_str(rest);
    simple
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
            let words = (0..command.len()).map(|at| words_in(&searched_text(command, at)));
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
                    table: by.table(),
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

    /// The files that [`plan`] removes.
    const REMOVED: [&str; 4] = ["scripts/gen.sh", "notes.txt", "old/a.txt", "old/run.py"];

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

    /// The number of problems and warnings for `[self_remove] files` with the same files.
    fn found_listed(target: &Path, command: &[&str]) -> (usize, usize) {
        let (mut rules, renamed) = (rules(command), BTreeMap::new());
        rules.self_remove.files = REMOVED.map(str::to_owned).into();
        let problems = listed_command_problems(target, &rules, &renamed).expect("problems");
        let warnings = listed_command_warnings(target, &rules, &renamed).expect("warnings");
        (problems.len(), warnings.len())
    }

    /// The number of problems and warnings for `[[remove]]`.
    fn found(target: &Path, command: &[&str]) -> (usize, usize) {
        let (rules, plan, renamed) = (rules(command), plan(), BTreeMap::new());
        let problems = removed_command_problems(target, &rules, &plan, &renamed).expect("problems");
        let warnings = removed_command_warnings(target, &rules, &plan, &renamed).expect("warnings");
        (problems.len(), warnings.len())
    }

    #[test]
    fn scripts_that_surely_need_a_removed_file_are_problems() {
        let dir = project();
        for script in [
            "sh scripts/gen.sh",
            "./scripts/gen.sh",
            "set -e; set -- +argument; cat notes.txt; true",
            "set -e -- +e; cat notes.txt; true",
            "cat < notes.txt",
            "cp notes.txt other.txt",
            "cp -r old/a.txt other",
            "python3 old/run.py",
            "uv run python3 old/run.py",
            "cat \\\n  notes.txt",
            "cd scripts && sh gen.sh && cp out.txt ..",
            "cd scripts; sh gen.sh",
            "cd old && cat a.txt",
            "grep [a-z] notes.txt > out.txt",
            "grep -v '^#' 'notes.txt' > out.txt 2>&1",
            "echo new > old/a.txt",
            "mkdir -p old && cd old && cat ../scripts/gen.sh",
            "cat notes.txt && echo new > notes.txt",
            "sh $PWD/scripts/gen.sh",
            "tee out.txt < notes.txt",
            "set -e; cat notes.txt > out.txt; echo done",
            "echo first\ncat notes.txt\n",
            // The command runs in the root before or after the other folder.
            "sh scripts/gen.sh && cd packages/web && sh scripts/gen.sh",
            "(cd packages/web && ls) && sh scripts/gen.sh",
            "ls packages/web; sh scripts/gen.sh",
            "cd packages/web && sh ../../scripts/gen.sh",
            "cd packages/web && cd ../.. && sh scripts/gen.sh",
            "touch -c notes.txt && cat notes.txt > uv.lock",
            "set -eu -- a; cat notes.txt; echo done",
            "head -n 5 notes.txt",
            "tail -rn 5 other.txt notes.txt",
            "sort -n notes.txt",
            "cat note\\s.txt",
            "\\cat \"scripts\"/gen\\.sh",
        ] {
            let command = ["sh", "-c", script];
            assert_eq!(found(dir.path(), &command).0, 1, "{script}");
            assert_eq!(found_listed(dir.path(), &command).0, 1, "{script}");
        }
        // These need the folder, but no file in it.
        for script in ["ls old > out.txt", "ls ./old", "cd old && ls"] {
            assert_eq!(found(dir.path(), &["sh", "-c", script]).0, 1, "{script}");
        }
        for command in [
            &["sh", "notes.txt"][..],
            &["ls", "old"],
            &["touch", "notes.txt"],
            &["bash", "-ec", "cat notes.txt; echo done"],
            &["bash", "-eo", "pipefail", "-c", "cat notes.txt; echo done"],
            &["bash", "--norc", "-c", "cat notes.txt; cat notes.txt"],
            &["sh", "-c", "cat notes.txt", "-c", "true"],
            &["cmd", "/C", "copy /y scripts\\gen.sh out.txt"],
            &["cmd", "/c", "type notes.txt > out.txt"],
        ] {
            assert_eq!(found(dir.path(), command).0, 1, "{command:?}");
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
            // Another folder that does not exist.
            "sh myscripts/gen.sh",
            "cat other/*.sh",
            "rm -f notes.txt; echo n > out.txt",
            "rm -rf old && echo n > out.txt",
            "touch -c notes.txt && echo n > out.txt",
        ] {
            assert_eq!(found(dir.path(), &["sh", "-c", script]), (0, 0), "{script}");
        }
    }

    /// Each of these may also work without the file.
    #[test]
    fn scripts_that_may_need_a_removed_file_are_warnings() {
        let dir = project();
        for script in [
            "if test -f notes.txt; then cat notes.txt > out.txt; else echo n > out.txt; fi",
            "if [ -f notes.txt ]; then cat notes.txt; fi",
            "test -f notes.txt && cat notes.txt",
            "[ -f notes.txt ] && cat notes.txt",
            "cat notes.txt > out.txt 2>/dev/null || echo n > out.txt",
            "cd scripts && sh gen.sh || echo new > ../out.txt",
            "for f in notes.txt; do cat $f; done",
            // The result of the script is the result of the last command.
            "cat notes.txt; echo done",
            "cat notes.txt | sort",
            "echo $(cat notes.txt)",
            // Another program may make the file.
            "npm run build && cat notes.txt",
            "make notes.txt && sh notes.txt",
            "npm ci && sh scripts/gen.sh",
            "python3 build.py && python3 old/run.py > out.txt",
            "python3 --version && tee out.txt < notes.txt",
            "exec cp other.txt out.txt; cat notes.txt",
            "pushd packages/web; popd; sh scripts/gen.sh",
            "if true; then cd packages/web; fi; sh scripts/gen.sh",
            "if false; then echo a > notes.txt; fi; cat notes.txt",
            "F=gen; cat scripts/$F.sh > out.txt",
            "for f in gen; do cat \"scripts/${f}.sh\" || exit 1; done",
            "F=scripts/gen; sh $F.sh",
            "cat scripts/$(basename gen).sh",
            "D=scripts; cat \"$D\"/*.sh > out.txt",
            "D=scripts; cat \"$D/gen.sh\" > out.txt",
            "for d in scripts; do cat \"$d\"/*.sh || exit 1; done > out.txt",
            "cat \"scripts\"/*.sh",
            "cat 'scripts'/*.sh",
            "cat scripts/\"gen\".*",
            "cat \"$(echo scripts)\"/gen.sh",
            "cat scri\"pts\"/gen.sh || true",
            "cat 'scri'pts/gen.sh || true",
            "bash -c 'cat \"scripts\"/*.sh'",
            "F=otes; echo a > $F; cat n$F.txt",
            "rm notes.txt",
            "FILE=notes.txt make",
            "tool --config=notes.txt",
            "tool --ignore=notes.txt > out.txt",
            "ls | grep -v notes.txt",
            "grep -v notes.txt other.txt",
            "sed 's| - scripts/gen.sh||' other.txt > out.txt",
            "sh -c 'cat notes.txt'",
            "cat scripts/*.sh",
            "cat [m-o]otes.txt",
            "cat {notes,other}.txt",
            "cd scripts && cat *.sh",
            "cd $HOME && sh scripts/gen.sh",
            "cd packages && sh scripts/gen.sh",
            "python3 -m old.run",
            "echo run notes.txt",
            "rm -f notes.txt; cat notes.txt || true",
            "touch -c notes.txt; cat notes.txt || true",
            "echo \"# notes.txt\"",
            "echo n > out.txt # from notes.txt",
            "echo 'it' \"isn't\" # a\ncat notes.txt || true",
            "cat other.txt#x; cat notes.txt || true",
            "cat note\\s.txt || true",
        ] {
            let command = ["sh", "-c", script];
            assert_eq!(found(dir.path(), &command), (0, 1), "{script}");
            assert_eq!(found_listed(dir.path(), &command), (0, 1), "{script}");
        }
        for script in [
            "echo old",
            "tool --exclude=old",
            "find . -not -path './old/*' -name '*.md'",
        ] {
            assert_eq!(found(dir.path(), &["sh", "-c", script]), (0, 1), "{script}");
        }
        for command in [
            ["python3", "fix.py", "--drop=scripts/gen.sh"],
            ["sed", "s| - scripts/gen.sh||", "other.txt"],
            ["python3", "-c", "print(1 > 2, 'notes.txt')"],
            ["python3", "-c", "cat notes.txt"],
        ] {
            assert_eq!(found(dir.path(), &command), (0, 1), "{command:?}");
            assert_eq!(found_listed(dir.path(), &command), (0, 1), "{command:?}");
        }
    }

    /// The arguments after the script of `-c`, or after a file, are not scripts.
    #[test]
    fn only_the_first_script_of_a_shell_runs() {
        let dir = project();
        for command in [
            &["sh", "-c", "true", "ignored", "-c", "cat notes.txt"][..],
            &["sh", "-c", "true", "-c", "cat notes.txt"],
            &["sh", "-ec", "true", "sh", "-c", "cat notes.txt"],
            &["sh", "other.txt", "-c", "cat notes.txt"],
            &["sh", "--", "-c", "cat notes.txt"],
            &["sh", "-s", "-", "-c", "cat notes.txt"],
        ] {
            assert_eq!(found(dir.path(), command), (0, 1), "{command:?}");
            assert_eq!(found_listed(dir.path(), command), (0, 1), "{command:?}");
        }
    }

    /// The value of `-n` is not a file.
    #[test]
    fn the_number_of_lines_is_not_a_file() {
        let dir = project();
        let mut plan = plan();
        plan.files.push(member("5"));
        for script in ["head -n 5 other.txt", "tail -c 5 other.txt"] {
            let rules = rules(&["sh", "-c", script]);
            let problems = removed_command_problems(dir.path(), &rules, &plan, &BTreeMap::new());
            assert!(problems.expect("problems").is_empty(), "{script}");
        }
    }

    /// A refusal may not stop a script that works after the press.
    #[cfg(unix)]
    #[test]
    fn a_script_that_works_without_the_files_is_not_a_problem() {
        for script in [
            "(cat notes.txt) || true",
            "(set -e; cat notes.txt); echo done",
            "(set -e); cat notes.txt; echo done",
            "set -e; set +e; cat notes.txt; echo done",
            "set -e; cat notes.txt && echo a; echo done",
            "set -- --version; cat notes.txt; true",
            "set -- -e; cat notes.txt; true",
            "set a -e; cat notes.txt; true",
            "set - -e; cat notes.txt; true",
            "set -e; set -u +e; cat notes.txt; true",
            "set -e; cat notes.txt || echo none",
            "set -e; cat notes.txt | sort; echo done",
            "{ cat notes.txt; echo done; }",
            "! cat notes.txt",
            "cat notes.txt & wait",
            "f() { cat notes.txt; }; echo done",
            "true # && cat notes.txt",
            "echo 'a; cat notes.txt'",
            "echo \"$(cat notes.txt)\"",
            "echo `cat notes.txt`",
            "cat <<END\nnotes.txt\nEND",
            "cat notes.txt\necho done\n",
            "cat notes.txt &&\necho a; echo done",
            "exit 0; cat notes.txt",
            "echo a \\| cat notes.txt",
            "echo \"a\\\" && cat notes.txt && echo\"",
            "echo \"$(echo \"a\" && cat notes.txt)\"",
            "echo a >&notes.txt",
            "cd \"$PWD\" && echo a > notes.txt && cat notes.txt",
            "echo a | tee notes.txt && cat notes.txt",
            "sh -c 'echo a > notes.txt' && cat < notes.txt",
            "mkdir -p old/new && cp packages/web/scripts/gen.sh old/new && ls old/new/gen.sh",
            "cd scripts; echo a > gen.sh; cat gen.sh",
            "sed -n -e p -e 's/notes.txt//' packages/web/scripts/gen.sh",
            "ls packages -I notes.txt; true",
            "case a in notes.txt) cat notes.txt;; esac",
            "X=notes.txt; echo $X",
            "ls 2>&1 | cat; cat < notes.txt; echo done",
            "test -f notes.txt && cat notes.txt; true",
            "while cat notes.txt; do echo a; done",
            "rm -rf old && mkdir old && ls old",
            "touch notes.txt && mv notes.txt a.txt && cat a.txt",
            "exec true; cat notes.txt",
            "echo 'echo a > notes.txt' > b.sh; sh b.sh && sh b.sh && cat notes.txt",
            "echo 'echo true > notes.txt' > b.sh; sh b.sh && sh notes.txt",
            "F=notes.txt; echo a > $F; cat notes.txt",
            "mkdir b && echo a > b/notes.txt && cp b/notes.txt . && cat notes.txt",
            "echo a > notes.txt; cp notes.txt a.txt; rm notes.txt",
            "echo a > notes.txt && sh -c 'rm notes.txt'",
            "false && echo a > notes.txt; echo done",
            "false && (true; echo a > notes.txt); echo done",
            "true || echo a > notes.txt",
            "touch -r packages a.txt",
            "touch -c notes.txt && echo new > uv.lock",
            "touch -c notes.txt",
            "rm -f notes.txt && echo new > uv.lock",
            "cat notes\\ .txt || echo none",
            "echo \"a\\n\" > b.txt && cat b.txt",
            "set -e; grep nothing other.txt && cat notes.txt; echo done",
        ] {
            let dir = project();
            let (problems, _) = found(dir.path(), &["sh", "-c", script]);
            let (listed_problems, _) = found_listed(dir.path(), &["sh", "-c", script]);
            for file in REMOVED {
                fs::remove_file(dir.path().join(file)).expect("remove");
            }
            fs::remove_dir(dir.path().join("old")).expect("remove");
            // `dash`, which is `sh` on many Linux systems, refuses `>&` before a file name.
            let mut shell = if script.contains(">&notes") {
                // ast-grep-ignore: rs-shell-invocation -- compares the result with a real shell
                std::process::Command::new("bash")
            } else {
                // ast-grep-ignore: rs-shell-invocation -- compares the result with a real shell
                std::process::Command::new("sh")
            };
            let run = shell
                .args(["-c", script])
                .current_dir(dir.path())
                .output()
                .expect("sh");
            assert!(run.status.success(), "{script}: {run:?}");
            assert_eq!(problems, 0, "{script}");
            if REMOVED.iter().all(|file| !dir.path().join(file).exists()) {
                assert_eq!(listed_problems, 0, "{script}");
            }
        }
    }

    /// Text after a `#` counts, because only a complete shell parser can find the comments.
    #[test]
    fn a_quoted_backslash_does_not_hide_a_removed_file() {
        let dir = project();
        for script in [
            r"tr -d '\\' < other.txt > uv.lock; sed -e 's/ #.*//' notes.txt >> uv.lock",
            r#"tr "\\" / < other.txt > uv.lock; grep -v " #" notes.txt | sort >> uv.lock"#,
            r"printf '%s\' a > uv.lock; awk '/^ #/ {next} {print}' notes.txt >> uv.lock",
            r"grep -v '\\' other.txt > uv.lock; grep -v ' #' notes.txt >> uv.lock || exit 1",
            r"echo \\' # ' notes.txt || true",
            r#"echo "a\\\" # " notes.txt || true"#,
            r"echo \\ notes.txt || true",
            r"echo a \\# notes.txt || true",
            r"echo a\ # notes.txt || true",
            r"F='a #'; echo ${F% #} > uv.lock; cat notes.txt >> uv.lock || exit 1",
            "echo a\u{a0}# > uv.lock; cat notes.txt >> uv.lock || exit 1",
            r"tr -d '\\' < other.txt > uv.lock # notes.txt",
            r#"echo "$(echo " # ")" notes.txt || true"#,
            r"echo $'\' # ' notes.txt || true",
            "echo `echo ' # '` notes.txt || true",
        ] {
            let command = ["sh", "-c", script];
            assert_eq!(found_listed(dir.path(), &command), (0, 1), "{script}");
            assert_eq!(found(dir.path(), &command), (0, 1), "{script}");
        }
    }

    /// Neither command needs or makes the file.
    #[test]
    fn a_listed_file_may_be_deleted_or_touched() {
        let dir = project();
        for script in [
            "rm -f notes.txt; echo n > out.txt",
            "touch -c notes.txt; true",
        ] {
            let found = found_listed(dir.path(), &["sh", "-c", script]);
            assert_eq!(found, (0, 0), "{script}");
        }
    }

    /// On Unix, `\` is an ordinary character in a file name.
    #[cfg(unix)]
    #[test]
    fn a_link_may_lead_to_a_name_with_a_backslash() {
        let dir = TempDir::new().expect("tempdir");
        let root = dir.path().join("repo");
        fs::create_dir(&root).expect("mkdir");
        fs::write(root.join(r"a\b.txt"), "x\n").expect("write");
        std::os::unix::fs::symlink(r"a\b.txt", root.join("link")).expect("link");
        for path in ["link", "../repo/link"] {
            assert_eq!(
                super::follow_links(&root, path).as_deref(),
                Some(r"a\b.txt")
            );
        }
    }

    /// A refusal and a warning read an escaped character in the same way.
    #[test]
    fn a_path_may_have_escaped_characters() {
        let dir = project();
        for (file, script, expected) in [
            ("docs/a b.md", r"cat docs/a\ b.md > uv.lock", (1, 1)),
            ("docs/a b.md", r#"cat "docs"/a\ b.md"#, (1, 1)),
            ("docs/a b.md", r#"cat "docs/a b.md""#, (1, 1)),
            ("docs/a b.md", r"cd docs && cat a\ b.md", (1, 1)),
            ("docs/a b.md", r"cat docs/a\ b.md || true", (0, 1)),
            ("docs/a b.md", r"cd docs && cat a\ b.md || true", (0, 1)),
            ("docs/a b.md", r"sh -c 'cat docs/a\ b.md'", (0, 1)),
            ("docs/a b.md", r#"sh -c "cat docs/a\\ b.md""#, (0, 1)),
            (
                "docs/a b.md",
                r#"sh -c "sh -c \"cat docs/a\\ b.md\"""#,
                (0, 1),
            ),
            ("docs/a b.md", r"F=a; cat docs/$F\ b.md", (0, 1)),
            ("docs/a b.md", r"cat docs/a\ c.md", (0, 0)),
            ("docs/a b.md", "cat docs/a b.md", (0, 0)),
            ("docs/$a.md", r"cat docs/\$a.md", (1, 1)),
            ("docs/$a.md", r#"cat "docs/\$a.md""#, (1, 1)),
            ("docs/a(1).md", r"cat docs/a\(1\).md", (1, 1)),
            ("docs/a(1).md", r"cat docs/a\(1\).md || true", (0, 1)),
            ("docs/a,b.md", r"cat docs/a\,b.md || true", (0, 1)),
        ] {
            let (mut rules, renamed) = (rules(&["sh", "-c", script]), BTreeMap::new());
            rules.self_remove.files = vec![file.to_owned()];
            let problems = listed_command_problems(dir.path(), &rules, &renamed);
            let warnings = listed_command_warnings(dir.path(), &rules, &renamed);
            let problems = problems.expect("problems").len();
            // The warnings do not matter next to a problem.
            let warnings = warnings.expect("warnings").len().max(problems);
            assert_eq!((problems, warnings), expected, "{file}: {script}");
        }
    }

    /// The name of the file is also an ordinary word.
    #[test]
    fn a_bare_word_is_not_surely_a_file() {
        let dir = project();
        fs::write(dir.path().join("build"), "x\n").expect("write");
        let mut plan = plan();
        plan.files = vec![member("build")];
        let renamed = BTreeMap::new();
        for (script, problems) in [
            ("npm run build", 0),
            ("echo run build > x", 0),
            ("sh build", 1),
        ] {
            let rules = rules(&["sh", "-c", script]);
            let found = removed_command_problems(dir.path(), &rules, &plan, &renamed);
            assert_eq!(found.expect("problems").len(), problems, "{script}");
            let found = removed_command_warnings(dir.path(), &rules, &plan, &renamed);
            assert!(
                problems > 0 || found.expect("warnings").len() == 1,
                "{script}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_may_leave_the_repository_and_come_back() {
        let dir = project();
        let name = dir.path().file_name().expect("name").to_string_lossy();
        let to = format!("../{name}/notes.txt");
        std::os::unix::fs::symlink(&to, dir.path().join("rel")).expect("symlink");
        for command in [
            &["cat", "rel"][..],
            &["cat", &to],
            &["sh", "-c", "cat rel"],
            &["sh", "-c", "cd packages && cat ../rel"],
        ] {
            assert_eq!(found(dir.path(), command).0, 1, "{command:?}");
        }
        let outside = ["cat", "../other/notes.txt"];
        assert_eq!(found(dir.path(), &outside).0, 0);
    }

    /// A file of `[self_remove] files` may not come back, so a script may not write it either.
    #[test]
    fn listed_files_follow_a_cd_too() {
        let dir = project();
        for (script, expected) in [
            ("cd packages/web && sh scripts/gen.sh", (0, 0)),
            // `press` does not know what the first script does.
            (
                "cd packages/web && sh scripts/gen.sh; sh ../../scripts/gen.sh",
                (0, 1),
            ),
            ("echo new > other.txt && cat other.txt", (0, 0)),
            ("mkdir -p old/sub && ls old", (0, 0)),
            ("echo new > scripts/gen.sh", (1, 1)),
            ("cd scripts && echo new > gen.sh", (1, 1)),
            ("echo new > notes.txt; echo done", (1, 1)),
            ("touch notes.txt && cat notes.txt", (1, 1)),
            ("cp a.txt notes.txt", (1, 1)),
            ("npm ci && echo new > notes.txt", (0, 1)),
            ("true || echo new > notes.txt", (0, 1)),
            ("echo new > notes.txt && rm notes.txt", (0, 1)),
            ("true && echo new > notes.txt; echo done", (0, 1)),
            ("cp packages/web/scripts/gen.sh scripts", (0, 1)),
            ("cd scripts && cp ../packages/web/scripts/gen.sh .", (0, 1)),
            ("F=note; echo new > ${F}s.txt", (0, 1)),
        ] {
            let found = found_listed(dir.path(), &["sh", "-c", script]);
            // The warnings do not matter next to a problem.
            let found = (found.0, if found.0 > 0 { 1 } else { found.1 });
            assert_eq!(found, expected, "{script}");
        }
    }
}
