//! Find the files that a shell script surely needs or writes.
//!
//! This is not a shell. It follows lists of simple commands. If a script has anything else, such as
//! `if`, `||`, or `$(...)`, nothing about it is sure, and the caller can only warn.

use std::mem::take;

use super::listed_commands::is_below;
use super::pathing::{posix_basename, posix_dirname, posix_normpath};
use super::rules::control_alias_key;

/// These words and programs decide whether, how often, or where other commands run.
const CONTROL: [&str; 24] = [
    "if", "then", "elif", "else", "fi", "while", "until", "for", "do", "done", "case", "esac",
    "select", "function", "{", "}", "!", "test", "[", "[[", "exit", "return", "pushd", "popd",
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
}

/// The parts of a script, or `None` if it has anything that [`Item`] does not.
fn items(script: &str) -> Option<Vec<Item>> {
    let mut items = Vec::new();
    let mut word: Option<Word> = None;
    let mut chars = script.chars().peekable();
    while let Some(c) = chars.next() {
        if !(c.is_whitespace() || "<>&;|()".contains(c)) {
            let word = word.get_or_insert_default();
            match c {
                '\\' if chars.next_if_eq(&'\n').is_some() => {}
                '\\' => word.text.extend(chars.next()),
                '\'' | '"' => loop {
                    match chars.next() {
                        Some(next) if next == c => break,
                        Some('\\') if c == '"' => match chars.next() {
                            Some('\n') => {}
                            Some(next) => {
                                if !"$`\"\\".contains(next) {
                                    word.text.push('\\');
                                }
                                word.text.push(next);
                            }
                            None => return None,
                        },
                        Some(next) => {
                            let is_open = c == '"' && "$`".contains(next);
                            word.is_open |= is_open;
                            if is_open && (next == '`' || chars.peek() == Some(&'(')) {
                                return None;
                            }
                            word.text.push(next);
                        }
                        None => return None,
                    }
                },
                // `$PWD/file` is `file`.
                '$' if word.text.is_empty() && chars.clone().take(4).eq("PWD/".chars()) => {
                    chars.nth(3);
                }
                _ => {
                    let in_name = !word.text.is_empty();
                    word.is_open |= "$`*?[~%".contains(c);
                    word.text.push(c);
                    let next = chars.peek();
                    if c == '`' || (c == '$' && next == Some(&'(')) || (c == '#' && !in_name) {
                        return None;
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
                        return None;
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
                        return None;
                    }
                    _ => {}
                }
                items.push(if c == '<' { Item::Read } else { Item::Write });
                continue;
            }
            // `name()`
            ('(', _) if before.is_some() => return None,
            ('&', Some('&')) => {
                chars.next();
                Item::And
            }
            ('&', _) | ('|', Some('|' | '&')) => return None,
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
        items.push(item);
    }
    items.extend(word.map(Item::Word));
    Some(items)
}

/// A file that the script needs or writes.
struct Use {
    path: String,
    is_write: bool,
    /// The number of its command.
    command: usize,
}

/// What [`script_uses`] knows about a script.
#[derive(Default)]
pub(super) struct ScriptUses {
    /// Whether the script has only simple commands. Otherwise, the lists are empty.
    pub is_simple: bool,
    /// The paths without which the script surely fails, from the root of the repository.
    pub needed: Vec<String>,
    /// The paths that surely exist after the script.
    pub written: Vec<String>,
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
    /// The number of `&&` in the current list outside brackets.
    and_count: usize,
    /// What counts only if the result of the current list does.
    list: Vec<Use>,
    /// What counts in any case.
    sure: Vec<Use>,
    /// The paths that the script has made.
    made: Vec<String>,
    /// `set -e`
    is_strict: bool,
    after_list: bool,
    /// Another program has run. It may have changed any file.
    other_ran: bool,
}

impl Script {
    fn path(&self, word: &Word) -> Option<String> {
        let is_path = !word.is_open && !word.text.is_empty() && !word.text.starts_with('/');
        is_path.then(|| posix_normpath(&format!("./{}/{}", self.folder, word.text)))
    }

    fn need(&mut self, path: String) {
        let key = control_alias_key(&path);
        let is_made = |made: &String| is_below(&key, &control_alias_key(made));
        if !self.other_ran && !self.made.iter().any(is_made) {
            self.list.push(Use {
                path,
                is_write: false,
                command: self.commands,
            });
        }
    }

    fn read(&mut self, word: &Word) {
        if let Some(path) = self.path(word) {
            self.need(path);
        }
    }

    fn write(&mut self, word: &Word) {
        // `> $FILE` may make any file.
        self.other_ran |= word.is_open;
        let Some(path) = self.path(word) else {
            return;
        };
        // The folder of a new file must exist.
        let folder = posix_dirname(&path);
        if !folder.is_empty() {
            self.need(folder.to_owned());
        }
        if !self.other_ran {
            // The first command of a list runs in any case.
            let uses = if self.and_count == 0 {
                &mut self.sure
            } else {
                &mut self.list
            };
            uses.push(Use {
                path: path.clone(),
                is_write: true,
                command: self.commands,
            });
        }
        self.made.push(path);
    }

    /// The script may delete what it has written.
    fn forget_writes(&mut self) {
        self.list.retain(|used| !used.is_write);
        self.sure.retain(|used| !used.is_write);
    }

    /// The result of a list counts only at the end of the script, or after `set -e`. That option
    /// ignores the result of a command before `&&`, and the command after it may not run.
    fn end_list(&mut self) {
        if take(&mut self.after_list) {
            let list = take(&mut self.list);
            if self.open.is_empty() {
                let is_single = take(&mut self.and_count) == 0;
                let last = list
                    .into_iter()
                    .filter(|used| used.command == self.commands);
                self.sure
                    .extend(last.filter(|_| self.is_strict && is_single));
            }
        }
    }

    /// Follow the command, or return `None` if it is not simple.
    fn end_command(&mut self) -> Option<()> {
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
                [first, ..] if matches!(&*first.text, "env" | "command" | "time") => 1,
                [uv, run, ..] if uv.text == "uv" && run.text == "run" => 2,
                _ => break,
            };
            words.drain(..prefix);
        }
        if words.is_empty() {
            return Some(());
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
            _ if CONTROL.contains(&name) => return None,
            "cd" => {
                let [to] = &words[..] else {
                    return None;
                };
                let folder = self.path(to).filter(|_| is_operand(to))?;
                self.folder = if folder == "." {
                    String::new()
                } else {
                    folder.clone()
                };
                self.need(folder);
            }
            "set" => {
                // The words after `--`, or after another word, are not options.
                let is_option = |word: &&Word| {
                    let text = &word.text;
                    (is_flags(text) && text != "-" || text.starts_with('+')) && !word.is_open
                };
                let options: Vec<_> = words.iter().take_while(is_option).collect();
                let is_off = options.iter().any(|word| word.text.starts_with('+'));
                let is_on = options.iter().any(|word| word.text.contains('e'));
                self.is_strict = !is_off && (self.is_strict || is_on);
            }
            "echo" | "printf" | "true" | ":" | "pwd" => {}
            "rm" => self.forget_writes(),
            "mkdir" => {
                self.other_ran |= words.iter().any(|word| word.is_open);
                let paths: Vec<_> = words.iter().filter_map(|word| self.path(word)).collect();
                for path in paths {
                    // `mkdir -p` makes the folders above too.
                    let above = path
                        .match_indices('/')
                        .map(|(end, _)| path[..end].to_owned());
                    self.made.extend(above);
                    self.made.push(path);
                }
            }
            // This option makes no file.
            "touch" if has_only("acm") && options.contains('c') => {}
            "touch" | "tee" if has_only("acm") => {
                words.retain(is_operand);
                words.iter().for_each(|word| self.write(word));
            }
            "type" | "cat" | "ls" | "wc" if has_only("aAclnmrRsvhiwpFtu1") => {
                words.retain(is_operand);
                words.iter().for_each(|word| self.read(word));
            }
            "head" | "tail" | "sort" if has_only("cnru0123456789") => {
                // `-n 5`
                let mut is_value = false;
                words.retain(|word| {
                    let is_file = is_operand(word) && !is_value;
                    is_value =
                        name != "sort" && !is_operand(word) && word.text.ends_with(['c', 'n']);
                    is_file
                });
                words.iter().for_each(|word| self.read(word));
            }
            "cp" | "mv" | "copy" | "move" if has_only("aflnpPrRv") => {
                if matches!(name, "mv" | "move") {
                    self.forget_writes();
                }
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
                    self.read(&program);
                } else if is_shell || runs_file.contains(&name) {
                    let file = words.iter().position(|word| !(is_shell && is_flag(word)));
                    if let Some(file) = file.filter(|at| is_operand(&words[*at])) {
                        self.read(&words[file]);
                    }
                }
                self.other_ran = true;
                self.forget_writes();
            }
        }
        Some(())
    }

    fn follow(mut self, script: &str) -> Option<ScriptUses> {
        // Whether the next word is the file of `<` or `>`.
        let (mut reads, mut writes) = (false, false);
        for item in items(script)? {
            if !matches!(item, Item::Word(_) | Item::Read | Item::Write) {
                self.end_command()?;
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
                Item::And => self.and_count += 1,
                Item::Next => self.after_list = true,
                Item::Pipe => self.list.clear(),
                Item::Open => {
                    self.end_list();
                    self.open.push((self.folder.clone(), self.is_strict));
                }
                Item::Close => (self.folder, self.is_strict) = self.open.pop()?,
            }
            (reads, writes) = (false, false);
        }
        self.end_command()?;
        let mut uses = ScriptUses {
            is_simple: true,
            ..ScriptUses::default()
        };
        for used in self.sure.into_iter().chain(self.list) {
            let paths = if used.is_write {
                &mut uses.written
            } else {
                &mut uses.needed
            };
            paths.push(used.path);
        }
        Some(uses)
    }
}

