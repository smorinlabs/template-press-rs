//! Cargo target selection in the source and projected worktrees.
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use toml::{Table, Value};

use super::{
    RenamePlan, SurfaceSnapshot, WorktreeKind, count_bin_env_tokens, is_removed, posix_dirname,
    posix_join, posix_normpath,
};
use crate::rebrand::cargo_manifest::{
    DeclaredPathKind, PackageTargets, auto_enabled, declared_cargo_paths, edition, metadata,
    relative,
};
use crate::rebrand::safety::{assert_ancestors_real, is_regular_lstat, read_regular_nofollow};

const SECTIONS: [(&str, &str, &str); 4] = [
    ("bin", "src/bin", "autobins"),
    ("test", "tests", "autotests"),
    ("bench", "benches", "autobenches"),
    ("example", "examples", "autoexamples"),
];

fn workspace_package(root: &Path, base: &str) -> Option<Table> {
    let mut dir = root.join(base);
    while dir.starts_with(root) {
        let file = dir.join("Cargo.toml");
        if let Ok(bytes) = read_regular_nofollow(&file)
            && let Ok(data) = toml::from_slice::<Table>(&bytes)
            && let Some(ws) = data.get("workspace")
        {
            return ws.get("package").and_then(Value::as_table).cloned();
        }
        if !dir.pop() {
            break;
        }
    }
    None
}

fn named<'a>(data: &'a Table, section: &str) -> BTreeMap<&'a str, Option<String>> {
    data.get(section)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let name = row.get("name")?.as_str()?;
            Some((
                name,
                row.get("path").and_then(Value::as_str).map(posix_normpath),
            ))
        })
        .collect()
}

fn auto_name<'a>(rel: &'a str, dir: &str) -> Option<&'a str> {
    let tail = rel.strip_prefix(dir)?.strip_prefix('/')?;
    let name = tail
        .strip_suffix("/main.rs")
        .or_else(|| tail.strip_suffix(".rs"))?;
    (!name.is_empty() && !name.starts_with('.') && !name.contains('/')).then_some(name)
}

pub(super) struct Targets<'a> {
    root: &'a Path,
    plan: &'a RenamePlan,
    before: BTreeSet<String>,
    after: BTreeMap<String, String>,
    removed: &'a BTreeSet<String>,
    removed_dirs: &'a [String],
    manifests: &'a [String],
    metadata: BTreeMap<String, PackageTargets>,
    pub(super) roots: Vec<String>,
}

impl<'a> Targets<'a> {
    pub(super) fn new(
        root: &'a Path,
        plan: &'a RenamePlan,
        snapshot: &SurfaceSnapshot,
        removed: &'a BTreeSet<String>,
        removed_dirs: &'a [String],
        manifests: &'a [String],
    ) -> Self {
        let mut before = BTreeSet::new();
        let mut after = BTreeMap::new();
        for entry in &snapshot.entries {
            if !matches!(
                entry.worktree_kind,
                WorktreeKind::File | WorktreeKind::Symlink
            ) {
                continue;
            }
            let path = entry.rel_posix();
            before.insert(path.clone());
            if !is_removed(&path, removed, removed_dirs) {
                after.insert(plan.translate(&path, None), path);
            }
        }
        Self {
            root,
            plan,
            before,
            after,
            removed,
            removed_dirs,
            manifests,
            metadata: BTreeMap::new(),
            roots: Vec::new(),
        }
    }

    // Unlisted, ignored siblings still participate in Cargo's path inference.
    // Resolve link destinations against the projected tree, including removals.
    fn exists(&self, path: &str, depth: u8) -> bool {
        if depth >= 32 || path.starts_with('/') || path.split('/').any(|s| s == "..") {
            return false;
        }
        let src = if let Some(old) = self.after.get(path) {
            old.as_str()
        } else {
            if self.before.contains(path)
                || is_removed(path, self.removed, self.removed_dirs)
                || self.plan.translate(path, None) != path
            {
                return false;
            }
            path
        };
        let disk = self.root.join(src);
        if assert_ancestors_real(&disk, self.root).is_err() {
            return false;
        }
        if is_regular_lstat(&disk) {
            return true;
        }
        let Ok(link) = fs::read_link(&disk) else {
            return false;
        };
        let dest = if link.is_absolute() {
            let Ok(rel) = link.strip_prefix(self.root) else {
                return link.is_file();
            };
            rel.to_string_lossy().into_owned()
        } else {
            posix_join(posix_dirname(path), &link.to_string_lossy())
        };
        self.exists(&posix_normpath(&dest), depth + 1)
    }

