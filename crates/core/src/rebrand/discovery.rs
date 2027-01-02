//! Target identity discovery and manifest cross-checks (validator, never authority).
//!
//! Ported from `template_press.rebrand.discovery` (OQ3, EMPIRICAL R2). Cross-checks the
//! committed `press/press-source.toml` against `pyproject.toml`, `package.json`,
//! `Cargo.toml`, and `git remote get-url origin`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::LazyLock;

use regex::Regex;

use super::cargo_manifest::{CargoFacts, read_cargo_facts};
use super::clean::py_repr;
use super::identity::{
    CARGO_IDENT_PREFIX, Identity, PYTHON_IDENTIFIER_RE, ValidationError, cargo_ident, occurs,
    token_occurs, validate_app_name, validate_cargo_name, validate_cargo_role, validate_cli_name,
    validate_npm_name, validate_owner, validate_package_name, validate_repo_name,
};
use super::inventory::{
    SurfaceSnapshot, capture_surface_snapshot, rewrite_surface_texts_with_snapshot,
    tracked_path_strings,
};
use super::languages::Language;
use super::node_manifest::{NodeManifest, read_node_manifest, unscoped};
use super::pathing::{ROOT_CONTROL, posix_basename};
use super::press_config::toml_string;
use super::receipt::{directory_history_from_receipt, self_remove_from_receipt};
use super::remove::removal_receipt_text;
use super::rules::{Rules, regenerate_suggestion};
use super::safety::{git_hardening_args, scrubbed_git_env};
use super::substitutions::{
    SubstitutionError, cargo_path_splits_with_snapshot, identity_row_rewriter_with_snapshot,
};

const CARGO_NAME_PATTERN: &str = r"^(?=.*[A-Za-z0-9])[A-Za-z_][A-Za-z0-9_-]*$";
const CARGO_ROLE_PATTERN: &str = r"^(?!.*_upper$)[a-z][a-z0-9_]*$";

static CARGO_USABLE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_-]*$").expect("valid cargo usable regex"));

static ORIGIN_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^(?:https?://github\.com/|git@github\.com:)(?P<owner>[^/]+)/(?P<repo>[^/]+?)(?:\.git)?/?$",
    )
    .expect("valid origin regex")
});

const RUST_KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "gen", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut",
    "pub", "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true", "try",
    "type", "unsafe", "use", "where", "while", "abstract", "become", "box", "do", "final", "macro",
    "override", "priv", "typeof", "unsized", "virtual", "yield",
];

/// Discovered identity facts read from a target repository's manifests and `git` origin.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Discovered {
    /// Python `[project].name` normalized with underscores.
    pub package_name: Option<String>,
    /// First `[project.scripts]` key (display / back-compat).
    pub app_name: Option<String>,
    /// GitHub owner from `git remote get-url origin`.
    pub owner: Option<String>,
    /// GitHub repo name from `git remote get-url origin`.
    pub repo_name: Option<String>,
    /// First `[project.authors]` name.
    pub author: Option<String>,
    /// First `[project.authors]` email.
    pub email: Option<String>,
    /// Python layout (`"src"`, `"flat"`, or `None`).
    pub layout: Option<String>,
    /// All `[project.scripts]` keys in manifest order.
    pub app_names: Vec<String>,
    /// Primary checked language kind (`"python"`, `"node"`, `"cargo"`, or `None`).
    pub source_kind: Option<String>,
    /// Whether `package.json` was inspected.
    pub node_checked: bool,
    /// Raw `package.json` `"name"`.
    pub npm_name: Option<String>,
    /// All `package.json` `bin` command names in manifest order.
    pub cli_names: Vec<String>,
    /// Unscoped hyphen-to-underscore package name derived from `package.json` `"name"`.
    pub manifest_package_name: Option<String>,
    /// Author name from `package.json`.
    pub manifest_author: Option<String>,
    /// Author email from `package.json`.
    pub manifest_email: Option<String>,
    /// Repository owner from `package.json` (never git origin).
    pub manifest_owner: Option<String>,
    /// Repository name from `package.json` (never git origin).
    pub manifest_repo_name: Option<String>,
    /// Object-form `package.json` `bin` keys only.
    pub named_cli_names: Vec<String>,
    /// Cargo workspace/crate facts when `Language::Rust` is checked.
    pub cargo: Option<CargoFacts>,
}

fn format_py_list(items: &[String]) -> String {
    let inner: Vec<String> = items.iter().map(|s| py_repr(s)).collect();
    format!("[{}]", inner.join(", "))
}

