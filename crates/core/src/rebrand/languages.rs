//! Target-language detection and `[rules] languages` validation.
//!
//! Ported from `template_press.rebrand.languages`.

use std::collections::BTreeSet;
use std::fmt;
use std::path::Path;
use std::str::FromStr;

use super::identity::ValidationError;
use super::safety::{SafetyError, read_regular_nofollow};

/// Supported target languages in canonical [`Language::ALL`] detection order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Language {
    /// Python target (`pyproject.toml` with `[project]`).
    Python,
    /// Node target (`package.json` with non-empty string `"name"`).
    Node,
    /// Rust target (`Cargo.toml` with `[package]` or `[workspace]`).
    Rust,
}

impl Language {
    /// All known and supported languages in canonical order (`python`, `node`, `rust`).
    pub const ALL: &'static [Self] = &[Self::Python, Self::Node, Self::Rust];

    /// Canonical wire string name (`"python"`, `"node"`, `"rust"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Python => "python",
            Self::Node => "node",
            Self::Rust => "rust",
        }
    }

    /// Root manifest filename that identifies this language.
    #[must_use]
    pub const fn manifest(self) -> &'static str {
        match self {
            Self::Python => "pyproject.toml",
            Self::Node => "package.json",
            Self::Rust => "Cargo.toml",
        }
    }
}

impl fmt::Display for Language {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Language {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "python" => Ok(Self::Python),
            "node" => Ok(Self::Node),
            "rust" => Ok(Self::Rust),
            other => Err(ValidationError::new(format!(
                "unknown language '{other}'; expected one of [\"python\", \"node\", \"rust\"]"
            ))),
        }
    }
}

/// A language whose root manifest declares a package identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DetectedLanguage {
    /// Detected language.
    pub language: Language,
    /// Root manifest file name.
    pub manifest: &'static str,
}

/// Resolved target languages: those to check and those deliberately ignored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageDecision {
    /// Languages that will be checked during discovery and pressing.
    pub checked: Vec<Language>,
    /// Detected languages absent from `[rules] languages` and ignored.
    pub ignored: Vec<DetectedLanguage>,
}