    fn owns(&self, base: &str, path: &str) -> bool {
        self.manifests
            .iter()
            .map(|m| posix_dirname(m))
            .filter(|d| d.is_empty() || path.strip_prefix(d).is_some_and(|p| p.starts_with('/')))
            .max_by_key(|d| d.len())
            == Some(base)
    }

    pub(super) fn check(
        &mut self,
        manifest: &str,
        data: &Table,
        new: &Table,
        texts: &[(String, String, String)],
        rewritten: &BTreeSet<String>,
    ) -> Vec<String> {
        let mut problems = Vec::new();
        let Some(pkg) = data
            .get("package")
            .or_else(|| data.get("project"))
            .and_then(Value::as_table)
        else {
            return problems;
        };
        let base = posix_dirname(manifest);
        let moved = self.plan.translate(manifest, None);
        let dest = posix_dirname(&moved);

        let package = pkg.get("name").and_then(Value::as_str).unwrap_or_default();
        let new_package = new
            .get("package")
            .or_else(|| new.get("project"))
            .and_then(|p| p.get("name"))
            .and_then(Value::as_str)
            .unwrap_or(package);
        let mut bins = BTreeMap::new();
        let mut fallback = Vec::new();
        let mut activated = Vec::new();
        if !self.metadata.contains_key(manifest)
            && let Some(all) = metadata(self.root, manifest)
        {
            self.metadata.extend(all);
        }
        let ws = workspace_package(self.root, base);
        let ed = self
            .metadata
            .get(manifest)
            .map_or_else(|| edition(pkg, ws.as_ref()), |p| p.edition.as_str());
        for declared in declared_cargo_paths(data) {
            if matches!(
                declared.kind,
                DeclaredPathKind::Target | DeclaredPathKind::Build
            ) {
                fallback.push(posix_normpath(&posix_join(base, &declared.value)));
            }
        }
        let lib = data.get("lib");
        let has_lib = lib.is_some()
            || (pkg.get("autolib").and_then(Value::as_bool) != Some(false)
                && self.before.contains(&posix_join(base, "src/lib.rs")));
        let explicit = named(data, "bin");
        let main = explicit.get(package) == Some(&None)
            || (auto_enabled(data, pkg, "bin", "autobins", ed)
                && !explicit.contains_key(package)
                && !explicit.values().flatten().any(|s| s == "src/main.rs"));
        for (rel, enabled) in [
            (
                "src/lib.rs",
                has_lib && lib.and_then(|t| t.get("path")).is_none(),
            ),
            (
                "build.rs",
                pkg.get("build").is_none_or(|v| v.as_bool() == Some(true)),
            ),
            ("src/main.rs", main),
        ] {
            let path = posix_join(base, rel);
            if enabled && self.before.contains(&path) {
                if rel == "src/main.rs" {
                    bins.insert(package.to_owned(), new_package.to_owned());
                }
                if self.plan.translate(&path, None) != posix_join(dest, rel) {
                    problems.push(format!("{manifest}: Cargo expects {path} at its conventional path. Declare an explicit path before renaming it."));
                }
                fallback.push(path);
            }
        }
        for (section, dir, flag) in SECTIONS {
            let auto = auto_enabled(data, pkg, section, flag, ed);
            let old = named(data, section);
            let next = named(new, section);
            let mut touched = BTreeSet::new();
            if section == "bin" && main && package != new_package {
                touched.insert(new_package.to_owned());
            }
            let old_entries = data
                .get(section)
                .and_then(Value::as_array)
                .into_iter()
                .flatten();
            let new_entries = new
                .get(section)
                .and_then(Value::as_array)
                .into_iter()
                .flatten();
            for (a, b) in old_entries.zip(new_entries) {
                let (Some(name), Some(to)) = (
                    a.get("name").and_then(Value::as_str),
                    b.get("name").and_then(Value::as_str),
                ) else {
                    continue;
                };
                if section == "bin" {
                    bins.insert(name.to_owned(), to.to_owned());
                }
                if name != to {
                    touched.insert(to.to_owned());
                    touched.insert(name.to_owned());
                }
                if a.get("path").is_some() {
                    continue;
                }
                let shapes = [format!("{dir}/{name}.rs"), format!("{dir}/{name}/main.rs")];
                if let Some(found) = shapes
                    .iter()
                    .map(|s| posix_join(base, s))
                    .find(|s| self.before.contains(s))
                {
                    fallback.push(found);
                } else if section == "bin"
                    && ed == "2015"
                    && !(name == package && self.before.contains(&posix_join(base, "src/main.rs")))
                {
                    let legacy = format!("src/{name}.rs");
                    let path = posix_join(base, &legacy);
                    if !has_lib && self.before.contains(&path) {
                        if self.plan.translate(&path, None)
                            != posix_join(dest, &format!("src/{to}.rs"))
                        {
                            problems.push(format!("{manifest}: [[bin]] '{name}' inferred path '{legacy}' would no longer match"));
                        }
                        fallback.push(path);
                    } else if let Some(path) = ["src/main.rs", "src/bin/main.rs"]
                        .iter()
                        .map(|s| posix_join(base, s))
                        .find(|p| self.before.contains(p))
                    {
                        fallback.push(path);
                    }
                }
            }
            for (path, src) in &self.after {
                let Some(rel) = relative(Path::new(dest), path) else {
                    continue;
                };
                let Some(name) = auto_name(&rel, dir) else {
                    continue;
                };
                let Some(prev) = relative(Path::new(base), src) else {
                    continue;
                };
                if rel != prev {
                    touched.insert(name.to_owned());
                }
                if !auto {
                    continue;
                }
                let was_active = auto_name(&prev, dir).is_some_and(|n| !old.contains_key(n))
                    && !old.values().flatten().any(|s| s == &prev);
                if was_active {
                    fallback.push(src.clone());
                    if section == "bin"
                        && let Some(n) = auto_name(&prev, dir)
                    {
                        bins.insert(n.to_owned(), name.to_owned());
                    }
                } else if !next.contains_key(name) && !next.values().flatten().any(|s| s == &rel) {
                    activated.push(src.clone());
                }
            }
            for name in touched {
                let inferred = next.get(name.as_str()) == Some(&None);
                if !inferred && (!auto || next.contains_key(name.as_str())) {
                    continue;
                }
                let mut shapes = vec![format!("{dir}/{name}.rs"), format!("{dir}/{name}/main.rs")];
                if section == "bin" && name == new_package {
                    shapes.push("src/main.rs".to_owned());
                }
                let candidates: Vec<_> = shapes
                    .into_iter()
                    .filter(|s| inferred || !next.values().flatten().any(|v| v == s))
                    .map(|s| posix_join(dest, &s))
                    .filter(|s| self.exists(s, 0))
                    .collect();
                if candidates.len() > 1 {
                    problems.push(format!("{manifest}: Cargo would have multiple candidates for {section} {name:?}: {}. Declare an explicit path.",candidates.join(", ")));
                }
            }
        }
        self.roots.extend(
            self.metadata
                .get(manifest)
                .map_or(&fallback, |p| &p.roots)
                .iter()
                .cloned(),
        );
        self.roots.extend(activated);
        for (name, to) in bins {
            for (path, before, after) in texts {
                if self.owns(base, path)
                    && count_bin_env_tokens(before, &name) != count_bin_env_tokens(after, &to)
                {
                    let advice = if rewritten.contains(path) {
                        "Declare a cargo_names table that names this binary"
                    } else {
                        "The file is excluded from rewriting; remove the exclusion or edit the token by hand"
                    };
                    problems.push(format!("{path}: CARGO_BIN_EXE_{name} tokens would not match the binary, which its file would name {to:?}. {advice}"));
                }
            }
        }
        problems
    }
}

