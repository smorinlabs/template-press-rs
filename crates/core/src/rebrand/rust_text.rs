//! Rust source and doctest lexer for `[[cargo_split]]` and Rust source-path safety.
//!
//! Ported from `template_press.rebrand.rust_text`. Every offset and [`Span`] is a UTF-8 byte
//! offset into the input `&str`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use regex::Regex;

/// Half-open UTF-8 byte span `(start, end)`.
pub(crate) type Span = super::keep_names::Span;

/// Half-open UTF-8 byte segment `(start, end)` of one doc line.
pub type Segment = (usize, usize);

/// What Cargo makes of a string literal holding a crate name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StringRole {
    /// `feature = "<name>"` inside `cfg`/`cfg!`/`cfg_attr`.
    Feature,
    /// `include_*!` or `#[path]` / `#[cfg_attr(..., path = ...)]` argument.
    Path,
    /// Other side of a `env!("CARGO_PKG_NAME")` comparison or `assert_eq!`/`assert_ne!`.
    PkgName,
    /// Unprovable string literal.
    Other,
}

/// Resolution category for a path-role string literal in Rust source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PathKind {
    /// `include!`, `include_str!`, or `include_bytes!` argument.
    Include,
    /// `#[path = "..."]` on an external `mod name;` or similar.
    ModulePath,
    /// `#[path = "..."]` or `#[cfg_attr(..., path = "...")]` on an inline `mod name { ... }`.
    InlineDir,
}

/// One string literal: its outer span and content span (UTF-8 byte offsets).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RustString {
    /// Outer start offset (including prefix/quote).
    pub start: usize,
    /// Start offset of inner string content.
    pub content_start: usize,
    /// End offset of inner string content.
    pub content_end: usize,
    /// Outer end offset (after closing quote/hashes).
    pub end: usize,
    /// Unterminated literal or disagreed across doc-comment readings: never provable.
    pub open: bool,
    /// Every line segment of the enclosing doc cluster, empty for real code literals.
    pub doc: Vec<Segment>,
    /// 0-based line index inside `doc`.
    pub line: usize,
    /// Start lines where an enclosing doc code block may begin (negative = unread text).
    pub starts: Vec<isize>,
    /// Whole doc line following doc text the press cannot read.
    pub unread: bool,
}

/// One enclosing `mod name { ... }` block and any plain `#[path]` attributes on it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct InlineModule {
    /// Module identifier (without leading `r#`).
    pub name: String,
    /// Unconditional `#[path = "..."]`, if present.
    pub path: Option<String>,
    /// Conditional `#[cfg_attr(..., path = "...")]` values in declaration order.
    pub conditional_paths: Vec<String>,
}

/// One external `mod name;` declaration in Rust code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleDeclaration {
    /// UTF-8 byte offset of `mod`.
    pub offset: usize,
    /// Module identifier (without leading `r#`).
    pub name: String,
    /// Whether an unconditional `#[path = ...]` attribute gives its file.
    pub attributed: bool,
    /// Whether a `#[cfg_attr(..., path = ...)]` attribute may redirect it.
    pub conditional: bool,
    /// Enclosing inline `mod outer { ... }` chain, outermost first.
    pub inline: Vec<InlineModule>,
}

/// One path-role string literal together with its Rust resolution context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RustPathLiteral {
    /// Underlying string literal.
    pub literal: RustString,
    /// Whether it is an `include*!`, external `#[path]`, or inline-module directory `#[path]`.
    pub kind: PathKind,
    /// Enclosing inline modules.
    pub inline: Vec<InlineModule>,
}

/// Fence tags that name another language (never compiled as Rust doctests by rustdoc).
pub const NOT_RUST_TAGS: &[&str] = &[
    "asm",
    "bash",
    "c",
    "console",
    "cpp",
    "css",
    "diff",
    "dockerfile",
    "html",
    "ini",
    "javascript",
    "json",
    "makefile",
    "markdown",
    "md",
    "notrust",
    "plain",
    "plaintext",
    "python",
    "sh",
    "shell",
    "sql",
    "text",
    "toml",
    "txt",
    "typescript",
    "xml",
    "yaml",
    "yml",
];

