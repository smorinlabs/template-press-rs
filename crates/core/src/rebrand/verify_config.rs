//! `[verify]` configuration for `press verify`.
//!
//! Ported from `template_press.rebrand.verify_config` (Task 9).
//! Pure TOML-table parser: reads scan scope fields, substring fields, equal-fields policy,
//! and source-anchored `[[verify.ignore]]` rules without performing file I/O.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use super::clean::py_repr;
use super::identity::{REQUIRED_FIELDS, ValidationError};
use super::ignores::Ignore;
use super::rules::RULES_REL;

/// Every identity field `press verify` may scan for.
pub const KNOWN_FIELDS: &[&str] = &[
    "package_name",
    "repo_name",
    "app_name",
    "author",
    "email",
    "owner",
    "app_name_upper",
    "display_name",
    "display_name_pascal",
    "npm_name",
    "cli_name",
];

/// Default identity fields scanned by `press verify`.
pub const DEFAULT_FIELDS: &[&str] = &["app_name", "package_name", "repo_name", "owner"];

const TOP_LEVEL_KEYS: &[&str] = &["extra_fields", "substring_fields", "equal_fields", "ignore"];
const IGNORE_KEYS: &[&str] = &[
    "field", "value", "file", "anchor", "line", "ordinal", "force", "reason",
];

/// Policy when two SOURCE identity fields hold the same value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EqualFieldsPolicy {
    /// Emit a warning only (default).
    #[default]
    Warn,
    /// Fail verification with exit 1.
    Error,
}

impl EqualFieldsPolicy {
    /// Wire string representation (`"warn"` or `"error"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }
}

/// Parsed `[verify]` configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyConfig {
    /// Ordered list of identity fields to scan.
    pub fields: Vec<String>,
    /// Subset of `fields` matched in substring (boundary-free) mode.
    pub substring_fields: BTreeSet<String>,
    /// Source-anchored, occurrence-pinned ignore rules.
    pub ignores: Vec<Ignore>,
    /// Policy for equal source fields.
    pub equal_fields: EqualFieldsPolicy,
}

impl Default for VerifyConfig {
    fn default() -> Self {
        Self {
            fields: DEFAULT_FIELDS.iter().map(|s| (*s).to_owned()).collect(),
            substring_fields: BTreeSet::new(),
            ignores: Vec::new(),
            equal_fields: EqualFieldsPolicy::Warn,
        }
    }
}

fn str_list(table: &toml::Table, key: &str) -> Result<Vec<String>, ValidationError> {
    let Some(val) = table.get(key) else {
        return Ok(Vec::new());
    };
    let Some(arr) = val.as_array() else {
        return Err(ValidationError::new(format!(
            "[verify] {key} must be a list of strings: {val}"
        )));
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(s) = item.as_str() else {
            return Err(ValidationError::new(format!(
                "[verify] {key} must be a list of strings: {val}"
            )));
        };
        out.push(s.to_owned());
    }
    Ok(out)
}