#[cfg(test)]
mod tests {
    use super::{auto_enabled, auto_name, edition, metadata};
    use std::fs;
    use toml::Table;

    #[test]
    fn edition_controls_auto_targets_even_with_empty_declarations() {
        let data: Table =
            toml::from_str("bin=[]\n[package]\nname='tool'\nedition.workspace=true\n")
                .expect("manifest");
        let pkg = data["package"].as_table().expect("package");
        for (version, expected) in [("2015", false), ("2021", true)] {
            let ws: Table = toml::from_str(&format!("edition='{version}'")).expect("workspace");
            assert_eq!(
                auto_enabled(&data, pkg, "bin", "autobins", edition(pkg, Some(&ws))),
                expected,
                "edition {version}"
            );
        }
        assert_eq!(
            auto_name("src/bin/main.rs", "src/bin"),
            Some("main"),
            "flat main"
        );
        assert_eq!(
            auto_name("tests/.hidden/main.rs", "tests"),
            None,
            "hidden tests"
        );
        assert_eq!(
            auto_name("tests/demo/main.rs", "tests"),
            Some("demo"),
            "nested test"
        );
    }

    #[test]
    fn metadata_honors_overrides_without_building_or_writing_a_lockfile() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        fs::create_dir(root.join("tests")).expect("tests");
        fs::write(root.join("Cargo.toml"),"[package]\nname='demo'\nversion='0.1.0'\nedition='2021'\n[[test]]\nname='abc'\npath='tests/custom.rs'\n").expect("manifest");
        fs::write(root.join("tests/custom.rs"), "#[test] fn test() {}").expect("selected");
        fs::write(root.join("tests/abc.rs"), "compile_error!(\"unused\");").expect("inactive");
        let map = metadata(root, "Cargo.toml").expect("offline metadata");
        assert_eq!(
            map["Cargo.toml"].roots,
            ["tests/custom.rs"],
            "only the declared test is active"
        );
        assert!(
            !root.join("Cargo.lock").exists(),
            "discovery must not create a lockfile"
        );
        assert!(
            !root.join("target").exists(),
            "discovery must not build a target"
        );
    }

    #[test]
    fn legacy_bin_inference_tracks_the_binary_and_its_owning_package() {
        use super::{RenamePlan, SurfaceSnapshot, Targets};
        use std::collections::BTreeSet;

        let tmp = tempfile::tempdir().expect("tempdir");
        // No manifest on disk. Exercise the fallback used when metadata is unavailable.
        let snapshot = SurfaceSnapshot {
            entries: Vec::new(),
            visibility_inputs: Vec::new(),
            git_config_inputs: Vec::new(),
            git_config_effective_sha256: String::new(),
            git_config_include_paths: Vec::new(),
        };
        let plan = RenamePlan::default();
        let removed = BTreeSet::new();
        let manifests = ["Cargo.toml".to_owned(), "member/Cargo.toml".to_owned()];
        let mut targets = Targets::new(tmp.path(), &plan, &snapshot, &removed, &[], &manifests);
        let old: Table =
            toml::from_str("[project]\nname='demo'\nedition='2015'\n[[bin]]\nname='tool'\n")
                .expect("old");
        let new: Table =
            toml::from_str("[project]\nname='demo'\nedition='2015'\n[[bin]]\nname='renamed'\n")
                .expect("new");
        let code = r#"env!("CARGO_BIN_EXE_tool")"#;
        let texts = ["tests/run.rs", "member/tests/run.rs"]
            .map(|path| (path.to_owned(), code.to_owned(), code.to_owned()));
        let rewritten = BTreeSet::from(["tests/run.rs".to_owned()]);
        targets.before.insert("src/tool.rs".to_owned());
        let problems = targets.check("Cargo.toml", &old, &new, &texts, &rewritten);
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems[0].contains("inferred path 'src/tool.rs'"));
        assert!(problems[1].starts_with("tests/run.rs: CARGO_BIN_EXE_tool"));
        assert!(problems[1].contains("cargo_names"));
        assert_eq!(targets.roots, ["src/tool.rs"]);

        targets.roots.clear();
        targets.before = BTreeSet::from(["src/bin/main.rs".to_owned()]);
        assert!(
            targets
                .check("Cargo.toml", &old, &old, &[], &rewritten)
                .is_empty()
        );
        assert_eq!(targets.roots, ["src/bin/main.rs"]);
    }

    #[cfg(unix)]
    #[test]
    fn inferred_sources_follow_links_but_respect_removals_and_cycles() {
        use super::{RenamePlan, Targets};
        use std::collections::BTreeSet;
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().canonicalize().expect("root");
        let plan = RenamePlan::default();
        let removed = BTreeSet::from(["gone.rs".to_owned()]);
        let targets = Targets {
            root: &root,
            plan: &plan,
            before: BTreeSet::new(),
            after: Default::default(),
            removed: &removed,
            removed_dirs: &[],
            manifests: &[],
            metadata: Default::default(),
            roots: Vec::new(),
        };
        fs::write(root.join("gone.rs"), "fn main() {}").expect("old");
        fs::write(root.join("active.rs"), "fn main() {}").expect("active");
        symlink("gone.rs", root.join("removed.rs")).expect("relative");
        symlink(root.join("active.rs"), root.join("main.rs")).expect("absolute");
        symlink("loop.rs", root.join("loop.rs")).expect("cycle");
        assert!(!targets.exists("removed.rs", 0));
        assert!(targets.exists("main.rs", 0));
        assert!(!targets.exists("loop.rs", 0));
    }
}