const LINES_BEFORE: usize = 40;
const LINES_AFTER: usize = 8;
const MAX_OPEN: usize = 6;
const MAX_STATES: isize = (2 * MAX_OPEN + 2) as isize;
const STRING_PREFIXES: &[&str] = &["r", "b", "br", "c", "cr"];
const QUOTING_MACROS: &[&str] = &["stringify", "concat"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum LexState {
    Code,
    String,
    Raw(usize),
    Comment(usize),
}

type DocStart = (isize, bool);
type DocReading = (LexState, Vec<DocStart>);
type LexedLine = (Vec<RustString>, Vec<Span>, LexState);
type LexedRow = (LexedLine, Vec<DocStart>);

struct DocLiteralsResult {
    literals: BTreeMap<usize, Vec<RustString>>,
    cut: bool,
    quoted: Vec<Span>,
    open_end: bool,
    chars: Vec<Span>,
}

static CHAR_LITERAL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^'(?:\\u\{[0-9A-Fa-f_]+\}|\\x[0-9A-Fa-f]{2}|\\.|[^\\'\r\n])'")
        .expect("valid char literal regex")
});
static CHAR_LITERAL_ANY_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"'(?:\\u\{[0-9A-Fa-f_]+\}|\\x[0-9A-Fa-f]{2}|\\.|[^\\'\r\n])'")
        .expect("valid char literal regex")
});
static FEATURE_BEFORE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bfeature\s*=\s*$").expect("valid feature regex"));
static CFG_CALL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(?:cfg!?|cfg_attr)\s*$").expect("valid cfg regex"));
static PKG_BEFORE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?:env!\(\s*"CARGO_PKG_NAME"\s*\)\s*(?:==|!=)\s*|\bassert_(?:eq|ne)!\(\s*env!\(\s*"CARGO_PKG_NAME"\s*\)\s*,\s*)$"#)
        .expect("valid pkg before regex")
});
static PKG_BEFORE_ASSERT_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"assert_(?:eq|ne)!\(\s*env!\(\s*"CARGO_PKG_NAME"\s*\)\s*,\s*$"#)
        .expect("valid pkg assert regex")
});
static PKG_AFTER_CMP_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^\s*(?:==|!=)\s*env!\(\s*"CARGO_PKG_NAME"\s*\)"#)
        .expect("valid pkg after cmp regex")
});
static ASSERT_BEFORE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bassert_(?:eq|ne)!\(\s*$").expect("valid assert before regex"));
static PKG_AFTER_ARG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^\s*,\s*env!\(\s*"CARGO_PKG_NAME"\s*\)\s*[,)]"#)
        .expect("valid pkg after arg regex")
});
static ARG_END_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*[,)]").expect("valid arg end regex"));
static OPERAND_END_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(?:[),;\]}{]|&&|\|\|)").expect("valid operand end regex"));
static OPERAND_START_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:(?:^|[(,{;\[])|(?:^|[^=!<>])=|&&|\|\||!|\b(?:if|while|return|match))\s*$")
        .expect("valid operand start regex")
});
static INCLUDE_BEFORE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(?:include_str|include_bytes|include)\s*!\s*[(\[{]\s*$")
        .expect("valid include regex")
});
static OUTER_PATH_ATTR_BEFORE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"#\s*\[\s*path\s*=\s*$").expect("valid outer path regex"));
static PATH_BEFORE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?:\b(?:include_str|include_bytes|include)\s*!\s*[(\[{]\s*|#!?\s*\[\s*path\s*=\s*)$",
    )
    .expect("valid path before regex")
});
static CFG_ATTR_PATH_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[(,]\s*path\s*=\s*$").expect("valid cfg_attr path regex"));
static CFG_ATTR_CALL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bcfg_attr\s*$").expect("valid cfg_attr call regex"));
static QUOTING_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(?:stringify|concat)\b").expect("valid quoting name regex"));
static ATTRIBUTE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^#!?\s*\[").expect("valid attr regex"));
static DOC_ATTRIBUTE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bdoc\s*=|\$").expect("valid doc attr regex"));
static DOC_VALUE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bdoc\s*=\s*").expect("valid doc val regex"));
static PLAIN_VALUE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^"[^"\\]*""#).expect("valid plain val regex"));
static MODULE_FILE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:pub(?:\s*\([^)]*\))?\s+)?mod\s+\w+\s*;").expect("valid mod file regex")
});
static FENCE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(`{3,}|~{3,})(.*)$").expect("valid fence regex"));
static FENCE_MARK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"`{3,}|~{3,}").expect("valid fence mark regex"));
static INDENTED_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\t| {4}").expect("valid indented regex"));
static ODD_SPACE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[^\S ]").expect("valid odd space regex"));
static FENCE_TAG_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]+$").expect("valid fence tag regex"));
static QUOTING_RENAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(?:stringify|concat)\s+as\b").expect("valid rename regex"));
static USE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\buse\b").expect("valid use regex"));
static MODULE_DECL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\bmod\s+(?:r#)?(?P<name>[^\W\d]\w*)\s*;").expect("valid mod decl regex")
});
static PATH_ATTR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"#\s*\[\s*path\s*=").expect("valid path attr regex"));
static INLINE_MOD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\bmod\s+(?:r#)?(?P<name>[^\W\d]\w*)\s*\{").expect("valid inline mod regex")
});
static PATH_VALUE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"\bpath\s*=\s*"""#).expect("valid path value regex"));
static QUOTE_HASHES_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""(#*)"#).expect("valid quote hashes regex"));

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_ident_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

fn next_char_len(text: &str, idx: usize) -> usize {
    text[idx..].chars().next().map_or(1, char::len_utf8)
}

/// Blank every non-`\n` byte to `' '` so UTF-8 byte offsets stay 1-to-1 with `text`.
fn blank_preserving_offsets(piece: &str) -> String {
    let mut out = String::with_capacity(piece.len());
    for &b in piece.as_bytes() {
        out.push(if b == b'\n' { '\n' } else { ' ' });
    }
    out
}

fn is_preceded_by_raw_mod_prefix(code: &str, mod_start: usize) -> bool {
    code[..mod_start].ends_with("r#")
}

/// Every string literal in `text`, skipping comments and char literals (including compiled doctests).
#[must_use]
pub fn rust_strings(text: &str) -> Vec<RustString> {
    scan(text).0
}

/// Offsets of `mod name;` declarations whose outer docs may end inside a string, comment, or quoting call.
#[must_use]
pub fn cut_module_docs(text: &str) -> Vec<usize> {
    scan(text).1
}

/// Argument spans of every `stringify!` and `concat!` call in `text` (code and compiled doctests).
#[must_use]
pub fn quoted_spans(text: &str) -> Vec<Span> {
    scan(text).2
}

/// Offsets where `text` renames `stringify!` or `concat!` in a `use` item.
#[must_use]
pub fn quoting_renames(text: &str) -> Vec<usize> {
    let mut code = String::with_capacity(text.len());
    let mut index = 0;
    while index < text.len() {
        if text[index..].starts_with("//") || text[index..].starts_with("/*") {
            let end = comment_end(text, index);
            let piece = &text[index..end];
            if is_doc(text, index, end) {
                code.push_str(piece);
            } else {
                code.push_str(&blank_preserving_offsets(piece));
            }
            index = end;
        } else {
            let (end, literal) = scan_token(text, index);
            let piece = &text[index..end];
            if literal.is_some() {
                code.push_str(&blank_preserving_offsets(piece));
            } else {
                code.push_str(piece);
            }
            index = end;
        }
    }
    QUOTING_RENAME_RE
        .find_iter(&code)
        .filter(|found| {
            let stmt_start = code[..found.start()].rfind(';').map_or(0, |pos| pos + 1);
            USE_RE.is_match(&code[stmt_start..found.start()])
        })
        .map(|found| found.start())
        .collect()
}

fn code_view(text: &str) -> (String, BTreeMap<usize, RustString>) {
    let mut out = String::with_capacity(text.len());
    let mut literals = BTreeMap::new();
    let mut index = 0;
    while index < text.len() {
        if text[index..].starts_with("//") || text[index..].starts_with("/*") {
            let end = comment_end(text, index);
            out.push_str(&blank_preserving_offsets(&text[index..end]));
            index = end;
        } else {
            let (end, literal) = scan_token(text, index);
            let piece = &text[index..end];
            if let Some(lit) = literal {
                literals.insert(index, lit);
                if piece.len() >= 2 {
                    out.push_str("\"\"");
                    out.push_str(&blank_preserving_offsets(&piece[2..]));
                } else {
                    out.push_str(&blank_preserving_offsets(piece));
                }
            } else if piece.starts_with('\'') && piece.len() > 1 {
                out.push_str(&blank_preserving_offsets(piece));
            } else {
                out.push_str(piece);
            }
            index = end;
        }
    }
    (out, literals)
}

/// `text` with comments and char literals blanked and string literals reduced to `""`, preserving byte offsets.
#[must_use]
pub fn rust_code_view(text: &str) -> String {
    code_view(text).0
}

fn mod_path_attributes(
    text: &str,
    code: &str,
    item_start: usize,
    mod_start: usize,
    literals: &BTreeMap<usize, RustString>,
) -> (Option<String>, Vec<String>, Vec<usize>) {
    let attributes = &code[item_start..mod_start];
    let mut unconditional = None;
    let mut conditional = Vec::new();
    let mut offsets = Vec::new();
    for m in PATH_VALUE_RE.find_iter(attributes) {
        let before_quotes = m.end() - 2;
        let lit_offset = item_start + before_quotes;
        let Some(literal) = literals.get(&lit_offset) else {
            continue;
        };
        if literal.open {
            continue;
        }
        let value = text[literal.content_start..literal.content_end].to_owned();
        if OUTER_PATH_ATTR_BEFORE_RE.is_match(&attributes[..before_quotes]) {
            unconditional = Some(value);
            offsets.push(lit_offset);
        } else if cfg_attr_path(attributes, before_quotes) {
            conditional.push(value);
            offsets.push(lit_offset);
        }
    }
    (unconditional, conditional, offsets)
}

enum ScanEvent {
    Mod { name: String },
    PathLit,
    Brace(u8),
}

fn scan_modules(text: &str) -> (Vec<ModuleDeclaration>, Vec<RustPathLiteral>) {
    let (code, literals) = code_view(text);
    let mut inline_openers: BTreeMap<usize, (usize, String)> = BTreeMap::new();
    for caps in INLINE_MOD_RE.captures_iter(&code) {
        let whole = caps.get(0).expect("full match");
        if is_preceded_by_raw_mod_prefix(&code, whole.start()) {
            continue;
        }
        let name = caps.name("name").expect("name").as_str().to_owned();
        inline_openers.insert(whole.end() - 1, (whole.start(), name));
    }

    let all_path_strings: Vec<RustString> = rust_strings(text)
        .into_iter()
        .filter(|lit| string_role(text, lit, "\0") == StringRole::Path)
        .collect();
    let code_path_offsets: BTreeSet<usize> = all_path_strings
        .iter()
        .filter(|lit| lit.doc.is_empty())
        .map(|lit| lit.start)
        .collect();

    let mut events: Vec<(usize, u8, ScanEvent)> = Vec::new();
    for caps in MODULE_DECL_RE.captures_iter(&code) {
        let whole = caps.get(0).expect("full match");
        if is_preceded_by_raw_mod_prefix(&code, whole.start()) {
            continue;
        }
        let name = caps.name("name").expect("name").as_str().to_owned();
        events.push((whole.start(), 0, ScanEvent::Mod { name }));
    }
    for offset in code_path_offsets {
        events.push((offset, 0, ScanEvent::PathLit));
    }
    for (idx, &b) in code.as_bytes().iter().enumerate() {
        if matches!(b, b'{' | b'}') {
            events.push((idx, 1, ScanEvent::Brace(b)));
        }
    }
    events.sort_by_key(|(pos, rank, _)| (*pos, *rank));

    let mut stack: Vec<Option<InlineModule>> = Vec::new();
    let mut found_mods: Vec<ModuleDeclaration> = Vec::new();
    let mut enclosing_at: BTreeMap<usize, Vec<InlineModule>> = BTreeMap::new();
    let mut inline_dir_offsets: BTreeSet<usize> = BTreeSet::new();

    for (pos, _, event) in events {
        match event {
            ScanEvent::PathLit => {
                enclosing_at.insert(pos, stack.iter().filter_map(Clone::clone).collect());
            }
            ScanEvent::Brace(b'{') => {
                if let Some((opener_start, name)) = inline_openers.get(&pos) {
                    let item_start = code[..*opener_start]
                        .rfind([';', '{', '}'])
                        .map_or(0, |p| p + 1);
                    let (path_val, cond_vals, attr_offsets) =
                        mod_path_attributes(text, &code, item_start, *opener_start, &literals);
                    inline_dir_offsets.extend(attr_offsets);
                    stack.push(Some(InlineModule {
                        name: name.clone(),
                        path: path_val,
                        conditional_paths: cond_vals,
                    }));
                } else {
                    stack.push(None);
                }
            }
            ScanEvent::Brace(_) => {
                let _ = stack.pop();
            }
            ScanEvent::Mod { name } => {
                let item_start = code[..pos].rfind([';', '{', '}']).map_or(0, |p| p + 1);
                let attrs = &code[item_start..pos];
                let (_, cond_vals, _) =
                    mod_path_attributes(text, &code, item_start, pos, &literals);
                found_mods.push(ModuleDeclaration {
                    offset: pos,
                    name,
                    attributed: PATH_ATTR_RE.is_match(attrs),
                    conditional: !cond_vals.is_empty(),
                    inline: stack.iter().filter_map(Clone::clone).collect(),
                });
            }
        }
    }

    let mut found_paths = Vec::with_capacity(all_path_strings.len());
    for lit in all_path_strings {
        if !lit.doc.is_empty() {
            let line_start = lit.doc[lit.line].0;
            let kind = if INCLUDE_BEFORE_RE.is_match(&text[line_start..lit.start]) {
                PathKind::Include
            } else {
                PathKind::ModulePath
            };
            found_paths.push(RustPathLiteral {
                literal: lit,
                kind,
                inline: Vec::new(),
            });
        } else if INCLUDE_BEFORE_RE.is_match(&code[..lit.start]) {
            found_paths.push(RustPathLiteral {
                literal: lit,
                kind: PathKind::Include,
                inline: Vec::new(),
            });
        } else if inline_dir_offsets.contains(&lit.start) {
            let inline = enclosing_at.get(&lit.start).cloned().unwrap_or_default();
            found_paths.push(RustPathLiteral {
                literal: lit,
                kind: PathKind::InlineDir,
                inline,
            });
        } else {
            let inline = enclosing_at.get(&lit.start).cloned().unwrap_or_default();
            found_paths.push(RustPathLiteral {
                literal: lit,
                kind: PathKind::ModulePath,
                inline,
            });
        }
    }

    (found_mods, found_paths)
}

/// Every external `mod name;` declaration and path-role string literal in `text`.
#[must_use]
pub fn rust_source_structure(text: &str) -> (Vec<ModuleDeclaration>, Vec<RustPathLiteral>) {
    scan_modules(text)
}

/// Every external `mod name;` declaration in `text` with its enclosing inline modules.
#[must_use]
pub fn module_declarations(text: &str) -> Vec<ModuleDeclaration> {
    scan_modules(text).0
}

/// Every path-role string literal in `text` with its resolution context.
#[must_use]
pub fn rust_path_literals(text: &str) -> Vec<RustPathLiteral> {
    scan_modules(text).1
}

/// Whether any span in `spans` wholly contains `span`.
#[must_use]
pub fn span_within(spans: &[Span], span: Span) -> bool {
    spans
        .iter()
        .any(|&(low, high)| low <= span.0 && span.1 <= high)
}

fn scan(text: &str) -> (Vec<RustString>, Vec<usize>, Vec<Span>, Vec<Span>) {
    let mut found: Vec<RustString> = Vec::new();
    let mut cut: BTreeSet<usize> = BTreeSet::new();
    let mut quoted: Vec<Span> = Vec::new();
    let mut chars: Vec<Span> = Vec::new();
    let mut docs: BTreeMap<usize, Vec<RustString>> = BTreeMap::new();

    let mut index = 0usize;
    let length = text.len();
    let mut last: Option<u8> = None;
    let mut attribute_end = 0usize;
    let mut unread = false;
    let mut pending = false;
    let mut calling = false;
    let mut called = false;
    let mut macros: Vec<bool> = Vec::new();
    let mut calls: Vec<bool> = Vec::new();
    let mut held = 0usize;
    let mut segment = 0usize;
    let mut word = String::new();
    let mut bang = false;
    let mut quoting = false;

    while index < length {
        if text[index..].starts_with("//") || text[index..].starts_with("/*") {
            let end = comment_end(text, index);
            if is_doc(text, index, end) {
                if !docs.contains_key(&index) {
                    let inner = text.as_bytes().get(index + 2) == Some(&b'!');
                    let clean = matches!(last, None | Some(b'{' | b'}' | b';' | b',' | b'('))
                        && !macros.last().copied().unwrap_or(false);
                    let cluster = doc_cluster(
                        text,
                        index,
                        clean,
                        unread || (inner && pending),
                        calling || (inner && called),
                    );
                    for (k, v) in cluster.literals {
                        docs.insert(k, v);
                    }
                    quoted.extend(cluster.quoted);
                    chars.extend(cluster.chars);
                    pending = !inner && (cluster.hidden || cluster.cut);
                    called = !inner && cluster.calling;
                    if (cluster.cut || cluster.calling)
                        && !inner
                        && MODULE_FILE_RE.is_match(&text[cluster.end..])
                    {
                        cut.insert(cluster.end);
                    }
                }
                if let Some(literals) = docs.remove(&index) {
                    found.extend(literals);
                }
            } else if held > 0 {
                quoted.push((segment, index));
                segment = end;
            }
            index = end;
            continue;
        }
        let start = index;
        if text.as_bytes()[index] == b'#' && index >= attribute_end {
            attribute_end = attribute_end_pos(text, index);
            if DOC_ATTRIBUTE_RE.is_match(&text[index..attribute_end]) {
                last = Some(b'#');
                let hides = hides_doc_text(text, index, attribute_end);
                let names = names_quoting(text, index, attribute_end);
                unread = unread || hides;
                calling = calling || names;
                if (hides || names) && text.as_bytes().get(index + 1) != Some(&b'!') {
                    pending = pending || hides;
                    called = called || names;
                    let item = item_start(text, index);
                    if MODULE_FILE_RE.is_match(&text[item..]) {
                        cut.insert(item);
                    }
                }
            }
        }
        let (next_idx, literal) = scan_token(text, index);
        index = next_idx;
        let has_lit = literal.is_some();
        if let Some(lit) = literal {
            found.push(lit);
        }
        let first_char = text[start..].chars().next().expect("non-empty token");
        let first_byte = text.as_bytes()[start];
        if matches!(first_byte, b'{' | b'(' | b'[') {
            macros.push(bang || macros.last().copied().unwrap_or(false));
            calls.push(quoting);
            if quoting && held == 0 {
                segment = start;
            }
            if quoting {
                held += 1;
            }
        } else if matches!(first_byte, b'}' | b')' | b']') {
            let _ = macros.pop();
            if calls.pop() == Some(true) {
                held -= 1;
                if held == 0 {
                    quoted.push((segment, index));
                }
            }
        }
        if first_byte == b'!' {
            bang = !word.is_empty();
        } else if !(first_char.is_whitespace() || is_ident_char(first_char)) || has_lit {
            bang = false;
        }
        if !first_char.is_whitespace() {
            quoting = first_byte == b'!' && QUOTING_MACROS.contains(&word.as_str());
            if is_ident_char(first_char) && !has_lit {
                word.clear();
                word.push_str(&text[start..index]);
            } else {
                word.clear();
            }
        }
        if start >= attribute_end && !first_char.is_whitespace() {
            last = Some(text.as_bytes()[index - 1]);
            unread = false;
            calling = false;
            if matches!(last, Some(b';' | b'}')) {
                pending = false;
                called = false;
            }
        }
    }
    if held > 0 {
        quoted.push((segment, length));
    }
    (found, cut.into_iter().collect(), quoted, chars)
}

fn item_start(text: &str, mut position: usize) -> usize {
    while position < text.len() {
        let ch = text[position..].chars().next().expect("char");
        if ch.is_whitespace() {
            position += ch.len_utf8();
        } else if text[position..].starts_with("//") || text[position..].starts_with("/*") {
            position = comment_end(text, position);
        } else {
            let end = attribute_end_pos(text, position);
            if end > position {
                position = end;
            } else {
                break;
            }
        }
    }
    position
}

fn hides_doc_text(text: &str, start: usize, end: usize) -> bool {
    let attribute = &text[start..end];
    DOC_VALUE_RE.find_iter(attribute).any(|found| {
        let Some(plain) = PLAIN_VALUE_RE.find(&attribute[found.end()..]) else {
            return true;
        };
        let s = plain.as_str();
        s.contains("/*") || s.contains("*/")
    })
}

fn names_quoting(text: &str, start: usize, end: usize) -> bool {
    let mut index = start;
    while index < end {
        if text[index..].starts_with("//") || text[index..].starts_with("/*") {
            index = comment_end(text, index);
            continue;
        }
        let (next_idx, literal) = scan_token(text, index);
        index = next_idx;
        if let Some(lit) = literal
            && QUOTING_NAME_RE.is_match(&text[lit.content_start..lit.content_end])
        {
            return true;
        }
    }
    false
}

fn scan_token(text: &str, index: usize) -> (usize, Option<RustString>) {
    let bytes = text.as_bytes();
    let b = bytes[index];
    if b == b'"' {
        let lit = scan_quoted(text, index, index + 1);
        return (lit.end, Some(lit));
    }
    if b == b'\'' {
        if let Some(m) = CHAR_LITERAL_RE.find(&text[index..]) {
            return (index + m.end(), None);
        }
        return (index + 1, None);
    }
    if !is_ident_byte(b) {
        return (index + next_char_len(text, index), None);
    }
    let mut word_end = index;
    while word_end < bytes.len() && is_ident_byte(bytes[word_end]) {
        word_end += 1;
    }
    let word = &text[index..word_end];
    if !STRING_PREFIXES.contains(&word) {
        return (word_end, None);
    }
    match scan_prefixed(text, index, word_end, word) {
        Some(lit) => (lit.end, Some(lit)),
        None => (word_end, None),
    }
}

fn comment_end(text: &str, start: usize) -> usize {
    if text[start..].starts_with("/*") {
        return block_comment(text, start, 0).0;
    }
    text[start..]
        .find('\n')
        .map_or(text.len(), |rel| start + rel)
}

fn block_comment(text: &str, start: usize, mut depth: usize) -> (usize, usize) {
    let bytes = text.as_bytes();
    let mut index = start;
    while index < bytes.len() {
        if bytes[index..].starts_with(b"/*") {
            depth += 1;
            index += 2;
        } else if bytes[index..].starts_with(b"*/") {
            depth -= 1;
            index += 2;
            if depth == 0 {
                return (index, 0);
            }
        } else {
            index += next_char_len(text, index);
        }
    }
    (bytes.len(), depth)
}

fn is_doc(text: &str, start: usize, end: usize) -> bool {
    let bytes = text.as_bytes();
    let mark = bytes[start + 1];
    if mark == b'*' && end - start < 5 {
        return false;
    }
    let third = bytes.get(start + 2).copied();
    let fourth = bytes.get(start + 3).copied();
    third == Some(b'!') || (third == Some(mark) && fourth != Some(mark))
}

fn attribute_end_pos(text: &str, start: usize) -> usize {
    let Some(m) = ATTRIBUTE_RE.find(&text[start..]) else {
        return start;
    };
    let mut depth = 1usize;
    let mut index = start + m.end();
    while index < text.len() && depth > 0 {
        if text[index..].starts_with("//") || text[index..].starts_with("/*") {
            index = comment_end(text, index);
            continue;
        }
        let b = text.as_bytes()[index];
        if b == b'[' {
            depth += 1;
        } else if b == b']' {
            depth -= 1;
        }
        index = scan_token(text, index).0;
    }
    index
}

struct DocCluster {
    literals: BTreeMap<usize, Vec<RustString>>,
    end: usize,
    hidden: bool,
    cut: bool,
    quoted: Vec<Span>,
    calling: bool,
    chars: Vec<Span>,
}

fn doc_cluster(text: &str, index: usize, clean: bool, unread: bool, calling: bool) -> DocCluster {
    let inner = text.as_bytes().get(index + 2) == Some(&b'!');
    let mut lines: Vec<Segment> = Vec::new();
    let mut owners: Vec<usize> = Vec::new();
    let mut restarts: BTreeSet<usize> = BTreeSet::from([0]);
    let mut whole = clean && !inner;
    let mut sealed = inner;
    let mut hidden = unread;
    let mut after_hidden = unread;
    let mut unknown: BTreeSet<usize> = BTreeSet::new();
    let mut open_from: Option<usize> = calling.then_some(0);
    let mut position = index;
    let mut after_attribute = false;

    while position < text.len() {
        let ch = text[position..].chars().next().expect("char");
        if ch.is_whitespace() {
            position += ch.len_utf8();
            continue;
        }
        let attr_end = attribute_end_pos(text, position);
        if attr_end > position {
            if DOC_ATTRIBUTE_RE.is_match(&text[position..attr_end]) {
                whole = false;
                sealed = sealed && !text[position..attr_end].contains('$');
                if hides_doc_text(text, position, attr_end) {
                    hidden = true;
                    after_hidden = true;
                }
                if open_from.is_none() && names_quoting(text, position, attr_end) {
                    open_from = Some(lines.len());
                }
            }
            after_attribute = true;
            position = attr_end;
        } else if text[position..].starts_with("//") || text[position..].starts_with("/*") {
            let end = comment_end(text, position);
            if is_doc(text, position, end) {
                if (text.as_bytes().get(position + 2) == Some(&b'!')) != inner {
                    break;
                }
                let block = text.as_bytes()[position + 1] == b'*';
                whole = whole && !block;
                if after_attribute {
                    restarts.insert(lines.len());
                    after_attribute = false;
                }
                if after_hidden {
                    unknown.insert(lines.len());
                    after_hidden = false;
                }
                let body_end = if block { end - 2 } else { end };
                let body = doc_lines(text, position + 3, body_end);
                let count = body.len();
                lines.extend(body);
                owners.extend(std::iter::repeat_n(position, count));
            }
            position = end;
        } else {
            break;
        }
    }

    sealed = sealed && !after_hidden;
    let unread_from = if sealed || unknown.is_empty() {
        lines.len()
    } else {
        *unknown.first().expect("non-empty unknown")
    };
    let DocLiteralsResult {
        literals,
        cut,
        mut quoted,
        open_end,
        chars,
    } = doc_literals(
        text,
        &lines,
        &owners,
        &restarts,
        whole,
        sealed,
        unread_from,
        &unknown,
    );
    if let Some(from_line) = open_from
        && from_line < lines.len()
    {
        quoted.push((lines[from_line].0, lines[lines.len() - 1].1));
    }
    let out_calling = !sealed && (open_end || open_from.is_some());
    DocCluster {
        literals,
        end: position,
        hidden,
        cut,
        quoted,
        calling: out_calling,
        chars,
    }
}

fn doc_lines(text: &str, mut start: usize, end: usize) -> Vec<Segment> {
    let mut out = Vec::new();
    while let Some(rel) = text[start..end].find('\n') {
        let nl = start + rel;
        let end_of_line = nl - usize::from(nl > start && text.as_bytes()[nl - 1] == b'\r');
        out.push((start, end_of_line));
        start = nl + 1;
    }
    let line_end = end
        - usize::from(
            end > start
                && text.as_bytes()[end - 1] == b'\r'
                && text.as_bytes().get(end) == Some(&b'\n'),
        );
    out.push((start, line_end));
    out
}

#[expect(
    clippy::too_many_arguments,
    reason = "mirrors Python _doc_literals state inputs directly for exact parity"
)]
fn doc_literals(
    text: &str,
    lines: &[Segment],
    owners: &[usize],
    restarts: &BTreeSet<usize>,
    mut proven: bool,
    sealed: bool,
    mut unread_from: usize,
    unknown: &BTreeSet<usize>,
) -> DocLiteralsResult {
    let bodies: Vec<&str> = lines.iter().map(|&(low, high)| &text[low..high]).collect();
    let margin = bodies
        .iter()
        .filter(|body| !body.trim().is_empty())
        .map(|body| body.len() - body.trim_start_matches(' ').len())
        .min()
        .unwrap_or(0);
    proven = proven && margin <= 3 && !bodies.iter().any(|b| ODD_SPACE_RE.is_match(b));
    let unseen = !proven;

    let mut readings: Vec<DocReading> = Vec::new();
    let mut lexed: Vec<(usize, Vec<LexedRow>)> = Vec::new();
    let mut closed: BTreeMap<DocStart, isize> = BTreeMap::new();
    let mut fence = String::new();
    let mut skipped = false;

    for (number, &body) in bodies.iter().enumerate() {
        if unknown.contains(&number) && number < unread_from {
            for (_, starts) in &readings {
                for &s in starts {
                    closed.insert(s, number.cast_signed() - 1);
                }
            }
            let tail = bodies[number..].join("\n");
            if let Some(states) = open_states(&tail) {
                readings = states
                    .into_iter()
                    .enumerate()
                    .map(|(n, state)| {
                        (
                            state,
                            vec![(
                                -1 - number.cast_signed() * MAX_STATES - n.cast_signed(),
                                true,
                            )],
                        )
                    })
                    .collect();
            } else {
                unread_from = number;
            }
        }
        if number >= unread_from {
            break;
        }
        let width = body.len() - body.trim_start_matches(' ').len();
        let marked = body.contains("```") || body.contains("~~~");
        let prose = !body.trim().is_empty() && !INDENTED_RE.is_match(body);
        let mut inside = !fence.is_empty();
        if !fence.is_empty() && closes_fence(body, &fence) && width.saturating_sub(margin) < 4 {
            fence.clear();
            inside = false;
            if width <= 3 {
                readings.clear();
                continue;
            }
            proven = false;
        }
        if inside {
            if skipped {
                continue;
            }
        } else if proven {
            let opener = (width == margin)
                .then(|| FENCE_RE.captures(&body[margin..]))
                .flatten();
            if let Some(caps) = opener {
                let mark = caps.get(1).expect("mark").as_str();
                let info = caps.get(2).expect("info").as_str();
                if mark.starts_with('~') || !info.contains('`') {
                    fence = mark.to_owned();
                    skipped = never_compiled(info);
                    readings = if skipped {
                        Vec::new()
                    } else {
                        vec![(LexState::Code, vec![(number.cast_signed() + 1, true)])]
                    };
                    continue;
                }
            }
            if marked || body.trim_start_matches(' ').starts_with('<') {
                proven = false;
            } else if prose {
                readings.clear();
                continue;
            }
        }
        if !inside {
            if prose {
                readings = lasting_readings(readings);
            }
            if unseen && restarts.contains(&number) {
                readings.push((LexState::Code, vec![(number.cast_signed(), true)]));
                readings = merge_readings(readings);
            }
            if INDENTED_RE.is_match(body) {
                readings.push((LexState::Code, vec![(number.cast_signed(), false)]));
                readings = merge_readings(readings);
            }
        }
        let row: Vec<(LexedLine, Vec<DocStart>)> = readings
            .into_iter()
            .map(|(state, starts)| (lex_line(body, state), starts))
            .collect();
        let mut next_readings = Vec::with_capacity(row.len() + 1);
        for ((_, _, state), starts) in &row {
            let mapped_starts: Vec<DocStart> = if *state == LexState::Code {
                for &s in starts {
                    closed.insert(s, number.cast_signed());
                }
                starts
                    .iter()
                    .map(|&(line_idx, durable)| {
                        if line_idx < 0 {
                            (number.cast_signed() + 1, true)
                        } else {
                            (line_idx, durable)
                        }
                    })
                    .collect()
            } else {
                starts.clone()
            };
            next_readings.push((*state, mapped_starts));
        }
        lexed.push((number, row));
        if marked && !proven {
            next_readings.push((LexState::Code, vec![(number.cast_signed() + 1, true)]));
        }
        readings = merge_readings(next_readings);
    }

    let cut = !sealed && readings.iter().any(|(state, _)| *state != LexState::Code);
    if !sealed {
        for (_, starts) in &readings {
            for &s in starts {
                closed.insert(s, bodies.len().cast_signed());
            }
        }
    }

    let mut found: BTreeMap<usize, Vec<RustString>> = BTreeMap::new();
    for &owner in owners {
        found.entry(owner).or_default();
    }
    for number in unread_from..bodies.len() {
        let (low, high) = lines[number];
        found.entry(owners[number]).or_default().push(RustString {
            start: low,
            content_start: low,
            content_end: high,
            end: high,
            open: true,
            doc: lines.to_vec(),
            line: number,
            starts: Vec::new(),
            unread: true,
        });
    }
    for (number, row) in &lexed {
        let mut binding: Vec<(&[RustString], &[Span], Vec<DocStart>)> = Vec::new();
        for ((literals, comments, _), starts) in row {
            let active: Vec<DocStart> = starts
                .iter()
                .copied()
                .filter(|s| closed.get(s).copied().unwrap_or(-1) >= number.cast_signed())
                .collect();
            if !active.is_empty() {
                binding.push((literals.as_slice(), comments.as_slice(), active));
            }
        }
        found
            .entry(owners[*number])
            .or_default()
            .extend(agreed_literals(&binding, lines, *number));
    }

    let code_lines: Vec<Segment> = lexed
        .iter()
        .filter(|(_, row)| !row.is_empty())
        .map(|(number, _)| lines[*number])
        .collect();
    let breaks: Vec<usize> = restarts
        .iter()
        .copied()
        .filter(|&n| n > 0 && n < lines.len())
        .map(|n| lines[n].0)
        .collect();
    let mut doc_chars = Vec::new();
    for &(low, high) in &code_lines {
        for m in CHAR_LITERAL_ANY_RE.find_iter(&text[low..high]) {
            doc_chars.push((low + m.start(), low + m.end()));
        }
    }
    let (calls, open_end) = doc_calls(text, &code_lines, &breaks);
    DocLiteralsResult {
        literals: found,
        cut,
        quoted: calls,
        open_end,
        chars: doc_chars,
    }
}

