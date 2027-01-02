//! Read identity-bearing facts and declared paths from Cargo workspace/package manifests.
//!
//! Ported from `template_press.rebrand.cargo_manifest`. Every manifest is read no-follow as
//! regular UTF-8 and every workspace member is checked for containment before reading.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Seek};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use toml::{Table, Value};

use super::identity::ValidationError;
use super::pathing::{fnmatch_case, posix_normpath};
use super::safety::{
    assert_under_root, is_regular_lstat, read_regular_nofollow, resolve_path_non_strict,
};

pub(super) struct PackageTargets {
    pub(super) roots: Vec<String>,
    pub(super) bins: Vec<String>,
    pub(super) edition: String,
}

pub(super) fn relative(root: &Path, raw: &str) -> Option<String> {
    let rel = Path::new(raw).strip_prefix(root).ok()?;
    if rel
        .components()
        .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return None;
    }
    Some(rel.to_str()?.replace('\\', "/"))
}

/// Query Cargo without building or resolving dependencies. The temporary file
/// keeps a full pipe from blocking the timeout. Only accept in-tree packages.
pub(super) fn metadata(target: &Path, manifest: &str) -> Option<BTreeMap<String, PackageTargets>> {
    let root = super::safety::canonicalize_clean(target).ok()?;
    let path = root.join(manifest);
    if assert_under_root(&path, &root).is_err() || !is_regular_lstat(&path) {
        return None;
    }
    let mut output = tempfile::tempfile().ok()?;
    let mut cmd = Command::new("cargo");
    cmd.env_clear();
    for key in [
        "PATH",
        "HOME",
        "USERPROFILE",
        "SystemRoot",
        "RUSTUP_HOME",
        "RUSTUP_TOOLCHAIN",
        "CARGO_HOME",
        "TMPDIR",
        "TEMP",
        "TMP",
    ] {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    let mut child = cmd
        .current_dir(&root)
        .env("CARGO_NET_OFFLINE", "true")
        .env("CARGO_TERM_COLOR", "never")
        .env("RUSTUP_AUTO_INSTALL", "0")
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--offline",
            "--manifest-path",
        ])
        .arg(path)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(output.try_clone().ok()?)
        .spawn()
        .ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return None,
            Ok(None) if start.elapsed() < Duration::from_secs(10) => {
                std::thread::sleep(Duration::from_millis(10))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    output.rewind().ok()?;
    let json: serde_json::Value = serde_json::from_reader(output.take(16 * 1024 * 1024)).ok()?;
    relative(&root, json.get("workspace_root")?.as_str()?)?;
    let mut all = BTreeMap::new();
    for pkg in json.get("packages")?.as_array()? {
        let key = relative(&root, pkg.get("manifest_path")?.as_str()?)?;
        let roots = pkg
            .get("targets")?
            .as_array()?
            .iter()
            .map(|item| relative(&root, item.get("src_path")?.as_str()?))
            .collect::<Option<Vec<_>>>()?;
        let bins = pkg
            .get("targets")?
            .as_array()?
            .iter()
            .filter(|t| {
                t.get("kind")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|kinds| kinds.iter().any(|k| k == "bin"))
            })
            .map(|t| Some(t.get("name")?.as_str()?.to_owned()))
            .collect::<Option<Vec<_>>>()?;
        let edition = pkg.get("edition")?.as_str()?.to_owned();
        all.insert(
            key,
            PackageTargets {
                roots,
                bins,
                edition,
            },
        );
    }
    Some(all)
}

const MANIFEST: &str = "Cargo.toml";
const DEPENDENCY_SECTIONS: &[&str] = &[
    "dependencies",
    "dev-dependencies",
    "build-dependencies",
    "dev_dependencies",
    "build_dependencies",
];
const TARGET_SECTIONS: &[(&str, &str)] = &[
    ("bin", "src/bin"),
    ("test", "tests"),
    ("example", "examples"),
    ("bench", "benches"),
];
const AUTHOR_MAX_CHARS: usize = 1024;

/// Identity-bearing facts collected from a root `Cargo.toml` and its workspace members.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CargoFacts {
    /// Sorted unique union of package, `[lib]`, and binary names.
    pub names: Vec<String>,
    /// Package names in manifest discovery order.
    pub packages: Vec<String>,
    /// Sorted unique binary names across all workspace packages.
    pub bins: Vec<String>,
    /// Root package name, or `None` for a virtual workspace manifest.
    pub primary: Option<String>,
    /// First parsed author name.
    pub author: Option<String>,
    /// First parsed author email.
    pub email: Option<String>,
    /// First parsed repository URL.
    pub repository: Option<String>,
    /// Sorted unique resolved external (non-local) dependency crate names.
    pub external_dependencies: Vec<String>,
}

/// Kind of path string declared inside a Cargo manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeclaredPathKind {
    /// `[workspace] members` or `default-members`.
    Member,
    /// `[workspace] exclude` (literal prefix, never a glob).
    Exclude,
    /// `path = "..."` in a dependency / patch / replace table.
    Dependency,
    /// `[lib]` / `[[bin]]` / `[[test]]` / `[[example]]` / `[[bench]]` path.
    Target,
    /// `[package] build = "..."`.
    Build,
    /// `[package] workspace = "..."`.
    Workspace,
}

/// One path string declared in a Cargo manifest, relative to that manifest's directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredPath {
    /// Category of declaration.
    pub kind: DeclaredPathKind,
    /// Human-readable declaration key for diagnostics.
    pub key: String,
    /// Declared relative path string.
    pub value: String,
}

impl DeclaredPath {
    /// Whether this declared path is a workspace member glob pattern.
    #[must_use]
    pub fn is_glob(&self) -> bool {
        self.kind == DeclaredPathKind::Member && has_glob_chars(&self.value)
    }
}

pub(super) fn has_glob_chars(pattern: &str) -> bool {
    pattern.contains(['*', '?', '['])
}