fn parse_ignore(entry: &toml::Value) -> Result<Ignore, ValidationError> {
    let Some(table) = entry.as_table() else {
        return Err(ValidationError::new(format!(
            "[verify.ignore] entry must be a table: {entry}"
        )));
    };
    let allowed: BTreeSet<&str> = IGNORE_KEYS.iter().copied().collect();
    let mut unknown: Vec<&str> = table
        .keys()
        .map(String::as_str)
        .filter(|k| !allowed.contains(k))
        .collect();
    if !unknown.is_empty() {
        unknown.sort_unstable();
        return Err(ValidationError::new(format!(
            "[verify.ignore] unknown key(s): {}",
            unknown.join(", ")
        )));
    }
    for key in ["field", "value", "file", "anchor", "reason"] {
        if let Some(val) = table.get(key)
            && !val.is_str()
        {
            return Err(ValidationError::new(format!(
                "[verify.ignore] {key} must be a string: {val}"
            )));
        }
    }
    for key in ["line", "ordinal"] {
        if let Some(val) = table.get(key)
            && !val.is_integer()
        {
            return Err(ValidationError::new(format!(
                "[verify.ignore] {key} must be an integer: {val}"
            )));
        }
    }
    if let Some(val) = table.get("force")
        && !val.is_bool()
    {
        return Err(ValidationError::new(format!(
            "[verify.ignore] force must be a boolean: {val}"
        )));
    }
    let to_usize = |key: &str| -> Result<Option<usize>, ValidationError> {
        let Some(val) = table.get(key) else {
            return Ok(None);
        };
        let Some(raw) = val.as_integer() else {
            return Err(ValidationError::new(format!(
                "[verify.ignore] {key} must be an integer: {val}"
            )));
        };
        let converted = usize::try_from(raw).map_err(|_| {
            ValidationError::new(format!("[verify.ignore] {key} must be non-negative: {raw}"))
        })?;
        Ok(Some(converted))
    };

    Ignore::new(
        table
            .get("field")
            .and_then(toml::Value::as_str)
            .map(str::to_owned),
        table
            .get("value")
            .and_then(toml::Value::as_str)
            .map(str::to_owned),
        table
            .get("file")
            .and_then(toml::Value::as_str)
            .unwrap_or("")
            .to_owned(),
        table
            .get("anchor")
            .and_then(toml::Value::as_str)
            .unwrap_or("")
            .to_owned(),
        to_usize("line")?,
        to_usize("ordinal")?,
        table
            .get("force")
            .and_then(toml::Value::as_bool)
            .unwrap_or(false),
        table
            .get("reason")
            .and_then(toml::Value::as_str)
            .unwrap_or("")
            .to_owned(),
    )
}

/// Parse the `[verify]` TOML value (or `None` when absent) into a [`VerifyConfig`].
pub fn parse_verify_config(raw: Option<&toml::Value>) -> Result<VerifyConfig, ValidationError> {
    let empty = toml::Table::new();
    let table = match raw {
        None => &empty,
        Some(val) => val.as_table().ok_or_else(|| {
            ValidationError::new(format!("[verify] must be a table, got {}", val.type_str()))
        })?,
    };
    let allowed: BTreeSet<&str> = TOP_LEVEL_KEYS.iter().copied().collect();
    let mut unknown: Vec<&str> = table
        .keys()
        .map(String::as_str)
        .filter(|k| !allowed.contains(k))
        .collect();
    if !unknown.is_empty() {
        unknown.sort_unstable();
        return Err(ValidationError::new(format!(
            "[verify] unknown key(s): {}",
            unknown.join(", ")
        )));
    }

    let known: BTreeSet<&str> = REQUIRED_FIELDS
        .iter()
        .copied()
        .chain(KNOWN_FIELDS.iter().copied())
        .collect();
    let mut fields: Vec<String> = DEFAULT_FIELDS.iter().map(|s| (*s).to_owned()).collect();
    for name in str_list(table, "extra_fields")? {
        if !known.contains(name.as_str()) {
            return Err(ValidationError::new(format!(
                "[verify] extra_fields: unknown field {}",
                py_repr(&name)
            )));
        }
        if !fields.contains(&name) {
            fields.push(name);
        }
    }

    let substring_fields: BTreeSet<String> =
        str_list(table, "substring_fields")?.into_iter().collect();
    let field_set: BTreeSet<&str> = fields.iter().map(String::as_str).collect();
    let unknown_sub: Vec<&str> = substring_fields
        .iter()
        .map(String::as_str)
        .filter(|f| !field_set.contains(f))
        .collect();
    if !unknown_sub.is_empty() {
        return Err(ValidationError::new(format!(
            "[verify] substring_fields not in fields: {}",
            unknown_sub.join(", ")
        )));
    }

    let equal_fields = match table.get("equal_fields") {
        None => EqualFieldsPolicy::Warn,
        Some(val) => match val.as_str() {
            Some("warn") => EqualFieldsPolicy::Warn,
            Some("error") => EqualFieldsPolicy::Error,
            _ => {
                return Err(ValidationError::new(format!(
                    "[verify] equal_fields must be 'warn' or 'error': {val}"
                )));
            }
        },
    };

    let ignores = match table.get("ignore") {
        None => Vec::new(),
        Some(val) => {
            let arr = val.as_array().ok_or_else(|| {
                ValidationError::new(format!("[verify] ignore must be a list of tables: {val}"))
            })?;
            arr.iter()
                .map(parse_ignore)
                .collect::<Result<Vec<_>, _>>()?
        }
    };

    Ok(VerifyConfig {
        fields,
        substring_fields,
        ignores,
        equal_fields,
    })
}

