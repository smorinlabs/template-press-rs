//! Scan rules the tool carries plus per-target `press/press-rules.toml` overrides (OQ4).
//!
//! Ported from `template_press.rebrand.rules`. Validates every declaration globally across all
//! platforms before selecting the active platform view.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::Path;
use std::str::FromStr;
use std::sync::LazyLock;

use regex::Regex;
use toml::Value;
use unicode_normalization::UnicodeNormalization;

use super::identity::{
    DISPLAY_FORM_NAMES, Identity, ValidationError, cargo_ident, validate_cargo_role,
};
use super::languages::Language;
use super::pathing::{ROOT_CONTROL, fnmatch_case, is_python_printable, posix_basename};
use super::safety::SafeRelPath;

/// Relative POSIX path of the per-target rules override file.
pub const RULES_REL: &str = "press/press-rules.toml";

/// Reason recorded for each file that self-removal deletes.
pub const SELF_REMOVE_REASON: &str = "press removed itself";

/// Stub files under this directory belong to `press`.
pub(super) const STUBS_DIR: &str = "press/stubs/";

/// Built-in directories skipped by default during rebrand scans.
pub const DEFAULT_EXCLUDE_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    ".venv",
    "dist",
    "build",
    "__pycache__",
    ".pytest_cache",
];

/// Built-in root-relative files excluded from the replace pass by default.
pub const DEFAULT_EXCLUDE_FILES: &[&str] =
    &["uv.lock", "bun.lock", "package-lock.json", "CHANGELOG.md"];

/// Allowed `{field}` placeholders in `[[replace]]` and `[[clean]]` patterns.
pub const ALLOWED_PLACEHOLDERS: &[&str] = &[
    "package_name",
    "repo_name",
    "app_name",
    "author",
    "email",
    "owner",
    "app_name_upper",
    "display_name",
    "npm_name",
    "cli_name",
];

static PLACEHOLDER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{([a-z_][a-z0-9_]*)\}").expect("valid placeholder regex"));
static BRACE_TOKEN_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\{[^{}]*\}").expect("valid brace regex"));
static CARGO_PLACEHOLDER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^cargo_(exact|ident)_([a-z][a-z0-9_]*)$").expect("valid cargo placeholder regex")
});
static CLEAN_PLACEHOLDER_INNER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z_]+$").expect("valid clean placeholder regex"));

const COMPONENT_KEYS: &[&str] = &["extra_exclude_dirs", "verify_ignore"];
const RULES_KEYS: &[&str] = &[
    "extra_exclude_dirs",
    "extra_exclude_files",
    "verify_ignore",
    "substring_rewrite_fields",
    "display_forms",
    "languages",
    "keep_names",
];
const ROOT_KEYS: &[&str] = &[
    "rules",
    "replace",
    "verify",
    "regenerate",
    "reset",
    "remove",
    "edit",
    "clean",
    "cargo_split",
    "self_remove",
];
const SELF_REMOVE_KEYS: &[&str] = &["enabled", "files", "blocks"];
const REPLACE_KEYS: &[&str] = &["pattern", "files", "paths", "content", "reason"];
const CARGO_SPLIT_KEYS: &[&str] = &["role", "package_files", "identifier_files"];
const REGENERATE_KEYS: &[&str] = &[
    "dir",
    "file",
    "command",
    "env",
    "platforms",
    "scan",
    "verify_exempt",
    "reason",
];
const RESET_KEYS: &[&str] = &["file", "stub", "stub_file", "platforms"];
const REMOVE_KEYS: &[&str] = &["file", "dir", "reason", "platforms"];
const EDIT_KEYS: &[&str] = &["file", "command", "expect", "env", "platforms"];
const CLEAN_KEYS: &[&str] = &["paths", "platforms"];

/// Supported target platforms matching Python's `sys.platform` vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Platform {
    /// macOS (`"darwin"`).
    Darwin,
    /// Linux (`"linux"`).
    Linux,
    /// Windows (`"win32"`).
    Win32,
}

impl Platform {
    /// All supported platform selectors in canonical sorted order.
    pub const ALL: &'static [Self] = &[Self::Darwin, Self::Linux, Self::Win32];

    /// Canonical wire string matching Python `sys.platform`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Darwin => "darwin",
            Self::Linux => "linux",
            Self::Win32 => "win32",
        }
    }

    /// Detect the current host platform.
    pub fn current() -> Result<Self, ValidationError> {
        #[cfg(target_os = "macos")]
        {
            Ok(Self::Darwin)
        }
        #[cfg(target_os = "linux")]
        {
            Ok(Self::Linux)
        }
        #[cfg(target_os = "windows")]
        {
            Ok(Self::Win32)
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            Err(ValidationError::new(format!(
                "unsupported runtime platform {:?}; expected one of [\"darwin\", \"linux\", \"win32\"]",
                std::env::consts::OS
            )))
        }
    }

    fn all_set() -> BTreeSet<Self> {
        Self::ALL.iter().copied().collect()
    }
}

impl fmt::Display for Platform {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Platform {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "darwin" => Ok(Self::Darwin),
            "linux" => Ok(Self::Linux),
            "win32" => Ok(Self::Win32),
            other => Err(ValidationError::new(format!(
                "unsupported runtime platform {other:?}; expected one of [\"darwin\", \"linux\", \"win32\"]"
            ))),
        }
    }
}

/// Post-command content scan policy for `[[regenerate]]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RegenerateScanMode {
    /// Full paranoid content scan including per-field substring mode (default).
    Strict,
    /// Boundary-safe content scan for hash-dense lockfiles.
    Boundary,
}

impl RegenerateScanMode {
    /// Wire string representation (`"strict"` or `"boundary"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Strict => "strict",
            Self::Boundary => "boundary",
        }
    }
}

/// One exact-match `[[replace]]` rule rendered against source and destination identities.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplaceRule {
    /// Template containing one or more `{field}` placeholders.
    pub pattern: String,
    /// Human rationale documented in `press/press-rules.toml`.
    pub reason: String,
    /// Optional POSIX glob file scopes (empty matches every file).
    pub files: Vec<String>,
    /// Whether this rule applies to path components and symlink targets.
    pub paths: bool,
    /// Whether this rule applies to file content.
    pub content: bool,
}

/// Opt-in `[[cargo_split]]` declaration for hyphen-free -> hyphenated crate renames.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CargoSplit {
    /// Role name in `cargo_names`.
    pub role: String,
    /// Globs of non-manifest files receiving the hyphenated package spelling.
    pub package_files: Vec<String>,
    /// Globs of non-`.rs` files receiving the underscore identifier spelling.
    pub identifier_files: Vec<String>,
}

/// One declared `[[regenerate]]` rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegenerateRule {
    /// Original directory template for a directory output. None for a file.
    pub raw_dir: Option<String>,
    /// Canonical POSIX relative path in source coordinates.
    pub file: String,
    /// Exact argv to execute (no shell).
    pub command: Vec<String>,
    /// Environment variable names forwarded into the deny-by-default child env.
    pub env: Vec<String>,
    /// Post-command content scan strictness.
    pub scan: RegenerateScanMode,
    /// Explicit hermetic-verify exemption beyond [`super::pathing::REGENERATE_EXEMPTIBLE`].
    pub verify_exempt: bool,
    /// Required non-empty printable reason when `verify_exempt` is true.
    pub reason: String,
}

/// Stub content source for a `[[reset]]` rule — exactly one of inline text or local file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResetStub {
    /// Inline stub text.
    Inline(String),
    /// Contained relative path to a stub file.
    File(String),
}

/// One declared `[[reset]]` rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResetRule {
    /// Canonical POSIX relative path in source coordinates.
    pub file: String,
    /// Stub content source.
    pub stub_source: ResetStub,
}

impl ResetRule {
    /// Inline stub text, if declared inline.
    #[must_use]
    pub fn stub(&self) -> Option<&str> {
        match &self.stub_source {
            ResetStub::Inline(s) => Some(s.as_str()),
            ResetStub::File(_) => None,
        }
    }

    /// Relative stub file path, if declared via `stub_file`.
    #[must_use]
    pub fn stub_file(&self) -> Option<&str> {
        match &self.stub_source {
            ResetStub::Inline(_) => None,
            ResetStub::File(f) => Some(f.as_str()),
        }
    }
}

/// One declared file `[[remove]]` rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoveRule {
    /// Canonical POSIX relative path in source coordinates.
    pub file: String,
    /// Required printable rationale.
    pub reason: String,
}

/// One declared directory `[[remove]]` (`dir = "..."`) rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoveDirRule {
    /// Canonical POSIX directory path in source coordinates.
    pub dir: String,
    /// Required printable rationale.
    pub reason: String,
}

/// One declared in-place `[[edit]]` rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditRule {
    /// Canonical POSIX relative path in source coordinates.
    pub file: String,
    /// Exact argv to execute (no shell).
    pub command: Vec<String>,
    /// Required non-empty printable post-condition substring.
    pub expect: String,
    /// Forwarded environment variable names.
    pub env: Vec<String>,
}

/// One declared pre-press `[[clean]]` rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanRule {
    /// Unrendered POSIX relative paths in source coordinates.
    pub paths: Vec<String>,
}

/// The `[self_remove]` settings. They are the same on every platform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelfRemove {
    /// Whether `press` removes itself when no flag says otherwise.
    pub enabled: bool,
    /// Whether the rules file has a `[self_remove]` table.
    pub declared: bool,
    /// Whether `press/press-rules.toml` exists.
    pub rules_file: bool,
    /// Listed files to delete, except stub sources.
    pub files: Vec<String>,
    /// Listed files with marked sections to cut.
    pub blocks: Vec<String>,
    /// Stub sources for all platforms, to be deleted last.
    pub stubs: Vec<String>,
}

impl Default for SelfRemove {
    fn default() -> Self {
        Self {
            enabled: true,
            declared: false,
            rules_file: false,
            files: Vec::new(),
            blocks: Vec::new(),
            stubs: Vec::new(),
        }
    }
}

/// Active, platform-selected scan and rewrite rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rules {
    /// Single path components skipped at any depth.
    pub exclude_dirs: BTreeSet<String>,
    /// Root-relative POSIX file paths excluded from the replace pass.
    pub exclude_files: BTreeSet<String>,
    /// Declared `[[regenerate]]` rules active on the selected platform.
    pub regenerate: Vec<RegenerateRule>,
    /// Declared `[[reset]]` rules active on the selected platform.
    pub reset: Vec<ResetRule>,
    /// Declared file `[[remove]]` rules active on the selected platform.
    pub remove: Vec<RemoveRule>,
    /// Single path components exempted from doctor/verify leak scans.
    pub verify_ignore: BTreeSet<String>,
    /// Declared `[[replace]]` rules.
    pub replace: Vec<ReplaceRule>,
    /// Fields opted into plain substring replacement.
    pub substring_rewrite_fields: BTreeSet<String>,
    /// Enabled display-name forms in declaration order.
    pub display_forms: Vec<String>,
    /// Declared `[[edit]]` rules active on the selected platform.
    pub edit: Vec<EditRule>,
    /// Declared `[[clean]]` rules active on the selected platform.
    pub clean: Vec<CleanRule>,
    /// Declared directory `[[remove]]` rules active on the selected platform.
    pub remove_dirs: Vec<RemoveDirRule>,
    /// Declared `[rules] languages`, or `None` when undeclared.
    pub languages: Option<Vec<Language>>,
    /// Declared independent names protected across every surface.
    pub keep_names: Vec<String>,
    /// Declared `[[cargo_split]]` opt-ins.
    pub cargo_split: Vec<CargoSplit>,
    /// The `[self_remove]` settings.
    pub self_remove: SelfRemove,
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            exclude_dirs: DEFAULT_EXCLUDE_DIRS
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            exclude_files: DEFAULT_EXCLUDE_FILES
                .iter()
                .map(|s| (*s).to_owned())
                .collect(),
            regenerate: Vec::new(),
            reset: Vec::new(),
            remove: Vec::new(),
            verify_ignore: BTreeSet::new(),
            replace: Vec::new(),
            substring_rewrite_fields: BTreeSet::new(),
            display_forms: DISPLAY_FORM_NAMES.iter().map(|s| (*s).to_owned()).collect(),
            edit: Vec::new(),
            clean: Vec::new(),
            remove_dirs: Vec::new(),
            languages: None,
            keep_names: Vec::new(),
            cargo_split: Vec::new(),
            self_remove: SelfRemove::default(),
        }
    }
}

/// Captured runtime platform together with its active selector-free [`Rules`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectedRules {
    /// Captured runtime platform.
    pub platform: Platform,
    /// Rules active on `platform`.
    pub rules: Rules,
}

#[derive(Clone)]
enum RemoveKind {
    File(RemoveRule),
    Dir(RemoveDirRule),
}

struct ParsedRules {
    rules: Rules,
    regenerate: Vec<(RegenerateRule, BTreeSet<Platform>)>,
    reset: Vec<(ResetRule, BTreeSet<Platform>)>,
    remove: Vec<(RemoveKind, BTreeSet<Platform>)>,
    edit: Vec<(EditRule, BTreeSet<Platform>)>,
    clean: Vec<(CleanRule, BTreeSet<Platform>)>,
}

/// Parse a `{cargo_exact_<role>}` or `{cargo_ident_<role>}[_upper]` placeholder inner name.
fn cargo_placeholder(inner: &str) -> Option<(&str, &str, bool)> {
    let caps = CARGO_PLACEHOLDER_RE.captures(inner)?;
    let kind = caps.get(1)?.as_str();
    let mut role = caps.get(2)?.as_str();
    let upper = kind == "ident" && role.ends_with("_upper");
    if upper {
        role = &role[..role.len() - "_upper".len()];
    }
    if role.is_empty()
        || role.ends_with("_upper")
        || !role.chars().next().is_some_and(char::is_alphabetic)
    {
        return None;
    }
    Some((kind, role, upper))
}

fn is_replace_placeholder(inner: &str) -> bool {
    ALLOWED_PLACEHOLDERS.contains(&inner) || cargo_placeholder(inner).is_some()
}