fn doc_calls(text: &str, lines: &[Segment], breaks: &[usize]) -> (Vec<Span>, bool) {
    let mut view = String::new();
    let base = lines.first().map_or(0, |&(low, _)| low);
    let mut position = base;
    for &(low, high) in lines {
        view.push_str(&blank_preserving_offsets(&text[position..low]));
        view.push_str(&text[low..high]);
        position = high;
    }
    let mut calls = Vec::new();
    let mut open_end = false;
    for name in QUOTING_NAME_RE.find_iter(&view) {
        let bang = item_start(&view, name.end());
        if view.as_bytes().get(bang) != Some(&b'!') {
            continue;
        }
        let opener = item_start(&view, bang + 1);
        if !matches!(view.as_bytes().get(opener), Some(b'(' | b'[' | b'{')) {
            continue;
        }
        let (end_opt, mut comments) = group_end(&view, opener + 1);
        let end = match end_opt {
            Some(e)
                if !breaks
                    .iter()
                    .any(|&cut| cut >= base && name.start() < cut - base && cut - base < e) =>
            {
                e
            }
            _ => {
                open_end = true;
                comments.clear();
                view.len()
            }
        };
        let mut start = name.start();
        for (low, high) in comments {
            calls.push((base + start, base + low));
            start = high;
        }
        calls.push((base + start, base + end));
    }
    (calls, open_end)
}