/// Stands for a character after `\`, which does not end a word.
fn hidden(c: char) -> char {
    let is_end = c.is_ascii() && (c.is_whitespace() || ";|&<>()[]{},:=".contains(c));
    let hidden = char::from_u32(0xE000 + u32::from(c)).filter(|_| is_end);
    hidden.unwrap_or(c)
}

/// `text` with the characters that [`readable_script`] has hidden.
pub(super) fn with_hidden(text: &str) -> String {
    let shown = |c: char| {
        let ascii = u32::from(c).checked_sub(0xE000).filter(|c| *c < 0x80);
        ascii.and_then(char::from_u32).unwrap_or(c)
    };
    text.chars().map(shown).collect()
}

/// A script with each escaped character as [`items`] reads it. A character that would end a word is
/// hidden until [`with_hidden`]. Comments stay, because finding them needs a complete shell parser.
pub(super) fn readable_script(script: &str) -> String {
    let mut text = String::new();
    let mut quote = None;
    let mut chars = script.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                let mut count = 1;
                while chars.next_if_eq(&'\\').is_some() {
                    count += 1;
                }
                // In quotes, the text may be another script, which reads the backslashes again.
                let is_script_space = quote.is_some() && chars.peek() == Some(&' ');
                if is_script_space || (quote != Some('\'') && count % 2 == 1) {
                    text.extend(chars.next().filter(|c| *c != '\n').map(hidden));
                } else if quote.is_none() {
                    text.push('\\');
                }
            }
            '\'' | '"' => {
                if quote.is_none() {
                    quote = Some(c);
                } else if quote == Some(c) {
                    quote = None;
                }
                text.push(c);
            }
            _ => text.push(c),
        }
    }
    text
}