/// Substitute `{field}` and `{cargo_*}` placeholders with `identity`'s values.
pub fn render_replace_pattern(
    pattern: &str,
    identity: &Identity,
) -> Result<String, ValidationError> {
    let mut out = String::with_capacity(pattern.len());
    let mut cursor = 0;
    for caps in PLACEHOLDER_RE.captures_iter(pattern) {
        let full = caps.get(0).expect("full match");
        let name = caps.get(1).expect("group 1").as_str();
        out.push_str(&pattern[cursor..full.start()]);
        if let Some((kind, role, upper)) = cargo_placeholder(name) {
            let Some(crate_name) = identity.cargo_names.get(role) else {
                return Err(ValidationError::new(format!(
                    "[[replace]] pattern {pattern:?} references {{{name}}} but \
                     this identity declares no cargo_names role {role:?}"
                )));
            };
            if kind == "exact" {
                out.push_str(crate_name);
            } else {
                let ident = cargo_ident(crate_name);
                if upper {
                    out.push_str(&ident.to_uppercase());
                } else {
                    out.push_str(&ident);
                }
            }
        } else if let Some(val) = identity.field_value(name) {
            out.push_str(&val);
        } else {
            return Err(ValidationError::new(format!(
                "[[replace]] pattern {pattern:?} references {{{name}}} but \
                 this identity does not declare it (display_name is optional \
                 \u{2014} add it to the identity or drop the rule)"
            )));
        }
        cursor = full.end();
    }
    out.push_str(&pattern[cursor..]);
    Ok(out)
}

/// Match a `[[replace]]` rule's `files` scope against a POSIX relative path (empty matches all).
#[must_use]
pub fn rule_matches_path(rule: &ReplaceRule, posix: &str) -> bool {
    if rule.files.is_empty() {
        return true;
    }
    rule.files.iter().any(|glob| fnmatch_case(posix, glob))
}

/// Paste-ready `[[regenerate]]` suggestion block for a known root lockfile, or `None`.
#[must_use]
pub fn regenerate_suggestion(file: &str) -> Option<String> {
    if file == "Cargo.lock" {
        return Some(
            "[rules]\nextra_exclude_files = [\"Cargo.lock\"]\n\n\
             [[regenerate]]\nfile = \"Cargo.lock\"\n\
             command = [\"cargo\", \"update\", \"--workspace\", \"--offline\"]\n"
                .to_owned(),
        );
    }
    let (note, command): (&str, &[&str]) = match file {
        "package-lock.json" => ("", &["npm", "install", "--package-lock-only", "--silent"]),
        "bun.lock" => (
            "# POSIX-only; Windows targets declare their own command.\n",
            &[
                "sh",
                "-c",
                "command -v bun >/dev/null 2>&1 || exit 127; rm -f bun.lock && exec bun install --lockfile-only",
            ],
        ),
        "pnpm-lock.yaml" => (
            "# Also add \"pnpm-lock.yaml\" to [rules] extra_exclude_files.\n",
            &["pnpm", "install", "--lockfile-only"],
        ),
        _ => return None,
    };
    let argv = command
        .iter()
        .map(|part| format!("\"{part}\""))
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!(
        "{note}[[regenerate]]\nfile = \"{file}\"\ncommand = [{argv}]\nscan = \"boundary\"\n"
    ))
}

/// Canonical caseless filesystem alias for one path component (Unicode 3.13 D145).
///
/// Strips trailing Windows dots/spaces, then applies `NFD -> casefold -> NFD`.
#[must_use]
pub(crate) fn alias_component(part: &str) -> String {
    let stripped = part.trim_end_matches([' ', '.']);
    if stripped.is_ascii() {
        return stripped.to_ascii_lowercase();
    }
    let mut folded = String::with_capacity(stripped.len());
    for ch in stripped.nfd() {
        match ch {
            'ß' | 'ẞ' => folded.push_str("ss"),
            other => {
                for lc in other.to_lowercase() {
                    folded.push(lc);
                }
            }
        }
    }
    folded.nfd().collect()
}

/// Collapse a POSIX relative path to its conservative cross-platform filesystem-alias key.
#[must_use]
pub(crate) fn control_alias_key(file: &str) -> String {
    file.split('/')
        .map(alias_component)
        .collect::<Vec<_>>()
        .join("/")
}

fn filesystem_alias_note(file: &str, other_file: &str) -> String {
    if file == other_file {
        String::new()
    } else {
        format!(
            "; declared paths {file:?} and {other_file:?} are one file on a \
             case-insensitive, normalization-insensitive, or Windows filesystem"
        )
    }
}

fn format_platforms(platforms: &BTreeSet<Platform>) -> String {
    let items: Vec<String> = platforms
        .iter()
        .map(|p| format!("'{}'", p.as_str()))
        .collect();
    format!("[{}]", items.join(", "))
}

pub(crate) fn reject_reserved(kind: &str, file: &str) -> Result<(), ValidationError> {
    let key = control_alias_key(file);
    if ROOT_CONTROL.iter().any(|c| control_alias_key(c) == key) {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: {kind} may not target press-owned control file \
             {file:?} \u{2014} press itself writes it after validation (reserved)"
        )));
    }
    Ok(())
}

pub(crate) fn declared_rel_path_str(context: &str, s: &str) -> Result<String, ValidationError> {
    if s.is_empty() {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: {context} must be a non-empty relative path string"
        )));
    }
    if s.contains('\0') {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: {context} must not contain NUL"
        )));
    }
    if s.chars().any(|ch| (ch as u32) < 0x20 || ch == '\x7f') {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: {context} must not contain control characters: {s:?}"
        )));
    }
    let rel = SafeRelPath::new(s)
        .map_err(|err| ValidationError::new(format!("{RULES_REL}: {context}: {err}")))?;
    Ok(rel.as_posix().to_owned())
}

fn declared_rel_path(context: &str, val: Option<&Value>) -> Result<String, ValidationError> {
    let Some(s) = val.and_then(Value::as_str).filter(|s| !s.is_empty()) else {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: {context} must be a non-empty relative path string"
        )));
    };
    declared_rel_path_str(context, s)
}

fn parse_str_list(
    table: &toml::Table,
    key: &str,
    default: &[&str],
) -> Result<Vec<String>, ValidationError> {
    let Some(val) = table.get(key) else {
        return Ok(default.iter().map(|s| (*s).to_owned()).collect());
    };
    let Some(arr) = val.as_array() else {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [rules] {key} must be a list of strings"
        )));
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(s) = item.as_str() else {
            return Err(ValidationError::new(format!(
                "{RULES_REL}: [rules] {key} must be a list of strings"
            )));
        };
        out.push(s.to_owned());
    }
    if COMPONENT_KEYS.contains(&key) {
        let nested: Vec<&String> = out
            .iter()
            .filter(|v| v.contains('/') || v.contains('\\'))
            .collect();
        if !nested.is_empty() {
            return Err(ValidationError::new(format!(
                "{RULES_REL}: [rules] {key} entries are single path-component \
                 names matched at any depth, including basenames; \
                 multi-component paths are invalid: {nested:?}"
            )));
        }
    }
    Ok(out)
}

fn parse_languages(table: &toml::Table) -> Result<Option<Vec<Language>>, ValidationError> {
    let Some(val) = table.get("languages") else {
        return Ok(None);
    };
    let prefix = format!("{RULES_REL}: [rules] languages");
    let Some(arr) = val.as_array() else {
        return Err(ValidationError::new(format!(
            "{prefix} must be a list of strings"
        )));
    };
    let mut raw = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(s) = item.as_str() else {
            return Err(ValidationError::new(format!(
                "{prefix} must be a list of strings"
            )));
        };
        raw.push(s);
    }
    if raw.is_empty() {
        return Err(ValidationError::new(format!("{prefix} must not be empty")));
    }
    let mut seen = BTreeSet::new();
    let mut parsed = Vec::with_capacity(raw.len());
    for item in &raw {
        if !seen.insert(*item) {
            return Err(ValidationError::new(format!(
                "{prefix} must not contain duplicates: {raw:?}"
            )));
        }
        let lang: Language = item.parse().map_err(|_| {
            ValidationError::new(format!(
                "{prefix} unknown language(s): [{item:?}]; expected a subset of [\"python\", \"node\", \"rust\"]"
            ))
        })?;
        parsed.push(lang);
    }
    Ok(Some(parsed))
}

fn parse_platforms(
    entry: &toml::Table,
    kind: &str,
    file: &str,
) -> Result<BTreeSet<Platform>, ValidationError> {
    let Some(raw) = entry.get("platforms") else {
        return Ok(Platform::all_set());
    };
    let Some(arr) = raw.as_array().filter(|a| !a.is_empty()) else {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: {kind} {file:?}: platforms must be a non-empty list \
             containing only ['darwin', 'linux', 'win32']"
        )));
    };
    let mut platforms = BTreeSet::new();
    for val in arr {
        let Some(s) = val.as_str() else {
            return Err(ValidationError::new(format!(
                "{RULES_REL}: {kind} {file:?}: platforms values must be exact \
                 members of ['darwin', 'linux', 'win32']: {val:?}"
            )));
        };
        let Ok(plat) = s.parse::<Platform>() else {
            return Err(ValidationError::new(format!(
                "{RULES_REL}: {kind} {file:?}: platforms values must be exact \
                 members of ['darwin', 'linux', 'win32']: {s:?}"
            )));
        };
        if !platforms.insert(plat) {
            return Err(ValidationError::new(format!(
                "{RULES_REL}: {kind} {file:?}: platforms contains duplicate value {s:?}"
            )));
        }
    }
    Ok(platforms)
}

fn parse_command(
    entry: &toml::Table,
    kind: &str,
    file: &str,
) -> Result<Vec<String>, ValidationError> {
    let Some(arr) = entry
        .get("command")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
    else {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: {kind} {file:?}: command must be a non-empty list of strings (the exact argv \u{2014} no shell)"
        )));
    };
    let mut command = Vec::with_capacity(arr.len());
    for elem in arr {
        let Some(s) = elem.as_str().filter(|s| !s.is_empty()) else {
            return Err(ValidationError::new(format!(
                "{RULES_REL}: {kind} {file:?}: command elements must be non-empty strings without control characters: {elem:?}"
            )));
        };
        if s.chars().any(|ch| (ch as u32) < 0x20 || ch == '\x7f') {
            return Err(ValidationError::new(format!(
                "{RULES_REL}: {kind} {file:?}: command elements must be non-empty strings without control characters: {s:?}"
            )));
        }
        command.push(s.to_owned());
    }
    Ok(command)
}

fn parse_env(entry: &toml::Table, kind: &str, file: &str) -> Result<Vec<String>, ValidationError> {
    let Some(raw) = entry.get("env") else {
        return Ok(Vec::new());
    };
    let Some(arr) = raw.as_array() else {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: {kind} {file:?}: env must be a list of variable names"
        )));
    };
    let mut env = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(name) = item.as_str().filter(|s| !s.is_empty()) else {
            return Err(ValidationError::new(format!(
                "{RULES_REL}: {kind} {file:?}: env entries are variable NAMES (non-empty, no '=', no control characters): {item:?}"
            )));
        };
        if name.contains('=') || name.chars().any(|ch| (ch as u32) < 0x20 || ch == '\x7f') {
            return Err(ValidationError::new(format!(
                "{RULES_REL}: {kind} {file:?}: env entries are variable NAMES (non-empty, no '=', no control characters): {name:?}"
            )));
        }
        env.push(name.to_owned());
    }
    Ok(env)
}

fn unknown_keys<'a>(table: &'a toml::Table, allowed: &[&str]) -> Vec<&'a str> {
    table
        .keys()
        .map(String::as_str)
        .filter(|k| !allowed.contains(k))
        .collect()
}

fn legacy_regenerate_error(value: &Value) -> ValidationError {
    let names: Vec<&str> = if let Some(s) = value.as_str() {
        vec![s]
    } else if let Some(arr) = value.as_array() {
        let strs: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
        if strs.is_empty() {
            vec!["<file>"]
        } else {
            strs
        }
    } else {
        vec!["<file>"]
    };
    let blocks = names
        .into_iter()
        .map(|name| {
            format!("[[regenerate]]\nfile    = \"{name}\"\ncommand = [\"<command>\", \"<args>\", \"...\"]")
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    ValidationError::new(format!(
        "{RULES_REL}: `regenerate` is no longer a list of filenames \u{2014} declare \
         each regeneration as a root-level [[regenerate]] table naming the \
         exact command that rebuilds the file (press infers nothing from a \
         filename):\n\n{blocks}"
    ))
}

fn parse_replace(entry: &Value) -> Result<ReplaceRule, ValidationError> {
    let Some(tbl) = entry.as_table() else {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [[replace]] entry must be a table"
        )));
    };
    let unknown = unknown_keys(tbl, REPLACE_KEYS);
    if !unknown.is_empty() {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [[replace]] unknown key(s): {}",
            unknown.join(", ")
        )));
    }
    let Some(pattern) = tbl
        .get("pattern")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [[replace]] pattern must be a non-empty string"
        )));
    };
    let brace_tokens: Vec<&str> = BRACE_TOKEN_RE
        .find_iter(pattern)
        .map(|m| m.as_str())
        .collect();
    if brace_tokens.is_empty() {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [[replace]] pattern {pattern:?} references no identity \
             field \u{2014} a placeholder-free rule renders FROM == TO (a committed \
             no-op); use e.g. {{app_name}}"
        )));
    }
    for token in brace_tokens {
        let inner = &token[1..token.len() - 1];
        if !is_replace_placeholder(inner) {
            return Err(ValidationError::new(format!(
                "{RULES_REL}: [[replace]] pattern {pattern:?} references an \
                 invalid or unknown placeholder {token:?}"
            )));
        }
    }
    let Some(reason) = tbl
        .get("reason")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    else {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [[replace]] {pattern:?}: reason is required"
        )));
    };
    let files = match tbl.get("files") {
        None => Vec::new(),
        Some(Value::Array(arr)) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                let Some(s) = item.as_str() else {
                    return Err(ValidationError::new(format!(
                        "{RULES_REL}: [[replace]] files must be a list of glob strings"
                    )));
                };
                out.push(s.to_owned());
            }
            out
        }
        Some(_) => {
            return Err(ValidationError::new(format!(
                "{RULES_REL}: [[replace]] files must be a list of glob strings"
            )));
        }
    };
    let paths = match tbl.get("paths") {
        None => false,
        Some(Value::Boolean(b)) => *b,
        Some(_) => {
            return Err(ValidationError::new(format!(
                "{RULES_REL}: [[replace]] paths must be a boolean"
            )));
        }
    };
    let content = match tbl.get("content") {
        None => true,
        Some(Value::Boolean(b)) => *b,
        Some(_) => {
            return Err(ValidationError::new(format!(
                "{RULES_REL}: [[replace]] content must be a boolean"
            )));
        }
    };
    if !paths && !content {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [[replace]] {pattern:?}: paths and content are both \
             false \u{2014} the rule would do nothing"
        )));
    }
    Ok(ReplaceRule {
        pattern: pattern.to_owned(),
        reason: reason.to_owned(),
        files,
        paths,
        content,
    })
}