fn group_end(text: &str, mut index: usize) -> (Option<usize>, Vec<Span>) {
    let mut depth = 1usize;
    let mut comments = Vec::new();
    while index < text.len() && depth > 0 {
        if text[index..].starts_with("//") || text[index..].starts_with("/*") {
            let end = comment_end(text, index);
            if !is_doc(text, index, end) {
                comments.push((index, end));
            }
            index = end;
            continue;
        }
        let b = text.as_bytes()[index];
        if matches!(b, b'(' | b'[' | b'{') {
            depth += 1;
        } else if matches!(b, b')' | b']' | b'}') {
            depth -= 1;
        }
        index = scan_token(text, index).0;
    }
    ((depth == 0).then_some(index), comments)
}

fn open_states(doc: &str) -> Option<Vec<LexState>> {
    let hashes: isize = QUOTE_HASHES_RE
        .captures_iter(doc)
        .map(|c| c.get(1).expect("hashes").as_str().len().cast_signed())
        .max()
        .unwrap_or(-1);
    let depth = doc.matches("*/").count();
    if hashes > MAX_OPEN.cast_signed() || depth > MAX_OPEN {
        return None;
    }
    let mut out = Vec::new();
    if hashes >= 0 {
        out.push(LexState::String);
        for count in 0..=hashes.cast_unsigned() {
            out.push(LexState::Raw(count));
        }
    }
    for count in 1..=depth {
        out.push(LexState::Comment(count));
    }
    Some(out)
}