fn read_origin(target: &Path) -> (Option<String>, Option<String>) {
    let Ok(output) = Command::new("git")
        .arg("-C")
        .arg(target)
        .args(git_hardening_args())
        .args(["remote", "get-url", "origin"])
        .env_clear()
        .envs(scrubbed_git_env(None, None))
        .output()
    else {
        return (None, None);
    };
    if !output.status.success() {
        return (None, None);
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let url = stdout.trim();
    ORIGIN_RE.captures(url).map_or((None, None), |caps| {
        (
            caps.name("owner").map(|m| m.as_str().to_owned()),
            caps.name("repo").map(|m| m.as_str().to_owned()),
        )
    })
}

fn read_python_project(target: &Path) -> Result<Option<toml::Table>, ValidationError> {
    let pyproject = target.join("pyproject.toml");
    if !pyproject.is_file() {
        return Ok(None);
    }
    let raw = fs::read_to_string(&pyproject).map_err(|err| {
        ValidationError::new(format!("cannot read {}: {err}", pyproject.display()))
    })?;
    let parsed: toml::Table = toml::from_str(&raw)
        .map_err(|err| ValidationError::new(format!("invalid {}: {err}", pyproject.display())))?;
    Ok(parsed
        .get("project")
        .and_then(toml::Value::as_table)
        .cloned())
}

/// Read identity facts from the manifests of `languages` (skipping any language in `ignored`).
pub fn discover(
    target: &Path,
    languages: Option<&[Language]>,
    ignored: &BTreeSet<Language>,
) -> Result<Discovered, ValidationError> {
    let mut selected: BTreeSet<Language> = BTreeSet::new();
    if let Some(langs) = languages {
        for &lang in langs {
            selected.insert(lang);
        }
    }
    let narrowed: BTreeSet<Language> = selected
        .iter()
        .copied()
        .filter(|&l| l != Language::Rust)
        .collect();
    let reads = |lang: Language| -> bool {
        !ignored.contains(&lang) && (narrowed.is_empty() || narrowed.contains(&lang))
    };

    let project = if reads(Language::Python) {
        read_python_project(target)?
    } else {
        None
    };
    let manifest = if reads(Language::Node) {
        read_node_manifest(target)
    } else {
        None
    };

    let mut checked = selected.clone();
    if checked.is_empty() {
        if project.is_some() {
            checked.insert(Language::Python);
        }
        if manifest.is_some() {
            checked.insert(Language::Node);
        }
    }
    let first_checked = [Language::Python, Language::Node, Language::Rust]
        .into_iter()
        .find(|l| checked.contains(l));
    let source_kind = first_checked.map(|lang| match lang {
        Language::Rust => "cargo".to_owned(),
        Language::Python => "python".to_owned(),
        Language::Node => "node".to_owned(),
    });
    let cargo = if selected.contains(&Language::Rust) {
        Some(read_cargo_facts(target).map_err(|err| ValidationError::new(err.to_string()))?)
    } else {
        None
    };

    let mut package_name = None;
    let mut app_name = None;
    let mut app_names = Vec::new();
    let mut author = None;
    let mut email = None;

    if let Some(ref proj) = project {
        if let Some(raw_name) = proj.get("name").and_then(toml::Value::as_str) {
            package_name = Some(raw_name.replace('-', "_"));
        }
        if let Some(scripts) = proj.get("scripts").and_then(toml::Value::as_table)
            && !scripts.is_empty()
        {
            app_names = scripts.keys().cloned().collect();
            app_name = app_names.first().cloned();
        }
        if let Some(authors) = proj.get("authors").and_then(toml::Value::as_array)
            && let Some(first) = authors.first().and_then(toml::Value::as_table)
        {
            author = first
                .get("name")
                .and_then(toml::Value::as_str)
                .map(str::to_owned);
            email = first
                .get("email")
                .and_then(toml::Value::as_str)
                .map(str::to_owned);
        }
    }

    let (owner, repo_name) = read_origin(target);
    let layout = package_name.as_deref().and_then(|pkg| {
        if target.join("src").join(pkg).is_dir() {
            Some("src".to_owned())
        } else if target.join(pkg).is_dir() {
            Some("flat".to_owned())
        } else {
            None
        }
    });

    let mut found = Discovered {
        package_name,
        app_name,
        owner,
        repo_name,
        author,
        email,
        layout,
        app_names,
        source_kind,
        cargo,
        ..Discovered::default()
    };

    if let Some(mf) = manifest {
        found.node_checked = true;
        found.manifest_package_name = mf.name.as_deref().map(|n| unscoped(n).replace('-', "_"));
        found.npm_name = mf.name;
        found.cli_names = mf.bins;
        found.named_cli_names = mf.named_bins;
        found.manifest_author = mf.author;
        found.manifest_email = mf.email;
        found.manifest_owner = mf.owner;
        found.manifest_repo_name = mf.repo_name;
    }
    Ok(found)
}

/// Propose source-config values from `package.json`; gaps stay `None`.
#[must_use]
pub fn node_proposal(
    manifest: &NodeManifest,
    owner: Option<&str>,
    repo_name: Option<&str>,
) -> BTreeMap<&'static str, Option<String>> {
    let package_name = manifest
        .name
        .as_deref()
        .map(|n| unscoped(n).replace('-', "_"));
    let mut app_name = None;
    let mut cli_name = None;
    if let Some(first) = manifest.bins.first() {
        if PYTHON_IDENTIFIER_RE.is_match(first) {
            app_name = Some(first.clone());
        } else if first.contains('-') {
            app_name = Some(first.replace('-', "_"));
            if manifest.named_bins.iter().any(|b| b == first) {
                cli_name = Some(first.clone());
            }
        } else {
            app_name = Some(first.clone());
        }
    }
    let npm_name = manifest.name.as_ref().and_then(|name| {
        let same_as_repo = repo_name.is_some_and(|r| r == name);
        let same_as_pkg = package_name.as_deref().is_some_and(|p| p == name);
        (!same_as_repo && !same_as_pkg).then(|| name.clone())
    });
    BTreeMap::from([
        ("package_name", package_name),
        ("repo_name", repo_name.map(str::to_owned)),
        ("app_name", app_name),
        ("author", manifest.author.clone()),
        ("email", manifest.email.clone()),
        ("owner", owner.map(str::to_owned)),
        ("npm_name", npm_name),
        ("cli_name", cli_name),
    ])
}

/// Build one `cargo_names` role per discovered Cargo name, keyed by lowercase underscore form.
#[must_use]
pub fn cargo_role_table(facts: &CargoFacts) -> BTreeMap<String, String> {
    let mut table: BTreeMap<String, String> = BTreeMap::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for name in &facts.names {
        let ident = cargo_ident(name);
        if !seen.insert(ident.clone()) {
            continue;
        }
        let base = ident.to_lowercase();
        let base = base.trim_start_matches('_');
        let mut role = base.to_owned();
        let mut suffix = 2usize;
        while table.contains_key(&role) {
            role = format!("{base}_{suffix}");
            suffix += 1;
        }
        table.insert(role, name.clone());
    }
    table
}

fn unloadable_names(facts: &CargoFacts) -> Vec<String> {
    cargo_role_table(facts)
        .into_iter()
        .filter_map(|(role, name)| {
            (!(validate_cargo_role(&role).is_ok() && validate_cargo_name(&name).is_ok()))
                .then_some(name)
        })
        .collect()
}

fn table_limit(names: &[String]) -> String {
    format!(
        "A cargo_names table cannot represent {}: its values must match {CARGO_NAME_PATTERN} \
         and its roles {CARGO_ROLE_PATTERN}. Choose identity fields whose rewrite keeps the \
         package and Rust spellings of that name consistent, or rename it.",
        format_py_list(names)
    )
}

/// Render a paste-ready `[identity.cargo_names]` / `[answers.cargo_names]` hint, or limit notice.
#[must_use]
pub fn cargo_table_hint(facts: &CargoFacts) -> String {
    let unloadable = unloadable_names(facts);
    if !unloadable.is_empty() {
        return table_limit(&unloadable);
    }
    let rows: Vec<String> = cargo_role_table(facts)
        .into_iter()
        .map(|(role, name)| format!("{role} = {}", toml_string(&name)))
        .collect();
    let mut lines = vec![
        "# press/press-source.toml".to_owned(),
        "[identity.cargo_names]".to_owned(),
    ];
    lines.extend(rows.iter().cloned());
    lines.push(String::new());
    lines.push("# press-answers.toml: replace each value with the new crate name".to_owned());
    lines.push("[answers.cargo_names]".to_owned());
    lines.extend(rows);
    lines.join("\n")
}