fn dedup_preserve_order(items: Vec<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if seen.insert(item.clone()) {
            out.push(item);
        }
    }
    out
}

fn parse_cargo_splits(raw: Option<&Value>) -> Result<Vec<CargoSplit>, ValidationError> {
    let Some(val) = raw else {
        return Ok(Vec::new());
    };
    let prefix = format!("{RULES_REL}: [[cargo_split]]");
    let Some(arr) = val.as_array() else {
        return Err(ValidationError::new(format!(
            "{prefix} must be an array of tables"
        )));
    };
    let mut splits: Vec<CargoSplit> = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(tbl) = item.as_table() else {
            return Err(ValidationError::new(format!(
                "{prefix} must be an array of tables"
            )));
        };
        let unknown = unknown_keys(tbl, CARGO_SPLIT_KEYS);
        if !unknown.is_empty() {
            return Err(ValidationError::new(format!(
                "{prefix} unknown key(s): {}",
                unknown.join(", ")
            )));
        }
        let Some(role) = tbl.get("role").and_then(Value::as_str) else {
            return Err(ValidationError::new(format!(
                "{prefix} role must be a cargo_names role string"
            )));
        };
        validate_cargo_role(role)?;
        if splits.iter().any(|s| s.role == role) {
            return Err(ValidationError::new(format!(
                "{prefix} role {role:?} is declared twice"
            )));
        }
        let parse_globs = |key: &str| -> Result<Vec<String>, ValidationError> {
            let Some(v) = tbl.get(key) else {
                return Ok(Vec::new());
            };
            let Some(list) = v.as_array() else {
                return Err(ValidationError::new(format!(
                    "{prefix} {role:?}: {key} must be a list of non-empty glob strings"
                )));
            };
            let mut out = Vec::with_capacity(list.len());
            for g in list {
                let Some(s) = g.as_str().filter(|s| !s.is_empty()) else {
                    return Err(ValidationError::new(format!(
                        "{prefix} {role:?}: {key} must be a list of non-empty glob strings"
                    )));
                };
                out.push(s.to_owned());
            }
            Ok(dedup_preserve_order(out))
        };
        let package_files = parse_globs("package_files")?;
        let identifier_files = parse_globs("identifier_files")?;
        let pkg_set: BTreeSet<&str> = package_files.iter().map(String::as_str).collect();
        let both: Vec<&str> = identifier_files
            .iter()
            .map(String::as_str)
            .filter(|g| pkg_set.contains(g))
            .collect();
        if !both.is_empty() {
            return Err(ValidationError::new(format!(
                "{prefix} {role:?}: glob(s) {both:?} are in both package_files \
                 and identifier_files; a file takes one spelling"
            )));
        }
        splits.push(CargoSplit {
            role: role.to_owned(),
            package_files,
            identifier_files,
        });
    }
    Ok(splits)
}

const PACKAGE: &str = "{package_name}";

fn validate_placeholder(path: &str) -> Result<(), ValidationError> {
    if path.replace(PACKAGE, "").contains(['{', '}']) {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: unknown or malformed placeholder in {path:?}. Only {PACKAGE} is supported"
        )));
    }
    Ok(())
}

fn validate_output(path: &str, dir: bool) -> Result<(), ValidationError> {
    validate_placeholder(path)?;
    reject_reserved("[[regenerate]]", path)?;
    if dir
        && (path.contains(['*', '?', '[', ']'])
            || ROOT_CONTROL.iter().any(|p| path_at_or_below(p, path)))
    {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: unsafe regeneration directory {path:?}"
        )));
    }
    Ok(())
}

impl RegenerateRule {
    /// Compose an ancestor rename with package placeholders that did not move.
    pub fn destination(&self, moved: &str, dest: &Identity) -> Result<String, ValidationError> {
        let Some(raw) = &self.raw_dir else {
            return Ok(moved.to_owned());
        };
        let parts: Vec<_> = raw
            .split('/')
            .zip(self.file.split('/'))
            .zip(moved.split('/'))
            .map(|((template, old), current)| {
                if old == current && template.contains(PACKAGE) {
                    template.replace(PACKAGE, &dest.package_name)
                } else {
                    current.to_owned()
                }
            })
            .collect();
        if parts.len() != raw.split('/').count() || parts.len() != moved.split('/').count() {
            return Err(ValidationError::new("regeneration directory changed depth"));
        }
        let out = declared_rel_path_str("[[regenerate]] dir", &parts.join("/"))?;
        validate_output(&out, true)?;
        Ok(out)
    }
}

impl Rules {
    /// A copy that also removes every `[self_remove]` file.
    #[must_use]
    pub fn with_self_removal(&self) -> Self {
        let mut rules = self.clone();
        rules
            .remove
            .extend(self.self_remove.files.iter().map(|file| RemoveRule {
                file: file.clone(),
                reason: SELF_REMOVE_REASON.to_owned(),
            }));
        rules
    }

    /// Render the selected rules with the current package, leaving the rules file reusable.
    pub fn render_package_paths(mut self, source: &Identity) -> Result<Self, ValidationError> {
        let render = |path: &str| {
            declared_rel_path_str(
                "regeneration path",
                &path.replace(PACKAGE, &source.package_name),
            )
        };
        self.exclude_files = self
            .exclude_files
            .iter()
            .map(|s| {
                if s.contains(PACKAGE) {
                    render(s)
                } else {
                    Ok(s.clone())
                }
            })
            .collect::<Result<_, _>>()?;
        for rule in &mut self.regenerate {
            rule.file = render(&rule.file)?;
            validate_output(&rule.file, rule.raw_dir.is_some())?;
        }
        // A `[[remove]]` path stays as written, because the receipt records it that way.
        let edits = self.edit.iter_mut().map(|r| ("[[edit]]", &mut r.file));
        let resets = self.reset.iter_mut().map(|r| ("[[reset]]", &mut r.file));
        for (kind, path) in edits.chain(resets).filter(|(_, p)| p.contains(PACKAGE)) {
            *path = render(path)?;
            reject_reserved(kind, path)?;
        }
        let stubs = self
            .reset
            .iter_mut()
            .filter_map(|r| match &mut r.stub_source {
                ResetStub::File(path) => Some(path),
                ResetStub::Inline(_) => None,
            });
        for path in stubs
            .chain(&mut self.self_remove.stubs)
            .filter(|path| path.contains(PACKAGE))
        {
            *path = render(path)?;
        }
        let platforms = Platform::all_set();
        let regen: Vec<_> = self
            .regenerate
            .iter()
            .map(|r| (r.clone(), platforms.clone()))
            .collect();
        let edits: Vec<_> = self
            .edit
            .iter()
            .map(|r| (r.clone(), platforms.clone()))
            .collect();
        let resets: Vec<_> = self
            .reset
            .iter()
            .map(|r| (r.clone(), platforms.clone()))
            .collect();
        let listed = self.self_remove.files.clone();
        collect_stubs(&mut self.self_remove, &resets)?;
        // `remove` may already hold the listed files. A stub is deleted later.
        let kept = &self.self_remove.files;
        self.remove.retain(|rule| {
            rule.reason != SELF_REMOVE_REASON
                || kept.contains(&rule.file)
                || !listed.contains(&rule.file)
        });
        let remove: Vec<_> = self
            .remove
            .iter()
            .cloned()
            .map(RemoveKind::File)
            .chain(self.remove_dirs.iter().cloned().map(RemoveKind::Dir))
            .map(|r| (r, platforms.clone()))
            .collect();
        // `[[remove]]` paths do not change here, and `remove` may already hold the listed files.
        validate_self_remove(&self.self_remove, &regen, &resets, &[], &edits, &[])?;
        validate_writer_overlaps(&regen, &resets, &remove, &edits)?;
        validate_exclude_membership(
            &regen,
            &resets,
            &edits,
            &self.exclude_files,
            &self.exclude_dirs,
        )?;
        for r in self.regenerate.iter().filter(|r| r.raw_dir.is_some()) {
            self.exclude_files.insert(format!("{}/", r.file));
        }
        Ok(self)
    }

    /// Report tracked generated BAML clients that would otherwise be text-rewritten.
    pub fn baml_problems(
        &self,
        source: &Identity,
        snapshot: &super::inventory::SurfaceSnapshot,
    ) -> Vec<String> {
        let mut problems = Vec::new();
        for path in super::inventory::tracked_path_strings(snapshot) {
            let Some((dir, marker)) = path.rsplit_once('/') else {
                continue;
            };
            if posix_basename(dir) != "baml_client" {
                continue;
            }
            let command = match marker {
                "inlinedbaml.py" => r#"["uv", "run", "--offline", "baml-cli", "generate"]"#,
                "inlinedbaml.ts" => r#"["npx", "baml-cli", "generate"]"#,
                _ => continue,
            };
            if self.regenerate.iter().any(|r| {
                r.file == path || (r.raw_dir.is_some() && path_at_or_below(&path, &r.file))
            }) || self.remove.iter().any(|r| r.file == path)
                || self
                    .remove_dirs
                    .iter()
                    .any(|r| path_at_or_below(&path, &r.dir))
            {
                continue;
            }
            let template = dir
                .split('/')
                .map(|s| if s == source.package_name { PACKAGE } else { s })
                .collect::<Vec<_>>()
                .join("/");
            problems.push(format!("baml client {dir} has no [[regenerate]] declaration, so it would be text-rewritten. Review this command before adding it to {RULES_REL}:\n  [[regenerate]]\n  dir = {template:?}\n  command = {command}\n  verify_exempt = true\n  reason = \"BAML client, rebuilt from baml_src\""));
        }
        problems
    }
}

fn parse_regenerate(
    tbl: &toml::Table,
) -> Result<(RegenerateRule, BTreeSet<Platform>), ValidationError> {
    let unknown = unknown_keys(tbl, REGENERATE_KEYS);
    if !unknown.is_empty() {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [[regenerate]] unknown key(s): {}",
            unknown.join(", ")
        )));
    }
    if tbl.contains_key("dir") == tbl.contains_key("file") {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [[regenerate]] requires exactly one of file or dir"
        )));
    }
    let key = if tbl.contains_key("dir") {
        "dir"
    } else {
        "file"
    };
    let file = declared_rel_path(&format!("[[regenerate]] {key}"), tbl.get(key))?;
    validate_output(&file, key == "dir")?;
    reject_reserved("[[regenerate]]", &file)?;
    let command = parse_command(tbl, "[[regenerate]]", &file)?;
    let env = parse_env(tbl, "[[regenerate]]", &file)?;
    let scan = match tbl.get("scan") {
        None => RegenerateScanMode::Strict,
        Some(Value::String(s)) if s == "strict" => RegenerateScanMode::Strict,
        Some(Value::String(s)) if s == "boundary" => RegenerateScanMode::Boundary,
        Some(other) => {
            return Err(ValidationError::new(format!(
                "{RULES_REL}: [[regenerate]] {file:?}: scan must be one of ['boundary', 'strict']: {other:?}"
            )));
        }
    };
    let verify_exempt = match tbl.get("verify_exempt") {
        None => false,
        Some(Value::Boolean(b)) => *b,
        Some(other) => {
            return Err(ValidationError::new(format!(
                "{RULES_REL}: [[regenerate]] {file:?}: verify_exempt must be a boolean: {other:?}"
            )));
        }
    };
    let has_reason_key = tbl.contains_key("reason");
    let reason = match tbl.get("reason") {
        None => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => {
            return Err(ValidationError::new(format!(
                "{RULES_REL}: [[regenerate]] {file:?}: reason must be a string: {other:?}"
            )));
        }
    };
    if reason.chars().any(|ch| !is_python_printable(ch)) {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [[regenerate]] {file:?}: reason must not contain control or non-printable characters"
        )));
    }
    if verify_exempt && reason.trim().is_empty() {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [[regenerate]] {file:?}: verify_exempt = true \
             requires a non-empty reason \u{2014} the exemption is bought loudly or not at all"
        )));
    }
    if has_reason_key && !verify_exempt {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [[regenerate]] {file:?}: reason is only valid with verify_exempt = true"
        )));
    }
    let platforms = parse_platforms(tbl, "[[regenerate]]", &file)?;
    Ok((
        RegenerateRule {
            raw_dir: (key == "dir").then(|| file.clone()),
            file,
            command,
            env,
            scan,
            verify_exempt,
            reason,
        },
        platforms,
    ))
}

fn parse_reset(tbl: &toml::Table) -> Result<(ResetRule, BTreeSet<Platform>), ValidationError> {
    let unknown = unknown_keys(tbl, RESET_KEYS);
    if !unknown.is_empty() {
        let hint = if unknown.contains(&"path") {
            " (the target key is 'file', not prior art's 'path')"
        } else {
            ""
        };
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [[reset]] unknown key(s): {}{hint}",
            unknown.join(", ")
        )));
    }
    let file = declared_rel_path("[[reset]] file", tbl.get("file"))?;
    reject_reserved("[[reset]]", &file)?;
    let has_stub = tbl.contains_key("stub");
    let has_stub_file = tbl.contains_key("stub_file");
    if has_stub == has_stub_file {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [[reset]] {file:?}: declare exactly one of stub \
             (inline string) or stub_file (contained local path)"
        )));
    }
    let stub_source = if has_stub {
        let Some(stub) = tbl.get("stub").and_then(Value::as_str) else {
            return Err(ValidationError::new(format!(
                "{RULES_REL}: [[reset]] {file:?}: stub must be a string"
            )));
        };
        ResetStub::Inline(stub.to_owned())
    } else {
        let sf = declared_rel_path(
            &format!("[[reset]] {file:?} stub_file"),
            tbl.get("stub_file"),
        )?;
        ResetStub::File(sf)
    };
    let platforms = parse_platforms(tbl, "[[reset]]", &file)?;
    Ok((ResetRule { file, stub_source }, platforms))
}