fn closes_fence(body: &str, fence: &str) -> bool {
    let run = body.trim_matches(' ');
    let ch = fence.chars().next().unwrap_or('`');
    run.len() >= fence.len() && run.chars().all(|c| c == ch)
}

fn never_compiled(info: &str) -> bool {
    let tags: Vec<&str> = info
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|t| !t.is_empty())
        .collect();
    if !tags.iter().all(|tag| FENCE_TAG_RE.is_match(tag)) {
        return false;
    }
    if tags.contains(&"ignore") {
        return !tags.iter().any(|tag| tag.starts_with("ignore-"));
    }
    !tags.is_empty() && tags.iter().all(|tag| NOT_RUST_TAGS.contains(tag))
}

/// 1-based line numbers of a Markdown file that rustdoc may compile as Rust doctests.
#[must_use]
pub fn compiled_markdown_lines(text: &str) -> BTreeSet<usize> {
    let mut found = BTreeSet::new();
    let mut fence = String::new();
    let mut compiled = false;
    let mut loose = false;
    let mut unproven = false;

    for (idx, raw) in text.split('\n').enumerate() {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let number = idx + 1;
        let body = line.trim_start_matches(' ');
        if unproven {
            found.insert(number);
            continue;
        }
        if loose && FENCE_MARK_RE.is_match(line) {
            unproven = true;
            found.insert(number);
            continue;
        }
        if !fence.is_empty() {
            if line.len() - body.len() < 4 && closes_fence(body, &fence) {
                fence.clear();
            } else if compiled {
                found.insert(number);
            }
            continue;
        }
        let opened = (line.len() - body.len() < 4)
            .then(|| FENCE_RE.captures(body))
            .flatten();
        if let Some(caps) = opened {
            let mark = caps.get(1).expect("mark").as_str();
            let info = caps.get(2).expect("info").as_str();
            if mark.starts_with('~') || !info.contains('`') {
                fence = mark.to_owned();
                compiled = !never_compiled(info.trim());
                continue;
            }
        }
        if FENCE_MARK_RE.is_match(line) {
            unproven = true;
        } else if body.starts_with('<') {
            loose = true;
        } else if INDENTED_RE.is_match(line) {
            found.insert(number);
        }
    }
    found
}

