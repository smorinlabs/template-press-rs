//! Load and render the per-run identity configs (`press/press-source.toml` and answers TOML).
//!
//! Ported from `template_press.rebrand.config`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use super::identity::{Identity, OPTIONAL_FIELDS, REQUIRED_FIELDS, ValidationError};
use super::pathing::ROOT_CONTROL;
use super::safety::{SafetyError, assert_under_root};

/// Relative POSIX path of the committed source identity file inside a target repository.
pub const SOURCE_CONFIG_REL: &str = "press/press-source.toml";

/// Error loading or verifying a target's identity configuration files.
#[non_exhaustive]
#[derive(Debug, thiserror::Error)]
pub enum PressConfigError {
    /// Safety or containment check failed (e.g. symlinked `press/` control directory or artifact).
    #[error(transparent)]
    Safety(#[from] SafetyError),

    /// Schema, TOML syntax, or identity field validation failed.
    #[error(transparent)]
    Validation(#[from] ValidationError),
}

/// Reject a control directory or artifact that is (or hides behind) a symlink (D8).
pub fn assert_control_real(target: &Path) -> Result<(), SafetyError> {
    let control = target.join("press");
    assert_under_root(&control, target)?;
    if fs::symlink_metadata(&control).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(SafetyError::Containment {
            detail: format!("control dir is a symlink: {}", control.display()),
        });
    }
    for rel in ROOT_CONTROL {
        let artifact = target.join(rel);
        if fs::symlink_metadata(&artifact).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(SafetyError::Containment {
                detail: format!("control artifact is a symlink: {}", artifact.display()),
            });
        }
    }
    Ok(())
}

/// Render a string as an escaped TOML basic-string literal matching Python `config.toml_string`.
#[must_use]
pub fn toml_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '\x7f' => {
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Render `[<table>.cargo_names]` rows, or empty when `identity.cargo_names` is empty.
#[must_use]
pub fn cargo_names_lines(table: &str, identity: &Identity) -> Vec<String> {
    if identity.cargo_names.is_empty() {
        return Vec::new();
    }
    let mut lines = Vec::with_capacity(identity.cargo_names.len() + 1);
    lines.push(format!("[{table}.cargo_names]"));
    for (role, name) in &identity.cargo_names {
        lines.push(format!("{role} = {}", toml_string(name)));
    }
    lines
}

fn toml_type_name(val: &toml::Value) -> &'static str {
    match val {
        toml::Value::String(_) => "str",
        toml::Value::Integer(_) => "int",
        toml::Value::Float(_) => "float",
        toml::Value::Boolean(_) => "bool",
        toml::Value::Datetime(_) => "datetime",
        toml::Value::Array(_) => "list",
        toml::Value::Table(_) => "dict",
    }
}

/// Parse and strictly validate an [`Identity`] from `[<table>]` in a TOML file.
pub fn load_identity_toml(path: &Path, table: &str) -> Result<Identity, ValidationError> {
    let raw = fs::read_to_string(path).map_err(|err| {
        ValidationError::new(format!("{}: cannot read file: {err}", path.display()))
    })?;
    let parsed: toml::Value = toml::from_str(&raw)
        .map_err(|err| ValidationError::new(format!("{}: invalid TOML: {err}", path.display())))?;
    let Some(section) = parsed.get(table).and_then(toml::Value::as_table) else {
        return Err(ValidationError::new(format!(
            "{}: missing [{table}] table",
            path.display()
        )));
    };

    let mut known: BTreeSet<&str> = BTreeSet::new();
    known.extend(REQUIRED_FIELDS.iter().copied());
    known.extend(OPTIONAL_FIELDS.iter().copied());
    known.insert("cargo_names");

    let unknown: Vec<&str> = section
        .keys()
        .map(String::as_str)
        .filter(|k| !known.contains(k))
        .collect();
    if !unknown.is_empty() {
        return Err(ValidationError::new(format!(
            "{}: [{table}] unknown key(s): {}",
            path.display(),
            unknown.join(", ")
        )));
    }

    let mut str_values = BTreeMap::new();
    for key in REQUIRED_FIELDS.iter().chain(OPTIONAL_FIELDS.iter()) {
        if let Some(val) = section.get(*key) {
            let Some(s) = val.as_str() else {
                return Err(ValidationError::new(format!(
                    "{}: [{table}] {key} must be a string, got {}",
                    path.display(),
                    toml_type_name(val)
                )));
            };
            str_values.insert((*key).to_owned(), s.to_owned());
        }
    }

    let mut cargo_map = BTreeMap::new();
    if let Some(cargo_val) = section.get("cargo_names") {
        let Some(cargo_table) = cargo_val.as_table() else {
            return Err(ValidationError::new(format!(
                "{}: [{table}] cargo_names must be a table, got {}",
                path.display(),
                toml_type_name(cargo_val)
            )));
        };
        for (role, val) in cargo_table {
            let Some(name) = val.as_str() else {
                return Err(ValidationError::new(format!(
                    "{}: [{table}.cargo_names] {role} must be a string, got {}",
                    path.display(),
                    toml_type_name(val)
                )));
            };
            cargo_map.insert(role.clone(), name.to_owned());
        }
    }

    let identity =
        Identity::from_mapping(&str_values, (!cargo_map.is_empty()).then_some(&cargo_map))?;
    identity.validate()?;
    Ok(identity)
}