fn parse_remove(tbl: &toml::Table) -> Result<(RemoveKind, BTreeSet<Platform>), ValidationError> {
    let unknown = unknown_keys(tbl, REMOVE_KEYS);
    if !unknown.is_empty() {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [[remove]] unknown key(s): {}",
            unknown.join(", ")
        )));
    }
    let has_file = tbl.contains_key("file");
    let has_dir = tbl.contains_key("dir");
    if has_file == has_dir {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [[remove]] requires exactly one of file or dir"
        )));
    }
    let path_key = if has_dir { "dir" } else { "file" };
    let path = declared_rel_path(&format!("[[remove]] {path_key}"), tbl.get(path_key))?;
    if has_dir && path.contains(['*', '?', '[']) {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [[remove]] dir {path:?} must not contain glob characters"
        )));
    }
    reject_reserved("[[remove]]", &path)?;
    if has_dir {
        let dir_alias = control_alias_key(&path);
        let dir_prefix = format!("{dir_alias}/");
        if ROOT_CONTROL.iter().any(|c| {
            let ck = control_alias_key(c);
            ck == dir_alias || ck.starts_with(&dir_prefix)
        }) {
            return Err(ValidationError::new(format!(
                "{RULES_REL}: [[remove]] dir {path:?} may not target or contain \
                 press-owned control paths"
            )));
        }
    }
    if has_file
        && matches!(
            posix_basename(&path),
            ".gitignore" | ".gitattributes" | ".gitmodules"
        )
    {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [[remove]] {path:?}: Git visibility inputs cannot \
             be removed by declaration \u{2014} deleting one changes Git's surface \
             after the rewrite plan was validated against it"
        )));
    }
    let Some(reason) = tbl
        .get("reason")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    else {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [[remove]] {path:?}: reason is required and must \
             be a non-empty string \u{2014} a removal is a deliberate, documented \
             decision, never a silent deletion"
        )));
    };
    if reason.chars().any(|ch| !is_python_printable(ch)) {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [[remove]] {path:?}: reason must not contain \
             control or non-printable characters \u{2014} it is interpolated into \
             the rendered plan"
        )));
    }
    let platforms = parse_platforms(tbl, "[[remove]]", &path)?;
    let kind = if has_dir {
        RemoveKind::Dir(RemoveDirRule {
            dir: path,
            reason: reason.to_owned(),
        })
    } else {
        RemoveKind::File(RemoveRule {
            file: path,
            reason: reason.to_owned(),
        })
    };
    Ok((kind, platforms))
}

fn parse_edit(tbl: &toml::Table) -> Result<(EditRule, BTreeSet<Platform>), ValidationError> {
    let unknown = unknown_keys(tbl, EDIT_KEYS);
    if !unknown.is_empty() {
        let hint = if unknown
            .iter()
            .any(|k| matches!(*k, "verify_exempt" | "scan"))
        {
            " (an edit earns no command-based verify exemption \u{2014} use the \
             separate [rules] verify_ignore policy for deliberate ignores)"
        } else {
            ""
        };
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [[edit]] unknown key(s): {}{hint}",
            unknown.join(", ")
        )));
    }
    let file = declared_rel_path("[[edit]] file", tbl.get("file"))?;
    reject_reserved("[[edit]]", &file)?;
    if alias_component(posix_basename(&file)) == ".gitignore" {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [[edit]] target {file:?} controls Git visibility \u{2014} \
             declared commands must preserve ignore inputs; make intentional \
             ignore-policy changes in a separate commit"
        )));
    }
    let command = parse_command(tbl, "[[edit]]", &file)?;
    let env = parse_env(tbl, "[[edit]]", &file)?;
    let Some(expect) = tbl
        .get("expect")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [[edit]] {file:?}: expect is required and must be a \
             non-empty string \u{2014} it is the post-condition substring the edited \
             file must contain once the command has run: {:?}",
            tbl.get("expect")
        )));
    };
    if expect.chars().any(|ch| !is_python_printable(ch)) {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [[edit]] {file:?}: expect must not contain control \
             or non-printable characters \u{2014} it is written to the receipt and \
             echoed in validation diagnostics"
        )));
    }
    let platforms = parse_platforms(tbl, "[[edit]]", &file)?;
    Ok((
        EditRule {
            file,
            command,
            expect: expect.to_owned(),
            env,
        },
        platforms,
    ))
}

fn parse_clean(tbl: &toml::Table) -> Result<(CleanRule, BTreeSet<Platform>), ValidationError> {
    let unknown = unknown_keys(tbl, CLEAN_KEYS);
    if !unknown.is_empty() {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [[clean]] unknown key(s): {}",
            unknown.join(", ")
        )));
    }
    let Some(arr) = tbl
        .get("paths")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
    else {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [[clean]] paths must be a non-empty list of strings"
        )));
    };
    let mut raw_paths = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(s) = item.as_str() else {
            return Err(ValidationError::new(format!(
                "{RULES_REL}: [[clean]] paths must be a non-empty list of strings"
            )));
        };
        raw_paths.push(s);
    }
    let mut paths = Vec::with_capacity(raw_paths.len());
    for raw in raw_paths {
        let path = declared_rel_path("[[clean]] paths", Some(&Value::String(raw.to_owned())))?;
        for m in BRACE_TOKEN_RE.find_iter(&path) {
            let token = m.as_str();
            let inner = &token[1..token.len() - 1];
            if !CLEAN_PLACEHOLDER_INNER_RE.is_match(inner) || !ALLOWED_PLACEHOLDERS.contains(&inner)
            {
                return Err(ValidationError::new(format!(
                    "{RULES_REL}: [[clean]] path {path:?} references an invalid or unknown placeholder {token:?}"
                )));
            }
        }
        let stripped = BRACE_TOKEN_RE.replace_all(&path, "");
        if stripped.contains('{') || stripped.contains('}') {
            return Err(ValidationError::new(format!(
                "{RULES_REL}: [[clean]] path {path:?} has an unbalanced or nested brace"
            )));
        }
        if paths.contains(&path) {
            return Err(ValidationError::new(format!(
                "{RULES_REL}: [[clean]] paths contains duplicate value {path:?}"
            )));
        }
        paths.push(path);
    }
    let joined = paths.join(", ");
    let platforms = parse_platforms(tbl, "[[clean]]", &joined)?;
    Ok((CleanRule { paths }, platforms))
}

fn platform_overlap(a: &BTreeSet<Platform>, b: &BTreeSet<Platform>) -> BTreeSet<Platform> {
    a.intersection(b).copied().collect()
}

fn path_at_or_below(path: &str, root: &str) -> bool {
    let pk = control_alias_key(path);
    let rk = control_alias_key(root);
    pk == rk || (pk.starts_with(&rk) && pk.as_bytes().get(rk.len()) == Some(&b'/'))
}

fn check_duplicate_target<'a>(
    seen: &mut BTreeMap<String, Vec<(&'a str, &'a BTreeSet<Platform>)>>,
    kind: &str,
    file: &'a str,
    plats: &'a BTreeSet<Platform>,
) -> Result<(), ValidationError> {
    let key = control_alias_key(file);
    if let Some(earlier_list) = seen.get(&key) {
        for &(earlier_file, earlier_plats) in earlier_list {
            let overlap = platform_overlap(earlier_plats, plats);
            if !overlap.is_empty() {
                return Err(ValidationError::new(format!(
                    "{RULES_REL}: duplicate {kind} target {file:?} has platform overlap {} \
                     \u{2014} each platform permits one writer{}",
                    format_platforms(&overlap),
                    filesystem_alias_note(file, earlier_file)
                )));
            }
        }
    }
    seen.entry(key).or_default().push((file, plats));
    Ok(())
}

fn validate_writer_overlaps(
    regenerate: &[(RegenerateRule, BTreeSet<Platform>)],
    reset: &[(ResetRule, BTreeSet<Platform>)],
    remove: &[(RemoveKind, BTreeSet<Platform>)],
    edit: &[(EditRule, BTreeSet<Platform>)],
) -> Result<(), ValidationError> {
    for (rule, plats) in regenerate.iter().filter(|(rule, _)| rule.raw_dir.is_some()) {
        let paths = regenerate
            .iter()
            .filter(|(r, _)| !std::ptr::eq(r, rule))
            .map(|(r, p)| (&r.file, p))
            .chain(edit.iter().map(|(r, p)| (&r.file, p)))
            .chain(reset.iter().map(|(r, p)| (&r.file, p)))
            .chain(remove.iter().map(|(r, p)| {
                (
                    match r {
                        RemoveKind::File(f) => &f.file,
                        RemoveKind::Dir(d) => &d.dir,
                    },
                    p,
                )
            }));
        for (path, platforms) in paths {
            if !plats.is_disjoint(platforms)
                && (path_at_or_below(path, &rule.file) || path_at_or_below(&rule.file, path))
            {
                return Err(ValidationError::new(format!(
                    "{RULES_REL}: regenerate dir {:?} and {path:?} overlap",
                    rule.file
                )));
            }
        }
    }
    let mut seen_regen = BTreeMap::new();
    for (rule, plats) in regenerate {
        check_duplicate_target(&mut seen_regen, "[[regenerate]]", &rule.file, plats)?;
    }

    let mut seen_reset = BTreeMap::new();
    for (rule, plats) in reset {
        check_duplicate_target(&mut seen_reset, "[[reset]]", &rule.file, plats)?;
    }

    for (rg, rg_plats) in regenerate {
        for (rs, rs_plats) in reset {
            if control_alias_key(&rg.file) != control_alias_key(&rs.file) {
                continue;
            }
            let overlap = platform_overlap(rg_plats, rs_plats);
            if !overlap.is_empty() {
                return Err(ValidationError::new(format!(
                    "{RULES_REL}: {:?} has [[regenerate]] and [[reset]] writer overlap on {} \
                     \u{2014} each platform permits exactly one mechanism per file{}",
                    rg.file,
                    format_platforms(&overlap),
                    filesystem_alias_note(&rg.file, &rs.file)
                )));
            }
        }
    }

    let file_removes: Vec<(&RemoveRule, &BTreeSet<Platform>)> = remove
        .iter()
        .filter_map(|(k, p)| match k {
            RemoveKind::File(r) => Some((r, p)),
            RemoveKind::Dir(_) => None,
        })
        .collect();
    let dir_removes: Vec<(&RemoveDirRule, &BTreeSet<Platform>)> = remove
        .iter()
        .filter_map(|(k, p)| match k {
            RemoveKind::Dir(r) => Some((r, p)),
            RemoveKind::File(_) => None,
        })
        .collect();

    let mut seen_remove = BTreeMap::new();
    for &(rule, plats) in &file_removes {
        check_duplicate_target(&mut seen_remove, "[[remove]]", &rule.file, plats)?;
    }

    for &(rm, rm_plats) in &file_removes {
        let rm_key = control_alias_key(&rm.file);
        for (rs, rs_plats) in reset {
            if let Some(sf) = rs.stub_file()
                && control_alias_key(sf) == rm_key
            {
                let overlap = platform_overlap(rs_plats, rm_plats);
                if !overlap.is_empty() {
                    return Err(ValidationError::new(format!(
                        "{RULES_REL}: {sf:?} is a [[reset]] stub_file and a [[remove]] target on {} \
                         \u{2014} the removal would destroy the stub source; drop one declaration{}",
                        format_platforms(&overlap),
                        filesystem_alias_note(sf, &rm.file)
                    )));
                }
            }
        }
        for (rg, rg_plats) in regenerate {
            if control_alias_key(&rg.file) == rm_key {
                let overlap = platform_overlap(rg_plats, rm_plats);
                if !overlap.is_empty() {
                    return Err(ValidationError::new(format!(
                        "{RULES_REL}: {:?} has [[remove]] and [[regenerate]] overlap on {} \
                         \u{2014} a removed file cannot also be rebuilt or reset{}",
                        rm.file,
                        format_platforms(&overlap),
                        filesystem_alias_note(&rm.file, &rg.file)
                    )));
                }
            }
        }
        for (rs, rs_plats) in reset {
            if control_alias_key(&rs.file) == rm_key {
                let overlap = platform_overlap(rs_plats, rm_plats);
                if !overlap.is_empty() {
                    return Err(ValidationError::new(format!(
                        "{RULES_REL}: {:?} has [[remove]] and [[reset]] overlap on {} \
                         \u{2014} a removed file cannot also be rebuilt or reset{}",
                        rm.file,
                        format_platforms(&overlap),
                        filesystem_alias_note(&rm.file, &rs.file)
                    )));
                }
            }
        }
    }

    for (idx, &(dir_rule, dir_plats)) in dir_removes.iter().enumerate() {
        let dir_path = &dir_rule.dir;
        for &(other_dir, other_plats) in &dir_removes[idx + 1..] {
            let overlap = platform_overlap(dir_plats, other_plats);
            if !overlap.is_empty()
                && (path_at_or_below(dir_path, &other_dir.dir)
                    || path_at_or_below(&other_dir.dir, dir_path))
            {
                return Err(ValidationError::new(format!(
                    "{RULES_REL}: [[remove]] dir {dir_path:?} has overlap at {:?} on {}",
                    other_dir.dir,
                    format_platforms(&overlap)
                )));
            }
        }
        for &(other_file, other_plats) in &file_removes {
            let overlap = platform_overlap(dir_plats, other_plats);
            if !overlap.is_empty() && path_at_or_below(&other_file.file, dir_path) {
                return Err(ValidationError::new(format!(
                    "{RULES_REL}: [[remove]] dir {dir_path:?} has overlap at {:?} on {}",
                    other_file.file,
                    format_platforms(&overlap)
                )));
            }
        }
        for (other_kind, other_path, other_plats) in regenerate
            .iter()
            .map(|(r, p)| ("[[regenerate]]", r.file.as_str(), p))
            .chain(reset.iter().map(|(r, p)| ("[[reset]]", r.file.as_str(), p)))
            .chain(edit.iter().map(|(r, p)| ("[[edit]]", r.file.as_str(), p)))
        {
            let overlap = platform_overlap(dir_plats, other_plats);
            if !overlap.is_empty()
                && (path_at_or_below(other_path, dir_path)
                    || path_at_or_below(dir_path, other_path))
            {
                return Err(ValidationError::new(format!(
                    "{RULES_REL}: [[remove]] dir {dir_path:?} has {other_kind} overlap at {other_path:?} on {}",
                    format_platforms(&overlap)
                )));
            }
        }
        for (rs, rs_plats) in reset {
            if let Some(sf) = rs.stub_file() {
                let overlap = platform_overlap(dir_plats, rs_plats);
                if !overlap.is_empty() && path_at_or_below(sf, dir_path) {
                    return Err(ValidationError::new(format!(
                        "{RULES_REL}: [[remove]] dir {dir_path:?} has stub_file overlap at {sf:?} on {}",
                        format_platforms(&overlap)
                    )));
                }
            }
        }
    }

    let mut seen_edit = BTreeMap::new();
    for (rule, plats) in edit {
        check_duplicate_target(&mut seen_edit, "[[edit]]", &rule.file, plats)?;
    }

    for (ed, ed_plats) in edit {
        let key = control_alias_key(&ed.file);
        for (other_kind, other_file, other_plats) in regenerate
            .iter()
            .map(|(r, p)| ("[[regenerate]]", r.file.as_str(), p))
            .chain(reset.iter().map(|(r, p)| ("[[reset]]", r.file.as_str(), p)))
            .chain(
                file_removes
                    .iter()
                    .map(|&(r, p)| ("[[remove]]", r.file.as_str(), p)),
            )
        {
            if control_alias_key(other_file) != key {
                continue;
            }
            let overlap = platform_overlap(other_plats, ed_plats);
            if !overlap.is_empty() {
                return Err(ValidationError::new(format!(
                    "{RULES_REL}: [[edit]] target {:?} may not also be a reset/remove/regenerate \
                     target \u{2014} {other_kind} declares it on {}{}",
                    ed.file,
                    format_platforms(&overlap),
                    filesystem_alias_note(&ed.file, other_file)
                )));
            }
        }
    }

    Ok(())
}