fn lasting_readings(readings: Vec<DocReading>) -> Vec<DocReading> {
    readings
        .into_iter()
        .filter_map(|(state, starts)| {
            let durable: Vec<DocStart> = starts.into_iter().filter(|&(_, d)| d).collect();
            (!durable.is_empty()).then_some((state, durable))
        })
        .collect()
}

fn merge_readings(readings: Vec<DocReading>) -> Vec<DocReading> {
    let mut order: Vec<LexState> = Vec::new();
    let mut by_state: BTreeMap<LexState, Vec<DocStart>> = BTreeMap::new();
    for (state, starts) in readings {
        let entry = by_state.entry(state).or_insert_with(|| {
            order.push(state);
            Vec::new()
        });
        for s in starts {
            if !entry.contains(&s) {
                entry.push(s);
            }
        }
    }
    order
        .into_iter()
        .filter_map(|state| by_state.remove(&state).map(|starts| (state, starts)))
        .collect()
}

fn lex_line(line: &str, state: LexState) -> LexedLine {
    let mut literals = Vec::new();
    let mut comments = Vec::new();
    let mut index = 0usize;

    match state {
        LexState::Code => {}
        LexState::Comment(depth) => {
            let (end, rem) = block_comment(line, 0, depth);
            comments.push((0, end));
            if rem > 0 {
                return (literals, comments, LexState::Comment(rem));
            }
            index = end;
        }
        LexState::String => {
            let mut rest = scan_quoted(line, 0, 0);
            rest.open = true;
            let still_open = rest.end == rest.content_end;
            let end = rest.end;
            literals.push(rest);
            if still_open {
                return (literals, comments, state);
            }
            index = end;
        }
        LexState::Raw(count) => {
            let closing = format!("\"{}", "#".repeat(count));
            let mut rest = scan_raw(line, 0, 0, &closing);
            rest.open = true;
            let still_open = rest.end == rest.content_end;
            let end = rest.end;
            literals.push(rest);
            if still_open {
                return (literals, comments, state);
            }
            index = end;
        }
    }

    while index < line.len() {
        if line[index..].starts_with("//") {
            comments.push((index, line.len()));
            break;
        }
        if line[index..].starts_with("/*") {
            let (end, depth) = block_comment(line, index, 0);
            comments.push((index, end));
            if depth > 0 {
                return (literals, comments, LexState::Comment(depth));
            }
            index = end;
            continue;
        }
        let (next_idx, literal) = scan_token(line, index);
        index = next_idx;
        let Some(mut lit) = literal else {
            continue;
        };
        if lit.end > lit.content_end {
            literals.push(lit);
            continue;
        }
        lit.open = true;
        let opener = &line[lit.start..lit.content_start];
        let next_state = if opener.contains('r') {
            LexState::Raw(opener.bytes().filter(|&b| b == b'#').count())
        } else {
            LexState::String
        };
        literals.push(lit);
        return (literals, comments, next_state);
    }
    (literals, comments, LexState::Code)
}

fn agreed_literals(
    readings: &[(&[RustString], &[Span], Vec<DocStart>)],
    doc: &[Segment],
    number: usize,
) -> Vec<RustString> {
    let base = doc[number].0;
    let mut sure: BTreeMap<RustString, BTreeSet<isize>> = BTreeMap::new();
    let mut doubted: Vec<Span> = Vec::new();
    for (literals, _, _) in readings {
        for literal in *literals {
            let mut holders = BTreeSet::new();
            let mut agreed = !literal.open;
            for (others, comments, starts) in readings {
                if others.contains(literal) {
                    for &(line_idx, _) in starts {
                        holders.insert(line_idx);
                    }
                } else if !comments
                    .iter()
                    .any(|&(low, high)| low <= literal.start && literal.end <= high)
                {
                    agreed = false;
                }
            }
            if agreed {
                sure.insert(literal.clone(), holders);
            } else {
                doubted.push((literal.start, literal.end));
            }
        }
    }

    let mut found: Vec<RustString> = sure
        .into_iter()
        .map(|(literal, holders)| RustString {
            start: literal.start + base,
            content_start: literal.content_start + base,
            content_end: literal.content_end + base,
            end: literal.end + base,
            open: false,
            doc: doc.to_vec(),
            line: number,
            starts: holders.into_iter().collect(),
            unread: false,
        })
        .collect();

    doubted.sort_unstable();
    let mut spans: Vec<Span> = Vec::new();
    for (low, high) in doubted {
        if let Some(last) = spans.last_mut()
            && low <= last.1
        {
            last.1 = last.1.max(high);
        } else {
            spans.push((low, high));
        }
    }
    for (low, high) in spans {
        found.push(RustString {
            start: low + base,
            content_start: low + base,
            content_end: high + base,
            end: high + base,
            open: true,
            doc: doc.to_vec(),
            line: number,
            starts: Vec::new(),
            unread: false,
        });
    }
    found.sort_by_key(|lit| lit.start);
    found
}

