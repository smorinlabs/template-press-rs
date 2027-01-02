//! Find the files without which a shell script surely fails.
//!
//! This is not a shell. It follows simple commands in `&&` lists, and it stops at everything else,
//! such as `if`, `||`, and `$(...)`. The caller can then only warn about the rest.

use std::mem::take;

use super::pathing::{posix_basename, posix_dirname, posix_normpath};
use super::rules::control_alias_key;

/// These words and programs decide whether, or how often, other commands run.
const CONTROL: [&str; 22] = [
    "if", "then", "elif", "else", "fi", "while", "until", "for", "do", "done", "case", "esac",
    "select", "function", "{", "}", "!", "test", "[", "[[", "exit", "return",
];

const SHELLS: [&str; 5] = ["sh", "bash", "zsh", "dash", "ksh"];

#[derive(Default)]
struct Word {
    text: String,
    /// The shell may replace a part of the text, for example a variable or a pattern.
    is_open: bool,
}

enum Item {
    Word(Word),
    /// `<`
    Read,
    /// `>` or `>>`
    Write,
    And,
    /// `;` or the end of a line
    Next,
    /// `|`: the script does not fail if the command before it does.
    Pipe,
    Open,
    Close,
    /// Something else, with the rest of the script.
    Unknown(String),
}

fn items(script: &str) -> Vec<Item> {
    let mut items = Vec::new();
    let mut word: Option<Word> = None;
    let mut chars = script.chars().peekable();
    while let Some(c) = chars.next() {
        if !(c.is_whitespace() || "<>&;|()".contains(c)) {
            let word = word.get_or_insert_default();
            match c {
                '\\' if chars.next_if_eq(&'\n').is_some() => {}
                '\\' => {
                    word.is_open = true;
                    chars.next();
                }
                '\'' | '"' => loop {
                    match chars.next() {
                        Some(next) if next == c => break,
                        Some('\\') if c == '"' => {
                            word.is_open = true;
                            chars.next();
                        }
                        Some(next) => {
                            let is_open = c == '"' && "$`".contains(next);
                            word.is_open |= is_open;
                            if is_open && (next == '`' || chars.peek() == Some(&'(')) {
                                items.push(Item::Unknown(chars.collect()));
                                return items;
                            }
                            word.text.push(next);
                        }
                        None => return Vec::new(),
                    }
                },
                _ => {
                    let in_name = !word.text.is_empty();
                    word.is_open |= "$`*?[~".contains(c);
                    word.text.push(c);
                    let next = chars.peek();
                    if c == '`' || (c == '$' && next == Some(&'(')) || (c == '#' && !in_name) {
                        items.push(Item::Unknown(chars.collect()));
                        return items;
                    }
                    // `[ -f file ]`, but not `[a-z]`
                    if c == '[' && !in_name && next.is_some_and(|next| next.is_whitespace()) {
                        word.is_open = false;
                    }
                }
            }
            continue;
        }
        let before = word.take();
        let next = chars.peek().copied();
        let item = match (c, next) {
            ('<' | '>', _) => {
                // The `2` of `2>file` is not a word.
                if let Some(before) = before
                    && !before.text.chars().all(|c| c.is_ascii_digit())
                {
                    items.push(Item::Word(before));
                }
                match (c, next) {
                    ('<', Some('<' | '(' | '>' | '&')) | ('>', Some('(')) => {
                        items.push(Item::Unknown(chars.collect()));
                        return items;
                    }
                    ('>', Some('>' | '|')) => {
                        chars.next();
                    }
                    ('>', Some('&')) => {
                        // `2>&1`, but not `>&file`
                        chars.next();
                        if chars.next_if(|c| c.is_ascii_digit() || *c == '-').is_some() {
                            continue;
                        }
                        items.push(Item::Unknown(chars.collect()));
                        return items;
                    }
                    _ => {}
                }
                items.push(if c == '<' { Item::Read } else { Item::Write });
                continue;
            }
            // `name()` and `&>file`
            ('(', _) if before.is_some() => Item::Unknown(chars.clone().collect()),
            ('&', Some('&')) => {
                chars.next();
                Item::And
            }
            ('&', _) => Item::Unknown(format!("&{}", chars.clone().collect::<String>())),
            ('|', Some('|' | '&')) => {
                Item::Unknown(format!("|{}", chars.clone().collect::<String>()))
            }
            ('|', _) => Item::Pipe,
            ('(', _) => Item::Open,
            (')', _) => Item::Close,
            (';' | '\n', _) => Item::Next,
            _ => {
                items.extend(before.map(Item::Word));
                continue;
            }
        };
        items.extend(before.map(Item::Word));
        let is_end = matches!(item, Item::Unknown(_));
        items.push(item);
        if is_end {
            return items;
        }
    }
    items.extend(word.map(Item::Word));
    items
}