/// Load a target's committed source identity (or an explicit override path), verifying control integrity.
pub fn load_source_config(
    target: &Path,
    override_path: Option<&Path>,
) -> Result<Option<Identity>, PressConfigError> {
    assert_control_real(target)?;
    let path = override_path.map_or_else(|| target.join(SOURCE_CONFIG_REL), Path::to_path_buf);
    if !path.is_file() {
        return Ok(None);
    }
    Ok(Some(load_identity_toml(&path, "identity")?))
}

/// Render `press/press-source.toml` verbatim to match Python `template-press`.
#[must_use]
pub fn render_source_config(identity: &Identity) -> String {
    let mut lines = vec![
        "# press/press-source.toml \u{2014} this repo's CURRENT identity (the FROM side".to_owned(),
        "# of a rebrand). Authoritative: press validates it against the repo".to_owned(),
        "# and refuses to run on mismatch. Commit this file.".to_owned(),
        "[identity]".to_owned(),
    ];
    for (key, value) in identity.as_prompted_fields() {
        lines.push(format!("{key} = {}", toml_string(&value)));
    }
    lines.extend(cargo_names_lines("identity", identity));
    let mut rendered = lines.join("\n");
    rendered.push('\n');
    rendered
}

/// Load a destination `[answers]` identity file.
pub fn load_answers(path: &Path) -> Result<Identity, ValidationError> {
    load_identity_toml(path, "answers")
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::{Path, PathBuf};

    use tempfile::TempDir;

    use super::{
        PressConfigError, SOURCE_CONFIG_REL, assert_control_real, load_answers, load_identity_toml,
        load_source_config, render_source_config, toml_string,
    };
    use crate::rebrand::identity::Identity;
    use crate::rebrand::safety::{SafetyError, create_symlink_auto, resolve_target_path};

    fn canonical_tempdir() -> (TempDir, PathBuf) {
        let td = TempDir::new().expect("create tempdir");
        let path = resolve_target_path(Path::new("."), td.path());
        (td, path)
    }

    fn sample_identity() -> Identity {
        Identity {
            package_name: "demo_widget".to_owned(),
            repo_name: "demo-widget".to_owned(),
            app_name: "dw".to_owned(),
            author: "Demo Author".to_owned(),
            email: "demo@example.com".to_owned(),
            owner: "demolabs".to_owned(),
            display_name: None,
            npm_name: None,
            cli_name: None,
            cargo_names: BTreeMap::new(),
        }
    }

    #[test]
    fn source_config_answers_quotes_and_cargo_names_round_trip() {
        let (_td, dir) = canonical_tempdir();
        assert_eq!(
            load_source_config(&dir, None).expect("absent returns none"),
            None
        );

        let mut ident = sample_identity();
        ident.author = "Demo \"Quoted\" Author".to_owned();
        ident.display_name = Some("Demo Widget".to_owned());
        ident
            .cargo_names
            .insert("core".to_owned(), "demo-core".to_owned());

        let rendered = render_source_config(&ident);
        assert!(rendered.contains("display_name = \"Demo Widget\""));
        assert!(rendered.contains("[identity.cargo_names]"));
        assert!(rendered.contains("core = \"demo-core\""));

        fs::create_dir_all(dir.join("press")).expect("mkdir press");
        fs::write(dir.join(SOURCE_CONFIG_REL), &rendered).expect("write source");
        assert_eq!(
            load_source_config(&dir, None).expect("load source"),
            Some(ident.clone())
        );

        let override_file = dir.join("elsewhere.toml");
        fs::write(&override_file, &rendered).expect("write override");
        assert_eq!(
            load_source_config(&dir, Some(&override_file)).expect("load override"),
            Some(ident)
        );

        let answers = dir.join("answers.toml");
        fs::write(
            &answers,
            "[answers]\n\
             package_name = \"new_app\"\n\
             repo_name = \"new-app\"\n\
             app_name = \"na\"\n\
             author = \"New Author\"\n\
             email = \"new@example.com\"\n\
             owner = \"newlabs\"\n",
        )
        .expect("write answers");
        let loaded = load_answers(&answers).expect("load answers");
        assert_eq!(loaded.package_name, "new_app");
        assert!(!render_source_config(&loaded).contains("display_name"));

        assert_eq!(
            toml_string("a\"b\\c\n\t\x01\x7f"),
            "\"a\\\"b\\\\c\\n\\t\\u0001\\u007F\""
        );
    }

    #[test]
    fn load_identity_toml_rejects_unknown_and_non_string_keys() {
        let (_td, dir) = canonical_tempdir();
        let base = "[identity]\n\
                    package_name = \"py_launch_blueprint\"\n\
                    repo_name = \"py-launch-blueprint\"\n\
                    app_name = \"plbp\"\n\
                    author = \"Steve Morin\"\n\
                    email = \"steve@example.com\"\n\
                    owner = \"smorinlabs\"\n";

        let unknown_key = dir.join("unknown_key.toml");
        fs::write(&unknown_key, format!("{base}display_extra = \"Old\"\n")).expect("write");
        assert!(
            load_identity_toml(&unknown_key, "identity")
                .unwrap_err()
                .to_string()
                .contains("display_extra")
        );

        let bad_type = dir.join("bad_type.toml");
        fs::write(&bad_type, format!("{base}display_name = 42\n")).expect("write");
        let msg = load_identity_toml(&bad_type, "identity")
            .unwrap_err()
            .to_string();
        assert!(msg.contains("display_name") && msg.contains("int"));

        let bad_cargo = dir.join("bad_cargo.toml");
        fs::write(&bad_cargo, format!("{base}cargo_names = \"nope\"\n")).expect("write");
        assert!(
            load_identity_toml(&bad_cargo, "identity")
                .unwrap_err()
                .to_string()
                .contains("cargo_names must be a table")
        );

        let bad_cargo_val = dir.join("bad_cargo_val.toml");
        fs::write(
            &bad_cargo_val,
            format!("{base}[identity.cargo_names]\ncore = true\n"),
        )
        .expect("write");
        assert!(
            load_identity_toml(&bad_cargo_val, "identity")
                .unwrap_err()
                .to_string()
                .contains("bool")
        );

        let missing_tbl = dir.join("missing.toml");
        fs::write(&missing_tbl, "[other]\na = 1\n").expect("write");
        assert!(
            load_identity_toml(&missing_tbl, "identity")
                .unwrap_err()
                .to_string()
                .contains("missing [identity]")
        );

        assert!(
            load_identity_toml(&dir.join("absent.toml"), "identity")
                .unwrap_err()
                .to_string()
                .contains("cannot read file")
        );

        let broken = dir.join("broken.toml");
        fs::write(&broken, "[identity\nnot valid").expect("write");
        assert!(
            load_identity_toml(&broken, "identity")
                .unwrap_err()
                .to_string()
                .contains("invalid TOML")
        );

        // Non-string required field names the field and type (float/list/dict/datetime), not "missing".
        for (snippet, expected_ty) in [
            ("display_name = 1.5\n", "float"),
            ("display_name = [\"x\"]\n", "list"),
            ("display_name = { a = 1 }\n", "dict"),
            ("display_name = 2026-01-01\n", "datetime"),
        ] {
            let p = dir.join(format!("ty_{expected_ty}.toml"));
            fs::write(&p, format!("{base}{snippet}")).expect("write");
            let err = load_identity_toml(&p, "identity").unwrap_err().to_string();
            assert!(err.contains(expected_ty), "expected {expected_ty} in {err}");
        }
    }

    #[test]
    fn assert_control_real_rejects_symlinked_press_dir_and_artifacts() {
        let (_td, dir) = canonical_tempdir();
        let outside = dir.join("outside");
        fs::create_dir_all(&outside).expect("mkdir outside");

        let t1 = dir.join("t1");
        fs::create_dir_all(&t1).expect("mkdir t1");
        assert_control_real(&t1).expect("absent press dir ok");
        create_symlink_auto(&outside, &t1.join("press"), true).expect("symlink press");
        assert!(matches!(
            assert_control_real(&t1),
            Err(SafetyError::Containment { .. })
        ));
        assert!(matches!(
            load_source_config(&t1, None),
            Err(PressConfigError::Safety(SafetyError::Containment { .. }))
        ));

        let t2 = dir.join("t2");
        fs::create_dir_all(t2.join("press")).expect("mkdir press");
        let evil = outside.join("evil.toml");
        fs::write(&evil, "[identity]\n").expect("write evil");
        create_symlink_auto(&evil, &t2.join(SOURCE_CONFIG_REL), false).expect("symlink source");
        assert!(matches!(
            assert_control_real(&t2),
            Err(SafetyError::Containment { .. })
        ));
    }
}