fn scan_quoted(text: &str, start: usize, content_start: usize) -> RustString {
    let bytes = text.as_bytes();
    let mut index = content_start;
    while index < bytes.len() && bytes[index] != b'"' {
        if bytes[index] == b'\\' {
            index += 1;
            if index < bytes.len() {
                index += next_char_len(text, index);
            }
        } else {
            index += next_char_len(text, index);
        }
    }
    let content_end = index.min(bytes.len());
    let end = (index + 1).min(bytes.len());
    RustString {
        start,
        content_start,
        content_end,
        end,
        open: false,
        doc: Vec::new(),
        line: 0,
        starts: Vec::new(),
        unread: false,
    }
}

fn scan_raw(text: &str, start: usize, content_start: usize, closing: &str) -> RustString {
    let close = text[content_start..]
        .find(closing)
        .map_or(text.len(), |rel| content_start + rel);
    let end = (close + closing.len()).min(text.len());
    RustString {
        start,
        content_start,
        content_end: close,
        end,
        open: false,
        doc: Vec::new(),
        line: 0,
        starts: Vec::new(),
        unread: false,
    }
}

fn scan_prefixed(text: &str, start: usize, word_end: usize, word: &str) -> Option<RustString> {
    let bytes = text.as_bytes();
    if word.contains('r') {
        let mut hashes = word_end;
        while hashes < bytes.len() && bytes[hashes] == b'#' {
            hashes += 1;
        }
        if hashes >= bytes.len() || bytes[hashes] != b'"' {
            return None;
        }
        let closing = format!("\"{}", "#".repeat(hashes - word_end));
        return Some(scan_raw(text, start, hashes + 1, &closing));
    }
    if bytes.get(word_end) == Some(&b'"') {
        return Some(scan_quoted(text, start, word_end + 1));
    }
    None
}

/// The string literal whose content holds `span`, if any.
#[must_use]
pub fn string_at(strings: &[RustString], span: Span) -> Option<&RustString> {
    let idx = strings.partition_point(|lit| lit.content_start <= span.0);
    let lit = idx.checked_sub(1).and_then(|i| strings.get(i))?;
    (span.1 <= lit.content_end).then_some(lit)
}

/// What Cargo makes of `literal` when it holds crate `name`.
#[must_use]
pub fn string_role(text: &str, literal: &RustString, name: &str) -> StringRole {
    if literal.open {
        return StringRole::Other;
    }
    if literal.doc.is_empty() {
        return role_in_code(text, literal, name);
    }
    if literal.starts.iter().copied().min().unwrap_or(-1) < 0 {
        return StringRole::Other;
    }
    let line_start = literal.doc[literal.line].0;
    let content = &text[literal.content_start..literal.content_end];
    if content != name
        && !PATH_BEFORE_RE.is_match(&text[line_start..literal.start])
        && !CFG_ATTR_PATH_RE.is_match(&text[line_start..literal.start])
    {
        return StringRole::Other;
    }
    let first = literal.line.saturating_sub(LINES_BEFORE);
    let unique_starts: BTreeSet<usize> = literal
        .starts
        .iter()
        .map(|&s| s.cast_unsigned().max(first))
        .collect();
    let mut roles = BTreeSet::new();
    for start in unique_starts {
        let (view, shifted) = block_view(text, literal, start);
        roles.insert(role_in_code(&view, &shifted, name));
    }
    if roles.len() == 1 {
        *roles.first().expect("one role")
    } else {
        StringRole::Other
    }
}

fn block_view(text: &str, literal: &RustString, start: usize) -> (String, RustString) {
    let slice_end = (literal.line + 1 + LINES_AFTER).min(literal.doc.len());
    let lines = &literal.doc[start..slice_end];
    let before: usize = lines[..literal.line - start]
        .iter()
        .map(|&(low, high)| high - low + 1)
        .sum();
    let line_origin = literal.doc[literal.line].0;
    let joined = lines
        .iter()
        .map(|&(low, high)| &text[low..high])
        .collect::<Vec<_>>()
        .join("\n");
    let shifted = RustString {
        start: literal.start - line_origin + before,
        content_start: literal.content_start - line_origin + before,
        content_end: literal.content_end - line_origin + before,
        end: literal.end - line_origin + before,
        open: false,
        doc: Vec::new(),
        line: 0,
        starts: Vec::new(),
        unread: false,
    };
    (joined, shifted)
}

fn without_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < text.len() {
        if text[index..].starts_with("//") || text[index..].starts_with("/*") {
            let end = comment_end(text, index);
            out.push_str(&blank_preserving_offsets(&text[index..end]));
            index = end;
        } else {
            let end = scan_token(text, index).0;
            out.push_str(&text[index..end]);
            index = end;
        }
    }
    out
}

fn role_in_code(text: &str, literal: &RustString, name: &str) -> StringRole {
    let clean = without_comments(text);
    let before = &clean[..literal.start];
    let content = &clean[literal.content_start..literal.content_end];
    if FEATURE_BEFORE_RE.is_match(before) && content == name {
        return if inside_cfg(&clean, literal.start) {
            StringRole::Feature
        } else {
            StringRole::Other
        };
    }
    if PATH_BEFORE_RE.is_match(before) || cfg_attr_path(&clean, literal.start) {
        return StringRole::Path;
    }
    if content == name && compared_with_pkg_name(&clean, literal) {
        return StringRole::PkgName;
    }
    StringRole::Other
}

fn cfg_attr_path(text: &str, position: usize) -> bool {
    if !CFG_ATTR_PATH_RE.is_match(&text[..position]) {
        return false;
    }
    let bytes = text.as_bytes();
    let lower = position.saturating_sub(4000);
    let mut depth = 0usize;
    for index in (lower..position).rev() {
        match bytes[index] {
            b')' => depth += 1,
            b'(' => {
                if depth == 0 {
                    let window_start = index.saturating_sub(32);
                    let mut start = window_start;
                    while !text.is_char_boundary(start) {
                        start += 1;
                    }
                    return CFG_ATTR_CALL_RE.is_match(&text[start..index]);
                }
                depth -= 1;
            }
            b';' | b'{' | b'}' | b'[' | b']' if depth == 0 => return false,
            _ => {}
        }
    }
    false
}

fn inside_cfg(text: &str, position: usize) -> bool {
    let bytes = text.as_bytes();
    let lower = position.saturating_sub(4000);
    let mut depth = 0usize;
    for index in (lower..position).rev() {
        match bytes[index] {
            b')' => depth += 1,
            b'(' => {
                if depth > 0 {
                    depth -= 1;
                } else {
                    let mut start = index.saturating_sub(32);
                    while !text.is_char_boundary(start) {
                        start += 1;
                    }
                    if CFG_CALL_RE.is_match(&text[start..index]) {
                        return true;
                    }
                }
            }
            b';' | b'{' | b'}' if depth == 0 => return false,
            _ => {}
        }
    }
    false
}

fn compared_with_pkg_name(text: &str, literal: &RustString) -> bool {
    let before = &text[..literal.start];
    let after = &text[literal.end..];
    if let Some(found) = PKG_BEFORE_RE.find(before) {
        if PKG_BEFORE_ASSERT_RE.is_match(before) {
            return ARG_END_RE.is_match(after);
        }
        return OPERAND_START_RE.is_match(&before[..found.start()])
            && OPERAND_END_RE.is_match(after);
    }
    if let Some(m) = PKG_AFTER_CMP_RE.find(after) {
        return OPERAND_START_RE.is_match(before) && OPERAND_END_RE.is_match(&after[m.end()..]);
    }
    ASSERT_BEFORE_RE.is_match(before) && PKG_AFTER_ARG_RE.is_match(after)
}