fn validate_exclude_membership(
    regenerate: &[(RegenerateRule, BTreeSet<Platform>)],
    reset: &[(ResetRule, BTreeSet<Platform>)],
    edit: &[(EditRule, BTreeSet<Platform>)],
    exclude_files: &BTreeSet<String>,
    exclude_dirs: &BTreeSet<String>,
) -> Result<(), ValidationError> {
    let mut paired_files: Vec<&str> = regenerate
        .iter()
        .filter(|(r, _)| r.raw_dir.is_none())
        .map(|(r, _)| r.file.as_str())
        .chain(reset.iter().map(|(r, _)| r.file.as_str()))
        .collect();
    paired_files.sort_unstable();
    let paired_exact: BTreeSet<&str> = paired_files.iter().copied().collect();
    let mut paired_spelling: BTreeMap<String, &str> = BTreeMap::new();
    for file in &paired_files {
        paired_spelling
            .entry(control_alias_key(file))
            .or_insert(*file);
    }

    let default_keys: BTreeSet<String> = DEFAULT_EXCLUDE_FILES
        .iter()
        .map(|f| control_alias_key(f))
        .collect();
    let mut excluded: BTreeMap<String, &str> = BTreeMap::new();
    for entry in exclude_files {
        excluded
            .entry(control_alias_key(entry))
            .or_insert(entry.as_str());
    }
    let excluded_dirs: BTreeMap<String, &str> = exclude_dirs
        .iter()
        .map(|e| (alias_component(e), e.as_str()))
        .collect();

    for (rg, _) in regenerate {
        if rg.raw_dir.is_none() && !exclude_files.contains(&rg.file) {
            return Err(ValidationError::new(format!(
                "{RULES_REL}: [[regenerate]] output {:?} must be listed in \
                 exclude_files (add it to [rules] extra_exclude_files) \u{2014} a \
                 non-excluded output is rewritten by the replace pass and then \
                 immediately overwritten by the declared command",
                rg.file
            )));
        }
    }
    for (rs, _) in reset {
        if !exclude_files.contains(&rs.file) {
            return Err(ValidationError::new(format!(
                "{RULES_REL}: [[reset]] target {:?} must be listed in \
                 exclude_files (add it to [rules] extra_exclude_files) \u{2014} a \
                 non-excluded target is also rewritten by the replace pass, so \
                 the result would depend on pass order",
                rs.file
            )));
        }
    }
    for (ed, _) in edit {
        let file = ed.file.as_str();
        for comp in file.split('/') {
            if let Some(&excl_dir) = excluded_dirs.get(&alias_component(comp)) {
                return Err(ValidationError::new(format!(
                    "{RULES_REL}: [[edit]] target {file:?} matches exclude_dirs \
                     entry {excl_dir:?} \u{2014} an edit target must receive the \
                     replace pass before its command runs; directory exclusions \
                     have no platform-disjoint writer exception"
                )));
            }
        }
        let key = control_alias_key(file);
        let Some(&alias_listed) = excluded.get(&key) else {
            continue;
        };
        let listed = if exclude_files.contains(file) {
            file
        } else {
            alias_listed
        };
        let alias_note = if listed == file {
            String::new()
        } else {
            format!(
                " (listed as {listed:?} \u{2014} one file on a case-insensitive, \
                 normalization-insensitive, or Windows filesystem)"
            )
        };
        if default_keys.contains(&key) {
            return Err(ValidationError::new(format!(
                "{RULES_REL}: [[edit]] target {file:?} must not be listed in \
                 exclude_files{alias_note} \u{2014} an edit target is rewritten by \
                 the replace pass first, then edited in place; press excludes \
                 this path by default, so no target declaration makes it \
                 editable (a platform-disjoint [[reset]]/[[regenerate]] included)"
            )));
        }
        if !paired_spelling.contains_key(&key) {
            return Err(ValidationError::new(format!(
                "{RULES_REL}: [[edit]] target {file:?} must not be listed in \
                 exclude_files{alias_note} \u{2014} an edit target is rewritten by \
                 the replace pass first, then edited in place"
            )));
        }
        if !exclude_files.contains(file) || !paired_exact.contains(file) {
            let mut mismatches = Vec::new();
            if !exclude_files.contains(file) {
                mismatches.push(format!("the exclude_files entry reads {listed:?}"));
            }
            if !paired_exact.contains(file) {
                mismatches.push(format!(
                    "the paired [[reset]]/[[regenerate]] target reads {:?}",
                    paired_spelling[&key]
                ));
            }
            return Err(ValidationError::new(format!(
                "{RULES_REL}: [[edit]] target {file:?} must not be listed in \
                 exclude_files \u{2014} the platform-disjoint exception requires the \
                 edit target, the exclusion entry, and the discarding \
                 [[reset]]/[[regenerate]] target to be spelled identically, \
                 but {}; those spellings name one file only where the filesystem is \
                 case- or normalization-insensitive, so honoring the pairing would \
                 un-exclude a path nothing writes",
                mismatches.join(" and ")
            )));
        }
    }
    Ok(())
}

fn parse_self_remove_list(table: &toml::Table, key: &str) -> Result<Vec<String>, ValidationError> {
    let Some(val) = table.get(key) else {
        return Ok(Vec::new());
    };
    let label = format!("[self_remove] {key}");
    let not_strings =
        || ValidationError::new(format!("{RULES_REL}: {label} must be a list of strings"));
    let mut seen = BTreeSet::new();
    let mut paths = Vec::new();
    for item in val.as_array().ok_or_else(not_strings)? {
        let path = declared_rel_path_str(&label, item.as_str().ok_or_else(not_strings)?)?;
        reject_reserved(&label, &path)?;
        if matches!(
            alias_component(posix_basename(&path)).as_str(),
            ".gitignore" | ".gitattributes" | ".gitmodules"
        ) {
            return Err(ValidationError::new(format!(
                "{RULES_REL}: {label} may not name the Git control file {path:?}"
            )));
        }
        if !seen.insert(control_alias_key(&path)) {
            return Err(ValidationError::new(format!(
                "{RULES_REL}: {label} lists {path:?} twice"
            )));
        }
        paths.push(path);
    }
    Ok(paths)
}

fn parse_self_remove(raw: Option<&Value>) -> Result<SelfRemove, ValidationError> {
    let mut parsed = SelfRemove {
        rules_file: true,
        ..SelfRemove::default()
    };
    let Some(val) = raw else {
        return Ok(parsed);
    };
    let Some(table) = val.as_table() else {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [self_remove] must be a table"
        )));
    };
    let unknown = unknown_keys(table, SELF_REMOVE_KEYS);
    if !unknown.is_empty() {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [self_remove] unknown key(s): {}",
            unknown.join(", ")
        )));
    }
    parsed.declared = true;
    if let Some(enabled) = table.get("enabled") {
        parsed.enabled = enabled.as_bool().ok_or_else(|| {
            ValidationError::new(format!(
                "{RULES_REL}: [self_remove] enabled must be a boolean"
            ))
        })?;
    }
    parsed.files = parse_self_remove_list(table, "files")?;
    parsed.blocks = parse_self_remove_list(table, "blocks")?;
    Ok(parsed)
}

/// Refuse listed paths that another declaration also writes or removes, on any platform.
fn validate_self_remove(
    self_remove: &SelfRemove,
    regenerate: &[(RegenerateRule, BTreeSet<Platform>)],
    reset: &[(ResetRule, BTreeSet<Platform>)],
    remove: &[(RemoveKind, BTreeSet<Platform>)],
    edit: &[(EditRule, BTreeSet<Platform>)],
    languages: &[Language],
) -> Result<(), ValidationError> {
    let overlap = |key: &str, path: &str, other: &str| {
        ValidationError::new(format!(
            "{RULES_REL}: [self_remove] {key} entry {path:?} is also {other}"
        ))
    };
    let files = self_remove.files.iter().map(|p| ("files", p));
    let blocks = self_remove.blocks.iter().map(|p| ("blocks", p));
    for (key, path) in files.chain(blocks) {
        let targets = regenerate
            .iter()
            .map(|(r, _)| ("a [[regenerate]] target", &r.file))
            .chain(reset.iter().map(|(r, _)| ("a [[reset]] target", &r.file)))
            .chain(remove.iter().map(|(r, _)| match r {
                RemoveKind::File(f) => ("a [[remove]] target", &f.file),
                RemoveKind::Dir(d) => ("in a [[remove]] dir", &d.dir),
            }));
        for (other, target) in targets {
            if path_at_or_below(path, target) {
                return Err(overlap(key, path, other));
            }
        }
    }
    // Only `blocks` may share a file with `[[edit]]`.
    for path in &self_remove.files {
        let file_key = control_alias_key(path);
        let same = |other: &str| control_alias_key(other) == file_key;
        if edit.iter().any(|(r, _)| same(&r.file)) {
            return Err(overlap("files", path, "an [[edit]] target"));
        }
        if self_remove.blocks.iter().any(|b| same(b)) {
            return Err(overlap("files", path, "listed in blocks"));
        }
        if languages.iter().any(|lang| same(lang.manifest())) {
            return Err(overlap("files", path, "a declared language's manifest"));
        }
    }
    Ok(())
}

/// Move stub sources out of `files`, so that they are deleted last.
///
/// Two spellings of a stub can be two files, so another spelling is refused. The paths of `stubs`
/// may be new, because they can have the package name.
fn collect_stubs(
    self_remove: &mut SelfRemove,
    reset: &[(ResetRule, BTreeSet<Platform>)],
) -> Result<(), ValidationError> {
    let known = std::mem::take(&mut self_remove.stubs);
    let used = reset.iter().filter_map(|(r, _)| r.stub_file());
    for (stub, is_known) in known
        .iter()
        .map(|stub| (stub.as_str(), true))
        .chain(used.map(|stub| (stub, false)))
    {
        let key = control_alias_key(stub);
        let mut aliases = self_remove.files.iter().filter(|f| f.as_str() != stub);
        if let Some(file) = aliases.find(|f| control_alias_key(f) == key) {
            return Err(ValidationError::new(format!(
                "{RULES_REL}: [self_remove] files entry {file:?} is another spelling of a \
                 [[reset]] stub_file{}. Use the same spelling in both places",
                filesystem_alias_note(file, stub)
            )));
        }
        let listed = self_remove.files.len();
        self_remove.files.retain(|f| f != stub);
        let wanted = is_known || stub.starts_with(STUBS_DIR) || self_remove.files.len() < listed;
        if wanted && !self_remove.stubs.iter().any(|s| s == stub) {
            self_remove.stubs.push(stub.to_owned());
        }
    }
    Ok(())
}

fn parse_table_array<'a>(
    data: &'a toml::Table,
    key: &str,
) -> Result<Vec<&'a toml::Table>, ValidationError> {
    let Some(val) = data.get(key) else {
        return Ok(Vec::new());
    };
    let Some(arr) = val.as_array() else {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [[{key}]] must be an array of tables"
        )));
    };
    let mut tables = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(tbl) = item.as_table() else {
            return Err(ValidationError::new(format!(
                "{RULES_REL}: [[{key}]] must be an array of tables"
            )));
        };
        tables.push(tbl);
    }
    Ok(tables)
}