/// Load and parse the `[verify]` table from `<target>/press/press-rules.toml`, defaulting when
/// the file or `[verify]` table is absent.
pub fn load_verify_config(target: &Path) -> Result<VerifyConfig, ValidationError> {
    let path = target.join(RULES_REL);
    if !path.is_file() {
        return parse_verify_config(None);
    }
    let raw = fs::read_to_string(&path)
        .map_err(|err| ValidationError::new(format!("cannot read {}: {err}", path.display())))?;
    let parsed: toml::Table = toml::from_str(&raw)
        .map_err(|err| ValidationError::new(format!("invalid {}: {err}", path.display())))?;
    parse_verify_config(parsed.get("verify"))
}

#[cfg(test)]
mod tests {
    use super::{DEFAULT_FIELDS, EqualFieldsPolicy, VerifyConfig, parse_verify_config};

    #[test]
    fn parse_verify_config_defaults_valid_and_rejections() {
        let def = parse_verify_config(None).expect("default");
        assert_eq!(def, VerifyConfig::default());
        assert_eq!(def.equal_fields.as_str(), "warn");
        assert_eq!(def.fields.len(), DEFAULT_FIELDS.len());

        let doc: toml::Table = toml::from_str(
            r#"
[verify]
extra_fields = ["email", "app_name"]
substring_fields = ["app_name"]
equal_fields = "error"

[[verify.ignore]]
field = "app_name"
file = "README.md"
anchor = "historical"
line = 3
ordinal = 0
force = true
reason = "historical note"
"#,
        )
        .expect("parse toml");
        let cfg = parse_verify_config(doc.get("verify")).expect("cfg");
        assert_eq!(cfg.equal_fields, EqualFieldsPolicy::Error);
        assert_eq!(cfg.equal_fields.as_str(), "error");
        assert!(cfg.fields.contains(&"email".to_owned()));
        assert!(cfg.substring_fields.contains("app_name"));
        assert_eq!(cfg.ignores.len(), 1);
        assert!(cfg.ignores[0].force);

        // Rejections: non-table, unknown key, unknown extra_field, substring not in fields, bad equal_fields, bad ignores.
        let bad_cases = [
            "verify = 123",
            "[verify]\nbogus = 1",
            "[verify]\nextra_fields = \"app_name\"",
            "[verify]\nextra_fields = [123]",
            "[verify]\nextra_fields = [\"nope\"]",
            "[verify]\nsubstring_fields = [\"email\"]",
            "[verify]\nequal_fields = \"fatal\"",
            "[verify]\nignore = \"nope\"",
            "[verify]\nignore = [123]",
            "[verify]\n[[verify.ignore]]\nunknown_k = 1\nfield = \"app_name\"",
            "[verify]\n[[verify.ignore]]\nfield = 123",
            "[verify]\n[[verify.ignore]]\nfield = \"app_name\"\nline = true",
            "[verify]\n[[verify.ignore]]\nfield = \"app_name\"\nline = -1",
            "[verify]\n[[verify.ignore]]\nfield = \"app_name\"\nforce = \"true\"",
            "[verify]\n[[verify.ignore]]\nfile = \"a.md\"",
        ];
        for raw in bad_cases {
            let t: toml::Table = toml::from_str(raw).expect("valid toml");
            assert!(
                parse_verify_config(t.get("verify")).is_err(),
                "expected error for:\n{raw}"
            );
        }

        // load_verify_config: absent file defaults; valid file loads; malformed TOML errors.
        let td = tempfile::TempDir::new().expect("tempdir");
        assert_eq!(
            super::load_verify_config(td.path()).expect("default"),
            VerifyConfig::default()
        );
        std::fs::create_dir_all(td.path().join("press")).expect("mk");
        std::fs::write(
            td.path().join("press/press-rules.toml"),
            "[verify]\nequal_fields = \"error\"\n",
        )
        .expect("w");
        assert_eq!(
            super::load_verify_config(td.path())
                .expect("loaded")
                .equal_fields,
            EqualFieldsPolicy::Error
        );
        std::fs::write(td.path().join("press/press-rules.toml"), "not = [toml").expect("bad");
        assert!(super::load_verify_config(td.path()).is_err());
    }
}