fn char_literals(text: &str) -> Vec<Span> {
    let mut found = Vec::new();
    let mut index = 0;
    while index < text.len() {
        if text[index..].starts_with("//") || text[index..].starts_with("/*") {
            index = comment_end(text, index);
            continue;
        }
        let end = scan_token(text, index).0;
        if text.as_bytes()[index] == b'\'' && end > index + 1 {
            found.push((index, end));
        }
        index = end;
    }
    found
}

/// Choose the `[[cargo_split]]` replacement spelling for each matched `span` (`None` leaves unchanged).
#[must_use]
pub fn split_rust_replacements(
    text: &str,
    spans: &[Span],
    name: &str,
    identifier: &str,
    package: &str,
) -> Vec<Option<String>> {
    let (strings, _, quoted, doc_chars) = scan(text);
    let mut chars = char_literals(text);
    chars.extend(doc_chars);
    let mut out = Vec::with_capacity(spans.len());
    for &span in spans {
        let literal = string_at(&strings, span);
        if span_within(&quoted, span)
            || span_within(&chars, span)
            || strings
                .iter()
                .any(|s| s.start <= span.0 && span.0 < s.content_start)
            || chars.iter().any(|&(low, _)| low == span.1)
        {
            out.push(None);
        } else if let Some(lit) = literal {
            if string_role(text, lit, name) == StringRole::Other {
                out.push(None);
            } else {
                out.push(Some(package.to_owned()));
            }
        } else {
            out.push(Some(identifier.to_owned()));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{
        PathKind, StringRole, compiled_markdown_lines, cut_module_docs, module_declarations,
        quoted_spans, quoting_renames, rust_code_view, rust_path_literals, rust_source_structure,
        rust_strings, span_within, split_rust_replacements, string_at, string_role,
    };

    #[test]
    fn strings_roles_quoting_and_split_replacements_work_in_code() {
        let src = r####"
// plain comment "ignored"
/* nested /* block */ comment "ignored" */
use foo::bar;
#[cfg(feature = "foo")]
#[path = "foo/mod.rs"]
mod foo;
#[cfg_attr(unix, path = "foo/unix.rs")]
mod inner {
    include_str!("foo/data.txt");
    fn check() {
        assert_eq!(env!("CARGO_PKG_NAME"), "foo");
        assert_ne!("foo", env!("CARGO_PKG_NAME"));
        if env!("CARGO_PKG_NAME") == "foo" && "foo" != env!("CARGO_PKG_NAME") {
            let _x = stringify!(foo /* plain */ + bar);
            let _y = concat!("foo", 'a', b"foo", r#"foo"#, c"foo", cr#"foo"#);
            let _z = "foo";
            let _raw_char = b'x';
            let _life: &'static str = "other";
        }
    }
}
"####;
        let literals = rust_strings(src);
        assert!(!literals.is_empty());
        let quoted = quoted_spans(src);
        assert!(!quoted.is_empty());

        let spans: Vec<(usize, usize)> =
            src.match_indices("foo").map(|(s, _)| (s, s + 3)).collect();
        let choices = split_rust_replacements(src, &spans, "foo", "new_foo", "new-foo");
        // Verify feature, path, pkg_name get package spelling ("new-foo"), identifier gets "new_foo",
        // stringify!/concat!/unprovable string get None.
        assert!(choices.contains(&Some("new-foo".to_owned())));
        assert!(choices.contains(&Some("new_foo".to_owned())));
        assert!(choices.contains(&None));

        // Verify string_role explicitly on feature, path, pkg_name, other.
        let roles: Vec<StringRole> = literals
            .iter()
            .map(|lit| string_role(src, lit, "foo"))
            .collect();
        assert!(roles.contains(&StringRole::Feature));
        assert!(roles.contains(&StringRole::Path));
        assert!(roles.contains(&StringRole::PkgName));
        assert!(roles.contains(&StringRole::Other));

        let (mods, paths) = rust_source_structure(src);
        assert_eq!(mods.len(), 1);
        assert_eq!(mods[0].name, "foo");
        assert!(mods[0].attributed);
        assert!(paths.iter().any(|p| p.kind == PathKind::ModulePath));
        assert!(paths.iter().any(|p| p.kind == PathKind::InlineDir));
        assert!(paths.iter().any(|p| p.kind == PathKind::Include));
        assert_eq!(module_declarations(src).len(), 1);
        assert_eq!(rust_path_literals(src).len(), paths.len());
        assert_eq!(rust_code_view(src).len(), src.len());
        assert!(
            string_at(
                &literals,
                (literals[0].content_start, literals[0].content_end)
            )
            .is_some()
        );
        assert!(span_within(&quoted, quoted[0]));
    }

    #[test]
    fn doc_comments_markdown_cut_docs_and_quoting_renames() {
        let doc_src = r#"
/// ```rust
/// assert_eq!(env!("CARGO_PKG_NAME"), "acme");
/// let _p = include_str!("acme/data.txt");
/// let _q = stringify!(acme);
/// let _c = 'a';
/// ```
/// ```toml
/// name = "acme"
/// ```
/// ```ignore
/// let _ignored = "acme";
/// ```
/// Plain prose "not code".
///
///     let _indented = "acme";
pub fn demo() {}

/// ```rust
/// let _open = "unterminated
mod broken_mod;

#[doc = include_str!("ext.md")]
/// "after unread"
mod unread_mod;

#[doc = "stringify!(acme"]
/// "after quoting attr"
mod quoting_mod;

use core::stringify as s;
use core::{concat as c};
fn not_rename(concat: u8) -> usize { concat as usize }
"#;
        let literals = rust_strings(doc_src);
        assert!(literals.iter().any(|l| !l.doc.is_empty() && !l.open));
        assert!(literals.iter().any(|l| l.unread));
        assert!(
            literals
                .iter()
                .any(|l| string_role(doc_src, l, "acme") == StringRole::PkgName)
        );
        assert!(
            literals
                .iter()
                .any(|l| string_role(doc_src, l, "acme") == StringRole::Path)
        );

        let cuts = cut_module_docs(doc_src);
        assert_eq!(cuts.len(), 3, "expected 3 cut module docs, got {cuts:?}");

        let renames = quoting_renames(doc_src);
        assert_eq!(
            renames.len(),
            2,
            "expected 2 quoting renames, got {renames:?}"
        );

        let md = "\
# Heading

```rust
let x = 1;
```

```toml
name = \"x\"
```

```ignore
let y = 2;
```

```ignore-linux
let z = 3;
```

    let indented = 4;

<div>html</div>
```text
still unproven after html + fence
";
        let compiled = compiled_markdown_lines(md);
        assert!(compiled.contains(&4));
        assert!(!compiled.contains(&8));
        assert!(!compiled.contains(&12));
        assert!(compiled.contains(&16));
        assert!(compiled.contains(&19));
        assert!(compiled.contains(&22));
    }

    #[test]
    fn doc_cluster_inner_block_comments_open_states_and_raw_strings() {
        let src = r####"
//! /*! inner block doc */
/*!
```rust
let s = r##"multi
line"##;
/* block
comment */
let ok = "acme";
```
*/
#![doc = include_str!("header.md")]
//! after unread with "quote" and */ closing
//! let again = "acme";
#[cfg_attr(all(unix, feature = "acme"), path = "acme/sub.rs")]
pub mod r#type;
"####;
        let literals = rust_strings(src);
        assert!(!literals.is_empty());
        let mods = module_declarations(src);
        assert_eq!(mods.len(), 1);
        assert_eq!(mods[0].name, "type");
        assert!(mods[0].conditional);

        // Unclosed quoting call and non-cfg feature attribute.
        let odd = "const S: &str = feature = \"acme\"; fn f() { stringify!(acme";
        let odd_literals = rust_strings(odd);
        assert_eq!(
            string_role(odd, &odd_literals[0], "acme"),
            StringRole::Other
        );
        assert!(!quoted_spans(odd).is_empty());

        // Markdown fence not at left margin (unproven).
        let md_blockquote = "> ```rust\nline after\n";
        assert!(compiled_markdown_lines(md_blockquote).contains(&2));
    }
}