fn as_table(val: Option<&Value>) -> Option<&Table> {
    val.and_then(Value::as_table)
}

fn opt_text(val: Option<&Value>) -> Option<String> {
    let trimmed = val?.as_str()?.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

pub(super) fn string_list(val: Option<&Value>) -> Vec<String> {
    let Some(items) = val.and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

fn load_manifest(path: &Path) -> Result<Table, ValidationError> {
    let bytes = read_regular_nofollow(path).map_err(|err| {
        ValidationError::new(format!(
            "cannot read Cargo manifest {}: {err}",
            path.display()
        ))
    })?;
    let raw = std::str::from_utf8(&bytes).map_err(|err| {
        ValidationError::new(format!(
            "cannot read Cargo manifest {}: {err}",
            path.display()
        ))
    })?;
    let value: Value = toml::from_str(raw).map_err(|err| {
        ValidationError::new(format!(
            "cannot read Cargo manifest {}: {err}",
            path.display()
        ))
    })?;
    match value {
        Value::Table(tbl) => Ok(tbl),
        _ => Err(ValidationError::new(format!(
            "cannot read Cargo manifest {}: top level must be a table",
            path.display()
        ))),
    }
}

pub(super) fn is_inherited(val: Option<&Value>) -> bool {
    as_table(val)
        .and_then(|t| t.get("workspace"))
        .and_then(Value::as_bool)
        == Some(true)
}

fn inherited_or_own<'a>(
    package: &'a Table,
    workspace_package: Option<&'a Table>,
    key: &str,
) -> Option<&'a Value> {
    let val = package.get(key);
    if is_inherited(val) {
        workspace_package.and_then(|ws| ws.get(key))
    } else {
        val
    }
}

fn within_prefix(key: &str, prefix: &str) -> bool {
    prefix == "."
        || key == prefix
        || (key.starts_with(prefix) && key.as_bytes().get(prefix.len()) == Some(&b'/'))
}

fn relative_pattern(pattern: &str) -> Result<&str, ValidationError> {
    if pattern.is_empty() || Path::new(pattern).is_absolute() || pattern.starts_with('/') {
        return Err(ValidationError::new(format!(
            "workspace member pattern must be relative: {pattern:?}"
        )));
    }
    Ok(pattern)
}