fn check_nesting_bound(raw: &str, manifest: &str) -> Result<(), ValidationError> {
    let mut depth: usize = 0;
    for byte in raw.bytes() {
        match byte {
            b'[' | b'{' => {
                depth += 1;
                if depth > 256 {
                    return Err(ValidationError::new(format!(
                        "cannot parse {manifest}: nesting depth limit exceeded"
                    )));
                }
            }
            b']' | b'}' => {
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }
    Ok(())
}

fn detect_one(target: &Path, language: Language) -> Result<bool, ValidationError> {
    let manifest = language.manifest();
    let raw = match read_regular_nofollow(&target.join(manifest)) {
        Ok(bytes) => bytes,
        Err(SafetyError::NotFound { .. }) => return Ok(false),
        Err(err) => {
            return Err(ValidationError::new(format!(
                "cannot read {manifest}: {err}"
            )));
        }
    };

    let text = std::str::from_utf8(&raw).map_err(|err| {
        ValidationError::new(format!("cannot parse {manifest}: invalid UTF-8: {err}"))
    })?;

    match language {
        Language::Node => {
            let without_bom = text.strip_prefix('\u{feff}').unwrap_or(text);
            check_nesting_bound(without_bom, manifest)?;
            let data: serde_json::Value = serde_json::from_str(without_bom)
                .map_err(|err| ValidationError::new(format!("cannot parse {manifest}: {err}")))?;
            let Some(obj) = data.as_object() else {
                return Err(ValidationError::new(format!(
                    "{manifest}: top level must be a JSON object"
                )));
            };
            let Some(name_val) = obj.get("name") else {
                return Ok(false);
            };
            match name_val.as_str() {
                Some(name) if !name.is_empty() => Ok(true),
                _ => Err(ValidationError::new(format!(
                    "{manifest}: 'name' must be a non-empty string"
                ))),
            }
        }
        Language::Python | Language::Rust => {
            check_nesting_bound(text, manifest)?;
            let data: toml::Value = toml::from_str(text)
                .map_err(|err| ValidationError::new(format!("cannot parse {manifest}: {err}")))?;
            let Some(table) = data.as_table() else {
                return Err(ValidationError::new(format!(
                    "{manifest}: top level must be a TOML table"
                )));
            };
            let keys: &[&str] = match language {
                Language::Python => &["project"],
                Language::Rust => &["package", "project", "workspace"],
                Language::Node => unreachable!(),
            };
            let mut found = false;
            for key in keys {
                if let Some(val) = table.get(*key) {
                    if !val.is_table() {
                        return Err(ValidationError::new(format!(
                            "{manifest}: [{key}] must be a table"
                        )));
                    }
                    found = true;
                }
            }
            Ok(found)
        }
    }
}

/// Detect languages from root manifests in canonical [`Language::ALL`] order.
pub fn detect_languages(target: &Path) -> Result<Vec<DetectedLanguage>, ValidationError> {
    let mut detected = Vec::new();
    for &language in Language::ALL {
        if detect_one(target, language)? {
            detected.push(DetectedLanguage {
                language,
                manifest: language.manifest(),
            });
        }
    }
    Ok(detected)
}

fn undeclared_refusal(detected: &[DetectedLanguage]) -> ValidationError {
    let manifests = detected
        .iter()
        .map(|d| d.manifest)
        .collect::<Vec<_>>()
        .join(", ");
    let supported: Vec<Language> = detected.iter().map(|d| d.language).collect();
    let listed = supported
        .iter()
        .map(|l| format!("\"{}\"", l.as_str()))
        .collect::<Vec<_>>()
        .join(", ");
    let prefix = format!(
        "target has several language manifests ({manifests}) and \
         [rules] languages is not declared; add this to press/press-rules.toml \
         under [rules]: "
    );
    if supported == [Language::Python, Language::Node] {
        return ValidationError::new(format!(
            "{prefix}languages = [\"python\"] when package.json is tooling only, \
             or languages = [{listed}] when both manifests carry this identity"
        ));
    }
    if supported.contains(&Language::Rust) {
        let others = supported
            .iter()
            .filter(|l| **l != Language::Rust)
            .map(|l| format!("\"{}\"", l.as_str()))
            .collect::<Vec<_>>()
            .join(", ");
        let scope = if supported.len() == 2 { "both" } else { "all" };
        return ValidationError::new(format!(
            "{prefix}languages = [{others}] when Cargo.toml is tooling only, \
             or languages = [{listed}] when {scope} manifests carry this identity"
        ));
    }
    ValidationError::new(format!("{prefix}languages = [{listed}]"))
}

/// Resolve detected root manifests against optional declared `[rules] languages`.
pub fn check_target_languages(
    target: &Path,
    declared: Option<&[Language]>,
    removed_files: &[&str],
) -> Result<LanguageDecision, ValidationError> {
    let detected = detect_languages(target)?;
    let Some(declared_langs) = declared else {
        if detected.len() > 1 {
            return Err(undeclared_refusal(&detected));
        }
        return Ok(LanguageDecision {
            checked: detected.into_iter().map(|d| d.language).collect(),
            ignored: Vec::new(),
        });
    };

    let detected_set: BTreeSet<Language> = detected.iter().map(|d| d.language).collect();
    let removed: BTreeSet<String> = removed_files
        .iter()
        .map(|r| r.trim_end_matches([' ', '.']).to_lowercase())
        .collect();

    for &language in declared_langs {
        let manifest = language.manifest();
        if !detected_set.contains(&language) {
            return Err(ValidationError::new(format!(
                "[rules] languages declares {} but the target has no \
                 {manifest} that declares a package identity",
                language.as_str()
            )));
        }
        if removed.contains(&manifest.to_lowercase()) {
            return Err(ValidationError::new(format!(
                "[rules] languages declares {} but {manifest} is a [[remove]] target",
                language.as_str()
            )));
        }
    }

    let declared_set: BTreeSet<Language> = declared_langs.iter().copied().collect();
    let ignored = detected
        .into_iter()
        .filter(|d| !declared_set.contains(&d.language))
        .collect();
    Ok(LanguageDecision {
        checked: declared_langs.to_vec(),
        ignored,
    })
}

/// Render one stderr notice line per detected language not declared in `[rules] languages`.
#[must_use]
pub fn render_ignored_languages(decision: &LanguageDecision) -> Vec<String> {
    decision
        .ignored
        .iter()
        .map(|d| {
            format!(
                "ignored {} ({}): not declared in [rules] languages",
                d.language.as_str(),
                d.manifest
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use tempfile::TempDir;

    use super::{
        DetectedLanguage, Language, LanguageDecision, check_target_languages, detect_languages,
        render_ignored_languages,
    };
    use crate::rebrand::safety::{create_symlink_auto, resolve_target_path};

    fn canonical_tempdir() -> (TempDir, PathBuf) {
        let td = TempDir::new().expect("create tempdir");
        let path = resolve_target_path(Path::new("."), td.path());
        (td, path)
    }

    #[test]
    fn language_enum_constants_and_parsing() {
        assert_eq!(
            Language::ALL,
            &[Language::Python, Language::Node, Language::Rust]
        );
        assert_eq!("python".parse::<Language>().expect("py"), Language::Python);
        assert_eq!("node".parse::<Language>().expect("node"), Language::Node);
        assert_eq!("rust".parse::<Language>().expect("rust"), Language::Rust);
        assert!(
            "perl".parse::<Language>().is_err(),
            "unknown language rejected"
        );
        assert_eq!(Language::Rust.to_string(), "rust");
    }

    #[test]
    fn detect_counts_identity_manifests_only() {
        let (_td, dir) = canonical_tempdir();
        fs::write(dir.join("pyproject.toml"), "[project]\nname = \"a\"\n").expect("write");
        fs::write(dir.join("package.json"), "{\"name\": \"a\"}").expect("write");
        fs::write(dir.join("Cargo.toml"), "[package]\nname = \"a\"\n").expect("write");

        let found = detect_languages(&dir).expect("detect");
        assert_eq!(
            found,
            vec![
                DetectedLanguage {
                    language: Language::Python,
                    manifest: "pyproject.toml"
                },
                DetectedLanguage {
                    language: Language::Node,
                    manifest: "package.json"
                },
                DetectedLanguage {
                    language: Language::Rust,
                    manifest: "Cargo.toml"
                },
            ]
        );
    }

    #[test]
    fn detect_rust_workspace_bom_and_non_identity_manifests() {
        let (_td, dir) = canonical_tempdir();
        fs::write(dir.join("Cargo.toml"), "[workspace]\nmembers = [\"a\"]\n").expect("write");
        assert_eq!(
            detect_languages(&dir).expect("detect"),
            vec![DetectedLanguage {
                language: Language::Rust,
                manifest: "Cargo.toml"
            }]
        );

        let (_td2, dir2) = canonical_tempdir();
        fs::write(dir2.join("pyproject.toml"), "[tool.x]\ny = 1\n").expect("write");
        fs::write(dir2.join("package.json"), "{\"scripts\": {}}").expect("write");
        fs::write(dir2.join("Cargo.toml"), "[dependencies]\n").expect("write");
        assert!(detect_languages(&dir2).expect("detect").is_empty());

        let (_td3, dir3) = canonical_tempdir();
        fs::write(dir3.join("package.json"), b"\xef\xbb\xbf{\"name\": \"a\"}").expect("write");
        assert_eq!(
            detect_languages(&dir3).expect("detect bom"),
            vec![DetectedLanguage {
                language: Language::Node,
                manifest: "package.json"
            }]
        );
    }

    #[test]
    fn detect_refuses_malformed_symlink_and_directory_manifests() {
        let deep_json = "[".repeat(100_000);
        let deep_toml = format!("a = {}", "[".repeat(100_000));
        let huge_json = format!("{{\"version\": {}}}", "1".repeat(5000));
        let huge_toml = format!("a = {}\n", "1".repeat(5000));

        let cases: &[(&str, &[u8])] = &[
            ("pyproject.toml", b"[project\n"),
            ("pyproject.toml", b"\xff\xfe\x00bad"),
            ("pyproject.toml", b"project = 1\n"),
            ("Cargo.toml", b"[package\n"),
            ("Cargo.toml", b"package = 1\n"),
            ("Cargo.toml", b"workspace = []\n"),
            ("package.json", b"{not json"),
            ("package.json", b"\xff\xfe\x00bad"),
            ("package.json", b"[]"),
            ("package.json", b"{\"name\": 1}"),
            ("package.json", b"{\"name\": \"\"}"),
            ("package.json", deep_json.as_bytes()),
            ("pyproject.toml", deep_toml.as_bytes()),
            ("package.json", huge_json.as_bytes()),
            ("Cargo.toml", huge_toml.as_bytes()),
            ("pyproject.toml", huge_toml.as_bytes()),
        ];

        for (name, body) in cases {
            let (_td, dir) = canonical_tempdir();
            fs::write(dir.join(name), body).expect("write malformed");
            let err = detect_languages(&dir).unwrap_err();
            assert!(
                err.to_string().contains(name),
                "error for {name} must mention manifest name: {err}"
            );
        }

        // Directory manifest refused.
        let (_td_dir, dir_case) = canonical_tempdir();
        fs::create_dir(dir_case.join("package.json")).expect("mkdir");
        assert!(
            detect_languages(&dir_case)
                .unwrap_err()
                .to_string()
                .contains("package.json")
        );

        // Symlink manifest refused.
        {
            let (_td_sym, sym_case) = canonical_tempdir();
            let real = sym_case.join("real.toml");
            fs::write(&real, "[project]\nname = \"a\"\n").expect("write real");
            create_symlink_auto(&real, &sym_case.join("pyproject.toml"), false).expect("symlink");
            assert!(
                detect_languages(&sym_case)
                    .unwrap_err()
                    .to_string()
                    .contains("pyproject.toml")
            );
        }
    }

    #[test]
    fn check_target_languages_enforces_multi_language_and_remove_rules() {
        // Empty dir -> empty decision.
        let (_td_empty, empty) = canonical_tempdir();
        assert_eq!(
            check_target_languages(&empty, None, &[]).expect("empty"),
            LanguageDecision {
                checked: Vec::new(),
                ignored: Vec::new(),
            }
        );

        // Single language undeclared continues.
        let (_td_single, single) = canonical_tempdir();
        fs::write(single.join("pyproject.toml"), "[project]\nname = \"a\"\n").expect("write");
        let single_dec = check_target_languages(&single, None, &[]).expect("single");
        assert_eq!(single_dec.checked, vec![Language::Python]);
        assert!(single_dec.ignored.is_empty());
        assert!(render_ignored_languages(&single_dec).is_empty());

        // Python + Node undeclared refused with tooling hint.
        let (_td_py_node, py_node) = canonical_tempdir();
        fs::write(py_node.join("pyproject.toml"), "[project]\nname = \"a\"\n").expect("write");
        fs::write(py_node.join("package.json"), "{\"name\": \"a\"}").expect("write");
        let err_py_node = check_target_languages(&py_node, None, &[])
            .unwrap_err()
            .to_string();
        assert!(err_py_node.contains("languages = [\"python\"]"));
        assert!(err_py_node.contains("languages = [\"python\", \"node\"]"));

        // Declared subset ignores rest.
        let subset =
            check_target_languages(&py_node, Some(&[Language::Python]), &[]).expect("subset");
        assert_eq!(subset.checked, vec![Language::Python]);
        assert_eq!(
            render_ignored_languages(&subset),
            vec!["ignored node (package.json): not declared in [rules] languages"]
        );

        // Node + Rust undeclared.
        let (_td_nr, nr) = canonical_tempdir();
        fs::write(nr.join("package.json"), "{\"name\": \"a\"}").expect("write");
        fs::write(nr.join("Cargo.toml"), "[package]\nname = \"a\"\n").expect("write");
        let err_nr = check_target_languages(&nr, None, &[])
            .unwrap_err()
            .to_string();
        assert!(err_nr.contains("languages = [\"node\"] when Cargo.toml is tooling only"));
        assert!(err_nr.contains("languages = [\"node\", \"rust\"] when both manifests"));

        // All three undeclared.
        fs::write(nr.join("pyproject.toml"), "[project]\nname = \"a\"\n").expect("write");
        let err_all = check_target_languages(&nr, None, &[])
            .unwrap_err()
            .to_string();
        assert!(
            err_all.contains("languages = [\"python\", \"node\"] when Cargo.toml is tooling only")
        );
        assert!(
            err_all.contains("languages = [\"python\", \"node\", \"rust\"] when all manifests")
        );

        // Declared language without manifest refused.
        let (_td_miss, miss) = canonical_tempdir();
        fs::write(miss.join("package.json"), "{\"name\": \"a\"}").expect("write");
        let err_miss = check_target_languages(&miss, Some(&[Language::Python]), &[])
            .unwrap_err()
            .to_string();
        assert!(err_miss.contains("python") && err_miss.contains("pyproject.toml"));

        // Declared manifest in [[remove]] refused (including case/trailing dot/space aliases).
        for removed in ["pyproject.toml", "PYPROJECT.TOML", "pyproject.toml. "] {
            let err_rem = check_target_languages(&single, Some(&[Language::Python]), &[removed])
                .unwrap_err()
                .to_string();
            assert!(
                err_rem.contains("[[remove]] target"),
                "removed manifest {removed:?} must be refused: {err_rem}"
            );
        }
    }
}