/// The position of the shell in `command` if the argument at `index` is the script of its `-c`.
pub(super) fn shell_of_script(command: &[String], index: usize) -> Option<usize> {
    let (option, before) = command.get(..index)?.split_last()?;
    let is_shell = |arg: &String| SHELLS.contains(&posix_basename(arg));
    let shell = before.iter().position(is_shell)?;
    (is_flags(option) && option.ends_with('c')).then_some(shell)
}

fn is_flags(arg: &str) -> bool {
    arg.starts_with('-') && !arg.starts_with("--")
}

/// Whether the shell reads all of `arguments` as its own options, and none of them is `-c`. Otherwise,
/// a later `-c` may belong to the script or the file that the shell runs.
fn are_shell_options(arguments: &[String]) -> bool {
    let mut is_value = false;
    arguments.iter().all(|arg| {
        // `-o pipefail`
        if take(&mut is_value) {
            return true;
        }
        is_value = is_flags(arg) && arg.ends_with('o');
        let is_long = arg.starts_with("--") && arg.len() > 2;
        is_long || (is_flags(arg) && arg.len() > 1 && !arg.contains(['c', 's']))
    })
}

/// What the argument at `index` of `command` needs and writes, if it is the script of `sh -c` or
/// `cmd /c`.
pub(super) fn script_uses(command: &[String], index: usize) -> Option<ScriptUses> {
    let (option, before) = command.get(..index)?.split_last()?;
    let is_cmd = |arg: &String| matches!(posix_basename(arg), "cmd" | "cmd.exe");
    if option.eq_ignore_ascii_case("/c") && before.iter().any(is_cmd) {
        let script = command[index].replace('\\', "/");
        return Some(Script::default().follow(&script).unwrap_or_default());
    }
    let shell = shell_of_script(command, index)?;
    if !are_shell_options(&command[shell + 1..index - 1]) {
        return Some(ScriptUses::default());
    }
    let mut options = command[shell + 1..index].iter();
    let start = Script {
        is_strict: options.any(|arg| is_flags(arg) && arg.contains('e')),
        ..Script::default()
    };
    Some(start.follow(&command[index]).unwrap_or_default())
}