/// Propose source-config values from Cargo facts; gaps stay `None`.
#[must_use]
pub fn cargo_proposal(
    facts: &CargoFacts,
    owner: Option<&str>,
    repo_name: Option<&str>,
) -> BTreeMap<&'static str, Option<String>> {
    let mut eff_owner = owner.map(str::to_owned);
    let mut eff_repo = repo_name.map(str::to_owned);
    if eff_owner.is_none()
        && let Some(ref repo_url) = facts.repository
        && let Some(caps) = ORIGIN_RE.captures(repo_url)
    {
        eff_owner = caps.name("owner").map(|m| m.as_str().to_owned());
        eff_repo = caps.name("repo").map(|m| m.as_str().to_owned());
    }
    let package_name = facts.primary.as_deref().map(cargo_ident);
    let app_name = facts
        .bins
        .first()
        .map(|b| cargo_ident(b))
        .or_else(|| package_name.clone());
    BTreeMap::from([
        ("package_name", package_name),
        ("repo_name", eff_repo),
        ("app_name", app_name),
        ("author", facts.author.clone()),
        ("email", facts.email.clone()),
        ("owner", eff_owner),
    ])
}

fn unmapped_name_is_related(
    name: &str,
    changing: &BTreeMap<String, String>,
    rules: &Rules,
) -> Result<bool, ValidationError> {
    let ident = cargo_ident(name);
    let spellings = if ident == name {
        vec![name]
    } else {
        vec![name, ident.as_str()]
    };
    for spelling in spellings {
        for (field, value) in changing {
            if occurs(spelling, field, value, &rules.substring_rewrite_fields)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn changing_values(source: &Identity, dest: Option<&Identity>) -> BTreeMap<String, String> {
    let wanted: Option<BTreeMap<String, String>> = dest.map(|d| {
        d.as_ordered_fields()
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect()
    });
    source
        .as_ordered_fields()
        .into_iter()
        .filter_map(|(k, v)| {
            let differs = wanted
                .as_ref()
                .is_none_or(|w| w.get(k).map(String::as_str) != Some(v.as_str()));
            differs.then(|| (k.to_owned(), v))
        })
        .collect()
}

fn identifier_on_surface(
    target: &Path,
    ident: &str,
    rules: &Rules,
    snapshot: Option<&SurfaceSnapshot>,
) -> Result<bool, SubstitutionError> {
    let removed_dirs: Vec<String> = rules
        .remove_dirs
        .iter()
        .map(|r| format!("{}/", r.dir))
        .collect();
    let rc: BTreeSet<String> = ROOT_CONTROL.iter().map(|s| (*s).to_owned()).collect();
    let skip_paths: BTreeSet<String> = rules.remove.iter().map(|r| r.file.clone()).collect();
    let field = format!("{CARGO_IDENT_PREFIX}crate");
    for (path, _where, text) in rewrite_surface_texts_with_snapshot(
        target,
        &rules.exclude_files,
        &rules.exclude_dirs,
        &rc,
        &skip_paths,
        snapshot,
    )? {
        if removed_dirs.iter().any(|prefix| path.starts_with(prefix)) {
            continue;
        }
        if token_occurs(&text, &field, ident)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn unmapped_name_is_broken(
    name: &str,
    target: &Path,
    rewrite: &dyn Fn(&str) -> Result<String, ValidationError>,
    changing: &BTreeMap<String, String>,
    rules: &Rules,
    snapshot: Option<&SurfaceSnapshot>,
) -> Result<bool, SubstitutionError> {
    if rules.keep_names.iter().any(|k| k == name)
        || !unmapped_name_is_related(name, changing, rules)?
    {
        return Ok(false);
    }
    let ident = cargo_ident(name);
    let new_name = rewrite(name)?;
    let new_ident = rewrite(&ident)?;
    if new_name == name && new_ident == ident {
        return Ok(false);
    }
    if !CARGO_USABLE_RE.is_match(&new_name) {
        return Ok(true);
    }
    if cargo_ident(&new_name) == new_ident {
        return Ok(false);
    }
    if new_name == name {
        return Ok(true);
    }
    identifier_on_surface(target, &ident, rules, snapshot)
}

fn declared_path_problems(
    target: &Path,
    source: &Identity,
    dest: &Identity,
    rules: &Rules,
    snapshot: Option<&SurfaceSnapshot>,
) -> Result<Vec<String>, SubstitutionError> {
    Ok(
        cargo_path_splits_with_snapshot(target, source, dest, rules, snapshot)?
            .into_iter()
            .map(|split| format!("cargo paths: {split}."))
            .collect(),
    )
}

fn is_valid_name(field: &str, value: &str) -> bool {
    match field {
        "package_name" => validate_package_name(value).is_ok(),
        "repo_name" => validate_repo_name(value).is_ok(),
        "app_name" => validate_app_name(value).is_ok(),
        "owner" => validate_owner(value).is_ok(),
        "npm_name" => validate_npm_name(value).is_ok(),
        "cli_name" => validate_cli_name(value).is_ok(),
        _ => false,
    }
}

/// Advice for a crate that has the same old name as several fields, which now get different names.
///
/// A `cargo_names` table cannot help, because its role must match each of those fields.
fn names_that_must_match(facts: &CargoFacts, source: &Identity, dest: &Identity) -> Option<String> {
    let new: BTreeMap<&str, String> = dest.as_ordered_fields().into_iter().collect();
    facts.names.iter().find_map(|name| {
        let fields: Vec<(&str, String)> = source
            .as_ordered_fields()
            .into_iter()
            .filter(|(field, old)| {
                *field != "app_name_upper" && (old == name || *old == cargo_ident(name))
            })
            .collect();
        let values: BTreeSet<String> = fields
            .iter()
            .filter_map(|(field, _)| new.get(field).map(|value| cargo_ident(value)))
            .collect();
        if values.len() < 2 {
            return None;
        }
        // Use one of the new names for every field, in the spelling of the field, such as hyphens in
        // `repo_name`. A name that is valid for one field can be invalid for another.
        let (exact, other): (Vec<_>, Vec<_>) = fields.iter().partition(|(_, old)| old == name);
        let example = exact.iter().chain(&other).find_map(|(field, _)| {
            let model = new.get(field)?;
            let names: Vec<(&str, String)> = fields
                .iter()
                .map(|(field, old)| {
                    let value = if old.contains('-') {
                        model.replace('_', "-")
                    } else {
                        cargo_ident(model)
                    };
                    (*field, value)
                })
                .collect();
            names
                .iter()
                .all(|(field, value)| is_valid_name(field, value))
                .then(|| {
                    let names: Vec<String> = names
                        .iter()
                        .map(|(field, value)| format!("{field} = {}", toml_string(value)))
                        .collect();
                    format!(" For example: {}", names.join(", "))
                })
        });
        let fields: Vec<&str> = fields.iter().map(|(field, _)| *field).collect();
        Some(format!(
            "The crate {} has the same name as {}, so their new names must match each other too.{}",
            py_repr(name),
            fields.join(" and "),
            example.unwrap_or_default()
        ))
    })
}

fn undeclared_lock_problem(
    target: &Path,
    rules: &Rules,
    snapshot: Option<&SurfaceSnapshot>,
) -> Result<Option<String>, SubstitutionError> {
    if rules.regenerate.iter().any(|r| r.file == "Cargo.lock") {
        return Ok(None);
    }
    let owned_snapshot;
    let snap = match snapshot {
        Some(s) => s,
        None => {
            owned_snapshot = capture_surface_snapshot(target)?;
            &owned_snapshot
        }
    };
    let tracked = tracked_path_strings(snap);
    if !tracked.contains("Cargo.lock") {
        return Ok(None);
    }
    Ok(Some(format!(
        "cargo_names: tracked Cargo.lock has no [[regenerate]] declaration, so it would keep \
         the source crate names. Add this block to press/press-rules.toml (press does not run \
         it; review the command first):\n{}",
        regenerate_suggestion("Cargo.lock").unwrap_or_default()
    )))
}

/// Fatal Cargo manifest and `cargo_names` consistency checks.
pub fn cargo_problems(
    target: &Path,
    source: &Identity,
    dest: Option<&Identity>,
    rules: &Rules,
) -> Result<Vec<String>, SubstitutionError> {
    cargo_problems_with_snapshot(target, source, dest, rules, None)
}

/// Whether a rule deletes a crate that is already gone.
///
/// A rule for a folder does not name the crate, so the receipt must show that it was there. The
/// list of `[self_remove]` counts only if `press` removes itself, or has done so.
fn a_crate_was_removed(target: &Path, source: &Identity, rules: &Rules) -> bool {
    let is_gone = |file: &str| posix_basename(file) == "Cargo.toml" && !target.join(file).exists();
    if rules.remove.iter().any(|rule| is_gone(&rule.file)) {
        return true;
    }
    let receipt = removal_receipt_text(target, rules).ok().flatten();
    let is_used = rules.self_remove.enabled || self_remove_from_receipt(receipt.as_deref()).removed;
    if is_used && rules.self_remove.files.iter().any(|file| is_gone(file)) {
        return true;
    }
    let history = directory_history_from_receipt(receipt.as_deref(), source).unwrap_or_default();
    history
        .iter()
        .filter(|old| rules.remove_dirs.iter().any(|rule| rule.dir == old.dir))
        .flat_map(|old| &old.members)
        .any(|member| is_gone(&member.current_file))
}

/// Fatal Cargo manifest and `cargo_names` consistency checks, optionally reusing a verified [`SurfaceSnapshot`].
pub fn cargo_problems_with_snapshot(
    target: &Path,
    source: &Identity,
    dest: Option<&Identity>,
    rules: &Rules,
    snapshot: Option<&SurfaceSnapshot>,
) -> Result<Vec<String>, SubstitutionError> {
    let facts = read_cargo_facts(target)?;
    let moved = match dest {
        Some(d) => Some(identity_row_rewriter_with_snapshot(
            source,
            d,
            Some(target),
            rules,
            snapshot,
        )?),
        None => None,
    };
    if let Some(ref rewrite) = moved {
        let kw_set: BTreeSet<&str> = RUST_KEYWORDS.iter().copied().collect();
        let mut keywords: BTreeSet<String> = BTreeSet::new();
        for name in &facts.names {
            let new_ident = cargo_ident(&rewrite(name)?);
            if new_ident != cargo_ident(name) && kw_set.contains(new_ident.as_str()) {
                keywords.insert(new_ident);
            }
        }
        if !keywords.is_empty() {
            let kw_list: Vec<String> = keywords.into_iter().collect();
            return Ok(vec![format!(
                "cargo_names: the press would name a crate {}, a Rust keyword that code can only \
                 spell as a raw identifier, which the press does not write. Choose another name",
                format_py_list(&kw_list)
            )]);
        }
    }

    if source.cargo_names.is_empty() {
        let (Some(d), Some(rewrite)) = (dest, moved.as_ref()) else {
            return Ok(Vec::new());
        };
        let changing = changing_values(source, Some(d));
        let mut broken = Vec::new();
        for name in &facts.names {
            if unmapped_name_is_broken(name, target, rewrite, &changing, rules, snapshot)? {
                broken.push(name.clone());
            }
        }
        if broken.is_empty() {
            return declared_path_problems(target, source, d, rules, snapshot);
        }
        if let Some(advice) = names_that_must_match(&facts, source, d) {
            return Ok(vec![format!(
                "cargo_names: the identity rows would rewrite crate name(s) {} inconsistently, \
                 so the press would leave a broken crate name. {advice}",
                format_py_list(&broken)
            )]);
        }
        let remedy = if unloadable_names(&facts).is_empty() {
            "Declare the table:\n"
        } else {
            ""
        };
        return Ok(vec![format!(
            "cargo_names: the identity rows would rewrite crate name(s) {} inconsistently, so \
             the press would leave a broken crate name. {remedy}{}",
            format_py_list(&broken),
            cargo_table_hint(&facts)
        )]);
    }

    let declared: BTreeSet<String> = source
        .cargo_names
        .values()
        .map(|n| cargo_ident(n))
        .collect();
    let mut out = Vec::new();
    if let Some(lock_problem) = undeclared_lock_problem(target, rules, snapshot)? {
        out.push(lock_problem);
    }
    let undeclared: Vec<String> = facts
        .names
        .iter()
        .filter(|n| !declared.contains(&cargo_ident(n)))
        .cloned()
        .collect();
    if !undeclared.is_empty() {
        out.push(format!(
            "cargo_names: target declares Cargo name(s) {} that are not source cargo_names \
             values; add a role for each (a name that must not change uses the same value in \
             both files)",
            format_py_list(&undeclared)
        ));
        let unloadable: Vec<String> = undeclared
            .iter()
            .filter(|n| validate_cargo_name(n).is_err())
            .cloned()
            .collect();
        if !unloadable.is_empty() {
            out.push(format!("cargo_names: {}", table_limit(&unloadable)));
        }
    }
    if let Some(ref rewrite) = moved {
        let exact: BTreeSet<&str> = source.cargo_names.values().map(String::as_str).collect();
        let mut respelled = Vec::new();
        for name in &facts.names {
            if name.contains('-')
                && !exact.contains(name.as_str())
                && declared.contains(&cargo_ident(name))
                && cargo_ident(&rewrite(name)?) != rewrite(&cargo_ident(name))?
            {
                respelled.push(name.clone());
            }
        }
        if !respelled.is_empty() {
            out.push(format!(
                "cargo_names: target names {} with a hyphen, but the matching role values have \
                 none, so the press would rename the crate's Rust identifier without its package \
                 name; declare each role with the hyphenated name",
                format_py_list(&respelled)
            ));
        }
    }
    let missing = missing_cargo_names(source, &facts);
    // The press keeps the names of the crates that it deletes, so this is then only a warning.
    if !missing.is_empty() && !a_crate_was_removed(target, source, rules) {
        out.push(format!(
            "cargo_names: source-config declares {} but no Cargo manifest contains that name",
            format_py_list(&missing)
        ));
    }
    let third_party: Vec<String> = facts
        .external_dependencies
        .iter()
        .filter(|n| declared.contains(&cargo_ident(n)))
        .cloned()
        .collect();
    if !third_party.is_empty() {
        out.push(format!(
            "cargo_names: non-local dependency {} resolves to a declared source name; rewriting \
             it would point at a different registry crate",
            format_py_list(&third_party)
        ));
    }
    if let Some(d) = dest {
        let destinations: BTreeSet<String> =
            d.cargo_names.values().map(|n| cargo_ident(n)).collect();
        let collisions: Vec<String> = facts
            .external_dependencies
            .iter()
            .filter(|n| {
                let id = cargo_ident(n);
                destinations.contains(&id) && !declared.contains(&id)
            })
            .cloned()
            .collect();
        if !collisions.is_empty() {
            out.push(format!(
                "cargo_names: non-local dependency {} has the same name as a destination crate, \
                 so Cargo could not tell them apart after the press; choose another destination \
                 name",
                format_py_list(&collisions)
            ));
        }
        if out.is_empty() {
            out = declared_path_problems(target, source, d, rules, snapshot)?;
        }
    }
    Ok(out)
}

/// The declared Cargo names that no manifest has.
fn missing_cargo_names(source: &Identity, facts: &CargoFacts) -> Vec<String> {
    let discovered: BTreeSet<String> = facts.names.iter().map(|n| cargo_ident(n)).collect();
    let declared = source.cargo_names.values();
    declared
        .filter(|n| !discovered.contains(&cargo_ident(n)))
        .cloned()
        .collect()
}

/// Non-fatal warnings for Cargo names left unchanged by a table-less press, and for declared names
/// that may belong to a removed crate.
pub fn cargo_warnings(
    target: &Path,
    source: &Identity,
    rules: &Rules,
    dest: Option<&Identity>,
) -> Result<Vec<String>, SubstitutionError> {
    let facts = read_cargo_facts(target)?;
    if !source.cargo_names.is_empty() {
        let missing = missing_cargo_names(source, &facts);
        if missing.is_empty() || !a_crate_was_removed(target, source, rules) {
            return Ok(Vec::new());
        }
        return Ok(vec![format!(
            "warning: cargo_names: source-config declares {} but no Cargo manifest contains that \
             name. This is right only for a crate that press deleted",
            format_py_list(&missing)
        )]);
    }
    let values = changing_values(source, dest);
    let mut warnings = Vec::new();
    for name in &facts.names {
        let is_kept = rules.keep_names.iter().any(|k| k == name);
        if is_kept || !unmapped_name_is_related(name, &values, rules)? {
            let why = if is_kept {
                "listed in keep_names"
            } else {
                "unrelated to the changing identity"
            };
            warnings.push(format!(
                "warning: cargo name {} is not rewritten: it is {why}",
                py_repr(name)
            ));
        }
    }
    Ok(warnings)
}

fn node_mismatches(declared: &BTreeMap<String, String>, found: &Discovered) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(npm_name) = declared.get("npm_name")
        && let Some(ref actual) = found.npm_name
        && actual != npm_name
    {
        out.push(format!(
            "npm_name: source-config says {} but package.json name is {}",
            py_repr(npm_name),
            py_repr(actual)
        ));
    }
    if let Some(cli_name) = declared.get("cli_name")
        && !found.cli_names.is_empty()
        && !found.cli_names.iter().any(|b| b == cli_name)
    {
        out.push(format!(
            "cli_name: source-config says {} but package.json bin exposes {}",
            py_repr(cli_name),
            format_py_list(&found.cli_names)
        ));
    }
    out
}

/// Return fatal mismatches between `source` and discovered target facts.
#[must_use]
pub fn mismatches(source: &Identity, found: &Discovered) -> Vec<String> {
    let mut out = Vec::new();
    let declared: BTreeMap<String, String> = source
        .as_ordered_fields()
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
    let checks: [(&str, Option<&str>); 5] = [
        ("package_name", found.package_name.as_deref()),
        ("owner", found.owner.as_deref()),
        ("repo_name", found.repo_name.as_deref()),
        ("author", found.author.as_deref()),
        ("email", found.email.as_deref()),
    ];
    for (field_name, discovered_value) in checks {
        if let Some(actual) = discovered_value
            && let Some(expected) = declared.get(field_name)
            && actual != expected
        {
            out.push(format!(
                "{field_name}: source-config says {} but target shows {}",
                py_repr(expected),
                py_repr(actual)
            ));
        }
    }
    if !found.app_names.is_empty()
        && let Some(expected_app) = declared.get("app_name")
        && !found.app_names.iter().any(|a| a == expected_app)
    {
        out.push(format!(
            "app_name: source-config says {} but target [project.scripts] exposes {}",
            py_repr(expected_app),
            format_py_list(&found.app_names)
        ));
    }
    if found.node_checked {
        out.extend(node_mismatches(&declared, found));
    }
    if found.source_kind.as_deref() == Some("python")
        && let Some(ref pkg) = found.package_name
        && found.layout.is_none()
    {
        out.push(format!(
            "layout: pyproject declares {} but neither src/{pkg}/ nor {pkg}/ exists",
            py_repr(pkg)
        ));
    }
    out
}

/// Return non-fatal `package.json` disagreements (one stderr line each).
#[must_use]
pub fn manifest_warnings(source: &Identity, found: &Discovered) -> Vec<String> {
    if !found.node_checked {
        return Vec::new();
    }
    let mut out = Vec::new();
    let push_warn = |out: &mut Vec<String>,
                     field_name: &str,
                     expected: &str,
                     actual: Option<&str>,
                     where_desc: &str| {
        if let Some(val) = actual
            && val != expected
        {
            out.push(format!(
                "warning: {field_name}: source-config says {} but {where_desc} shows {}",
                py_repr(expected),
                py_repr(val)
            ));
        }
    };
    push_warn(
        &mut out,
        "package_name",
        &source.package_name,
        found.manifest_package_name.as_deref(),
        "package.json name",
    );
    push_warn(
        &mut out,
        "author",
        &source.author,
        found.manifest_author.as_deref(),
        "package.json author",
    );
    push_warn(
        &mut out,
        "email",
        &source.email,
        found.manifest_email.as_deref(),
        "package.json author",
    );
    if !found.cli_names.is_empty()
        && source.cli_name.is_none()
        && !found.cli_names.iter().any(|b| b == &source.app_name)
    {
        out.push(format!(
            "warning: app_name: source-config says {} but package.json bin exposes {}",
            py_repr(&source.app_name),
            format_py_list(&found.cli_names)
        ));
    }
    let owner = found.owner.as_deref().unwrap_or(&source.owner);
    let repo = found.repo_name.as_deref().unwrap_or(&source.repo_name);
    push_warn(
        &mut out,
        "owner",
        owner,
        found.manifest_owner.as_deref(),
        "package.json repository",
    );
    push_warn(
        &mut out,
        "repo_name",
        repo,
        found.manifest_repo_name.as_deref(),
        "package.json repository",
    );
    out
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use tempfile::TempDir;

    use super::{
        cargo_problems, cargo_proposal, cargo_role_table, cargo_table_hint, cargo_warnings,
        discover, manifest_warnings, mismatches, node_proposal,
    };
    use crate::rebrand::cargo_manifest::CargoFacts;
    use crate::rebrand::identity::Identity;
    use crate::rebrand::languages::Language;
    use crate::rebrand::node_manifest::NodeManifest;
    use crate::rebrand::rules::Rules;
    use crate::rebrand::safety::{git_hardening_args, resolve_target_path, scrubbed_git_env};

    fn canonical_tempdir() -> (TempDir, PathBuf) {
        let td = TempDir::new().expect("tempdir");
        let p = resolve_target_path(Path::new("."), td.path());
        (td, p)
    }

    fn git(repo: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(repo)
            .env_clear()
            .envs(scrubbed_git_env(None, None))
            .args(git_hardening_args())
            .args(args)
            .output()
            .expect("spawn git");
        assert!(out.status.success());
    }

    fn init_repo(dir: &Path) {
        fs::create_dir_all(dir).expect("mkdir");
        git(dir, &["init", "-q", "-b", "main"]);
        git(dir, &["config", "user.name", "Test"]);
        git(dir, &["config", "user.email", "test@example.com"]);
    }

    fn src_id() -> Identity {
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
    fn discover_mismatches_manifest_warnings_and_proposals() {
        let (_td, base) = canonical_tempdir();
        let py_repo = base.join("py");
        init_repo(&py_repo);
        git(
            &py_repo,
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/demolabs/demo-widget.git",
            ],
        );
        fs::create_dir_all(py_repo.join("src/demo_widget")).expect("mkdir");
        fs::write(
            py_repo.join("pyproject.toml"),
            r#"
[project]
name = "demo-widget"
authors = [{ name = "Demo Author", email = "demo@example.com" }]

[project.scripts]
dw = "demo_widget.cli:main"
"#,
        )
        .expect("write pyproject");
        let found = discover(&py_repo, Some(&[Language::Python]), &BTreeSet::new()).expect("disc");
        assert_eq!(found.layout.as_deref(), Some("src"));
        assert_eq!(found.source_kind.as_deref(), Some("python"));
        assert!(mismatches(&src_id(), &found).is_empty());

        let mut wrong = src_id();
        wrong.owner = "other".to_owned();
        wrong.app_name = "other_cli".to_owned();
        let probs = mismatches(&wrong, &found);
        assert_eq!(probs.len(), 2);

        // Node discovery, node_proposal, and manifest_warnings.
        let node_repo = base.join("node");
        init_repo(&node_repo);
        fs::write(
            node_repo.join("package.json"),
            r#"{
  "name": "@demolabs/demo-widget",
  "author": "Other Dev <other@example.com>",
  "bin": { "demo-cli": "bin/cli.js" },
  "repository": "https://github.com/otherorg/other-repo.git"
}"#,
        )
        .expect("write pkg");
        let nfound = discover(&node_repo, Some(&[Language::Node]), &BTreeSet::new())
            .expect("node discovery");
        assert!(nfound.node_checked);
        let mut nsrc = src_id();
        nsrc.npm_name = Some("@wrong/pkg".to_owned());
        nsrc.cli_name = Some("wrong-cli".to_owned());
        assert_eq!(mismatches(&nsrc, &nfound).len(), 2);
        let warns = manifest_warnings(&src_id(), &nfound);
        assert!(warns.len() >= 4);

        let mf = NodeManifest {
            name: Some("@acme/my-tool".to_owned()),
            author: Some("Alice".to_owned()),
            email: Some("a@b.co".to_owned()),
            bins: vec!["my-tool".to_owned()],
            named_bins: vec!["my-tool".to_owned()],
            owner: Some("acme".to_owned()),
            repo_name: Some("my-tool".to_owned()),
            dependency_names: Vec::new(),
        };
        let prop = node_proposal(&mf, Some("acme"), Some("my-tool"));
        assert_eq!(prop["app_name"].as_deref(), Some("my_tool"));
        assert_eq!(prop["cli_name"].as_deref(), Some("my-tool"));
        assert_eq!(prop["npm_name"].as_deref(), Some("@acme/my-tool"));
    }

    #[test]
    fn cargo_discovery_role_table_hint_problems_and_warnings() {
        let facts = CargoFacts {
            primary: Some("demo-widget".to_owned()),
            packages: vec!["demo-widget".to_owned(), "demo-core".to_owned()],
            names: vec![
                "_bad_upper".to_owned(),
                "demo-widget".to_owned(),
                "demo_widget".to_owned(),
                "demo-core".to_owned(),
            ],
            bins: vec!["dw-bin".to_owned()],
            author: Some("Demo".to_owned()),
            email: Some("demo@example.com".to_owned()),
            repository: Some("git@github.com:demolabs/demo-widget.git".to_owned()),
            external_dependencies: Vec::new(),
        };
        let roles = cargo_role_table(&facts);
        assert_eq!(roles["demo_widget"], "demo-widget");
        assert!(cargo_table_hint(&facts).contains("cannot represent"));
        let good_facts = CargoFacts {
            names: vec!["demo-core".to_owned(), "demo-widget".to_owned()],
            ..facts
        };
        assert!(cargo_table_hint(&good_facts).contains("[identity.cargo_names]"));
        let cprop = cargo_proposal(&good_facts, None, None);
        assert_eq!(cprop["owner"].as_deref(), Some("demolabs"));
        assert_eq!(cprop["app_name"].as_deref(), Some("dw_bin"));

        // Real Rust target for cargo_problems + cargo_warnings.
        let (_td, base) = canonical_tempdir();
        let rs_repo = base.join("rs");
        init_repo(&rs_repo);
        fs::create_dir_all(rs_repo.join("src")).expect("mkdir");
        fs::write(
            rs_repo.join("Cargo.toml"),
            r#"
[package]
name = "demo-widget"
version = "0.1.0"
edition = "2021"

[dependencies]
serde = "1"
"#,
        )
        .expect("write cargo");
        fs::write(rs_repo.join("src/lib.rs"), "pub fn f() {}\n").expect("lib");
        fs::write(rs_repo.join("Cargo.lock"), "# lock\n").expect("lock");
        git(&rs_repo, &["add", "-A"]);
        git(&rs_repo, &["commit", "-q", "-m", "init"]);

        let found = discover(&rs_repo, Some(&[Language::Rust]), &BTreeSet::new()).expect("rdisc");
        assert_eq!(found.source_kind.as_deref(), Some("cargo"));
        assert!(found.cargo.is_some());

        // Table-less unrelated/kept warning + keyword refusal.
        let mut rules = Rules::default();
        rules.keep_names.push("demo-widget".to_owned());
        let cwarns = cargo_warnings(&rs_repo, &src_id(), &rules, None).expect("warns");
        assert_eq!(cwarns.len(), 1);
        assert!(cwarns[0].contains("keep_names"));

        let mut kw_dst = src_id();
        kw_dst.package_name = "match_pkg".to_owned();
        kw_dst.repo_name = "match".to_owned();
        let mut src_with_table = src_id();
        src_with_table
            .cargo_names
            .insert("root".to_owned(), "demo_widget".to_owned());
        src_with_table
            .cargo_names
            .insert("missing".to_owned(), "ghost-crate".to_owned());
        src_with_table
            .cargo_names
            .insert("ext".to_owned(), "serde".to_owned());
        let mut dst_with_table = src_id();
        dst_with_table.package_name = "acme_tool".to_owned();
        dst_with_table.repo_name = "acme-tool".to_owned();
        dst_with_table.app_name = "at".to_owned();
        dst_with_table
            .cargo_names
            .insert("root".to_owned(), "acme-tool".to_owned());
        dst_with_table
            .cargo_names
            .insert("missing".to_owned(), "acme-ghost".to_owned());
        dst_with_table
            .cargo_names
            .insert("ext".to_owned(), "acme-ext".to_owned());
        let probs = cargo_problems(
            &rs_repo,
            &src_with_table,
            Some(&dst_with_table),
            &Rules::default(),
        )
        .expect("probs");
        assert!(probs.iter().any(|p| p.contains("Cargo.lock")));
        assert!(
            probs
                .iter()
                .any(|p| p.contains("no Cargo manifest contains"))
        );
        assert!(probs.iter().any(|p| p.contains("non-local dependency")));
        assert!(probs.iter().any(|p| p.contains("with a hyphen")));
    }

    #[test]
    fn discovery_covers_flat_layout_invalid_toml_node_proposals_and_cargo_edge_cases() {
        let (_td, base) = canonical_tempdir();

        // Auto-detected flat Python layout + missing layout mismatch + invalid pyproject.toml.
        let flat = base.join("flat_py");
        init_repo(&flat);
        fs::create_dir_all(flat.join("demo_widget")).expect("mkdir");
        fs::write(
            flat.join("pyproject.toml"),
            "[project]\nname = \"demo-widget\"\n",
        )
        .expect("pyproject");
        let f_flat = discover(&flat, None, &BTreeSet::new()).expect("auto flat");
        assert_eq!(f_flat.layout.as_deref(), Some("flat"));
        assert!(manifest_warnings(&src_id(), &f_flat).is_empty());

        fs::remove_dir_all(flat.join("demo_widget")).expect("rm");
        let f_nolayout = discover(&flat, None, &BTreeSet::new()).expect("no layout");
        assert!(f_nolayout.layout.is_none());
        assert!(
            mismatches(&src_id(), &f_nolayout)
                .iter()
                .any(|m| m.contains("neither src/demo_widget/ nor demo_widget/ exists"))
        );

        fs::write(flat.join("pyproject.toml"), "not = [valid toml").expect("bad toml");
        assert!(discover(&flat, Some(&[Language::Python]), &BTreeSet::new()).is_err());

        // Auto-detect Node when languages = None + node_proposal branches.
        let n_auto = base.join("node_auto");
        init_repo(&n_auto);
        fs::write(
            n_auto.join("package.json"),
            r#"{"name": "demo-widget", "bin": {"other-bin": "b.js"}}"#,
        )
        .expect("pkg");
        let nf = discover(&n_auto, None, &BTreeSet::new()).expect("auto node");
        assert_eq!(nf.source_kind.as_deref(), Some("node"));
        assert!(
            manifest_warnings(&src_id(), &nf)
                .iter()
                .any(|w| w.contains("warning: app_name:"))
        );

        let mf_ident = NodeManifest {
            name: Some("my_tool".to_owned()),
            author: None,
            email: None,
            bins: vec!["my_tool".to_owned()],
            named_bins: vec!["my_tool".to_owned()],
            owner: None,
            repo_name: None,
            dependency_names: Vec::new(),
        };
        let p_ident = node_proposal(&mf_ident, Some("acme"), Some("my-tool"));
        assert_eq!(p_ident["app_name"].as_deref(), Some("my_tool"));
        assert!(p_ident["npm_name"].is_none());

        let mf_str_bin = NodeManifest {
            name: Some("my-tool".to_owned()),
            author: None,
            email: None,
            bins: vec!["my-tool".to_owned()],
            named_bins: Vec::new(),
            owner: None,
            repo_name: None,
            dependency_names: Vec::new(),
        };
        let p_str = node_proposal(&mf_str_bin, Some("acme"), Some("my-tool"));
        assert_eq!(p_str["app_name"].as_deref(), Some("my_tool"));
        assert!(p_str["cli_name"].is_none());
        assert!(p_str["npm_name"].is_none());

        let mf_other = NodeManifest {
            name: Some("123tool".to_owned()),
            author: None,
            email: None,
            bins: vec!["123tool".to_owned()],
            named_bins: Vec::new(),
            owner: None,
            repo_name: None,
            dependency_names: Vec::new(),
        };
        assert_eq!(
            node_proposal(&mf_other, None, None)["app_name"].as_deref(),
            Some("123tool")
        );

        // cargo_role_table duplicate suffix disambiguation + cargo_proposal fallback to package_name.
        let dup_facts = CargoFacts {
            primary: Some("demo-widget".to_owned()),
            packages: vec!["_dup".to_owned(), "__dup".to_owned()],
            names: vec!["_dup".to_owned(), "__dup".to_owned()],
            bins: Vec::new(),
            author: None,
            email: None,
            repository: None,
            external_dependencies: Vec::new(),
        };
        let dup_roles = cargo_role_table(&dup_facts);
        assert_eq!(dup_roles.get("dup").map(String::as_str), Some("_dup"));
        assert_eq!(dup_roles.get("dup_2").map(String::as_str), Some("__dup"));
        let prop_nobin = cargo_proposal(&dup_facts, Some("own"), Some("rep"));
        assert_eq!(prop_nobin["app_name"].as_deref(), Some("demo_widget"));

        // Table-less cargo_problems: dest=None, keyword refusal, broken rewrite, consistent rewrite,
        // unrelated warning, tabled undeclared + unloadable + dest collision + clean lockfile.
        let rs = base.join("rs_edges");
        init_repo(&rs);
        fs::create_dir_all(rs.join("src")).expect("mk");
        fs::write(
            rs.join("Cargo.toml"),
            r#"
[package]
name = "demo-widget"
version = "0.1.0"
edition = "2021"

[dependencies]
serde = "1"
"#,
        )
        .expect("cargo");
        fs::write(rs.join("src/lib.rs"), "pub use demo_widget::f;\n").expect("lib");
        git(&rs, &["add", "-A"]);
        git(&rs, &["commit", "-q", "-m", "init"]);

        // Table-less dest = None -> empty.
        assert!(
            cargo_problems(&rs, &src_id(), None, &Rules::default())
                .expect("none")
                .is_empty()
        );

        // Rust keyword refusal when rewriting demo-widget -> match.
        let mut kw_dst = src_id();
        kw_dst.package_name = "match".to_owned();
        kw_dst.repo_name = "match".to_owned();
        let kw_probs =
            cargo_problems(&rs, &src_id(), Some(&kw_dst), &Rules::default()).expect("kw");
        assert!(kw_probs.iter().any(|p| p.contains("Rust keyword")));

        // Table-less broken rewrite: package_name changes (demo_widget -> acme_tool) while repo_name
        // stays demo-widget, so demo-widget stays demo-widget while ident demo_widget rewrites!
        let mut split_dst = src_id();
        split_dst.package_name = "acme_tool".to_owned();
        let broken_probs =
            cargo_problems(&rs, &src_id(), Some(&split_dst), &Rules::default()).expect("broken");
        assert!(broken_probs.iter().any(|p| p.contains("inconsistently")));

        // Table-less broken rewrite where name changes to non-matching ident (identifier_on_surface).
        let mut diff_dst = src_id();
        diff_dst.package_name = "acme_tool".to_owned();
        diff_dst.repo_name = "other-name".to_owned();
        let diff_probs =
            cargo_problems(&rs, &src_id(), Some(&diff_dst), &Rules::default()).expect("diff");
        assert!(diff_probs.iter().any(|p| p.contains("inconsistently")));

        // Table-less consistent rewrite -> no problems.
        let mut ok_dst = src_id();
        ok_dst.package_name = "acme_tool".to_owned();
        ok_dst.repo_name = "acme-tool".to_owned();
        assert!(
            cargo_problems(&rs, &src_id(), Some(&ok_dst), &Rules::default())
                .expect("ok")
                .is_empty()
        );

        // Table-less unrelated cargo_warnings (when source identity doesn't mention demo-widget).
        let mut unrelated_src = src_id();
        unrelated_src.package_name = "other_pkg".to_owned();
        unrelated_src.repo_name = "other-pkg".to_owned();
        let uwarns = cargo_warnings(&rs, &unrelated_src, &Rules::default(), None).expect("uw");
        assert!(uwarns.iter().any(|w| w.contains("unrelated")));

        // Tabled cargo_warnings returns empty.
        let mut tabled_src = src_id();
        tabled_src
            .cargo_names
            .insert("root".to_owned(), "demo-widget".to_owned());
        assert!(
            cargo_warnings(&rs, &tabled_src, &Rules::default(), None)
                .expect("tw")
                .is_empty()
        );

        // Tabled cargo_problems: destination collides with external dep `serde`.
        let mut col_dst = ok_dst.clone();
        col_dst
            .cargo_names
            .insert("root".to_owned(), "serde".to_owned());
        let col_probs =
            cargo_problems(&rs, &tabled_src, Some(&col_dst), &Rules::default()).expect("col");
        assert!(
            col_probs
                .iter()
                .any(|p| p.contains("same name as a destination crate"))
        );

        // Tabled clean path with declared Cargo.lock regeneration -> no problems.
        let mut clean_dst = ok_dst;
        clean_dst
            .cargo_names
            .insert("root".to_owned(), "acme-tool".to_owned());
        let mut regen_rules = Rules::default();
        regen_rules
            .regenerate
            .push(crate::rebrand::rules::RegenerateRule {
                raw_dir: None,
                file: "Cargo.lock".to_owned(),
                command: vec!["cargo".to_owned(), "generate-lockfile".to_owned()],
                reason: "r".to_owned(),
                env: Vec::new(),
                scan: crate::rebrand::rules::RegenerateScanMode::Strict,
                verify_exempt: false,
            });
        assert!(
            cargo_problems(&rs, &tabled_src, Some(&clean_dst), &regen_rules)
                .expect("clean tabled")
                .is_empty()
        );

        // Tabled undeclared crate (including unloadable `_bad` crate name).
        let rs_und = base.join("rs_undeclared");
        init_repo(&rs_und);
        fs::create_dir_all(rs_und.join("src")).expect("mk");
        fs::write(
            rs_und.join("Cargo.toml"),
            "[package]\nname = \"demo-widget\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[[bin]]\nname = \"_\"\npath = \"src/main.rs\"\n",
        )
        .expect("cargo");
        fs::write(rs_und.join("src/main.rs"), "fn main() {}\n").expect("main");
        git(&rs_und, &["add", "-A"]);
        git(&rs_und, &["commit", "-q", "-m", "init"]);
        let und_probs = cargo_problems(&rs_und, &tabled_src, None, &Rules::default()).expect("und");
        assert!(
            und_probs
                .iter()
                .any(|p| p.contains("not source cargo_names"))
        );
        assert!(und_probs.iter().any(|p| p.contains("cannot represent")));
    }
}
