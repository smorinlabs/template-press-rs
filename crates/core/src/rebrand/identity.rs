//! Identity model, validators, and linear-time boundary-safe token matching.
//!
//! Ported from `template_press.rebrand.identity`. Replaces Python lookaround regexes with
//! guaranteed linear-time UTF-8/ASCII boundary scanning.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use regex::Regex;
use thiserror::Error;

/// Maximum npm package name length (scope included).
pub const NPM_NAME_MAX_LENGTH: usize = 214;

/// Prefix for exact Cargo crate name rewrite rows (`cargo_exact_<role>`).
pub const CARGO_EXACT_PREFIX: &str = "cargo_exact_";

/// Prefix for underscore Cargo identifier rewrite rows (`cargo_ident_<role>`).
pub const CARGO_IDENT_PREFIX: &str = "cargo_ident_";

/// Tag prefix for `CARGO_BIN_EXE_<name>` rewrite rows (`cargo_binenv_<tag>`).
pub const CARGO_BIN_ENV_TAG: &str = "cargo_binenv_";

/// Cargo integration-test binary path environment variable prefix.
pub const CARGO_BIN_EXE_PREFIX: &str = "CARGO_BIN_EXE_";

/// The six required identity fields, in canonical presentation order.
pub const REQUIRED_FIELDS: &[&str] = &[
    "package_name",
    "repo_name",
    "app_name",
    "author",
    "email",
    "owner",
];

/// Optional identity fields, in canonical presentation order.
pub const OPTIONAL_FIELDS: &[&str] = &["display_name", "npm_name", "cli_name"];

/// Base identity fields whose value is a single path component and renames paths.
pub const RENAME_FIELDS: &[&str] = &["package_name", "repo_name", "app_name", "app_name_upper"];

/// Closed set of exact display-name rewrite form names, in precedence order.
pub const DISPLAY_FORM_NAMES: &[&str] = &["spaced", "pascal", "camel"];

pub(crate) static PYTHON_IDENTIFIER_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z][a-z0-9_]*$").expect("valid static regex"));
static REPO_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z][a-z0-9-]*$").expect("valid static regex"));
static GITHUB_OWNER_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^[a-z0-9](?:[a-z0-9-]{0,37}[a-z0-9])?$").expect("valid static regex")
});
static EMAIL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[^@\s]+@[^@\s]+\.[^@\s]+$").expect("valid static regex"));
static NPM_NAME_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:@[a-z0-9~-][a-z0-9._~-]*/)?[a-z0-9~-][a-z0-9._~-]*$")
        .expect("valid static regex")
});
static CLI_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9._-]*$").expect("valid static regex"));
static CARGO_ROLE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z][a-z0-9_]*$").expect("valid static regex"));
static CARGO_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_-]*$").expect("valid static regex"));

/// Validation error returned when an identity, config, rule, or language check fails.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct ValidationError(pub String);

impl ValidationError {
    /// Construct a [`ValidationError`] from any message string.
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

/// Validate `package_name` (lowercase Python identifier).
pub fn validate_package_name(name: &str) -> Result<&str, ValidationError> {
    if !PYTHON_IDENTIFIER_RE.is_match(name) {
        return Err(ValidationError::new(format!(
            "package name must be a valid lowercase Python identifier \
             (matching ^[a-z][a-z0-9_]*$): '{name}'"
        )));
    }
    Ok(name)
}

/// Validate `repo_name` (lowercase alphanumeric + hyphens).
pub fn validate_repo_name(name: &str) -> Result<&str, ValidationError> {
    if !REPO_NAME_RE.is_match(name) {
        return Err(ValidationError::new(format!(
            "repo name must be lowercase alphanumeric + hyphens \
             (matching ^[a-z][a-z0-9-]*$): '{name}'"
        )));
    }
    Ok(name)
}

/// Validate GitHub `owner` (1-39 chars, alphanumeric + hyphens, not leading/trailing hyphen).
pub fn validate_owner(name: &str) -> Result<&str, ValidationError> {
    if !GITHUB_OWNER_RE.is_match(name) {
        return Err(ValidationError::new(format!(
            "GitHub owner must be 1-39 chars, alphanumeric + hyphens, \
             not starting/ending with hyphen: '{name}'"
        )));
    }
    Ok(name)
}

/// Validate `email` (`local@domain.tld`).
pub fn validate_email(value: &str) -> Result<&str, ValidationError> {
    if !EMAIL_RE.is_match(value) {
        return Err(ValidationError::new(format!(
            "email must look like local@domain.tld: '{value}'"
        )));
    }
    Ok(value)
}

/// Validate free-form `author` (non-empty, no ASCII control characters, not `.` or `..`).
pub fn validate_author(value: &str) -> Result<&str, ValidationError> {
    if value.trim().is_empty() {
        return Err(ValidationError::new("author must not be empty"));
    }
    if value.chars().any(|ch| (ch as u32) < 0x20 || ch == '\x7f') {
        return Err(ValidationError::new(format!(
            "author must not contain control characters: {value:?}"
        )));
    }
    if matches!(value, "." | "..") {
        return Err(ValidationError::new(format!(
            "author must not be a path dot segment: '{value}'"
        )));
    }
    Ok(value)
}

/// Validate `app_name` (lowercase Python identifier, safe for env-var prefixes).
pub fn validate_app_name(name: &str) -> Result<&str, ValidationError> {
    if !PYTHON_IDENTIFIER_RE.is_match(name) {
        return Err(ValidationError::new(format!(
            "app name must be a valid lowercase Python identifier \
             (matching ^[a-z][a-z0-9_]*$): '{name}'"
        )));
    }
    Ok(name)
}

/// Validate free-form `display_name` (non-empty, no ASCII control characters, not `.` or `..`).
pub fn validate_display_name(value: &str) -> Result<&str, ValidationError> {
    if value.trim().is_empty() {
        return Err(ValidationError::new("display name must not be empty"));
    }
    if value.chars().any(|ch| (ch as u32) < 0x20 || ch == '\x7f') {
        return Err(ValidationError::new(format!(
            "display name must not contain control characters: {value:?}"
        )));
    }
    if matches!(value, "." | "..") {
        return Err(ValidationError::new(format!(
            "display name must not be a path dot segment: '{value}'"
        )));
    }
    Ok(value)
}

/// Validate optional `npm_name` (optionally scoped lowercase npm package name, `<= 214` chars).
pub fn validate_npm_name(name: &str) -> Result<&str, ValidationError> {
    if name.len() > NPM_NAME_MAX_LENGTH || !NPM_NAME_RE.is_match(name) {
        return Err(ValidationError::new(format!(
            "npm name must be an optionally scoped lowercase npm package name \
             of at most {NPM_NAME_MAX_LENGTH} characters: '{name}'"
        )));
    }
    Ok(name)
}

/// Validate optional `cli_name` (lowercase alphanumeric plus `.`, `_`, `-`, not dot segment).
pub fn validate_cli_name(name: &str) -> Result<&str, ValidationError> {
    if !CLI_NAME_RE.is_match(name) || matches!(name, "." | "..") {
        return Err(ValidationError::new(format!(
            "cli name must be lowercase alphanumeric plus . _ - and not a dot segment: '{name}'"
        )));
    }
    Ok(name)
}

/// Validate a `cargo_names` role key (lowercase identifier not ending in `_upper`).
pub fn validate_cargo_role(role: &str) -> Result<&str, ValidationError> {
    if role.ends_with("_upper") {
        return Err(ValidationError::new(format!(
            "cargo_names role may not end in '_upper' (that suffix selects the \
             uppercase form in [[replace]] placeholders): '{role}'"
        )));
    }
    if !CARGO_ROLE_RE.is_match(role) {
        return Err(ValidationError::new(format!(
            "cargo_names role must be lowercase letters, digits, and \
             underscores, starting with a letter: '{role}'"
        )));
    }
    Ok(role)
}

/// Validate a `cargo_names` crate name value (letter/underscore start, at least one alnum).
pub fn validate_cargo_name(name: &str) -> Result<&str, ValidationError> {
    if !CARGO_NAME_RE.is_match(name) || !name.bytes().any(|b| b.is_ascii_alphanumeric()) {
        return Err(ValidationError::new(format!(
            "cargo_names name must start with a letter or underscore, use \
             letters, digits, hyphens, and underscores, and contain at \
             least one letter or digit: '{name}'"
        )));
    }
    Ok(name)
}

/// Dispatch a single identity field name to its validator (mirrors Python `VALIDATORS[field]`).
#[cfg(feature = "config")]
pub(crate) fn validate_field(field: &str, value: &str) -> Result<(), ValidationError> {
    match field {
        "package_name" => validate_package_name(value).map(|_| ()),
        "repo_name" => validate_repo_name(value).map(|_| ()),
        "app_name" => validate_app_name(value).map(|_| ()),
        "author" => validate_author(value).map(|_| ()),
        "email" => validate_email(value).map(|_| ()),
        "owner" => validate_owner(value).map(|_| ()),
        "display_name" => validate_display_name(value).map(|_| ()),
        "npm_name" => validate_npm_name(value).map(|_| ()),
        "cli_name" => validate_cli_name(value).map(|_| ()),
        _ => Ok(()),
    }
}

/// Closed set of exact display-name forms (`spaced`, `pascal`, `camel`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayForms {
    /// Original display name verbatim.
    pub spaced: String,
    /// Space-separated words capitalized (preserving inner casing) and concatenated.
    pub pascal: String,
    /// `pascal` with its first character lowercased.
    pub camel: String,
}