fn parse_rules_file(target: &Path) -> Result<ParsedRules, ValidationError> {
    let override_path = target.join(RULES_REL);
    if !override_path.is_file() {
        return Ok(ParsedRules {
            rules: Rules::default(),
            regenerate: Vec::new(),
            reset: Vec::new(),
            remove: Vec::new(),
            edit: Vec::new(),
            clean: Vec::new(),
        });
    }
    let raw = fs::read_to_string(&override_path)
        .map_err(|err| ValidationError::new(format!("{RULES_REL}: cannot read file: {err}")))?;
    let parsed: Value = toml::from_str(&raw)
        .map_err(|err| ValidationError::new(format!("{RULES_REL}: invalid TOML: {err}")))?;
    let Some(data) = parsed.as_table() else {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: top level must be a TOML table"
        )));
    };
    let unknown_root = unknown_keys(data, ROOT_KEYS);
    if !unknown_root.is_empty() {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: unknown root-level table(s): {}",
            unknown_root.join(", ")
        )));
    }
    let empty_table = toml::Table::new();
    let table = match data.get("rules") {
        None => &empty_table,
        Some(Value::Table(t)) => t,
        Some(_) => {
            return Err(ValidationError::new(format!(
                "{RULES_REL}: [rules] must be a table"
            )));
        }
    };
    if let Some(legacy) = table.get("regenerate") {
        return Err(legacy_regenerate_error(legacy));
    }
    let unknown_rule_keys = unknown_keys(table, RULES_KEYS);
    if !unknown_rule_keys.is_empty() {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [rules] unknown key(s): {}",
            unknown_rule_keys.join(", ")
        )));
    }

    let replace = match data.get("replace") {
        None => Vec::new(),
        Some(Value::Array(arr)) => arr
            .iter()
            .map(parse_replace)
            .collect::<Result<Vec<_>, _>>()?,
        Some(_) => {
            return Err(ValidationError::new(format!(
                "{RULES_REL}: [[replace]] must be an array of tables"
            )));
        }
    };

    let regenerate = match data.get("regenerate") {
        None => Vec::new(),
        Some(val) => {
            let Some(arr) = val.as_array() else {
                return Err(legacy_regenerate_error(val));
            };
            if arr.iter().any(|e| !e.is_table()) {
                return Err(legacy_regenerate_error(val));
            }
            arr.iter()
                .map(|e| parse_regenerate(e.as_table().expect("table")))
                .collect::<Result<Vec<_>, _>>()?
        }
    };
    let reset = parse_table_array(data, "reset")?
        .into_iter()
        .map(parse_reset)
        .collect::<Result<Vec<_>, _>>()?;
    let remove = parse_table_array(data, "remove")?
        .into_iter()
        .map(parse_remove)
        .collect::<Result<Vec<_>, _>>()?;
    let edit = parse_table_array(data, "edit")?
        .into_iter()
        .map(parse_edit)
        .collect::<Result<Vec<_>, _>>()?;
    let clean = parse_table_array(data, "clean")?
        .into_iter()
        .map(parse_clean)
        .collect::<Result<Vec<_>, _>>()?;

    let substring_fields: BTreeSet<String> =
        parse_str_list(table, "substring_rewrite_fields", &[])?
            .into_iter()
            .collect();
    let bad_substring: Vec<&str> = substring_fields
        .iter()
        .map(String::as_str)
        .filter(|f| !ALLOWED_PLACEHOLDERS.contains(f) && *f != "display_name_pascal")
        .collect();
    if !bad_substring.is_empty() {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [rules] substring_rewrite_fields unknown field(s): {}",
            bad_substring.join(", ")
        )));
    }
    if substring_fields.contains("display_name") {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [rules] substring_rewrite_fields must not include \
             'display_name' \u{2014} it is a no-op (runtime pair tags are \
             display_name_spaced/pascal/camel, never bare 'display_name'); \
             use [rules] display_forms instead"
        )));
    }

    let display_forms_list = parse_str_list(table, "display_forms", DISPLAY_FORM_NAMES)?;
    let bad_forms = display_forms_list
        .iter()
        .any(|f| !DISPLAY_FORM_NAMES.contains(&f.as_str()));
    if bad_forms || display_forms_list.is_empty() {
        return Err(ValidationError::new(format!(
            "{RULES_REL}: [rules] display_forms must be a non-empty subset of \
             [\"spaced\", \"pascal\", \"camel\"]: {display_forms_list:?}"
        )));
    }

    let defaults = Rules::default();
    let mut exclude_files = defaults.exclude_files;
    exclude_files.extend(parse_str_list(table, "extra_exclude_files", &[])?);
    let mut exclude_dirs = defaults.exclude_dirs;
    exclude_dirs.extend(parse_str_list(table, "extra_exclude_dirs", &[])?);

    for f in &exclude_files {
        validate_placeholder(f)?;
    }
    if exclude_dirs.iter().any(|d| d.contains(['{', '}'])) {
        return Err(ValidationError::new(
            "extra_exclude_dirs does not support placeholders",
        ));
    }
    validate_writer_overlaps(&regenerate, &reset, &remove, &edit)?;
    validate_exclude_membership(&regenerate, &reset, &edit, &exclude_files, &exclude_dirs)?;

    let languages = parse_languages(table)?;
    if let Some(ref langs) = languages {
        for &lang in langs {
            let manifest = lang.manifest();
            let manifest_key = control_alias_key(manifest);
            for (rm_kind, _) in &remove {
                if let RemoveKind::File(rm) = rm_kind
                    && control_alias_key(&rm.file) == manifest_key
                {
                    return Err(ValidationError::new(format!(
                        "{RULES_REL}: [rules] languages declares {} but \
                         {manifest} is a [[remove]] target{}",
                        lang.as_str(),
                        filesystem_alias_note(&rm.file, manifest)
                    )));
                }
            }
        }
    }

    let verify_ignore: BTreeSet<String> = parse_str_list(table, "verify_ignore", &[])?
        .into_iter()
        .collect();
    let keep_names = dedup_preserve_order(parse_str_list(table, "keep_names", &[])?);
    let cargo_split = parse_cargo_splits(data.get("cargo_split"))?;
    let mut self_remove = parse_self_remove(data.get("self_remove"))?;
    validate_self_remove(
        &self_remove,
        &regenerate,
        &reset,
        &remove,
        &edit,
        languages.as_deref().unwrap_or_default(),
    )?;
    collect_stubs(&mut self_remove, &reset)?;

    Ok(ParsedRules {
        rules: Rules {
            exclude_dirs,
            exclude_files,
            regenerate: Vec::new(),
            reset: Vec::new(),
            remove: Vec::new(),
            verify_ignore,
            replace,
            substring_rewrite_fields: substring_fields,
            display_forms: dedup_preserve_order(display_forms_list),
            edit: Vec::new(),
            clean: Vec::new(),
            remove_dirs: Vec::new(),
            languages,
            keep_names,
            cargo_split,
            self_remove,
        },
        regenerate,
        reset,
        remove,
        edit,
        clean,
    })
}

fn select_rules(parsed: ParsedRules, platform: Platform) -> SelectedRules {
    let active_edits: Vec<EditRule> = parsed
        .edit
        .into_iter()
        .filter_map(|(rule, plats)| plats.contains(&platform).then_some(rule))
        .collect();
    let active_clean: Vec<CleanRule> = parsed
        .clean
        .into_iter()
        .filter_map(|(rule, plats)| plats.contains(&platform).then_some(rule))
        .collect();
    let mut active_remove = Vec::new();
    let mut active_remove_dirs = Vec::new();
    for (kind, plats) in parsed.remove {
        if !plats.contains(&platform) {
            continue;
        }
        match kind {
            RemoveKind::File(r) => active_remove.push(r),
            RemoveKind::Dir(r) => active_remove_dirs.push(r),
        }
    }
    let active_edit_paths: BTreeSet<&str> = active_edits.iter().map(|r| r.file.as_str()).collect();
    let exclude_files = parsed
        .rules
        .exclude_files
        .into_iter()
        .filter(|path| !active_edit_paths.contains(path.as_str()))
        .collect();
    let active_regen = parsed
        .regenerate
        .into_iter()
        .filter_map(|(rule, plats)| plats.contains(&platform).then_some(rule))
        .collect();
    let active_reset = parsed
        .reset
        .into_iter()
        .filter_map(|(rule, plats)| plats.contains(&platform).then_some(rule))
        .collect();

    SelectedRules {
        platform,
        rules: Rules {
            exclude_files,
            regenerate: active_regen,
            reset: active_reset,
            remove: active_remove,
            edit: active_edits,
            clean: active_clean,
            remove_dirs: active_remove_dirs,
            ..parsed.rules
        },
    }
}

/// Parse all declarations globally, then select active rules for `platform` (or current host).
pub fn load_selected_rules(
    target: &Path,
    platform: Option<Platform>,
) -> Result<SelectedRules, ValidationError> {
    let target_platform = match platform {
        Some(p) => p,
        None => Platform::current()?,
    };
    let parsed = parse_rules_file(target)?;
    Ok(select_rules(parsed, target_platform))
}