pub(super) fn rel_posix(path: &Path, root: &Path) -> String {
    if let Ok(rel) = path.strip_prefix(root) {
        let s = rel
            .components()
            .filter_map(|c| match c {
                Component::Normal(p) => Some(p.to_string_lossy().into_owned()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("/");
        return if s.is_empty() { ".".to_owned() } else { s };
    }
    // Compute relative path with leading `..` components when outside `root`.
    let root_comps: Vec<Component<'_>> = root.components().collect();
    let path_comps: Vec<Component<'_>> = path.components().collect();
    let common = root_comps
        .iter()
        .zip(path_comps.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let mut parts: Vec<String> = vec!["..".to_owned(); root_comps.len().saturating_sub(common)];
    for comp in &path_comps[common..] {
        if let Component::Normal(p) = comp {
            parts.push(p.to_string_lossy().into_owned());
        }
    }
    if parts.is_empty() {
        ".".to_owned()
    } else {
        parts.join("/")
    }
}

pub(super) fn normalize_joined_path(base: &Path, rel: &str) -> PathBuf {
    let combined = base.join(rel);
    let mut stack: Vec<Component<'_>> = Vec::new();
    for comp in combined.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => match stack.last() {
                Some(Component::Normal(_)) => {
                    stack.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => stack.push(comp),
            },
            other => stack.push(other),
        }
    }
    let mut out = PathBuf::new();
    for comp in stack {
        out.push(comp.as_os_str());
    }
    out
}

pub(super) fn is_excluded(key: &str, workspace: &Table) -> Result<bool, ValidationError> {
    let mut excluded = false;
    for pattern in string_list(workspace.get("exclude")) {
        let pat = relative_pattern(&pattern)?;
        if within_prefix(key, &posix_normpath(pat)) {
            excluded = true;
            break;
        }
    }
    if !excluded {
        return Ok(false);
    }
    for pattern in string_list(workspace.get("members")) {
        if within_prefix(key, &posix_normpath(&pattern)) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn expand_glob_dirs(root: &Path, pattern: &str) -> Vec<PathBuf> {
    let mut found = expand_glob(root, pattern);
    found.retain(|path| path.is_dir());
    found
}

/// The files and folders that `pattern` matches.
pub(super) fn expand_glob(root: &Path, pattern: &str) -> Vec<PathBuf> {
    let segs: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let mut current = vec![root.to_path_buf()];
    for seg in segs {
        let mut next = Vec::new();
        if seg == "**" {
            // Collect current plus all nested subdirectories recursively (without following symlinks).
            let mut stack = current.clone();
            let mut visited = BTreeSet::new();
            while let Some(dir) = stack.pop() {
                if !visited.insert(dir.clone()) {
                    continue;
                }
                next.push(dir.clone());
                if let Ok(rd) = fs::read_dir(&dir) {
                    for entry in rd.flatten() {
                        if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                            stack.push(entry.path());
                        }
                    }
                }
            }
        } else if !has_glob_chars(seg) {
            for dir in current {
                let candidate = dir.join(seg);
                if candidate.exists() {
                    next.push(candidate);
                }
            }
        } else {
            for dir in current {
                if let Ok(rd) = fs::read_dir(&dir) {
                    for entry in rd.flatten() {
                        let name = entry.file_name();
                        let name_str = name.to_string_lossy();
                        if fnmatch_case(&name_str, seg) {
                            next.push(entry.path());
                        }
                    }
                }
            }
        }
        current = next;
    }
    current.sort();
    current.dedup();
    current
}

fn expand_member_pattern(root: &Path, pattern: &str) -> Result<Vec<PathBuf>, ValidationError> {
    relative_pattern(pattern)?;
    if !has_glob_chars(pattern) {
        let literal = normalize_joined_path(root, pattern);
        if !literal.is_dir() {
            return Err(ValidationError::new(format!(
                "{MANIFEST}: workspace member is not a directory: {pattern:?}"
            )));
        }
        return Ok(vec![literal]);
    }
    Ok(expand_glob_dirs(root, pattern))
}

fn member_dirs(root: &Path, workspace: &Table) -> Result<Vec<PathBuf>, ValidationError> {
    let mut seen = BTreeSet::new();
    let mut ordered = Vec::new();
    for pattern in string_list(workspace.get("members")) {
        for directory in expand_member_pattern(root, &pattern)? {
            let key = rel_posix(&directory, root);
            if !is_excluded(&key, workspace)? && seen.insert(key) {
                ordered.push(directory);
            }
        }
    }
    Ok(ordered)
}

fn load_member_manifest(root: &Path, directory: &Path) -> Result<Table, ValidationError> {
    let manifest = directory.join(MANIFEST);
    assert_under_root(directory, root)
        .and_then(|()| assert_under_root(&manifest, root))
        .map_err(|err| ValidationError::new(format!("workspace member outside the root: {err}")))?;
    load_manifest(&manifest)
}

fn through_symlink(root: &Path, directory: &Path) -> bool {
    assert_under_root(&directory.join(MANIFEST), root).is_err()
}

fn bin_entries(data: &Table) -> Vec<&Table> {
    data.get("bin")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_table).collect())
        .unwrap_or_default()
}

fn claimed_bin_paths(entries: &[&Table]) -> BTreeSet<String> {
    entries
        .iter()
        .filter_map(|e| e.get("path").and_then(Value::as_str))
        .map(posix_normpath)
        .collect()
}

fn auto_bins(directory: &Path, claimed: &BTreeSet<String>) -> Vec<String> {
    let bin_dir = directory.join("src").join("bin");
    let Ok(rd) = fs::read_dir(&bin_dir) else {
        return Vec::new();
    };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(fs::DirEntry::file_name);

    let mut stems = Vec::new();
    for entry in entries {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.starts_with('.') {
            continue;
        }
        if ft.is_file() {
            if let Some(stem) = name_str.strip_suffix(".rs") {
                let rel = format!("src/bin/{name_str}");
                if !claimed.contains(&rel) {
                    stems.push(stem.to_owned());
                }
            }
        } else if ft.is_dir() {
            let main_rs = entry.path().join("main.rs");
            let rel = format!("src/bin/{name_str}/main.rs");
            if main_rs.is_file() && !claimed.contains(&rel) {
                stems.push(name_str.to_owned());
            }
        }
    }
    stems
}

pub(super) fn edition<'a>(pkg: &'a Table, ws: Option<&'a Table>) -> &'a str {
    match pkg.get("edition") {
        Some(Value::String(e)) => e,
        Some(Value::Table(t)) if t.get("workspace").and_then(Value::as_bool) == Some(true) => ws
            .and_then(|w| w.get("edition"))
            .and_then(Value::as_str)
            .unwrap_or("2015"),
        _ => "2015",
    }
}

pub(super) fn auto_enabled(
    data: &Table,
    pkg: &Table,
    section: &str,
    flag: &str,
    edition: &str,
) -> bool {
    pkg.get(flag)
        .and_then(Value::as_bool)
        .unwrap_or_else(|| edition != "2015" || !data.get(section).is_some_and(Value::is_array))
}

fn package_bins(
    directory: &Path,
    data: &Table,
    package: &Table,
    pkg_name: &str,
    ws: Option<&Table>,
) -> Vec<String> {
    let entries = bin_entries(data);
    let mut bins: Vec<String> = entries
        .iter()
        .filter_map(|e| opt_text(e.get("name")))
        .collect();
    let claimed = claimed_bin_paths(&entries);
    if auto_enabled(data, package, "bin", "autobins", edition(package, ws)) {
        let main_path = directory.join("src").join("main.rs");
        if is_regular_lstat(&main_path) && !claimed.contains("src/main.rs") {
            bins.push(pkg_name.to_owned());
        }
        bins.extend(auto_bins(directory, &claimed));
    }
    bins
}

/// `(name, rel_path)` of each auto-discovered `src/bin` binary under `directory`.
#[must_use]
pub fn auto_discovered_bins(directory: &Path, data: &Table) -> Vec<(String, String)> {
    let Some(package) = as_table(data.get("package").or_else(|| data.get("project"))) else {
        return Vec::new();
    };
    if !auto_enabled(data, package, "bin", "autobins", edition(package, None)) {
        return Vec::new();
    }
    let claimed = claimed_bin_paths(&bin_entries(data));
    auto_bins(directory, &claimed)
        .into_iter()
        .map(|stem| {
            let file = format!("src/bin/{stem}.rs");
            let rel = if directory.join(&file).is_file() {
                file
            } else {
                format!("src/bin/{stem}")
            };
            (stem, rel)
        })
        .collect()
}

fn parse_author(raw: Option<&Value>) -> (Option<String>, Option<String>) {
    let Some(entries) = raw.and_then(Value::as_array) else {
        return (None, None);
    };
    let Some(first) = entries.iter().find_map(Value::as_str) else {
        return (None, None);
    };
    if first.chars().count() > AUTHOR_MAX_CHARS {
        return (None, None);
    }
    let (name_part, email_part) = match first.split_once('<') {
        Some((n, rest)) => (n, Some(rest.split_once('>').map_or(rest, |(e, _)| e))),
        None => (first, None),
    };
    let name = {
        let t = name_part.trim();
        (!t.is_empty()).then(|| t.to_owned())
    };
    let email = email_part.and_then(|e| {
        let t = e.trim();
        (!t.is_empty()).then(|| t.to_owned())
    });
    (name, email)
}

pub(super) fn dependency_tables(data: &Table) -> Vec<&Table> {
    let mut tables = Vec::new();
    for section in DEPENDENCY_SECTIONS {
        if let Some(tbl) = as_table(data.get(*section)) {
            tables.push(tbl);
        }
    }
    if let Some(targets) = as_table(data.get("target")) {
        for target_entry in targets.values() {
            if let Some(target_tbl) = target_entry.as_table() {
                for section in DEPENDENCY_SECTIONS {
                    if let Some(tbl) = as_table(target_tbl.get(*section)) {
                        tables.push(tbl);
                    }
                }
            }
        }
    }
    tables
}

fn resolved_dependency(key: &str, spec: &Value, workspace_deps: Option<&Table>) -> Option<String> {
    if spec.is_str() {
        return Some(key.to_owned());
    }
    let tbl = spec.as_table()?;
    if tbl.contains_key("path") {
        return None;
    }
    if tbl.get("workspace").and_then(Value::as_bool) == Some(true) {
        let inherited = workspace_deps?.get(key)?;
        return resolved_dependency(key, inherited, None);
    }
    Some(opt_text(tbl.get("package")).unwrap_or_else(|| key.to_owned()))
}

fn external_dependencies(manifests: &[&Table], workspace_deps: Option<&Table>) -> Vec<String> {
    let mut resolved = BTreeSet::new();
    if let Some(ws_deps) = workspace_deps {
        for (key, spec) in ws_deps {
            if let Some(name) = resolved_dependency(key, spec, workspace_deps) {
                resolved.insert(name);
            }
        }
    }
    for data in manifests {
        for table in dependency_tables(data) {
            for (key, spec) in table {
                if let Some(name) = resolved_dependency(key, spec, workspace_deps) {
                    resolved.insert(name);
                }
            }
        }
    }
    resolved.into_iter().collect()
}

fn path_dependency_dirs(
    directory: &Path,
    data: &Table,
    workspace_deps: Option<&Table>,
    root: &Path,
) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for table in dependency_tables(data) {
        for (key, spec) in table {
            let Some(mut entry) = spec.as_table() else {
                continue;
            };
            let mut base = directory;
            if entry.get("workspace").and_then(Value::as_bool) == Some(true) {
                base = root;
                let Some(inherited) = workspace_deps
                    .and_then(|ws| ws.get(key))
                    .and_then(Value::as_table)
                else {
                    continue;
                };
                entry = inherited;
            }
            if let Some(path_str) = entry.get("path").and_then(Value::as_str) {
                found.push(normalize_joined_path(base, path_str));
            }
        }
    }
    found
}

fn workspace_manifests(
    root: &Path,
    root_data: Table,
) -> Result<Vec<(PathBuf, Table)>, ValidationError> {
    let has_workspace = root_data.contains_key("workspace");
    let workspace = as_table(root_data.get("workspace"))
        .cloned()
        .unwrap_or_default();
    let workspace_deps = as_table(workspace.get("dependencies")).cloned();

    let mut manifests = vec![(root.to_path_buf(), root_data)];
    let mut seen = BTreeSet::from([".".to_owned()]);

    for directory in member_dirs(root, &workspace)? {
        let key = rel_posix(&directory, root);
        if seen.insert(key) {
            let manifest = load_member_manifest(root, &directory)?;
            manifests.push((directory, manifest));
        }
    }

    if !has_workspace {
        return Ok(manifests);
    }

    let mut index = 0;
    while index < manifests.len() {
        let dep_dirs = path_dependency_dirs(
            &manifests[index].0,
            &manifests[index].1,
            workspace_deps.as_ref(),
            root,
        );
        index += 1;
        for dependency in dep_dirs {
            let key = rel_posix(&dependency, root);
            if seen.contains(&key)
                || key == ".."
                || key.starts_with("../")
                || is_excluded(&key, &workspace)?
                || fs::symlink_metadata(dependency.join(MANIFEST)).is_err()
            {
                continue;
            }
            seen.insert(key);
            let manifest = load_member_manifest(root, &dependency)?;
            manifests.push((dependency, manifest));
        }
    }
    Ok(manifests)
}

fn declared_dependency_paths(data: &Table) -> Vec<DeclaredPath> {
    let mut tables = dependency_tables(data);
    if let Some(ws_deps) =
        as_table(data.get("workspace")).and_then(|w| as_table(w.get("dependencies")))
    {
        tables.push(ws_deps);
    }
    if let Some(patch) = as_table(data.get("patch")) {
        for entry in patch.values() {
            if let Some(tbl) = entry.as_table() {
                tables.push(tbl);
            }
        }
    }
    if let Some(replace) = as_table(data.get("replace")) {
        tables.push(replace);
    }

    let mut out = Vec::new();
    for table in tables {
        for (key, spec) in table {
            if let Some(path) = spec
                .as_table()
                .and_then(|t| t.get("path"))
                .and_then(Value::as_str)
            {
                out.push(DeclaredPath {
                    kind: DeclaredPathKind::Dependency,
                    key: format!("dependency '{key}' path"),
                    value: path.to_owned(),
                });
            }
        }
    }
    out
}

/// Every declared path inside one parsed Cargo manifest in stable order.
#[must_use]
pub fn declared_cargo_paths(data: &Table) -> Vec<DeclaredPath> {
    let mut found = Vec::new();
    if let Some(workspace) = as_table(data.get("workspace")) {
        for key in ["members", "default-members"] {
            for item in string_list(workspace.get(key)) {
                found.push(DeclaredPath {
                    kind: DeclaredPathKind::Member,
                    key: format!("workspace {key}"),
                    value: item,
                });
            }
        }
        for item in string_list(workspace.get("exclude")) {
            found.push(DeclaredPath {
                kind: DeclaredPathKind::Exclude,
                key: "workspace exclude".to_owned(),
                value: item,
            });
        }
    }
    found.extend(declared_dependency_paths(data));
    if let Some(lib_path) = as_table(data.get("lib"))
        .and_then(|t| t.get("path"))
        .and_then(Value::as_str)
    {
        found.push(DeclaredPath {
            kind: DeclaredPathKind::Target,
            key: "[lib] path".to_owned(),
            value: lib_path.to_owned(),
        });
    }
    for &(section, _) in TARGET_SECTIONS {
        if let Some(entries) = data.get(section).and_then(Value::as_array) {
            for entry in entries {
                if let Some(path) = entry
                    .as_table()
                    .and_then(|t| t.get("path"))
                    .and_then(Value::as_str)
                {
                    found.push(DeclaredPath {
                        kind: DeclaredPathKind::Target,
                        key: format!("[[{section}]] path"),
                        value: path.to_owned(),
                    });
                }
            }
        }
    }
    if let Some(package) = as_table(data.get("package").or_else(|| data.get("project"))) {
        if let Some(build) = package.get("build").and_then(Value::as_str) {
            found.push(DeclaredPath {
                kind: DeclaredPathKind::Build,
                key: "package.build".to_owned(),
                value: build.to_owned(),
            });
        }
        if let Some(ws) = package.get("workspace").and_then(Value::as_str) {
            found.push(DeclaredPath {
                kind: DeclaredPathKind::Workspace,
                key: "package.workspace".to_owned(),
                value: ws.to_owned(),
            });
        }
    }
    found
}

fn unpathed_targets(data: &Table) -> Vec<(&'static str, &'static str, String)> {
    let mut found = Vec::new();
    for &(section, dir) in TARGET_SECTIONS {
        if let Some(entries) = data.get(section).and_then(Value::as_array) {
            for entry in entries {
                if let Some(tbl) = entry.as_table()
                    && !tbl.contains_key("path")
                    && let Some(name) = tbl.get("name").and_then(Value::as_str)
                {
                    found.push((section, dir, name.to_owned()));
                }
            }
        }
    }
    found
}

/// Candidate files Cargo may infer for each named target that declares no explicit `path`.
#[must_use]
pub fn named_target_files(data: &Table) -> Vec<String> {
    let mut out = Vec::new();
    for (_, dir, name) in unpathed_targets(data) {
        out.push(format!("{dir}/{name}.rs"));
        out.push(format!("{dir}/{name}/main.rs"));
    }
    out
}

/// Inferred target paths `(before, after)` when a manifest rewrite renames unpathed targets.
///
/// Returns `None` if the rewrite changed which target sections declare no `path`.
#[must_use]
pub fn inferred_target_paths(
    before: &Table,
    after: &Table,
    directory: &Path,
) -> Option<Vec<(DeclaredPath, DeclaredPath)>> {
    let old = unpathed_targets(before);
    let new = unpathed_targets(after);
    if old.len() != new.len()
        || old
            .iter()
            .zip(new.iter())
            .any(|((s1, _, _), (s2, _, _))| s1 != s2)
    {
        return None;
    }
    let mut pairs = Vec::new();
    for ((section, base, name), (_, _, new_name)) in old.into_iter().zip(new) {
        for (old_shape, new_shape) in [
            (format!("{name}.rs"), format!("{new_name}.rs")),
            (format!("{name}/main.rs"), format!("{new_name}/main.rs")),
        ] {
            let candidate = directory.join(base).join(&old_shape);
            if is_regular_lstat(&candidate) {
                let key = format!("[[{section}]] '{name}' inferred path");
                pairs.push((
                    DeclaredPath {
                        kind: DeclaredPathKind::Target,
                        key: key.clone(),
                        value: format!("{base}/{old_shape}"),
                    },
                    DeclaredPath {
                        kind: DeclaredPathKind::Target,
                        key,
                        value: format!("{base}/{new_shape}"),
                    },
                ));
                break;
            }
        }
    }
    Some(pairs)
}

/// Root-relative POSIX paths of every `Cargo.toml` a build of `target` reads.
pub fn cargo_manifest_files(target: &Path) -> Result<Vec<String>, ValidationError> {
    let root = resolve_path_non_strict(target)
        .map_err(|err| ValidationError::new(format!("cannot resolve target root: {err}")))?;
    let root_data = load_manifest(&root.join(MANIFEST))?;
    let mut manifests = workspace_manifests(&root, root_data)?;
    let mut seen: BTreeSet<String> = manifests
        .iter()
        .map(|(dir, _)| rel_posix(dir, &root))
        .collect();

    let mut index = 0;
    while index < manifests.len() {
        let declared = declared_cargo_paths(&manifests[index].1);
        let dir_clone = manifests[index].0.clone();
        index += 1;
        for item in declared {
            if item.kind != DeclaredPathKind::Dependency {
                continue;
            }
            let mut dependency = normalize_joined_path(&dir_clone, &item.value);
            let key = rel_posix(&dependency, &root);
            if seen.contains(&key)
                || key == ".."
                || key.starts_with("../")
                || fs::symlink_metadata(dependency.join(MANIFEST)).is_err()
            {
                continue;
            }
            seen.insert(key);
            if through_symlink(&root, &dependency) {
                let Ok(real) = crate::rebrand::safety::canonicalize_clean(&dependency) else {
                    continue;
                };
                let real_key = rel_posix(&real, &root);
                if !seen.insert(real_key) || through_symlink(&root, &real) {
                    continue;
                }
                dependency = real;
            }
            let manifest = load_member_manifest(&root, &dependency)?;
            manifests.push((dependency, manifest));
        }
    }

    Ok(manifests
        .into_iter()
        .map(|(dir, _)| rel_posix(&dir.join(MANIFEST), &root))
        .collect())
}

/// Read identity facts from the root `Cargo.toml` and all Cargo workspace members.
pub fn read_cargo_facts(target: &Path) -> Result<CargoFacts, ValidationError> {
    let root = resolve_path_non_strict(target)
        .map_err(|err| ValidationError::new(format!("cannot resolve target root: {err}")))?;
    let root_data = load_manifest(&root.join(MANIFEST))?;
    let workspace_package = as_table(root_data.get("workspace"))
        .and_then(|w| as_table(w.get("package")))
        .cloned();
    let workspace_deps = as_table(root_data.get("workspace"))
        .and_then(|w| as_table(w.get("dependencies")))
        .cloned();

    let manifests = workspace_manifests(&root, root_data)?;
    let targets = metadata(&root, MANIFEST).unwrap_or_default();

    let mut packages = Vec::new();
    let mut names = BTreeSet::new();
    let mut bins = BTreeSet::new();
    let mut author: (Option<String>, Option<String>) = (None, None);
    let mut repository: Option<String> = None;
    let mut primary: Option<String> = None;

    for (directory, data) in &manifests {
        let Some(package) = as_table(data.get("package").or_else(|| data.get("project"))) else {
            continue;
        };
        let Some(name) = opt_text(package.get("name")) else {
            return Err(ValidationError::new(format!(
                "Cargo package has no name: {}",
                directory.display()
            )));
        };
        packages.push(name.clone());
        names.insert(name.clone());
        if *directory == root {
            primary = Some(name.clone());
        }
        if let Some(lib_name) = as_table(data.get("lib")).and_then(|t| opt_text(t.get("name"))) {
            names.insert(lib_name);
        }
        let rel = rel_posix(&directory.join(MANIFEST), &root);
        if let Some(found) = targets.get(&rel) {
            bins.extend(found.bins.iter().cloned());
        } else {
            bins.extend(package_bins(
                directory,
                data,
                package,
                &name,
                workspace_package.as_ref(),
            ));
        }
        if author == (None, None) {
            author = parse_author(inherited_or_own(
                package,
                workspace_package.as_ref(),
                "authors",
            ));
        }
        if repository.is_none() {
            repository = opt_text(inherited_or_own(
                package,
                workspace_package.as_ref(),
                "repository",
            ));
        }
    }
    if author == (None, None) {
        author = parse_author(workspace_package.as_ref().and_then(|w| w.get("authors")));
    }
    if repository.is_none() {
        repository = opt_text(workspace_package.as_ref().and_then(|w| w.get("repository")));
    }

    let manifest_refs: Vec<&Table> = manifests.iter().map(|(_, data)| data).collect();
    let external = external_dependencies(&manifest_refs, workspace_deps.as_ref());
    let all_names: Vec<String> = names.union(&bins).cloned().collect();

    Ok(CargoFacts {
        names: all_names,
        packages,
        bins: bins.into_iter().collect(),
        primary,
        author: author.0,
        email: author.1,
        repository,
        external_dependencies: external,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use tempfile::TempDir;

    use super::{
        DeclaredPathKind, auto_discovered_bins, cargo_manifest_files, declared_cargo_paths,
        inferred_target_paths, named_target_files, read_cargo_facts,
    };
    use crate::rebrand::safety::{create_symlink_auto, resolve_target_path};

    fn canonical_tempdir() -> (TempDir, PathBuf) {
        let td = TempDir::new().expect("create tempdir");
        let path = resolve_target_path(Path::new("."), td.path());
        (td, path)
    }

    fn write(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }
        fs::write(path, text).expect("write");
    }

    fn pkg(name: &str, extra: &str) -> String {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n{extra}")
    }

    #[test]
    fn single_crate_auto_bins_claimed_bins_and_lib_name() {
        let (_td, dir) = canonical_tempdir();
        write(
            &dir.join("Cargo.toml"),
            &format!("{}[lib]\nname = \"acme_lib\"\n", pkg("acme-widget", "")),
        );
        write(&dir.join("src/main.rs"), "fn main() {}\n");
        write(&dir.join("src/bin/one.rs"), "fn main() {}\n");
        write(&dir.join("src/bin/two/main.rs"), "fn main() {}\n");
        write(&dir.join("src/bin/empty-dir/other.rs"), "");
        write(&dir.join("src/bin/notes.txt"), "");

        let facts = read_cargo_facts(&dir).expect("facts");
        assert_eq!(facts.primary.as_deref(), Some("acme-widget"));
        assert_eq!(facts.packages, vec!["acme-widget"]);
        assert_eq!(facts.bins, vec!["acme-widget", "one", "two"]);
        assert_eq!(facts.names, vec!["acme-widget", "acme_lib", "one", "two"]);

        let parsed: toml::Table =
            toml::from_str(&fs::read_to_string(dir.join("Cargo.toml")).expect("read"))
                .expect("toml");
        assert_eq!(
            auto_discovered_bins(&dir, &parsed),
            vec![
                ("one".to_owned(), "src/bin/one.rs".to_owned()),
                ("two".to_owned(), "src/bin/two".to_owned()),
            ]
        );

        // Claimed path suppresses auto-discovery.
        write(
            &dir.join("Cargo.toml"),
            &format!(
                "{}[[bin]]\nname = \"declared\"\npath = \"./src/bin/one.rs\"\n\
                 [[bin]]\nname = \"mainbin\"\npath = \"src/main.rs\"\n",
                pkg("acme-widget", "edition = \"2021\"\n")
            ),
        );
        let claimed = read_cargo_facts(&dir).expect("claimed facts");
        assert_eq!(claimed.bins, vec!["declared", "mainbin", "two"]);

        // autobins = false ignores all auto-discovered bins.
        write(
            &dir.join("Cargo.toml"),
            &format!(
                "{}[[bin]]\nname = \"declared\"\npath = \"src/x.rs\"\n",
                pkg("acme-widget", "autobins = false\n")
            ),
        );
        let no_auto = read_cargo_facts(&dir).expect("autobins false");
        assert_eq!(no_auto.bins, vec!["declared"]);
    }

    #[test]
    fn workspace_globs_excludes_inheritance_and_path_deps() {
        let (_td, dir) = canonical_tempdir();
        write(
            &dir.join("Cargo.toml"),
            "[workspace]\n\
             members = [\"crates/*\", \"tools/explicit\"]\n\
             exclude = [\"crates/skipped\", \"tools/explicit\"]\n\
             [workspace.package]\n\
             authors = [\"Example Person <person@example.test>\"]\n\
             repository = \"https://github.com/example-org/acme-repo\"\n\
             [workspace.dependencies]\n\
             acme-c = { path = \"crates/c\" }\n\
             ext = { package = \"ext-real\", version = \"1\" }\n",
        );
        write(
            &dir.join("crates/one/Cargo.toml"),
            &pkg(
                "acme-one",
                "authors.workspace = true\nrepository.workspace = true\n\
                 [dependencies]\nserde = \"1\"\nacme-c = { workspace = true }\next = { workspace = true }\n\
                 [target.'cfg(unix)'.build-dependencies]\nunix-b = \"1\"\n",
            ),
        );
        write(&dir.join("crates/c/Cargo.toml"), &pkg("acme-c", ""));
        write(&dir.join("crates/skipped/Cargo.toml"), "not = [valid");
        write(&dir.join("crates/plain-file"), "");
        write(
            &dir.join("tools/explicit/Cargo.toml"),
            &pkg("acme-explicit", ""),
        );

        let facts = read_cargo_facts(&dir).expect("workspace facts");
        assert_eq!(facts.primary, None);
        assert_eq!(facts.packages, vec!["acme-c", "acme-one", "acme-explicit"]);
        assert_eq!(facts.author.as_deref(), Some("Example Person"));
        assert_eq!(facts.email.as_deref(), Some("person@example.test"));
        assert_eq!(
            facts.repository.as_deref(),
            Some("https://github.com/example-org/acme-repo")
        );
        assert_eq!(
            facts.external_dependencies,
            vec!["ext-real", "serde", "unix-b"]
        );

        let files = cargo_manifest_files(&dir).expect("manifest files");
        assert!(files.contains(&"Cargo.toml".to_owned()));
        assert!(files.contains(&"crates/one/Cargo.toml".to_owned()));
        assert!(files.contains(&"crates/c/Cargo.toml".to_owned()));
    }

    #[test]
    fn declared_inferred_paths_and_security_refusals() {
        let (_td, base) = canonical_tempdir();
        let root = base.join("ws");
        write(
            &root.join("Cargo.toml"),
            &format!(
                "{}[lib]\npath = \"src/custom.rs\"\n\
                 [[bin]]\nname = \"tool\"\n\
                 [[test]]\nname = \"it\"\npath = \"tests/it.rs\"\n\
                 [dependencies]\nlocal = {{ path = \"crates/local\" }}\n\
                 [patch.crates-io]\np = {{ path = \"crates/p\" }}\n",
                pkg("acme", "build = \"build.rs\"\nworkspace = \".\"\n")
            ),
        );
        write(&root.join("src/bin/tool.rs"), "fn main() {}\n");
        let parsed: toml::Table =
            toml::from_str(&fs::read_to_string(root.join("Cargo.toml")).expect("read"))
                .expect("toml");
        let declared = declared_cargo_paths(&parsed);
        assert!(
            declared
                .iter()
                .any(|d| d.kind == DeclaredPathKind::Build && d.value == "build.rs")
        );
        assert!(
            declared
                .iter()
                .any(|d| d.kind == DeclaredPathKind::Workspace && d.value == ".")
        );
        assert!(
            declared
                .iter()
                .any(|d| d.kind == DeclaredPathKind::Target && d.value == "src/custom.rs")
        );
        assert!(
            declared
                .iter()
                .any(|d| d.kind == DeclaredPathKind::Dependency && d.value == "crates/p")
        );
        assert_eq!(
            named_target_files(&parsed),
            vec!["src/bin/tool.rs", "src/bin/tool/main.rs"]
        );

        let after_tbl: toml::Table =
            toml::from_str(&format!("{}[[bin]]\nname = \"newtool\"\n", pkg("zeta", "")))
                .expect("toml");
        let inferred = inferred_target_paths(&parsed, &after_tbl, &root).expect("inferred");
        assert_eq!(inferred.len(), 1);
        assert_eq!(inferred[0].0.value, "src/bin/tool.rs");
        assert_eq!(inferred[0].1.value, "src/bin/newtool.rs");

        // Refusals: member outside root, absolute member, bare glob dir, symlinked manifest.
        let bad1 = base.join("bad1");
        write(
            &bad1.join("Cargo.toml"),
            "[workspace]\nmembers = [\"../outside\"]\n",
        );
        write(&base.join("outside/Cargo.toml"), &pkg("out", ""));
        assert!(
            read_cargo_facts(&bad1).is_err(),
            "member outside root refused"
        );

        let bad2 = base.join("bad2");
        write(
            &bad2.join("Cargo.toml"),
            &format!(
                "[workspace]\nmembers = [\"{}\"]\n",
                base.join("outside").display()
            ),
        );
        assert!(read_cargo_facts(&bad2).is_err(), "absolute member refused");

        let bad3 = base.join("bad3");
        write(
            &bad3.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/*\"]\n",
        );
        fs::create_dir_all(bad3.join("crates/bare")).expect("mkdir bare");
        assert!(
            read_cargo_facts(&bad3).is_err(),
            "glob dir without manifest refused"
        );

        {
            let bad4 = base.join("bad4");
            fs::create_dir_all(&bad4).expect("mkdir bad4");
            create_symlink_auto(
                base.join("outside/Cargo.toml"),
                &bad4.join("Cargo.toml"),
                false,
            )
            .expect("symlink");
            assert!(
                read_cargo_facts(&bad4).is_err(),
                "symlinked root manifest refused"
            );
        }
    }

    #[test]
    fn edge_cases_starstar_globs_authors_symlink_deps_and_errors() {
        let (_td, base) = canonical_tempdir();
        let root = base.join("starws");
        write(
            &root.join("Cargo.toml"),
            "[workspace]\n\
             members = [\"crates/**/a\"]\n\
             exclude = [\"crates/nested/skip\"]\n\
             [workspace.package]\n\
             authors = [\"Solo Author\"]\n\
             [workspace.dependencies]\n\
             missing-ws = \"1\"\n",
        );
        write(
            &root.join("crates/nested/a/Cargo.toml"),
            &pkg(
                "acme-a",
                "authors = [\"Name Only\"]\n\
                 [dependencies]\n\
                 b = { path = \"../b\" }\n\
                 ext_out = { path = \"../../../../outside\" }\n\
                 skip_dep = { path = \"../skip\" }\n\
                 non_table_ws = { workspace = true }\n\
                 [replace]\n\
                 \"foo:0.1.0\" = { path = \"../b\" }\n",
            ),
        );
        write(&root.join("crates/nested/b/Cargo.toml"), &pkg("acme-b", ""));
        write(
            &root.join("crates/nested/skip/Cargo.toml"),
            &pkg("acme-skip", ""),
        );
        write(&base.join("outside/Cargo.toml"), &pkg("outside", ""));

        let parsed_root: toml::Table =
            toml::from_str(&fs::read_to_string(root.join("Cargo.toml")).expect("read"))
                .expect("toml");
        let declared = declared_cargo_paths(&parsed_root);
        assert!(declared.iter().any(super::DeclaredPath::is_glob));
        assert!(declared.iter().any(|d| !d.is_glob()));
        assert!(auto_discovered_bins(&root, &parsed_root).is_empty());

        let parsed_a: toml::Table = toml::from_str(
            &fs::read_to_string(root.join("crates/nested/a/Cargo.toml")).expect("read"),
        )
        .expect("toml");
        assert!(
            declared_cargo_paths(&parsed_a)
                .iter()
                .any(|d| d.kind == DeclaredPathKind::Dependency && d.value == "../b")
        );

        let facts = read_cargo_facts(&root).expect("starstar workspace");
        assert_eq!(facts.author.as_deref(), Some("Name Only"));
        assert_eq!(facts.email, None);
        assert!(facts.packages.contains(&"acme-a".to_owned()));
        assert!(facts.packages.contains(&"acme-b".to_owned()));
        assert!(!facts.packages.contains(&"acme-skip".to_owned()));

        // `cargo_manifest_files` follows an in-root symlinked path dep and skips invalid ones.
        {
            let link_root = base.join("linkws");
            write(
                &link_root.join("Cargo.toml"),
                &pkg(
                    "link-root",
                    "[dependencies]\n\
                     via_link = { path = \"crates/alias\" }\n\
                     ext_out = { path = \"../outside\" }\n\
                     dangling = { path = \"crates/dangling\" }\n",
                ),
            );
            write(
                &link_root.join("crates/real/Cargo.toml"),
                &pkg("real-dep", ""),
            );
            create_symlink_auto(
                link_root.join("crates/real"),
                &link_root.join("crates/alias"),
                true,
            )
            .expect("symlink");
            create_symlink_auto(
                base.join("nonexistent"),
                &link_root.join("crates/dangling"),
                true,
            )
            .expect("symlink");
            let files = cargo_manifest_files(&link_root).expect("manifest files with symlink");
            assert!(files.contains(&"crates/real/Cargo.toml".to_owned()));
        }

        // Inferred `src/bin/<name>/main.rs` and mismatch returning None.
        let inf_dir = base.join("inf");
        write(&inf_dir.join("src/bin/subbin/main.rs"), "fn main() {}\n");
        let before: toml::Table =
            toml::from_str(&format!("{}[[bin]]\nname = \"subbin\"\n", pkg("a", ""))).expect("toml");
        let after: toml::Table =
            toml::from_str(&format!("{}[[bin]]\nname = \"newbin\"\n", pkg("b", ""))).expect("toml");
        let mismatch: toml::Table = toml::from_str(&pkg("b", "")).expect("toml");
        let pairs = inferred_target_paths(&before, &after, &inf_dir).expect("inferred");
        assert_eq!(pairs[0].0.value, "src/bin/subbin/main.rs");
        assert_eq!(pairs[0].1.value, "src/bin/newbin/main.rs");
        assert!(inferred_target_paths(&before, &mismatch, &inf_dir).is_none());

        // Autobins disabled returns empty auto_discovered_bins.
        let disabled: toml::Table = toml::from_str(&pkg("a", "autobins = false\n")).expect("toml");
        assert!(auto_discovered_bins(&inf_dir, &disabled).is_empty());

        // Missing package name, missing literal member dir, non-UTF-8 & malformed TOML, huge author.
        let noname = base.join("noname");
        write(
            &noname.join("Cargo.toml"),
            "[package]\nversion = \"0.1.0\"\n",
        );
        assert!(read_cargo_facts(&noname).is_err());

        let missing_member = base.join("missing_member");
        write(
            &missing_member.join("Cargo.toml"),
            "[workspace]\nmembers = [\"does/not/exist\"]\n",
        );
        assert!(read_cargo_facts(&missing_member).is_err());

        let bad_toml = base.join("bad_toml");
        write(&bad_toml.join("Cargo.toml"), "not = [toml");
        assert!(read_cargo_facts(&bad_toml).is_err());

        let bad_utf8 = base.join("bad_utf8");
        fs::create_dir_all(&bad_utf8).expect("mkdir");
        fs::write(bad_utf8.join("Cargo.toml"), b"\xff\xfe").expect("write");
        assert!(read_cargo_facts(&bad_utf8).is_err());

        let huge_author = base.join("huge_author");
        write(
            &huge_author.join("Cargo.toml"),
            &pkg("a", &format!("authors = [\"{}\"]\n", "a".repeat(1200))),
        );
        let hf = read_cargo_facts(&huge_author).expect("huge author ignored");
        assert_eq!(hf.author, None);
    }
}