impl DisplayForms {
    /// Look up one form by name (`"spaced"`, `"pascal"`, or `"camel"`).
    #[must_use]
    pub fn get(&self, form: &str) -> Option<&str> {
        match form {
            "spaced" => Some(&self.spaced),
            "pascal" => Some(&self.pascal),
            "camel" => Some(&self.camel),
            _ => None,
        }
    }

    /// Return all three forms in [`DISPLAY_FORM_NAMES`] order.
    #[must_use]
    pub fn as_ordered_pairs(&self) -> [(&'static str, &str); 3] {
        [
            ("spaced", &self.spaced),
            ("pascal", &self.pascal),
            ("camel", &self.camel),
        ]
    }
}

/// Compute the closed set of exact display-name forms (`spaced`, `pascal`, `camel`).
#[must_use]
pub fn display_forms(value: &str) -> DisplayForms {
    let mut pascal = String::with_capacity(value.len());
    for word in value.split_whitespace() {
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            for up in first.to_uppercase() {
                pascal.push(up);
            }
            pascal.push_str(chars.as_str());
        }
    }
    let mut camel = String::with_capacity(pascal.len());
    let mut pchars = pascal.chars();
    if let Some(first) = pchars.next() {
        for low in first.to_lowercase() {
            camel.push(low);
        }
        camel.push_str(pchars.as_str());
    }
    DisplayForms {
        spaced: value.to_owned(),
        pascal,
        camel,
    }
}

/// One repository identity — either the source (`FROM`) or destination (`TO`) of a rebrand.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// Lowercase Python/Rust package identifier (underscores).
    pub package_name: String,
    /// Repository slug (lowercase + hyphens).
    pub repo_name: String,
    /// Primary CLI / env-var short name (lowercase identifier).
    pub app_name: String,
    /// Author name.
    pub author: String,
    /// Author email.
    pub email: String,
    /// GitHub owner / organization.
    pub owner: String,
    /// Optional humanized display name (e.g. `"Template Press"`).
    pub display_name: Option<String>,
    /// Optional root `package.json` `"name"` (may be scoped, e.g. `"@org/pkg"`).
    pub npm_name: Option<String>,
    /// Optional root `package.json` `"bin"` command name.
    pub cli_name: Option<String>,
    /// Optional sorted map of Cargo role -> exact Cargo crate name.
    pub cargo_names: BTreeMap<String, String>,
}

impl Identity {
    /// Derived uppercase form of `app_name` used for environment-variable prefixes.
    #[must_use]
    pub fn app_name_upper(&self) -> String {
        self.app_name.to_uppercase()
    }

    /// Ordered field `(name, value)` pairs including derived `app_name_upper` and set optionals.
    #[must_use]
    pub fn as_ordered_fields(&self) -> Vec<(&'static str, String)> {
        let mut fields = vec![
            ("package_name", self.package_name.clone()),
            ("repo_name", self.repo_name.clone()),
            ("app_name", self.app_name.clone()),
            ("app_name_upper", self.app_name_upper()),
            ("author", self.author.clone()),
            ("email", self.email.clone()),
            ("owner", self.owner.clone()),
        ];
        if let Some(ref display_name) = self.display_name {
            fields.push(("display_name", display_name.clone()));
        }
        if let Some(ref npm_name) = self.npm_name {
            fields.push(("npm_name", npm_name.clone()));
        }
        if let Some(ref cli_name) = self.cli_name {
            fields.push(("cli_name", cli_name.clone()));
        }
        fields
    }