/// Load active rules for the current host platform.
pub fn load_rules(target: &Path) -> Result<Rules, ValidationError> {
    Ok(load_selected_rules(target, None)?.rules)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::PathBuf;

    use tempfile::TempDir;

    use super::{
        Platform, RegenerateScanMode, Rules, SELF_REMOVE_REASON, SelfRemove, control_alias_key,
        load_rules, load_selected_rules, regenerate_suggestion, render_replace_pattern,
        rule_matches_path,
    };
    use crate::rebrand::identity::Identity;
    use crate::rebrand::languages::Language;
    use crate::rebrand::pathing::{ROOT_CONTROL, exempt_regenerated_paths, rule_scope_hits};

    fn write_rules(body: &str) -> (TempDir, PathBuf) {
        let td = TempDir::new().expect("tempdir");
        let dir = fs::canonicalize(td.path()).expect("canon");
        fs::create_dir_all(dir.join("press")).expect("mkdir press");
        fs::write(dir.join("press/press-rules.toml"), body).expect("write rules");
        (td, dir)
    }

    fn sample_identity() -> Identity {
        let mut cargo = BTreeMap::new();
        cargo.insert("core".to_owned(), "acme-core".to_owned());
        Identity {
            package_name: "py_launch_blueprint".to_owned(),
            repo_name: "py-launch-blueprint".to_owned(),
            app_name: "plbp".to_owned(),
            author: "Steve Morin".to_owned(),
            email: "steve@example.com".to_owned(),
            owner: "smorinlabs".to_owned(),
            display_name: Some("Py Launch Blueprint".to_owned()),
            npm_name: None,
            cli_name: None,
            cargo_names: cargo,
        }
    }

    #[test]
    fn defaults_and_basic_overrides_match_python() {
        let defaults = Rules::default();
        assert!(defaults.exclude_dirs.contains(".git"));
        assert!(!defaults.exclude_dirs.contains("press"));
        assert!(defaults.exclude_files.contains("uv.lock"));
        assert!(defaults.regenerate.is_empty());

        let td = TempDir::new().expect("td");
        assert_eq!(load_rules(td.path()).expect("absent defaults"), defaults);

        let (_td2, dir2) = write_rules(
            "[rules]\n\
             extra_exclude_dirs = [\"vendored\"]\n\
             extra_exclude_files = [\"docs/history.md\"]\n\
             verify_ignore = [\"fixtures\"]\n\
             substring_rewrite_fields = [\"app_name\"]\n\
             display_forms = [\"spaced\"]\n\
             languages = [\"python\", \"rust\"]\n\
             keep_names = [\"@acme/extra\", \"@acme/extra\"]\n",
        );
        let rules = load_rules(&dir2).expect("load overrides");
        assert!(rules.exclude_dirs.contains("vendored"));
        assert!(rules.exclude_dirs.contains(".git"));
        assert!(rules.exclude_files.contains("docs/history.md"));
        assert!(rules.verify_ignore.contains("fixtures"));
        assert!(rules.substring_rewrite_fields.contains("app_name"));
        assert_eq!(rules.display_forms, vec!["spaced"]);
        assert_eq!(
            rules.languages,
            Some(vec![Language::Python, Language::Rust])
        );
        assert_eq!(rules.keep_names, vec!["@acme/extra"]);
    }

    #[test]
    fn replace_cargo_split_and_rendering_validation() {
        let (_td, dir) = write_rules(
            "[[replace]]\n\
             pattern = \"_{app_name}_owned\"\n\
             files = [\"tests/**\"]\n\
             paths = false\n\
             content = true\n\
             reason = \"ownership guard\"\n\
             [[cargo_split]]\n\
             role = \"core\"\n\
             package_files = [\"README.md\"]\n\
             identifier_files = [\"docs/*.md\"]\n",
        );
        let rules = load_rules(&dir).expect("parse replace + split");
        assert_eq!(rules.replace.len(), 1);
        assert!(rule_matches_path(&rules.replace[0], "tests/a/b.rs"));
        assert!(!rule_matches_path(&rules.replace[0], "src/lib.rs"));
        assert!(
            rule_scope_hits(
                &rules.replace[0],
                "new_tests/a.rs",
                &[("tests".to_owned(), "new_tests".to_owned())]
            )
            .expect("scope hits")
        );
        assert_eq!(rules.cargo_split.len(), 1);

        let id = sample_identity();
        assert_eq!(
            render_replace_pattern(
                "_{app_name_upper}_{cargo_exact_core}_{cargo_ident_core}_{cargo_ident_core_upper}",
                &id
            )
            .expect("render"),
            "_PLBP_acme-core_acme_core_ACME_CORE"
        );
        let mut no_display = id.clone();
        no_display.display_name = None;
        assert!(render_replace_pattern("{display_name}!", &no_display).is_err());
        assert!(render_replace_pattern("{cargo_exact_missing}", &id).is_err());

        for bad in [
            "[[bogus_section]]\npattern = \"{app_name}\"\nreason = \"r\"\n",
            "[[replace]]\npattern = \"literal\"\nreason = \"r\"\n",
            "[[replace]]\npattern = \"{package_name}/{app_name1}\"\nreason = \"r\"\n",
            "[[replace]]\npattern = \"{app_name}\"\n",
            "[[replace]]\npattern = \"{app_name}\"\nreason = \"r\"\npaths = false\ncontent = false\n",
            "[rules]\nsubstring_rewrite_fields = [\"display_name\"]\n",
            "[rules]\nverify_ignore = [\"docs/nested\"]\n",
            "[rules]\ndisplay_forms = []\n",
            "[rules]\nregenerate = [\"uv.lock\"]\n",
            "regenerate = [\"uv.lock\"]\n",
            "[[cargo_split]]\nrole = \"core\"\npackage_files = [\"a.md\"]\nidentifier_files = [\"a.md\"]\n",
        ] {
            let (_t, d) = write_rules(bad);
            assert!(load_rules(&d).is_err(), "expected failure for:\n{bad}");
        }
    }

    #[test]
    fn platform_selection_aliases_edit_reset_remove_and_clean() {
        // Unicode NFC vs NFD + Windows trailing dot/space alias equality.
        assert_eq!(
            control_alias_key("src/caf\u{00e9}.py"),
            control_alias_key("SRC/CAFE\u{0301}.PY. ")
        );

        // Disjoint platform edit + reset exception on target-added exclude_files.
        let (_td, dir) = write_rules(
            "[rules]\nextra_exclude_files = [\"meta.toml\"]\n\
             [[edit]]\nfile = \"meta.toml\"\ncommand = [\"tool\", \"bump\"]\nexpect = \"0.1.0\"\nplatforms = [\"darwin\"]\n\
             [[reset]]\nfile = \"meta.toml\"\nstub = \"\"\nplatforms = [\"win32\"]\n\
             [[regenerate]]\nfile = \"bun.lock\"\ncommand = [\"bun\", \"install\"]\nscan = \"boundary\"\nverify_exempt = true\nreason = \"lockfile\"\nplatforms = [\"darwin\", \"linux\"]\n\
             [[remove]]\ndir = \"docs/history\"\nreason = \"template history\"\nplatforms = [\"darwin\"]\n\
             [[remove]]\nfile = \"notes.md\"\nreason = \"template note\"\nplatforms = [\"linux\"]\n\
             [[clean]]\npaths = [\"src/{package_name}\", \"tests\"]\nplatforms = [\"darwin\"]\n",
        );
        let mac = load_selected_rules(&dir, Some(Platform::Darwin)).expect("darwin");
        assert!(!mac.rules.exclude_files.contains("meta.toml"));
        assert_eq!(mac.rules.edit.len(), 1);
        assert!(mac.rules.reset.is_empty());
        assert_eq!(mac.rules.regenerate.len(), 1);
        assert_eq!(mac.rules.regenerate[0].scan, RegenerateScanMode::Boundary);
        assert_eq!(mac.rules.remove_dirs.len(), 1);
        assert!(mac.rules.remove.is_empty());
        assert_eq!(mac.rules.clean.len(), 1);

        let exempt = exempt_regenerated_paths(&mac.rules, &BTreeMap::new()).expect("exempt");
        assert_eq!(exempt.len(), 1);
        assert!(exempt[0].1.contains("lockfile"));

        let win = load_selected_rules(&dir, Some(Platform::Win32)).expect("win32");
        assert!(win.rules.exclude_files.contains("meta.toml"));
        assert!(win.rules.edit.is_empty());
        assert_eq!(win.rules.reset.len(), 1);
        assert_eq!(win.rules.reset[0].stub(), Some(""));
        assert!(win.rules.regenerate.is_empty());

        // Overlaps, alias collisions, reserved control files, invalid clean/edit/remove.
        for bad in [
            "[[regenerate]]\nfile = \"bun.lock\"\ncommand = [\"a\"]\nplatforms = [\"darwin\", \"linux\"]\n\
             [[regenerate]]\nfile = \"BUN.LOCK.\"\ncommand = [\"b\"]\nplatforms = [\"linux\"]\n",
            "[[reset]]\nfile = \"CHANGELOG.md\"\nstub = \"x\"\n\
             [[remove]]\nfile = \"CHANGELOG.md\"\nreason = \"r\"\n",
            "[[reset]]\nfile = \"CHANGELOG.md\"\nstub_file = \"press/stubs/c.md\"\n\
             [[remove]]\nfile = \"press/stubs/c.md\"\nreason = \"r\"\n",
            "[[remove]]\ndir = \"press\"\nreason = \"r\"\n",
            "[[remove]]\nfile = \"PRESS/press-source.toml.\"\nreason = \"r\"\n",
            "[[remove]]\nfile = \".gitignore\"\nreason = \"r\"\n",
            "[[edit]]\nfile = \"pyproject.toml\"\ncommand = [\"uv\"]\nexpect = \"v\\t1\"\n",
            "[[edit]]\nfile = \"pyproject.toml\"\ncommand = [\"uv\"]\nexpect = \"1\"\nverify_exempt = true\n",
            "[[edit]]\nfile = \"bun.lock\"\ncommand = [\"bun\"]\nexpect = \"1\"\n",
            "[rules]\nextra_exclude_files = [\"pyproject.toml\"]\n[[edit]]\nfile = \"pyproject.toml\"\ncommand = [\"uv\"]\nexpect = \"1\"\n",
            "[[clean]]\npaths = [\"src/{nope}\"]\n",
            "[[clean]]\npaths = [\"src/{package_name\"]\n",
            "[[clean]]\npaths = [\"src\", \"src\"]\n",
            "[rules]\nlanguages = [\"python\"]\n[[remove]]\nfile = \"PYPROJECT.TOML.\"\nreason = \"r\"\n",
        ] {
            let (_t, d) = write_rules(bad);
            assert!(
                load_selected_rules(&d, Some(Platform::Darwin)).is_err(),
                "expected refusal for:\n{bad}"
            );
        }

        assert!(
            regenerate_suggestion("Cargo.lock")
                .expect("cargo")
                .contains("cargo")
        );
        assert!(
            regenerate_suggestion("bun.lock")
                .expect("bun")
                .contains("boundary")
        );
        assert!(
            regenerate_suggestion("package-lock.json")
                .expect("npm")
                .contains("npm")
        );
        assert!(
            regenerate_suggestion("pnpm-lock.yaml")
                .expect("pnpm")
                .contains("pnpm")
        );
        assert!(regenerate_suggestion("nested/Cargo.lock").is_none());
        assert!("freebsd".parse::<Platform>().is_err());
        assert_eq!(Platform::Linux.to_string(), "linux");
        assert_eq!(RegenerateScanMode::Strict.as_str(), "strict");
        assert_eq!(RegenerateScanMode::Boundary.as_str(), "boundary");
    }

    #[test]
    fn validation_refusals_cover_every_schema_and_overlap_branch() {
        // Explicit exercise of ResetRule::stub_file + empty files rule_matches_path + German ß casefold.
        assert_eq!(
            control_alias_key("Straße.txt"),
            control_alias_key("strasse.txt")
        );
        let (_td_ok, dir_ok) = write_rules(
            "[rules]\nextra_exclude_files = [\"doc.md\"]\n\
             [[replace]]\npattern = \"{app_name}\"\nreason = \"r\"\n\
             [[reset]]\nfile = \"doc.md\"\nstub_file = \"press/stub.md\"\n\
             [[regenerate]]\nfile = \"uv.lock\"\ncommand = [\"uv\", \"lock\"]\nenv = [\"UV_CACHE_DIR\"]\nscan = \"strict\"\n\
             [[cargo_split]]\nrole = \"core\"\n",
        );
        let ok = load_rules(&dir_ok).expect("valid defaults");
        assert!(rule_matches_path(&ok.replace[0], "any/path.rs"));
        assert_eq!(ok.reset[0].stub(), None);
        assert_eq!(ok.reset[0].stub_file(), Some("press/stub.md"));
        assert_eq!(ok.regenerate[0].env, vec!["UV_CACHE_DIR"]);

        // Invalid TOML & unreadable file.
        let (_td_bad, dir_bad) = write_rules("[rules\nbroken");
        assert!(load_rules(&dir_bad).is_err());

        // Exercise every schema, type, platform, command, env, and overlap refusal.
        let cases = [
            // [rules] container & unknown key & str_list & substring & display_forms & languages
            "rules = \"not-table\"\n",
            "[rules]\nunknown_key = 1\n",
            "[rules]\nextra_exclude_files = \"not-list\"\n",
            "[rules]\nextra_exclude_files = [1]\n",
            "[rules]\nsubstring_rewrite_fields = [\"not_a_field\"]\n",
            "[rules]\ndisplay_forms = [\"bogus\"]\n",
            "[rules]\nlanguages = \"python\"\n",
            "[rules]\nlanguages = [1]\n",
            "[rules]\nlanguages = []\n",
            "[rules]\nlanguages = [\"python\", \"python\"]\n",
            "[rules]\nlanguages = [\"go\"]\n",
            "[rules]\nregenerate = \"uv.lock\"\n",
            "[rules]\nregenerate = 7\n",
            "regenerate = \"uv.lock\"\n",
            // [[replace]]
            "replace = \"not-array\"\n",
            "replace = [1]\n",
            "[[replace]]\npattern = \"{app_name}\"\nreason = \"r\"\nextra = 1\n",
            "[[replace]]\npattern = \"\"\nreason = \"r\"\n",
            "[[replace]]\npattern = \"{cargo_ident__upper}\"\nreason = \"r\"\n",
            "[[replace]]\npattern = \"{app_name}\"\nreason = \"r\"\nfiles = \"x\"\n",
            "[[replace]]\npattern = \"{app_name}\"\nreason = \"r\"\nfiles = [1]\n",
            "[[replace]]\npattern = \"{app_name}\"\nreason = \"r\"\npaths = \"yes\"\n",
            "[[replace]]\npattern = \"{app_name}\"\nreason = \"r\"\ncontent = \"yes\"\n",
            // [[cargo_split]]
            "cargo_split = \"bad\"\n",
            "cargo_split = [1]\n",
            "[[cargo_split]]\nrole = \"core\"\nextra = 1\n",
            "[[cargo_split]]\nrole = 1\n",
            "[[cargo_split]]\nrole = \"core\"\n[[cargo_split]]\nrole = \"core\"\n",
            "[[cargo_split]]\nrole = \"core\"\npackage_files = \"x\"\n",
            "[[cargo_split]]\nrole = \"core\"\npackage_files = [\"\"]\n",
            // [[regenerate]]
            "[[regenerate]]\nfile = \"uv.lock\"\ncommand = [\"uv\"]\nextra = 1\n",
            "[[regenerate]]\nfile = \"\"\ncommand = [\"uv\"]\n",
            "[[regenerate]]\nfile = \"a\\u0000b\"\ncommand = [\"uv\"]\n",
            "[[regenerate]]\nfile = \"a\\nb\"\ncommand = [\"uv\"]\n",
            "[[regenerate]]\nfile = \"../escape\"\ncommand = [\"uv\"]\n",
            "[[regenerate]]\nfile = \"uv.lock\"\ncommand = []\n",
            "[[regenerate]]\nfile = \"uv.lock\"\ncommand = [\"\"]\n",
            "[[regenerate]]\nfile = \"uv.lock\"\ncommand = [\"a\\nb\"]\n",
            "[[regenerate]]\nfile = \"uv.lock\"\ncommand = [\"uv\"]\nenv = \"X\"\n",
            "[[regenerate]]\nfile = \"uv.lock\"\ncommand = [\"uv\"]\nenv = [\"\"]\n",
            "[[regenerate]]\nfile = \"uv.lock\"\ncommand = [\"uv\"]\nenv = [\"A=1\"]\n",
            "[[regenerate]]\nfile = \"uv.lock\"\ncommand = [\"uv\"]\nscan = \"loose\"\n",
            "[[regenerate]]\nfile = \"uv.lock\"\ncommand = [\"uv\"]\nverify_exempt = \"yes\"\n",
            "[[regenerate]]\nfile = \"uv.lock\"\ncommand = [\"uv\"]\nverify_exempt = true\nreason = 1\n",
            "[[regenerate]]\nfile = \"uv.lock\"\ncommand = [\"uv\"]\nverify_exempt = true\nreason = \"a\\tb\"\n",
            "[[regenerate]]\nfile = \"uv.lock\"\ncommand = [\"uv\"]\nverify_exempt = true\nreason = \"  \"\n",
            "[[regenerate]]\nfile = \"uv.lock\"\ncommand = [\"uv\"]\nreason = \"unexpected\"\n",
            "[[regenerate]]\nfile = \"uv.lock\"\ncommand = [\"uv\"]\nplatforms = []\n",
            "[[regenerate]]\nfile = \"uv.lock\"\ncommand = [\"uv\"]\nplatforms = [1]\n",
            "[[regenerate]]\nfile = \"uv.lock\"\ncommand = [\"uv\"]\nplatforms = [\"freebsd\"]\n",
            "[[regenerate]]\nfile = \"uv.lock\"\ncommand = [\"uv\"]\nplatforms = [\"linux\", \"linux\"]\n",
            "[[regenerate]]\nfile = \"not-excluded.lock\"\ncommand = [\"uv\"]\n",
            // [[reset]]
            "reset = \"not-array\"\n",
            "reset = [1]\n",
            "[[reset]]\npath = \"CHANGELOG.md\"\nstub = \"\"\n",
            "[[reset]]\nfile = \"CHANGELOG.md\"\nstub = \"\"\nextra = 1\n",
            "[[reset]]\nfile = \"CHANGELOG.md\"\n",
            "[[reset]]\nfile = \"CHANGELOG.md\"\nstub = \"a\"\nstub_file = \"b\"\n",
            "[[reset]]\nfile = \"CHANGELOG.md\"\nstub = 1\n",
            "[[reset]]\nfile = \"not-excluded.md\"\nstub = \"\"\n",
            // [[remove]]
            "[[remove]]\nfile = \"a.md\"\nreason = \"r\"\nextra = 1\n",
            "[[remove]]\nreason = \"r\"\n",
            "[[remove]]\nfile = \"a.md\"\ndir = \"b\"\nreason = \"r\"\n",
            "[[remove]]\ndir = \"docs/*\"\nreason = \"r\"\n",
            "[[remove]]\nfile = \"a.md\"\nreason = \"  \"\n",
            "[[remove]]\nfile = \"a.md\"\nreason = \"bad\\tchar\"\n",
            // [[edit]]
            "[[edit]]\nfile = \"a.toml\"\ncommand = [\"t\"]\nexpect = \"1\"\nother = 1\n",
            "[[edit]]\nfile = \"sub/.GITIGNORE.\"\ncommand = [\"t\"]\nexpect = \"1\"\n",
            "[[edit]]\nfile = \"a.toml\"\ncommand = [\"t\"]\nexpect = \"\"\n",
            "[[edit]]\nfile = \"dist/a.toml\"\ncommand = [\"t\"]\nexpect = \"1\"\n",
            "[rules]\nextra_exclude_files = [\"META.TOML\"]\n\
             [[edit]]\nfile = \"meta.toml\"\ncommand = [\"t\"]\nexpect = \"1\"\nplatforms = [\"darwin\"]\n\
             [[reset]]\nfile = \"META.TOML\"\nstub = \"\"\nplatforms = [\"win32\"]\n",
            // [[clean]]
            "[[clean]]\npaths = [\"a\"]\nextra = 1\n",
            "[[clean]]\npaths = []\n",
            "[[clean]]\npaths = [1]\n",
            // Writer overlaps
            "[[reset]]\nfile = \"CHANGELOG.md\"\nstub = \"a\"\n\
             [[reset]]\nfile = \"changelog.md\"\nstub = \"b\"\n",
            "[[regenerate]]\nfile = \"CHANGELOG.md\"\ncommand = [\"a\"]\n\
             [[reset]]\nfile = \"CHANGELOG.md\"\nstub = \"b\"\n",
            "[[remove]]\nfile = \"a.md\"\nreason = \"r\"\n\
             [[remove]]\nfile = \"A.MD\"\nreason = \"r\"\n",
            "[[regenerate]]\nfile = \"uv.lock\"\ncommand = [\"a\"]\n\
             [[remove]]\nfile = \"uv.lock\"\nreason = \"r\"\n",
            "[[remove]]\ndir = \"docs\"\nreason = \"r\"\n\
             [[remove]]\ndir = \"docs/sub\"\nreason = \"r\"\n",
            "[[remove]]\ndir = \"docs\"\nreason = \"r\"\n\
             [[remove]]\nfile = \"docs/a.md\"\nreason = \"r\"\n",
            "[[remove]]\ndir = \"docs\"\nreason = \"r\"\n\
             [[edit]]\nfile = \"docs/a.md\"\ncommand = [\"t\"]\nexpect = \"1\"\n",
            "[[remove]]\ndir = \"press/stubs\"\nreason = \"r\"\n\
             [[reset]]\nfile = \"CHANGELOG.md\"\nstub_file = \"press/stubs/c.md\"\n",
            "[[edit]]\nfile = \"a.toml\"\ncommand = [\"a\"]\nexpect = \"1\"\n\
             [[edit]]\nfile = \"A.TOML\"\ncommand = [\"b\"]\nexpect = \"2\"\n",
            "[[edit]]\nfile = \"a.toml\"\ncommand = [\"a\"]\nexpect = \"1\"\n\
             [[remove]]\nfile = \"A.TOML\"\nreason = \"r\"\n",
        ];
        for bad in cases {
            let (_t, d) = write_rules(bad);
            assert!(
                load_selected_rules(&d, Some(Platform::Darwin)).is_err(),
                "expected refusal for:\n{bad}"
            );
        }
    }

    #[test]
    fn directory_rules_reject_ambiguous_or_unsafe_writers() {
        for (fields, expected) in [
            ("dir = 'client'\nfile = 'client/code.py'", "exactly one"),
            ("dir = 'src/{unknown}'", "unknown or malformed placeholder"),
            ("dir = 'build/*'", "unsafe regeneration directory"),
            (
                "dir = 'build'\n[[remove]]\nfile = 'build/manifest'\nreason = 'obsolete'",
                "overlap",
            ),
            (
                "dir = 'build'\n[[remove]]\ndir = 'build/sub'\nreason = 'obsolete'",
                "overlap",
            ),
            (
                "dir = 'build'\n[[edit]]\nfile = 'build/meta'\ncommand = ['git']\nexpect = 'ok'",
                "overlap",
            ),
            (
                "dir = 'build'\n[[reset]]\nfile = 'build/meta'\nstub = 'clean'",
                "overlap",
            ),
        ] {
            let (_td, root) =
                write_rules(&format!("[[regenerate]]\ncommand = ['git']\n{fields}\n"));
            let error = load_rules(&root).expect_err("unsafe writer").to_string();
            assert!(error.contains(expected), "{fields}: {error}");
        }
        let (_td, root) = write_rules("[rules]\nextra_exclude_dirs = ['{package_name}']\n");
        let error = load_rules(&root)
            .expect_err("directory placeholder")
            .to_string();
        assert!(error.contains("does not support placeholders"), "{error}");
    }

    #[test]
    fn directory_placeholder_composes_with_an_independent_parent_rename() {
        let (_td, root) = write_rules(
            r#"
            [rules]
            extra_exclude_files = ["src/{package_name}/cache.txt"]
            [[regenerate]]
            dir = "src/{package_name}/client"
            command = ["git"]
        "#,
        );
        let src = sample_identity();
        let rules = load_rules(&root)
            .expect("rules")
            .render_package_paths(&src)
            .expect("render");
        assert!(
            rules
                .exclude_files
                .contains("src/py_launch_blueprint/cache.txt")
        );
        let rule = &rules.regenerate[0];
        let mut dst = src;
        dst.package_name = "next_tool".to_owned();
        assert_eq!(
            rule.destination("lib/py_launch_blueprint/client", &dst)
                .expect("compose"),
            "lib/next_tool/client"
        );
        assert!(rule.destination("lib/client", &dst).is_err());
    }

    const SHARED_STUBS: &str = "[rules]\n\
        extra_exclude_files = [\"a.md\", \"LICENSE\"]\n\
        [[reset]]\nfile = \"a.md\"\nstub_file = \"press/stubs/w.md\"\nplatforms = [\"win32\"]\n\
        [[reset]]\nfile = \"LICENSE\"\nstub_file = \"press/license.txt\"\n";

    #[test]
    fn self_remove_defaults_without_rules_file() {
        let td = TempDir::new().expect("td");
        let got = load_rules(td.path()).expect("load").self_remove;
        assert_eq!(got, SelfRemove::default());
        assert!(got.enabled && !got.declared && !got.rules_file);
        assert!(got.files.is_empty() && got.blocks.is_empty() && got.stubs.is_empty());
    }

    #[test]
    fn self_remove_defaults_without_table() {
        let (_td, dir) = write_rules("");
        let got = load_rules(&dir).expect("load").self_remove;
        assert!(got.enabled && !got.declared && got.rules_file);
    }

    /// On Linux, two spellings are two files, and only one of them is the stub.
    #[test]
    fn self_remove_refuses_another_spelling_of_a_stub() {
        for (stub, listed) in [
            ("shared/header.txt", "shared/HEADER.txt"),
            ("press/stubs/w.md", "press/stubs/W.md"),
        ] {
            let reset = format!("[[reset]]\nfile = \"CHANGELOG.md\"\nstub_file = \"{stub}\"\n");
            assert_self_remove_error(
                &format!("{reset}[self_remove]\nfiles = [\"{listed}\"]\n"),
                &["[self_remove] files", stub, listed, "are one file"],
            );
        }
    }

    #[test]
    fn self_remove_opt_out() {
        let (_td, dir) = write_rules("[self_remove]\nenabled = false\n");
        let got = load_rules(&dir).expect("load").self_remove;
        assert!(!got.enabled && got.declared && got.rules_file);
    }

    #[test]
    fn self_remove_collects_stubs_for_all_platforms() {
        let (_td, dir) = write_rules(SHARED_STUBS);
        for &platform in Platform::ALL {
            let got = load_selected_rules(&dir, Some(platform)).expect("load");
            assert_eq!(got.rules.self_remove.stubs, ["press/stubs/w.md"]);
        }
    }

    #[test]
    fn self_remove_listed_shared_stub_is_deleted_last() {
        let (_td, dir) = write_rules(&format!(
            "{SHARED_STUBS}[self_remove]\n\
             files = [\"press/license.txt\", \"press/stubs/w.md\", \"a.yml\"]\n"
        ));
        let got = load_rules(&dir).expect("load").self_remove;
        assert_eq!(got.stubs, ["press/stubs/w.md", "press/license.txt"]);
        assert_eq!(got.files, ["a.yml"]);
    }

    /// A rule of another platform can name a listed stub with `{package_name}`.
    #[test]
    fn self_remove_deletes_each_rendered_stub_once() {
        let reset = |file: &str, stub: &str, platform: &str| {
            format!(
                "[[reset]]\nfile = \"{file}\"\nstub_file = \"press/stubs/{stub}.md\"\n\
                 platforms = [\"{platform}\"]\n"
            )
        };
        let start = "[rules]\nextra_exclude_files = [\"a.md\", \"b.md\"]\n";
        let source = Identity {
            package_name: "demo_widget".to_owned(),
            ..sample_identity()
        };
        let load = |body: &str| {
            let (_td, dir) = write_rules(body);
            let got = load_selected_rules(&dir, Some(Platform::Linux)).expect("load");
            let removing = got.rules.with_self_removal();
            removing.render_package_paths(&source)
        };
        let templated = reset("a.md", "{package_name}", "win32");
        let list = |file: &str| format!("[self_remove]\nfiles = [\"{file}\", \"c.md\"]\n");

        let listed = list("press/stubs/demo_widget.md");
        let got = load(&format!("{start}{templated}{listed}")).expect("render");
        assert_eq!(got.self_remove.stubs, ["press/stubs/demo_widget.md"]);
        assert_eq!(got.self_remove.files, ["c.md"]);
        let removed: Vec<_> = got.remove.iter().map(|rule| &rule.file).collect();
        assert_eq!(removed, ["c.md"]);

        let exact = reset("b.md", "demo_widget", "linux");
        let got = load(&format!("{start}{templated}{exact}")).expect("render");
        assert_eq!(got.self_remove.stubs, ["press/stubs/demo_widget.md"]);

        let listed = list("press/stubs/Demo_widget.md");
        let err = load(&format!("{start}{templated}{listed}")).expect_err("spelling");
        assert!(err.to_string().contains("another spelling"), "{err}");
    }

    #[test]
    fn with_self_removal_adds_remove_rules() {
        let (_td, dir) =
            write_rules("[self_remove]\nenabled = false\nfiles = [\"a.yml\"]\nblocks = [\"b\"]\n");
        let rules = load_rules(&dir).expect("load");
        assert_eq!(rules.self_remove.blocks, ["b"]);
        let before = rules.clone();
        let removing = rules.with_self_removal();
        assert_eq!(removing.remove.len(), 1);
        assert_eq!(removing.remove[0].file, "a.yml");
        assert_eq!(removing.remove[0].reason, SELF_REMOVE_REASON);
        assert_eq!(rules, before);
    }

    fn assert_self_remove_error(body: &str, needles: &[&str]) {
        let (_td, dir) = write_rules(body);
        let err = load_rules(&dir).expect_err(body).to_string();
        for needle in needles {
            assert!(err.contains(needle), "{body:?}: {needle:?} not in {err}");
        }
    }

    #[test]
    fn self_remove_rejects_bad_declarations() {
        assert_self_remove_error("self_remove = 1\n", &["[self_remove] must be a table"]);
        assert_self_remove_error("[self_remove]\nfile = []\n", &["[self_remove]", "file"]);
        assert_self_remove_error("[self_remove]\nenabled = 1\n", &["[self_remove] enabled"]);
        for key in ["files", "blocks"] {
            let label = format!("[self_remove] {key}");
            for value in ["\"a\"", "[1]"] {
                assert_self_remove_error(&format!("[self_remove]\n{key} = {value}\n"), &[&label]);
            }
            for path in ["/abs", "../x"] {
                assert_self_remove_error(
                    &format!("[self_remove]\n{key} = [\"{path}\"]\n"),
                    &[&label, path],
                );
            }
            assert_self_remove_error(
                &format!("[self_remove]\n{key} = [\"dup\", \"DUP\"]\n"),
                &[&label, "DUP"],
            );
            let visibility = [
                ".gitignore",
                ".gitattributes",
                ".gitmodules",
                "sub/.gitignore",
            ];
            for path in ROOT_CONTROL.iter().copied().chain(visibility) {
                assert_self_remove_error(
                    &format!("[self_remove]\n{key} = [\"{path}\"]\n"),
                    &[&label, path],
                );
            }
        }
    }

    #[test]
    fn self_remove_rejects_overlapping_declarations() {
        const EXCLUDE: &str = "[rules]\nextra_exclude_files = [\"held.cfg\"]\n";
        let remove = "[[remove]]\nfile = \"held.cfg\"\nreason = \"r\"\n".to_owned();
        let remove_dir = "[[remove]]\ndir = \"d\"\nreason = \"r\"\n".to_owned();
        let reset = format!("{EXCLUDE}[[reset]]\nfile = \"held.cfg\"\nstub = \"\"\n");
        let regenerate =
            format!("{EXCLUDE}[[regenerate]]\nfile = \"held.cfg\"\ncommand = [\"x\"]\n");
        let regen_dir = "[[regenerate]]\ndir = \"d\"\ncommand = [\"x\"]\n".to_owned();
        let edit = "[[edit]]\nfile = \"held.cfg\"\ncommand = [\"x\"]\nexpect = \"y\"\n".to_owned();

        for (rule, path) in [
            (&remove, "held.cfg"),
            (&remove_dir, "d/f"),
            (&reset, "held.cfg"),
            (&regenerate, "held.cfg"),
            (&regen_dir, "d/f"),
            (&edit, "held.cfg"),
        ] {
            assert_self_remove_error(
                &format!("{rule}[self_remove]\nfiles = [\"{path}\"]\n"),
                &["[self_remove] files", path],
            );
        }
        assert_self_remove_error(
            "[self_remove]\nfiles = [\"held.cfg\"]\nblocks = [\"HELD.cfg\"]\n",
            &["[self_remove] files", "held.cfg", "blocks"],
        );
        for (rule, path) in [
            (&remove, "held.cfg"),
            (&remove_dir, "d/f"),
            (&reset, "held.cfg"),
            (&regenerate, "held.cfg"),
            (&regen_dir, "d/f"),
        ] {
            assert_self_remove_error(
                &format!("{rule}[self_remove]\nblocks = [\"{path}\"]\n"),
                &["[self_remove] blocks", path],
            );
        }
        let (_td, dir) = write_rules(&format!("{edit}[self_remove]\nblocks = [\"held.cfg\"]\n"));
        load_rules(&dir).expect("an [[edit]] target may hold blocks");

        assert_self_remove_error(
            "[rules]\nlanguages = [\"rust\"]\n[self_remove]\nfiles = [\"Cargo.toml\"]\n",
            &["[self_remove] files", "Cargo.toml"],
        );
    }

    #[test]
    fn self_remove_rechecks_rendered_regenerate_outputs() {
        let (_td, dir) = write_rules(
            "[[regenerate]]\ndir = \"{package_name}/gen\"\ncommand = [\"x\"]\n\
             [self_remove]\nfiles = [\"py_launch_blueprint/gen/a\"]\n",
        );
        let err = load_rules(&dir)
            .expect("placeholder not rendered yet")
            .render_package_paths(&sample_identity())
            .expect_err("overlap after rendering")
            .to_string();
        assert!(err.contains("[self_remove] files"), "{err}");
    }
}