/// What is sure about the next command.
#[derive(Default, PartialEq, Eq)]
enum Sure {
    /// It may not run.
    Nothing,
    /// It runs, but another program may have made the files that it reads.
    Runs,
    /// It runs, and the script has made only the files in `made`.
    #[default]
    Files,
}

#[derive(Default)]
struct Script {
    /// The folder of the last `cd`, from the root of the repository.
    folder: String,
    /// The folder and `set -e` before each open bracket.
    open: Vec<(String, bool)>,
    command: Vec<Word>,
    /// The number of commands so far.
    commands: usize,
    /// The paths that the current `&&` list needs, each with the number of its command.
    list: Vec<(usize, String)>,
    /// The paths that the script needs in any case.
    needed: Vec<String>,
    /// The paths that the script has made.
    made: Vec<String>,
    /// `set -e`
    is_strict: bool,
    after_list: bool,
    sure: Sure,
}

impl Script {
    fn path(&self, word: &Word) -> Option<String> {
        let is_path = !word.is_open && !word.text.is_empty() && !word.text.starts_with('/');
        is_path.then(|| posix_normpath(&format!("./{}/{}", self.folder, word.text)))
    }

    fn is_made(&self, path: &str) -> bool {
        let path = control_alias_key(path);
        let mut made = self.made.iter().map(|made| control_alias_key(made));
        made.any(|made| {
            path.strip_prefix(&made)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
    }

    fn need(&mut self, path: Option<String>) {
        if let Some(path) = path
            && self.sure != Sure::Nothing
            && !self.is_made(&path)
        {
            self.list.push((self.commands, path));
        }
    }

    /// A program runs the file. Another program rarely makes such a file.
    fn run(&mut self, word: &Word) {
        self.need(self.path(word));
    }

    fn read(&mut self, word: &Word) {
        if self.sure == Sure::Files {
            self.need(self.path(word));
        }
    }

    /// The folder of a new file must exist.
    fn write(&mut self, word: &Word) {
        if let Some(path) = self.path(word) {
            let folder = posix_dirname(&path);
            if !folder.is_empty() && self.sure == Sure::Files {
                self.need(Some(folder.to_owned()));
            }
            self.made.push(path);
        }
    }

    fn make(&mut self, words: &[Word]) {
        let paths: Vec<_> = words.iter().filter_map(|word| self.path(word)).collect();
        for path in paths {
            // `mkdir -p` makes the folders above too.
            let above = path.match_indices('/').map(|(end, _)| &path[..end]);
            self.made.extend(above.map(str::to_owned));
            self.made.push(path);
        }
    }

    /// The result of a list counts only at the end of the script, or after `set -e`. That option
    /// ignores all commands of the list except the last one.
    fn end_list(&mut self) {
        if take(&mut self.after_list) {
            let list = take(&mut self.list);
            if self.is_strict && self.open.is_empty() {
                let last = list.into_iter().filter(|(at, _)| *at == self.commands);
                self.needed.extend(last.map(|(_, path)| path));
            }
        }
    }

    fn end_command(&mut self) {
        let mut words = take(&mut self.command);
        // `NAME=value`
        let is_setting = |word: &Word| {
            word.text.split_once('=').is_some_and(|(name, _)| {
                !name.is_empty() && name.chars().all(|c| c == '_' || c.is_ascii_alphanumeric())
            })
        };
        loop {
            let prefix = match &words[..] {
                [first, ..] if is_setting(first) => 1,
                [first, ..] if matches!(&*first.text, "env" | "exec" | "command" | "time") => 1,
                [uv, run, ..] if uv.text == "uv" && run.text == "run" => 2,
                _ => break,
            };
            words.drain(..prefix);
        }
        if words.is_empty() || self.sure == Sure::Nothing {
            return;
        }
        let program = words.remove(0);
        let name = if program.is_open { "" } else { &*program.text };
        let options: String = words
            .iter()
            .filter_map(|word| word.text.strip_prefix('-'))
            .collect();
        // Another option may take the next word as its value.
        let has_only = |known: &str| options.chars().all(|c| known.contains(c));
        let is_operand = |word: &Word| !word.text.starts_with('-');
        match name {
            _ if CONTROL.contains(&name) => self.sure = Sure::Nothing,
            "cd" | "pushd" => match &words[..] {
                [to] if is_operand(to) && self.path(to).is_some() => {
                    self.read(to);
                    let folder = self.path(to).unwrap_or_default();
                    self.folder = if folder == "." { String::new() } else { folder };
                }
                _ => self.sure = Sure::Nothing,
            },
            "set" => {
                let is_off = words.iter().any(|word| word.text.starts_with('+'));
                self.is_strict = !is_off && (self.is_strict || options.contains('e'));
            }
            "echo" | "printf" | "true" | ":" | "pwd" | "rm" => {}
            "mkdir" => self.make(&words),
            "touch" | "tee" => words.iter().for_each(|word| self.write(word)),
            "cat" | "ls" | "wc" if has_only("aAclnmrRsvhiwpFtu1") => {
                words.retain(is_operand);
                words.iter().for_each(|word| self.read(word));
            }
            "head" | "tail" | "sort" if has_only("cnru0123456789") => {
                words.retain(is_operand);
                words.iter().for_each(|word| self.read(word));
            }
            "cp" | "mv" if has_only("aflnpPrRv") => {
                words.retain(is_operand);
                if let Some(to) = words.pop() {
                    words.iter().for_each(|word| self.read(word));
                    self.write(&to);
                }
            }
            "grep" | "sed"
                if has_only("nEivrhoclwxFH") && !(name == "sed" && options.contains('i')) =>
            {
                words.retain(is_operand);
                // The first operand is a pattern.
                words.iter().skip(1).for_each(|word| self.read(word));
            }
            _ => {
                let is_shell = SHELLS.contains(&name);
                let runs_file = ["source", ".", "python", "python3", "node", "ruby", "perl"];
                let is_flag = |word: &Word| {
                    let flags = word.text.strip_prefix('-');
                    flags.is_some_and(|f| !f.is_empty() && f.chars().all(|c| "eux".contains(c)))
                };
                if name.contains('/') {
                    self.run(&program);
                } else if is_shell || runs_file.contains(&name) {
                    let file = words.iter().position(|word| !(is_shell && is_flag(word)));
                    if let Some(file) = file.filter(|at| is_operand(&words[*at])) {
                        let file = words.remove(file);
                        self.run(&file);
                    }
                }
                self.sure = Sure::Runs;
                self.make(&words);
            }
        }
    }

    fn follow(mut self, script: &str) -> Vec<String> {
        // Whether the next word is the file of `<` or `>`.
        let (mut reads, mut writes) = (false, false);
        for item in items(script) {
            if !matches!(item, Item::Word(_) | Item::Read | Item::Write) {
                self.end_command();
            } else if self.command.is_empty() && !reads && !writes {
                self.end_list();
                self.commands += 1;
            }
            match item {
                Item::Word(word) if reads => self.read(&word),
                Item::Word(word) if writes => self.write(&word),
                Item::Word(word) => self.command.push(word),
                Item::Read | Item::Write => {
                    (reads, writes) = (matches!(item, Item::Read), matches!(item, Item::Write));
                    continue;
                }
                Item::And => {}
                Item::Next => self.after_list = true,
                Item::Pipe => self.list.clear(),
                Item::Open => {
                    self.end_list();
                    self.open.push((self.folder.clone(), self.is_strict));
                }
                Item::Close => {
                    (self.folder, self.is_strict) = self.open.pop().unwrap_or_default();
                }
                Item::Unknown(rest) => {
                    self.sure = Sure::Nothing;
                    if rest.replace("&&", "").contains([';', '|', '&', '\n']) {
                        self.list.clear();
                    }
                }
            }
            (reads, writes) = (false, false);
        }
        self.end_command();
        self.needed
            .extend(self.list.into_iter().map(|(_, path)| path));
        self.needed
    }
}

/// The argument at `index` of `command`, and whether `-e` is set, if it is the script of `sh -c`.
pub(super) fn script_at(command: &[String], index: usize) -> Option<(&str, bool)> {
    let flags = |arg: &String| arg.starts_with('-') && !arg.starts_with("--");
    let (option, before) = command.get(..index)?.split_last()?;
    let shell = before
        .iter()
        .position(|arg| SHELLS.contains(&posix_basename(arg)))?;
    (flags(option) && option.ends_with('c')).then(|| {
        let options = &command[shell + 1..index];
        let is_strict = options.iter().any(|arg| flags(arg) && arg.contains('e'));
        (&*command[index], is_strict)
    })
}

/// The paths without which the script surely fails, from the root of the repository.
pub(super) fn needed_paths(script: &str, is_strict: bool) -> Vec<String> {
    let start = Script {
        is_strict,
        ..Script::default()
    };
    start.follow(script)
}