    /// Ordered prompted fields (same as [`Self::as_ordered_fields`] without `app_name_upper`).
    #[must_use]
    pub fn as_prompted_fields(&self) -> Vec<(&'static str, String)> {
        self.as_ordered_fields()
            .into_iter()
            .filter(|(k, _)| *k != "app_name_upper")
            .collect()
    }

    /// TOML control mapping written into `press/press-source.toml` and `[press.to]`.
    #[cfg(feature = "config")]
    #[must_use]
    pub fn control_mapping(&self) -> toml::Table {
        let mut table = toml::Table::new();
        for (key, value) in self.as_prompted_fields() {
            table.insert(key.to_owned(), toml::Value::String(value));
        }
        if !self.cargo_names.is_empty() {
            let mut cargo = toml::Table::new();
            for (role, name) in &self.cargo_names {
                cargo.insert(role.clone(), toml::Value::String(name.clone()));
            }
            table.insert("cargo_names".to_owned(), toml::Value::Table(cargo));
        }
        table
    }

    /// Look up one string field value by name (excluding `cargo_names`).
    #[must_use]
    pub fn field_value(&self, field: &str) -> Option<String> {
        match field {
            "package_name" => Some(self.package_name.clone()),
            "repo_name" => Some(self.repo_name.clone()),
            "app_name" => Some(self.app_name.clone()),
            "app_name_upper" => Some(self.app_name_upper()),
            "author" => Some(self.author.clone()),
            "email" => Some(self.email.clone()),
            "owner" => Some(self.owner.clone()),
            "display_name" => self.display_name.clone(),
            "display_name_pascal" => self
                .display_name
                .as_deref()
                .map(|s| display_forms(s).pascal),
            "npm_name" => self.npm_name.clone(),
            "cli_name" => self.cli_name.clone(),
            _ => None,
        }
    }

    /// Validate every set field and every `cargo_names` entry.
    pub fn validate(&self) -> Result<(), ValidationError> {
        validate_package_name(&self.package_name)?;
        validate_repo_name(&self.repo_name)?;
        validate_app_name(&self.app_name)?;
        validate_author(&self.author)?;
        validate_email(&self.email)?;
        validate_owner(&self.owner)?;
        if let Some(ref display_name) = self.display_name {
            validate_display_name(display_name)?;
        }
        if let Some(ref npm_name) = self.npm_name {
            validate_npm_name(npm_name)?;
        }
        if let Some(ref cli_name) = self.cli_name {
            validate_cli_name(cli_name)?;
        }
        for (role, name) in &self.cargo_names {
            validate_cargo_role(role)?;
            validate_cargo_name(name)?;
        }
        Ok(())
    }

    /// Build an [`Identity`] from a key-value map and optional `cargo_names` table.
    pub fn from_mapping(
        data: &BTreeMap<String, String>,
        cargo_names: Option<&BTreeMap<String, String>>,
    ) -> Result<Self, ValidationError> {
        let missing: Vec<&str> = REQUIRED_FIELDS
            .iter()
            .copied()
            .filter(|k| !data.contains_key(*k))
            .collect();
        if !missing.is_empty() {
            return Err(ValidationError::new(format!(
                "identity is missing fields: {}",
                missing.join(", ")
            )));
        }
        Ok(Self {
            package_name: data["package_name"].clone(),
            repo_name: data["repo_name"].clone(),
            app_name: data["app_name"].clone(),
            author: data["author"].clone(),
            email: data["email"].clone(),
            owner: data["owner"].clone(),
            display_name: data.get("display_name").cloned(),
            npm_name: data.get("npm_name").cloned(),
            cli_name: data.get("cli_name").cloned(),
            cargo_names: cargo_names.cloned().unwrap_or_default(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BoundaryRule {
    /// `(?<![A-Za-z0-9_-]) ... (?![A-Za-z0-9-])`
    AppName,
    /// `(?<![A-Za-z0-9-]) ... (?![A-Za-z-])`
    AppNameUpper,
    /// `(?<![A-Za-z0-9_-]) ... (?![A-Za-z0-9_-])`
    ExactName,
    /// `(?<![A-Za-z0-9]) ... (?![A-Za-z0-9])`
    Alnum,
}

impl BoundaryRule {
    fn for_field(field: &str) -> Self {
        if field == "app_name" {
            Self::AppName
        } else if field == "app_name_upper" {
            Self::AppNameUpper
        } else if matches!(field, "npm_name" | "cli_name") || is_cargo_field(field) {
            Self::ExactName
        } else {
            Self::Alnum
        }
    }

    fn left_blocks(self, b: u8) -> bool {
        match self {
            Self::AppName | Self::ExactName => {
                b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
            }
            Self::AppNameUpper => b.is_ascii_alphanumeric() || b == b'-',
            Self::Alnum => b.is_ascii_alphanumeric(),
        }
    }

    fn right_blocks(self, b: u8) -> bool {
        match self {
            Self::AppName => b.is_ascii_alphanumeric() || b == b'-',
            Self::AppNameUpper => b.is_ascii_alphabetic() || b == b'-',
            Self::ExactName => b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'),
            Self::Alnum => b.is_ascii_alphanumeric(),
        }
    }
}

/// Find non-overlapping UTF-8 byte spans where `value` matches `text` under `field`'s conservative
/// boundary rules.
pub fn find_token_spans(
    text: &str,
    field: &str,
    value: &str,
) -> Result<Vec<(usize, usize)>, ValidationError> {
    if value.is_empty() {
        return Err(ValidationError::new(format!(
            "identity field '{field}' must not be empty"
        )));
    }
    let rule = BoundaryRule::for_field(field);
    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    let mut search_from = 0;

    while let Some(rel_idx) = text[search_from..].find(value) {
        let start = search_from + rel_idx;
        let end = start + value.len();
        let left_ok = start == 0 || !rule.left_blocks(bytes[start - 1]);
        let right_ok = end == bytes.len() || !rule.right_blocks(bytes[end]);
        if left_ok && right_ok {
            spans.push((start, end));
            search_from = end;
        } else {
            search_from = next_char_boundary(text, start);
        }
    }
    Ok(spans)
}

/// Find the first boundary-matched span of `value` starting at or after `from_byte`.
pub fn find_token_span_from(
    text: &str,
    field: &str,
    value: &str,
    from_byte: usize,
) -> Result<Option<(usize, usize)>, ValidationError> {
    if value.is_empty() {
        return Err(ValidationError::new(format!(
            "identity field '{field}' must not be empty"
        )));
    }
    if from_byte > text.len() {
        return Ok(None);
    }
    let rule = BoundaryRule::for_field(field);
    let bytes = text.as_bytes();
    let mut search_from = from_byte;

    while let Some(rel_idx) = text[search_from..].find(value) {
        let start = search_from + rel_idx;
        let end = start + value.len();
        let left_ok = start == 0 || !rule.left_blocks(bytes[start - 1]);
        let right_ok = end == bytes.len() || !rule.right_blocks(bytes[end]);
        if left_ok && right_ok {
            return Ok(Some((start, end)));
        }
        search_from = next_char_boundary(text, start);
    }
    Ok(None)
}

fn next_char_boundary(text: &str, byte_idx: usize) -> usize {
    text[byte_idx..]
        .chars()
        .next()
        .map_or(text.len(), |ch| byte_idx + ch.len_utf8())
}

/// Whether `value` occurs in `text` under `field`'s conservative boundary rules.
pub fn token_occurs(text: &str, field: &str, value: &str) -> Result<bool, ValidationError> {
    Ok(find_token_span_from(text, field, value, 0)?.is_some())
}

/// Dispatch to plain substring membership when `field` is in `substring_fields`, else boundary match.
pub fn occurs(
    text: &str,
    field: &str,
    value: &str,
    substring_fields: &BTreeSet<String>,
) -> Result<bool, ValidationError> {
    if substring_fields.contains(field) {
        return Ok(text.contains(value));
    }
    token_occurs(text, field, value)
}

/// Replace every conservative boundary-matched occurrence of `current` with literal `replacement`.
///
/// `replacement` is always literal text (backslashes are never interpreted as regex templates).
pub fn replace_token(
    text: &str,
    field: &str,
    current: &str,
    replacement: &str,
) -> Result<String, ValidationError> {
    let spans = find_token_spans(text, field, current)?;
    if spans.is_empty() {
        return Ok(text.to_owned());
    }
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    for (start, end) in spans {
        out.push_str(&text[cursor..start]);
        out.push_str(replacement);
        cursor = end;
    }
    out.push_str(&text[cursor..]);
    Ok(out)
}

/// Hyphenated form of `source.package_name` when no other source/dest identity value claims it.
#[must_use]
pub fn distinct_hyphen_form(source: &Identity, dest: &Identity) -> Option<String> {
    let hyphen = source.package_name.replace('_', "-");
    if hyphen == source.package_name || source.package_name == dest.package_name {
        return None;
    }
    let mut claimed = BTreeSet::new();
    for identity in [source, dest] {
        for (field, value) in identity.as_ordered_fields() {
            if field != "package_name" {
                claimed.insert(value);
            }
        }
        for name in identity.cargo_names.values() {
            claimed.insert(name.clone());
        }
    }
    if claimed.contains(&hyphen) {
        None
    } else {
        Some(hyphen)
    }
}

/// Whether `value` of `field` is a single renameable path component.
#[must_use]
pub fn field_renames_paths(field: &str, value: &str) -> bool {
    if field == "npm_name" {
        return !value.contains('/');
    }
    if field.starts_with(CARGO_BIN_ENV_TAG) {
        return false;
    }
    field == "cli_name" || RENAME_FIELDS.contains(&field) || is_cargo_field(field)
}

/// Whether a rewrite pair may rename paths (both sides must be single path components).
#[must_use]
pub fn pair_renames_paths(field: &str, current: &str, replacement: &str) -> bool {
    field_renames_paths(field, current) && field_renames_paths(field, replacement)
}

/// Rust identifier spelling of a Cargo crate name (hyphens replaced with underscores).
#[must_use]
pub fn cargo_ident(name: &str) -> String {
    name.replace('-', "_")
}

/// Whether `field` is a Cargo rewrite row tag (`cargo_exact_*`, `cargo_ident_*`, `cargo_binenv_*`).
#[must_use]
pub fn is_cargo_field(field: &str) -> bool {
    field.starts_with(CARGO_EXACT_PREFIX)
        || field.starts_with(CARGO_IDENT_PREFIX)
        || field.starts_with(CARGO_BIN_ENV_TAG)
}

/// Equal-length tie order: Cargo names (`0`), then `npm_name` (`1`), then everything else (`2`).
#[must_use]
pub fn exact_name_rank(field: &str) -> u8 {
    if is_cargo_field(field) {
        0
    } else if field == "npm_name" {
        1
    } else {
        2
    }
}

/// Each Cargo spelling by row tag; an identical underscore form is omitted.
#[must_use]
pub fn cargo_field_values(identity: &Identity) -> BTreeMap<String, String> {
    let mut values = BTreeMap::new();
    for (role, name) in &identity.cargo_names {
        values.insert(format!("{CARGO_EXACT_PREFIX}{role}"), name.clone());
        let ident = cargo_ident(name);
        if ident != *name {
            values.insert(format!("{CARGO_IDENT_PREFIX}{role}"), ident);
        }
    }
    values
}

/// `(tag, from, to)` rewrite triples for the Cargo name table, longest source first.
#[must_use]
pub fn cargo_name_pairs(source: &Identity, dest: &Identity) -> Vec<(String, String, String)> {
    let mut pairs = Vec::new();
    for (role, old) in &source.cargo_names {
        let Some(new) = dest.cargo_names.get(role) else {
            continue;
        };
        let exact_tag = format!("{CARGO_EXACT_PREFIX}{role}");
        let ident_tag = format!("{CARGO_IDENT_PREFIX}{role}");
        let old_ident = cargo_ident(old);
        let new_ident = cargo_ident(new);

        if old != new {
            pairs.push((exact_tag, old.clone(), new.clone()));
        }
        if old_ident != *old && old_ident != new_ident {
            pairs.push((ident_tag, old_ident, new_ident));
        }
    }
    pairs.sort_by(|a, b| {
        b.1.len()
            .cmp(&a.1.len())
            .then_with(|| {
                (!a.0.starts_with(CARGO_EXACT_PREFIX)).cmp(&(!b.0.starts_with(CARGO_EXACT_PREFIX)))
            })
            .then_with(|| a.0.cmp(&b.0))
    });
    pairs
}

/// `(tag, from, to)` pairs for `CARGO_BIN_EXE_<name>` of each changed Cargo name.
#[must_use]
pub fn cargo_bin_env_pairs(source: &Identity, dest: &Identity) -> Vec<(String, String, String)> {
    cargo_name_pairs(source, dest)
        .into_iter()
        .map(|(tag, old, new)| {
            (
                format!("{CARGO_BIN_ENV_TAG}{tag}"),
                format!("{CARGO_BIN_EXE_PREFIX}{old}"),
                format!("{CARGO_BIN_EXE_PREFIX}{new}"),
            )
        })
        .collect()
}

/// Declared `[[cargo_split]]` roles that actually split (hyphen-free source -> hyphenated dest).
#[must_use]
pub fn cargo_split_roles<'a>(
    source: &Identity,
    dest: &Identity,
    roles: impl IntoIterator<Item = &'a str>,
) -> BTreeSet<String> {
    roles
        .into_iter()
        .filter(|role| {
            let Some(old) = source.cargo_names.get(*role) else {
                return false;
            };
            let Some(new) = dest.cargo_names.get(*role) else {
                return false;
            };
            *old == cargo_ident(old) && *new != cargo_ident(new)
        })
        .map(str::to_owned)
        .collect()
}

/// Whether the target has already been pressed (has a prior receipt) for `cargo_split` validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PressHistoryState {
    /// Target has not been pressed yet (no receipt).
    Unpressed,
    /// Target already has a press receipt.
    AlreadyPressed,
}

/// Return `(refusals, warnings)` for declared `[[cargo_split]]` roles.
#[must_use]
pub fn cargo_split_problems(
    source: &Identity,
    dest: &Identity,
    roles: &[String],
    history: PressHistoryState,
) -> (Vec<String>, Vec<String>) {
    let mut problems = Vec::new();
    let mut warnings = Vec::new();
    for role in roles {
        let where_label = format!("[[cargo_split]] role '{role}'");
        let (Some(old), Some(new)) = (source.cargo_names.get(role), dest.cargo_names.get(role))
        else {
            problems.push(format!(
                "{where_label} is not a cargo_names role in both the source config \
                 and the answers file"
            ));
            continue;
        };
        if *old != cargo_ident(old) {
            if history == PressHistoryState::AlreadyPressed {
                warnings.push(format!(
                    "warning: {where_label} is inert: source name '{old}' already \
                     has a hyphen, so a previous press split it. Remove the \
                     block from press/press-rules.toml"
                ));
            } else {
                problems.push(format!(
                    "{where_label} is unnecessary: source name '{old}' has a hyphen, so \
                     its package and identifier spellings already differ. Remove \
                     the block"
                ));
            }
        } else if *new == cargo_ident(new) {
            problems.push(format!(
                "{where_label} is unnecessary: destination '{new}' has no hyphen, so \
                 both spellings stay identical. Remove the block"
            ));
        }
    }
    (problems, warnings)
}

/// Return an explanation if `source` and `dest` Cargo name tables cannot be pressed, or `None`.
#[must_use]
pub fn cargo_identity_problem(
    source: &Identity,
    dest: &Identity,
    split_roles: &BTreeSet<String>,
) -> Option<String> {
    if source.cargo_names.is_empty() && dest.cargo_names.is_empty() {
        return None;
    }
    if source.cargo_names.is_empty() || dest.cargo_names.is_empty() {
        return Some(
            "cargo_names must be declared on both the source config and the \
             answers file, or on neither"
                .to_owned(),
        );
    }
    let src_keys: Vec<&String> = source.cargo_names.keys().collect();
    let dst_keys: Vec<&String> = dest.cargo_names.keys().collect();
    if src_keys != dst_keys {
        return Some(format!(
            "cargo_names role sets differ: source has {src_keys:?}, destination has {dst_keys:?}"
        ));
    }
    for (side, mapping) in [
        ("source", &source.cargo_names),
        ("destination", &dest.cargo_names),
    ] {
        let mut seen: BTreeMap<String, &str> = BTreeMap::new();
        for (role, name) in mapping {
            let key = cargo_ident(name);
            if let Some(prev) = seen.insert(key.clone(), role.as_str()) {
                return Some(format!(
                    "cargo_names roles '{prev}' and '{role}' have the \
                     same underscore-normalized {side} name '{key}'"
                ));
            }
        }
    }
    for (role, new) in &dest.cargo_names {
        let new_ident = cargo_ident(new);
        for (other, old) in &source.cargo_names {
            if other == role {
                continue;
            }
            let old_ident = cargo_ident(old);
            if new == old || new == &old_ident || &new_ident == old || new_ident == old_ident {
                return Some(format!(
                    "cargo_names destination '{new}' for role '{role}' equals \
                     source name '{old}' of role '{other}'; sequential \
                     rewrites would chain"
                ));
            }
        }
    }
    for (role, old) in &source.cargo_names {
        let new = &dest.cargo_names[role];
        let new_ident = cargo_ident(new);
        if *old == cargo_ident(old) && *new != new_ident && !split_roles.contains(role) {
            return Some(format!(
                "cargo_names role '{role}' maps '{old}', which has no hyphen, to \
                 '{new}', which has one. Text alone cannot tell the package \
                 spelling of '{old}' from its Rust identifier, so the press \
                 cannot tell whether to write '{new}' or '{new_ident}'; \
                 use '{new_ident}' as the destination, rename the \
                 source crate to a hyphenated name first, or declare \
                 [[cargo_split]] role = \"{role}\" in press/press-rules.toml to \
                 do this rename in one press"
            ));
        }
    }
    let Some((primary_role, _)) = source
        .cargo_names
        .iter()
        .find(|(_, name)| cargo_ident(name) == source.package_name)
    else {
        return Some(format!(
            "package_name '{}' is not the underscore form of any source cargo_names value",
            source.package_name
        ));
    };
    let dst_primary = &dest.cargo_names[primary_role];
    if dest.package_name != cargo_ident(dst_primary) {
        return Some(format!(
            "destination package_name '{}' is not the underscore form of cargo_names \
             role '{primary_role}' destination '{dst_primary}'",
            dest.package_name
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};

    use super::{
        DISPLAY_FORM_NAMES, Identity, OPTIONAL_FIELDS, PressHistoryState, cargo_bin_env_pairs,
        cargo_field_values, cargo_ident, cargo_identity_problem, cargo_name_pairs,
        cargo_split_problems, cargo_split_roles, display_forms, distinct_hyphen_form,
        exact_name_rank, field_renames_paths, find_token_span_from, find_token_spans,
        is_cargo_field, occurs, pair_renames_paths, replace_token, token_occurs, validate_author,
        validate_cargo_name, validate_cargo_role, validate_cli_name, validate_display_name,
        validate_npm_name,
    };

    fn make_identity() -> Identity {
        Identity {
            package_name: "demo_widget".to_owned(),
            repo_name: "demo-widget".to_owned(),
            app_name: "press".to_owned(),
            author: "Demo Author".to_owned(),
            email: "demo@example.com".to_owned(),
            owner: "demolabs".to_owned(),
            display_name: None,
            npm_name: None,
            cli_name: None,
            cargo_names: BTreeMap::new(),
        }
    }

    fn make_cargo(pkg: &str, entries: &[(&str, &str)]) -> Identity {
        let mut id = make_identity();
        id.package_name = pkg.to_owned();
        id.cargo_names = entries
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        id
    }

    #[test]
    fn app_name_upper_and_field_ordering() {
        let ident = make_identity();
        assert_eq!(ident.app_name_upper(), "PRESS");
        let keys: Vec<&str> = ident
            .as_ordered_fields()
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        assert_eq!(
            keys,
            vec![
                "package_name",
                "repo_name",
                "app_name",
                "app_name_upper",
                "author",
                "email",
                "owner",
            ]
        );
        assert_eq!(OPTIONAL_FIELDS, &["display_name", "npm_name", "cli_name"]);
        assert_eq!(ident.as_prompted_fields().len(), 6);

        let mut with_opts = make_identity();
        with_opts.display_name = Some("Demo".to_owned());
        with_opts.npm_name = Some("@a/b".to_owned());
        with_opts.cli_name = Some("demo".to_owned());
        let opt_keys: Vec<&str> = with_opts
            .as_ordered_fields()
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        assert_eq!(
            &opt_keys[opt_keys.len() - 3..],
            &["display_name", "npm_name", "cli_name"]
        );
        assert_eq!(with_opts.field_value("npm_name").as_deref(), Some("@a/b"));
        assert!(with_opts.field_value("unknown").is_none());
    }

    #[test]
    fn validators_and_from_mapping_round_trip() {
        let ident = make_identity();
        ident.validate().expect("good identity must validate");

        let prompted: BTreeMap<String, String> = ident
            .as_prompted_fields()
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect();
        assert_eq!(
            Identity::from_mapping(&prompted, None).expect("round-trip"),
            ident
        );
        let partial = BTreeMap::from([("package_name".to_owned(), "x".to_owned())]);
        let missing_err = Identity::from_mapping(&partial, None).unwrap_err();
        assert!(missing_err.to_string().contains("app_name"));

        let mut bad_pkg = make_identity();
        bad_pkg.package_name = "Demo-Widget".to_owned();
        assert!(bad_pkg.validate().is_err(), "bad package_name rejected");

        let mut bad_repo = make_identity();
        bad_repo.repo_name = "Demo_Widget".to_owned();
        assert!(bad_repo.validate().is_err(), "bad repo_name rejected");

        let mut bad_app = make_identity();
        bad_app.app_name = "my-app".to_owned();
        assert!(bad_app.validate().is_err(), "bad app_name rejected");

        let mut bad_email = make_identity();
        bad_email.email = "not-an-email".to_owned();
        assert!(bad_email.validate().is_err(), "bad email rejected");

        let mut bad_owner = make_identity();
        bad_owner.owner = "-bad-".to_owned();
        assert!(bad_owner.validate().is_err(), "bad owner rejected");

        assert!(validate_author("").is_err(), "empty author rejected");
        assert!(validate_author("line\nbreak").is_err(), "newline rejected");
        assert!(validate_author(".").is_err(), "dot rejected");
        assert!(validate_author("..").is_err(), "dotdot rejected");
        assert_eq!(validate_author("Node.js").expect("valid"), "Node.js");

        assert!(
            validate_display_name("   ").is_err(),
            "blank display rejected"
        );
        assert!(validate_display_name("Py\0Launch").is_err(), "NUL rejected");
        assert!(validate_display_name(".").is_err(), "dot rejected");
        assert!(validate_display_name("..").is_err(), "dotdot rejected");
        assert_eq!(
            validate_display_name("Py Launch Blueprint").expect("valid"),
            "Py Launch Blueprint"
        );

        for good in ["acme-widget", "@acme/widget-api", "a.b_c~d"] {
            assert_eq!(validate_npm_name(good).expect("valid npm"), good);
        }
        let too_long = "a".repeat(215);
        for bad in ["", "Acme", "@acme", "@acme/", "a/b", "@a/b/c", &too_long] {
            assert!(validate_npm_name(bad).is_err(), "bad npm rejected: {bad}");
        }

        for good in ["acme-cli", "acme.cli", "a1"] {
            assert_eq!(validate_cli_name(good).expect("valid cli"), good);
        }
        for bad in ["", ".", "..", "a/b", "-a", "Acme"] {
            assert!(validate_cli_name(bad).is_err(), "bad cli rejected: {bad}");
        }

        assert!(validate_cargo_role("core").is_ok(), "valid role");
        assert!(
            validate_cargo_role("core_upper").is_err(),
            "_upper suffix rejected"
        );
        assert!(
            validate_cargo_role("Core").is_err(),
            "uppercase role rejected"
        );
        assert!(
            validate_cargo_role("1x").is_err(),
            "digit-led role rejected"
        );

        for good in ["_acme_widget", "_a", "_1", "acme-core"] {
            assert!(
                validate_cargo_name(good).is_ok(),
                "valid cargo name: {good}"
            );
        }
        for bad in ["_", "__", "_-", "-_", "", "1x", "-x"] {
            assert!(validate_cargo_name(bad).is_err(), "bad cargo name: {bad}");
        }
    }

    #[test]
    fn boundary_safe_token_matching_and_literal_replacement() {
        let prose = "Compress the archive; express delivery raises pressure. Run press now.";
        let out = replace_token(prose, "app_name", "press", "potato").expect("replace");
        assert!(
            out.contains("Compress") && out.contains("express") && out.contains("pressure"),
            "English words must be spared: {out}"
        );
        assert!(
            out.ends_with("Run potato now."),
            "standalone app_name replaced"
        );

        assert_eq!(
            replace_token("press_config.toml", "app_name", "press", "potato").expect("replace"),
            "potato_config.toml"
        );
        assert!(
            !token_occurs("foo_press", "app_name", "press").expect("check"),
            "underscore on left of app_name blocks match"
        );

        let env_text = "export PRESS_LOG_LEVEL=debug  # _PRESS_COMPLETE too PRESS000";
        let env_out = replace_token(env_text, "app_name_upper", "PRESS", "POTATO").expect("rep");
        assert!(env_out.contains("POTATO_LOG_LEVEL"));
        assert!(env_out.contains("_POTATO_COMPLETE"));
        assert!(env_out.contains("POTATO000"));
        assert_eq!(
            replace_token("EXPRESS IMPRESSION", "app_name_upper", "PRESS", "POTATO").expect("rep"),
            "EXPRESS IMPRESSION"
        );

        assert_eq!(
            replace_token("demo_widget_extra.py", "package_name", "demo_widget", "p").expect("rep"),
            "p_extra.py"
        );
        assert_eq!(
            replace_token("xdemo_widget", "package_name", "demo_widget", "p").expect("rep"),
            "xdemo_widget"
        );

        assert_eq!(
            replace_token("ongoing work", "owner", "go", "potatolabs").expect("rep"),
            "ongoing work"
        );
        assert_eq!(
            replace_token("go run it", "owner", "go", "potatolabs").expect("rep"),
            "potatolabs run it"
        );
        assert_eq!(
            replace_token("Announcement", "author", "Ann", "Potato").expect("rep"),
            "Announcement"
        );

        // Literal replacement never expands backslashes.
        assert_eq!(
            replace_token("by Old Name.", "author", "Old Name", r"C:\Users\1 Bob").expect("rep"),
            r"by C:\Users\1 Bob."
        );

        // Empty value refused.
        assert!(find_token_spans("abc", "author", "").is_err());

        // Exact name boundaries reject siblings with hyphen/underscore.
        assert!(!token_occurs("@acme/widget-extra", "npm_name", "@acme/widget").expect("check"));
        assert!(token_occurs("@acme/widget/sub", "npm_name", "@acme/widget").expect("check"));

        let sub_fields = BTreeSet::from(["app_name".to_owned()]);
        assert!(occurs("xpressy", "app_name", "press", &sub_fields).expect("substring"));
        assert!(!occurs("xpressy", "app_name", "press", &BTreeSet::new()).expect("boundary"));
    }

    #[test]
    fn display_forms_preserve_inner_casing_and_order() {
        let forms = display_forms("Py Launch Blueprint");
        assert_eq!(forms.spaced, "Py Launch Blueprint");
        assert_eq!(forms.pascal, "PyLaunchBlueprint");
        assert_eq!(forms.camel, "pyLaunchBlueprint");
        assert_eq!(forms.get("pascal"), Some("PyLaunchBlueprint"));
        assert_eq!(forms.get("unknown"), None);
        let names: Vec<&str> = forms
            .as_ordered_pairs()
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        assert_eq!(names, DISPLAY_FORM_NAMES);

        let lower = display_forms("acme widget");
        assert_eq!(lower.pascal, "AcmeWidget");
        assert_eq!(lower.camel, "acmeWidget");

        let single = display_forms("NumPy");
        assert_eq!(single.spaced, "NumPy");
        assert_eq!(single.pascal, "NumPy");
        assert_eq!(single.camel, "numPy");
    }

    #[test]
    fn cargo_identity_helpers_pairs_and_problems() {
        assert_eq!(cargo_ident("a-b-c"), "a_b_c");
        assert!(is_cargo_field("cargo_exact_core"));
        assert!(is_cargo_field("cargo_ident_core"));
        assert!(is_cargo_field("cargo_binenv_cargo_exact_core"));
        assert!(!is_cargo_field("package_name"));
        assert_eq!(exact_name_rank("cargo_exact_core"), 0);
        assert_eq!(exact_name_rank("npm_name"), 1);
        assert_eq!(exact_name_rank("package_name"), 2);

        assert!(!field_renames_paths("npm_name", "@org/pkg"));
        assert!(field_renames_paths("npm_name", "pkg"));
        assert!(!field_renames_paths("cargo_binenv_x", "CARGO_BIN_EXE_x"));
        assert!(pair_renames_paths("npm_name", "old", "new"));
        assert!(!pair_renames_paths("npm_name", "old", "@org/new"));

        let empty = make_identity();
        assert!(cargo_identity_problem(&empty, &empty, &BTreeSet::new()).is_none());

        let src = make_cargo("acme_core", &[("core", "acme-core"), ("widget", "acme")]);
        let dst = make_cargo("zeta_core", &[("core", "zeta-core"), ("widget", "zeta")]);
        assert!(cargo_identity_problem(&src, &dst, &BTreeSet::new()).is_none());

        let pairs = cargo_name_pairs(&src, &dst);
        assert_eq!(
            pairs,
            vec![
                (
                    "cargo_exact_core".to_owned(),
                    "acme-core".to_owned(),
                    "zeta-core".to_owned()
                ),
                (
                    "cargo_ident_core".to_owned(),
                    "acme_core".to_owned(),
                    "zeta_core".to_owned()
                ),
                (
                    "cargo_exact_widget".to_owned(),
                    "acme".to_owned(),
                    "zeta".to_owned()
                ),
            ]
        );
        assert!(cargo_name_pairs(&src, &src).is_empty());
        assert_eq!(cargo_bin_env_pairs(&src, &dst).len(), 3);
        assert_eq!(cargo_field_values(&src).len(), 3);

        // Half-specified, differing roles, collisions, chains, package_name mismatches.
        assert!(cargo_identity_problem(&src, &empty, &BTreeSet::new()).is_some());
        let extra_role = make_cargo("zeta_core", &[("core", "zeta-core")]);
        assert!(
            cargo_identity_problem(&src, &extra_role, &BTreeSet::new())
                .expect("role mismatch")
                .contains("role")
        );
        let dup_src = make_cargo("a_b", &[("a", "a-b"), ("b", "a_b")]);
        let ok_dst = make_cargo("p_q", &[("a", "x-y"), ("b", "p-q")]);
        assert!(
            cargo_identity_problem(&dup_src, &ok_dst, &BTreeSet::new())
                .expect("underscore collision")
                .contains("same underscore")
        );
        let chain_src = make_cargo("two_x", &[("a", "one-x"), ("b", "two-x")]);
        let chain_dst = make_cargo("three_x", &[("a", "two_x"), ("b", "three-x")]);
        assert!(
            cargo_identity_problem(&chain_src, &chain_dst, &BTreeSet::new())
                .expect("chain")
                .contains("chain")
        );
        let bad_pkg_src = make_cargo("other_name", &[("core", "acme-core")]);
        let one_dst = make_cargo("zeta_core", &[("core", "zeta-core")]);
        assert!(
            cargo_identity_problem(&bad_pkg_src, &one_dst, &BTreeSet::new())
                .expect("pkg mismatch")
                .contains("package_name")
        );
        let bad_pkg_dst = make_cargo("zeta_other", &[("core", "zeta-core")]);
        assert!(
            cargo_identity_problem(
                &make_cargo("acme_core", &[("core", "acme-core")]),
                &bad_pkg_dst,
                &BTreeSet::new()
            )
            .expect("dst pkg mismatch")
            .contains("package_name")
        );

        // Cargo split opt-in & problems.
        let split_src = make_cargo("acme", &[("core", "acme")]);
        let split_dst = make_cargo("zeta_core", &[("core", "zeta-core")]);
        assert!(
            cargo_identity_problem(&split_src, &split_dst, &BTreeSet::new()).is_some(),
            "unsplit hyphen-free->hyphenated must fail"
        );
        let roles = cargo_split_roles(&split_src, &split_dst, ["core"]);
        assert!(roles.contains("core"));
        assert!(cargo_identity_problem(&split_src, &split_dst, &roles).is_none());

        let (p_unpressed, w_unpressed) = cargo_split_problems(
            &src,
            &dst,
            &["core".to_owned()],
            PressHistoryState::Unpressed,
        );
        assert_eq!(p_unpressed.len(), 1);
        assert!(w_unpressed.is_empty());

        let (p_pressed, w_pressed) = cargo_split_problems(
            &src,
            &dst,
            &["core".to_owned()],
            PressHistoryState::AlreadyPressed,
        );
        assert!(p_pressed.is_empty());
        assert_eq!(w_pressed.len(), 1);

        // Distinct hyphen form.
        let mut h_src = make_identity();
        h_src.package_name = "acme_widget".to_owned();
        h_src.repo_name = "acme-repo".to_owned();
        let mut h_dst = make_identity();
        h_dst.package_name = "zeta_gadget".to_owned();
        assert_eq!(
            distinct_hyphen_form(&h_src, &h_dst).as_deref(),
            Some("acme-widget")
        );
        h_src.repo_name = "acme-widget".to_owned();
        assert_eq!(distinct_hyphen_form(&h_src, &h_dst), None);

        // Claimed by cargo_names or identical package_name returns None.
        let mut h_cargo_src = make_identity();
        h_cargo_src.package_name = "acme_widget".to_owned();
        h_cargo_src.repo_name = "acme-repo".to_owned();
        h_cargo_src
            .cargo_names
            .insert("core".to_owned(), "acme-widget".to_owned());
        assert_eq!(distinct_hyphen_form(&h_cargo_src, &h_dst), None);
        assert_eq!(distinct_hyphen_form(&h_dst, &h_dst), None);
    }

    #[test]
    fn identity_field_accessors_validate_optionals_and_edge_cases() {
        let mut id = make_identity();
        id.display_name = Some("Demo Widget".to_owned());
        id.npm_name = Some("@org/demo-widget".to_owned());
        id.cli_name = Some("demo-cli".to_owned());
        id.cargo_names
            .insert("core".to_owned(), "demo-core".to_owned());
        id.validate().expect("valid identity with all optionals");

        for (field, expected) in [
            ("package_name", Some("demo_widget")),
            ("repo_name", Some("demo-widget")),
            ("app_name", Some("press")),
            ("app_name_upper", Some("PRESS")),
            ("author", Some("Demo Author")),
            ("email", Some("demo@example.com")),
            ("owner", Some("demolabs")),
            ("display_name", Some("Demo Widget")),
            ("npm_name", Some("@org/demo-widget")),
            ("cli_name", Some("demo-cli")),
            ("unknown_field", None),
        ] {
            assert_eq!(
                id.field_value(field).as_deref(),
                expected,
                "field_value({field:?}) mismatch"
            );
        }

        let forms = display_forms("Demo Widget");
        assert_eq!(forms.get("spaced"), Some("Demo Widget"));
        assert_eq!(forms.get("pascal"), Some("DemoWidget"));
        assert_eq!(forms.get("camel"), Some("demoWidget"));
        assert_eq!(forms.get("other"), None);
        let empty_forms = display_forms("   ");
        assert_eq!(empty_forms.pascal, "");
        assert_eq!(empty_forms.camel, "");

        assert!(
            find_token_span_from("abc", "app_name", "", 0).is_err(),
            "empty value must fail"
        );
        assert_eq!(
            find_token_span_from("abc", "app_name", "a", 99).expect("past end"),
            None
        );

        let split_src = make_cargo("acme", &[("core", "acme")]);
        let same_dst = make_cargo("zeta", &[("core", "zeta")]);
        assert!(cargo_split_roles(&split_src, &same_dst, ["missing", "core"]).is_empty());
        let (p_missing, _) = cargo_split_problems(
            &split_src,
            &same_dst,
            &["missing".to_owned(), "core".to_owned()],
            PressHistoryState::Unpressed,
        );
        assert_eq!(
            p_missing.len(),
            2,
            "missing role and hyphen-free destination must both produce problems"
        );
        assert!(
            cargo_name_pairs(&split_src, &make_cargo("zeta", &[("other", "zeta")])).is_empty(),
            "unmatched role is skipped"
        );
    }
}
