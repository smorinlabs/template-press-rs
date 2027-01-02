//! Check that Cargo can still load the new project when a press deletes crates of a workspace.
//!
//! The results follow Cargo: a pattern in `members` may match fewer crates than before, but every
//! path that a manifest names must exist.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use toml::{Table, Value};

use super::cargo_manifest::{
    cargo_manifest_files, dependency_tables, expand_glob, has_glob_chars, is_excluded,
    is_inherited, normalize_joined_path, rel_posix, string_list,
};
use super::languages::Language;
use super::pathing::{posix_basename, posix_dirname, posix_full_match, posix_normpath};
use super::removal_types::RemovalPlan;
use super::reset::load_stub_content;
use super::rules::Rules;
use super::safety::{
    SafetyError, assert_under_root, read_regular_nofollow, resolve_path_non_strict,
};
use super::self_remove::cut_blocks;
use super::substitutions::SubstitutionError;

const MANIFEST: &str = "Cargo.toml";

/// What [`removed_crate_problems`] found.
#[derive(Debug, Default)]
pub struct RemovedCrateProblems {
    /// Why Cargo could not load the new project.
    pub problems: Vec<String>,
    /// The same for manifests that a command may still change.
    pub warnings: Vec<String>,
}

/// The files that a press deletes, with the table that lists each.
struct Removed<'a> {
    files: BTreeMap<&'a str, &'static str>,
}

impl Removed<'_> {
    /// The table that deletes the crate in `folder`.
    fn crate_table(&self, folder: &str) -> Option<&'static str> {
        self.files.get(&*format!("{folder}/{MANIFEST}")).copied()
    }

    /// A file in `folder` that stays. A folder without one is deleted too.
    fn first_kept(&self, root: &Path, folder: &str) -> Option<String> {
        let mut entries: Vec<_> = fs::read_dir(root.join(folder)).ok()?.flatten().collect();
        entries.sort_by_key(std::fs::DirEntry::file_name);
        entries.into_iter().find_map(|entry| {
            let path = format!("{folder}/{}", entry.file_name().to_string_lossy());
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                self.first_kept(root, &path)
            } else {
                (!self.files.contains_key(&*path)).then_some(path)
            }
        })
    }

    /// The problems with the workspace table of the root manifest.
    fn workspace_problems(
        &self,
        root: &Path,
        workspace: &Table,
    ) -> Result<Vec<String>, SubstitutionError> {
        let mut problems = Vec::new();
        let is_member = |path: &str| {
            let members = string_list(workspace.get("members"));
            let mut members = members.iter().map(|member| posix_normpath(member));
            members.any(|member| posix_full_match(path, &member))
        };
        for key in ["members", "default-members"] {
            for pattern in string_list(workspace.get(key)) {
                if !has_glob_chars(&pattern) {
                    let folder = rel_posix(&normalize_joined_path(root, &pattern), root);
                    if let Some(table) = self.crate_table(&folder) {
                        problems.push(format!(
                            "workspace {key} names {folder}, but {table} deletes that crate"
                        ));
                    }
                    continue;
                }
                let mut deleted = None;
                let mut matches = 0;
                for path in expand_glob(root, &pattern) {
                    let path = rel_posix(&path, root);
                    let Some(table) = self.crate_table(&path) else {
                        matches += usize::from(!self.files.contains_key(&*path));
                        continue;
                    };
                    let kept = self.first_kept(root, &path);
                    if let Some(file) = kept {
                        matches += 1;
                        // `exclude` helps only a folder that `members` matches. Without `exclude`,
                        // that folder is already a problem of `members`.
                        let is_problem = if key == "members" {
                            !is_excluded(&path, workspace)?
                        } else {
                            !is_member(&path)
                        };
                        if is_problem {
                            problems.push(format!(
                                "workspace {key} pattern {pattern:?} still matches {path}, \
                                 because {file} stays, but {table} deletes {path}/{MANIFEST}"
                            ));
                        }
                    } else {
                        deleted = Some((path, table));
                    }
                }
                // In a pressed project, the folder is already gone.
                let pattern_path = posix_normpath(&pattern);
                let deleted = deleted.or_else(|| {
                    let folders = self.files.keys().map(|file| posix_dirname(file));
                    let mut matching = folders.filter(|path| posix_full_match(path, &pattern_path));
                    matching.find_map(|path| Some((path.to_owned(), self.crate_table(path)?)))
                });
                if let Some((folder, table)) = deleted
                    && matches == 0
                {
                    problems.push(format!(
                        "workspace {key} pattern {pattern:?} matches nothing after {table} deletes \
                         {folder}"
                    ));
                }
            }
        }
        Ok(problems)
    }

    /// The path dependencies of the manifest in `folder` on a deleted crate, and whether the root
    /// manifest has the path.
    fn dependency_problems(
        &self,
        root: &Path,
        folder: &str,
        data: &Table,
        shared: Option<&Table>,
    ) -> Vec<(String, bool)> {
        let mut tables = dependency_tables(data);
        // Cargo ignores these tables in other manifests.
        if folder.is_empty() {
            let patches = data.get("patch").and_then(Value::as_table);
            tables.extend(
                patches
                    .iter()
                    .flat_map(|t| t.values())
                    .filter_map(Value::as_table),
            );
            tables.extend(data.get("replace").and_then(Value::as_table));
        }
        let mut problems = Vec::new();
        for (name, spec) in tables.into_iter().flatten() {
            let from_root = is_inherited(Some(spec));
            let (spec, folder) = if from_root {
                (shared.and_then(|deps| deps.get(name)), "")
            } else {
                (Some(spec), folder)
            };
            let Some(path) = spec.and_then(|s| s.get("path")).and_then(Value::as_str) else {
                continue;
            };
            let used = rel_posix(&normalize_joined_path(&root.join(folder), path), root);
            if let Some(table) = self.crate_table(&used) {
                let problem =
                    format!("dependency {name:?} is in {used}, but {table} deletes that crate");
                let problem = (problem, from_root);
                if !problems.contains(&problem) {
                    problems.push(problem);
                }
            }
        }
        problems
    }
}

/// Something in a manifest that needs a deleted crate.
struct Need {
    manifest: String,
    problem: String,
    /// The root manifest has the path of the crate.
    from_root: bool,
}

/// The files that `plan` deletes, unless it deletes no crate or the project is not a Cargo project.
fn removed_files<'a>(
    target: &Path,
    rules: &Rules,
    plan: &'a RemovalPlan,
    removes_press: bool,
) -> Option<Removed<'a>> {
    let listed = &rules.self_remove.files;
    let files: BTreeMap<&str, &'static str> = plan
        .members()
        .into_iter()
        .filter(|member| !member.missing_ok)
        .map(|member| {
            let by_press = removes_press && listed.contains(&member.file);
            let table = if by_press {
                "[self_remove] files"
            } else {
                "[[remove]]"
            };
            (&*member.current_file, table)
        })
        .collect();
    let has_crate = files.keys().any(|file| is_crate_manifest(file));
    let other_languages = rules
        .languages
        .as_ref()
        .is_some_and(|languages| !languages.contains(&Language::Rust));
    let is_checked = has_crate
        && !other_languages
        && !files.contains_key(MANIFEST)
        && target.join(MANIFEST).is_file();
    is_checked.then_some(Removed { files })
}

/// What in the manifests needs a crate of `removed`. `read` returns the table of a manifest.
fn needs(
    target: &Path,
    removed: &Removed<'_>,
    read: impl Fn(&Path, &str) -> Result<Option<Table>, SubstitutionError>,
) -> Result<Vec<Need>, SubstitutionError> {
    let root = resolve_path_non_strict(target)?;
    let mut shared = None;
    let mut needs = Vec::new();
    for manifest in cargo_manifest_files(target)? {
        if removed.files.contains_key(&*manifest) {
            continue;
        }
        let Some(data) = read(&root, &manifest)? else {
            // Another check reports it.
            continue;
        };
        let mut problems = Vec::new();
        if manifest == MANIFEST
            && let Some(workspace) = data.get("workspace").and_then(Value::as_table)
        {
            let found = removed.workspace_problems(&root, workspace)?;
            problems.extend(found.into_iter().map(|problem| (problem, true)));
            shared = workspace
                .get("dependencies")
                .and_then(Value::as_table)
                .cloned();
        }
        let folder = posix_dirname(&manifest);
        problems.extend(removed.dependency_problems(&root, folder, &data, shared.as_ref()));
        needs.extend(problems.into_iter().map(|(problem, from_root)| Need {
            manifest: manifest.clone(),
            problem,
            from_root,
        }));
    }
    Ok(needs)
}

/// Find what in the Cargo manifests of a pressed project needs a crate that `plan` has deleted.
/// `plan` has the current paths.
///
/// # Errors
///
/// Returns [`SubstitutionError`] if a manifest cannot be read.
pub fn crates_still_needed(
    target: &Path,
    rules: &Rules,
    plan: &RemovalPlan,
) -> Result<Vec<String>, SubstitutionError> {
    let Some(mut removed) = removed_files(target, rules, plan, rules.self_remove.enabled) else {
        return Ok(Vec::new());
    };
    // A command may have made a file again.
    removed
        .files
        .retain(|file, _| fs::symlink_metadata(target.join(file)).is_err());
    let read = |root: &Path, manifest: &str| {
        let bytes = read_regular_nofollow(&root.join(manifest))?;
        Ok(toml::from_str(&String::from_utf8_lossy(&bytes)).ok())
    };
    let needs = needs(target, &removed, read)?;
    Ok(needs
        .into_iter()
        .map(|need| format!("{}: {}", need.manifest, need.problem))
        .collect())
}

/// Find what in the Cargo manifests still needs a crate that `plan` deletes.
///
/// With `cut`, the text in the `[self_remove] blocks` counts as deleted too.
///
/// # Errors
///
/// Returns [`SubstitutionError`] if a manifest or a stub cannot be read.
pub fn removed_crate_problems(
    target: &Path,
    rules: &Rules,
    plan: &RemovalPlan,
    cut: bool,
) -> Result<RemovedCrateProblems, SubstitutionError> {
    let mut found = RemovedCrateProblems::default();
    let Some(removed) = removed_files(target, rules, plan, cut) else {
        return Ok(found);
    };
    let read = |root: &Path, manifest: &str| manifest_after_removal(root, rules, manifest, cut);
    let edited = |manifest: &str| {
        rules.edit.iter().any(|rule| rule.file == manifest)
            || rules.regenerate.iter().any(|rule| rule.file == manifest)
    };
    for need in needs(target, &removed, read)? {
        let Need {
            manifest,
            problem,
            from_root,
        } = need;
        if edited(&manifest) || (from_root && edited(MANIFEST)) {
            found.warnings.push(format!(
                "{manifest}: {problem}. Cargo cannot load the new project unless a command \
                 changes this."
            ));
        } else {
            found.problems.push(format!(
                "{manifest}: {problem}, so Cargo could not load the new project \u{2014} keep \
                 the crate, or remove what needs it with an [[edit]] command{}",
                if problem.contains("[self_remove]") {
                    " or a [self_remove] block"
                } else {
                    ""
                }
            ));
        }
    }
    Ok(found)
}

fn is_crate_manifest(file: &str) -> bool {
    posix_basename(file) == MANIFEST && file != MANIFEST
}

/// The manifest after resets and block cuts, or `None` if it is not valid.
fn manifest_after_removal(
    root: &Path,
    rules: &Rules,
    manifest: &str,
    cut: bool,
) -> Result<Option<Table>, SubstitutionError> {
    let text = if let Some(rule) = rules.reset.iter().find(|rule| rule.file == manifest) {
        load_stub_content(root, rule)?
    } else {
        let bytes = read_regular_nofollow(&root.join(manifest))?;
        String::from_utf8_lossy(&bytes).into_owned()
    };
    let text = if cut && rules.self_remove.blocks.iter().any(|file| file == manifest) {
        cut_blocks(&text).map_or(text, |cut| cut.text)
    } else {
        text
    };
    Ok(toml::from_str(&text).ok())
}

/// Delete the folders that are empty after the crates with a manifest in `removed` are gone.
///
/// Git does not keep an empty folder, but a pattern in `members` still matches it, and Cargo then
/// fails.
///
/// # Errors
///
/// Returns [`SafetyError`] if a folder cannot be read, is outside `root`, or is behind a link.
pub fn remove_empty_crate_folders<'a>(
    root: &Path,
    removed: impl IntoIterator<Item = &'a str>,
) -> Result<(), SafetyError> {
    fn clean(folder: &Path) -> std::io::Result<()> {
        for entry in fs::read_dir(folder)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                clean(&entry.path())?;
            }
        }
        if fs::read_dir(folder)?.next().is_none() {
            fs::remove_dir(folder)?;
        }
        Ok(())
    }

    for manifest in removed.into_iter().filter(|file| is_crate_manifest(file)) {
        let folder = root.join(posix_dirname(manifest));
        assert_under_root(&folder, root)?;
        if folder.is_dir() {
            clean(&folder).map_err(|source| SafetyError::Io {
                context: format!("delete empty folders in {}", folder.display()),
                source,
            })?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use tempfile::TempDir;

    use super::{
        RemovedCrateProblems, crates_still_needed, remove_empty_crate_folders,
        removed_crate_problems,
    };
    use crate::rebrand::languages::Language;
    use crate::rebrand::removal_types::{RemovalMember, RemovalPlan};
    use crate::rebrand::rules::{EditRule, ResetRule, ResetStub, Rules};
    use crate::rebrand::safety::{create_symlink_auto, resolve_target_path};

    /// The files of the crate `xtask`, which the tests delete.
    const DELETED: [&str; 2] = ["xtask/Cargo.toml", "xtask/src/lib.rs"];

    fn write(root: &Path, path: &str, text: &str) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, text).expect("write");
    }

    /// A workspace with the crates `xtask` and `xa`.
    fn workspace(manifest: &str) -> (TempDir, PathBuf) {
        let dir = TempDir::new().expect("tempdir");
        let root = resolve_target_path(Path::new("."), dir.path());
        write(&root, "Cargo.toml", manifest);
        for name in ["xtask", "xa"] {
            let text = format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n");
            write(&root, &format!("{name}/Cargo.toml"), &text);
            write(&root, &format!("{name}/src/lib.rs"), "");
        }
        (dir, root)
    }

    fn plan(files: &[&str]) -> RemovalPlan {
        let member = |file: &&str| RemovalMember {
            file: (*file).to_owned(),
            current_file: (*file).to_owned(),
            reason: "template only".to_owned(),
            source_dir: None,
            missing_ok: false,
        };
        RemovalPlan {
            files: files.iter().map(member).collect(),
            ..RemovalPlan::default()
        }
    }

    fn check(root: &Path, rules: &Rules, files: &[&str], cut: bool) -> RemovedCrateProblems {
        removed_crate_problems(root, rules, &plan(files), cut).expect("check")
    }

    /// Each result is what `cargo metadata` or `cargo check` says about the remaining files.
    #[test]
    fn follows_cargo_for_each_kind_of_reference() {
        let dependency = "{ path = \"xtask\" }";
        for (manifest, expected) in [
            ("[workspace]\nmembers = [\"x*\"]\n".to_owned(), None),
            (
                "[workspace]\nmembers = [\"xa\"]\nexclude = [\"xtask\"]\n".to_owned(),
                None,
            ),
            (
                "[workspace]\nmembers = [\"x*\"]\ndefault-members = [\"x*\"]\n".to_owned(),
                None,
            ),
            (
                // No crate uses this entry.
                format!(
                    "[workspace]\nmembers = [\"x*\"]\n[workspace.dependencies]\nq = {dependency}\n"
                ),
                None,
            ),
            (
                "[workspace]\nmembers = [\"xa\", \"./xtask\"]\n".to_owned(),
                Some("workspace members names xtask, but [[remove]] deletes"),
            ),
            (
                "[workspace]\nmembers = [\"xt*\", \"xa\"]\n".to_owned(),
                Some("workspace members pattern \"xt*\" matches nothing"),
            ),
            (
                "[workspace]\nmembers = [\"x*\"]\ndefault-members = [\"xtask\"]\n".to_owned(),
                Some("workspace default-members names xtask"),
            ),
            (
                "[workspace]\nmembers = [\"x*\"]\ndefault-members = [\"xt*\", \"xa\"]\n".to_owned(),
                Some("workspace default-members pattern \"xt*\" matches nothing"),
            ),
            (
                format!("[package]\nname = \"a\"\n[dev-dependencies]\nq = {dependency}\n"),
                Some("dependency \"q\" is in xtask, but [[remove]] deletes"),
            ),
            (
                format!("[package]\nname = \"a\"\n[patch.crates-io]\nq = {dependency}\n"),
                Some("dependency \"q\" is in xtask"),
            ),
            (
                format!(
                    "[package]\nname = \"a\"\n[dependencies]\nq.workspace = true\n\
                     [workspace.dependencies]\nq = {dependency}\n"
                ),
                Some("dependency \"q\" is in xtask"),
            ),
        ] {
            let (_dir, root) = workspace(&manifest);
            let found = check(&root, &Rules::default(), &DELETED, false);
            assert!(found.warnings.is_empty(), "{manifest}: {found:?}");
            match expected {
                None => assert!(found.problems.is_empty(), "{manifest}: {found:?}"),
                Some(text) => {
                    assert_eq!(found.problems.len(), 1, "{manifest}: {found:?}");
                    assert!(found.problems[0].contains(text), "{manifest}: {found:?}");
                }
            }
        }
    }

    #[test]
    fn a_member_may_not_depend_on_a_deleted_crate() {
        let (_dir, root) = workspace("[workspace]\nmembers = [\"x*\"]\n");
        let text = "[package]\nname = \"xa\"\n[dependencies]\nxtask = { path = \"../xtask\" }\n";
        write(&root, "xa/Cargo.toml", text);
        let found = check(&root, &Rules::default(), &DELETED, false);
        assert_eq!(found.problems.len(), 1, "{found:?}");
        assert!(found.problems[0].starts_with("xa/Cargo.toml: dependency \"xtask\""));

        // Cargo reads these tables only in the root manifest.
        for table in ["patch.crates-io", "replace"] {
            let text =
                format!("[package]\nname = \"xa\"\n[{table}]\nq = {{ path = \"../xtask\" }}\n");
            write(&root, "xa/Cargo.toml", &text);
            let found = check(&root, &Rules::default(), &DELETED, false);
            assert!(found.problems.is_empty(), "{table}: {found:?}");
        }
    }

    /// Cargo looks for a manifest in every folder that a pattern matches, but it skips files.
    #[test]
    fn a_folder_that_stays_needs_its_manifest() {
        let (_dir, root) = workspace("[workspace]\nmembers = [\"x*\"]\n");
        let found = check(&root, &Rules::default(), &DELETED[..1], false);
        assert_eq!(found.problems.len(), 1, "{found:?}");
        assert!(found.problems[0].contains("because xtask/src/lib.rs stays"));

        write(
            &root,
            "Cargo.toml",
            "[workspace]\nmembers = [\"x*\"]\nexclude = [\"xtask\"]\n",
        );
        let found = check(&root, &Rules::default(), &DELETED[..1], false);
        assert!(found.problems.is_empty(), "{found:?}");

        write(&root, "Cargo.toml", "[workspace]\nmembers = [\"xt*\"]\n");
        write(&root, "xt.md", "notes\n");
        let found = check(&root, &Rules::default(), &DELETED, false);
        assert!(found.problems.is_empty(), "{found:?}");
    }

    /// Cargo accepts a folder without a manifest in `default-members` only if `members` matches it
    /// too and `exclude` names it.
    #[test]
    fn a_folder_that_stays_may_not_be_a_default_member() {
        let (_dir, root) = workspace("");
        for (members, default_members, exclude, is_accepted) in [
            ("xa", "xt*", "none", false),
            ("xa", "x*", "none", false),
            ("xa", "xt*", "xtask", false),
            ("x*", "xt*", "xtask", true),
            ("x*", "x*", "xtask", true),
        ] {
            let manifest = format!(
                "[workspace]\nmembers = [\"{members}\"]\n\
                 default-members = [\"{default_members}\", \"xa\"]\nexclude = [\"{exclude}\"]\n"
            );
            write(&root, "Cargo.toml", &manifest);
            let found = check(&root, &Rules::default(), &DELETED[..1], false).problems;
            assert_eq!(found.is_empty(), is_accepted, "{manifest}: {found:?}");
            let cause = format!("default-members pattern {default_members:?} still matches xtask");
            assert!(found.iter().all(|text| text.contains(&cause)), "{found:?}");
            // The folder goes away with its last file.
            let found = check(&root, &Rules::default(), &DELETED, false).problems;
            let is_empty = default_members == "xt*";
            assert_eq!(found.len(), usize::from(is_empty), "{manifest}: {found:?}");
        }
    }

    #[test]
    fn a_block_a_reset_or_a_command_can_change_the_manifest() {
        let manifest = "[workspace]\nmembers = [\n  \"xa\",\n  # press:template-only start\n  \"xtask\",\n  \
                        # press:template-only end\n]\n";
        let (_dir, root) = workspace(manifest);
        let mut rules = Rules::default();
        rules.self_remove.files = DELETED.map(str::to_owned).into();
        let found = check(&root, &rules, &DELETED, true);
        assert!(found.problems[0].contains("but [self_remove] files deletes"));
        assert!(found.problems[0].ends_with("or a [self_remove] block"));
        rules.self_remove.blocks = vec!["Cargo.toml".to_owned()];
        assert!(check(&root, &rules, &DELETED, true).problems.is_empty());
        assert_eq!(check(&root, &rules, &DELETED, false).problems.len(), 1);

        let mut rules = Rules::default();
        rules.edit.push(edit("Cargo.toml"));
        let found = check(&root, &rules, &DELETED, false);
        assert!(found.problems.is_empty(), "{found:?}");
        assert_eq!(found.warnings.len(), 1, "{found:?}");

        let mut rules = Rules::default();
        rules.reset.push(ResetRule {
            file: "Cargo.toml".to_owned(),
            stub_source: ResetStub::Inline("[workspace]\nmembers = [\"xa\"]\n".to_owned()),
        });
        let found = check(&root, &rules, &DELETED, false);
        assert!(found.problems.is_empty(), "{found:?}");
    }

    fn edit(file: &str) -> EditRule {
        EditRule {
            file: file.to_owned(),
            command: vec!["true".to_owned()],
            env: Vec::new(),
            expect: "xa".to_owned(),
        }
    }

    /// An inherited dependency has its path in the root manifest, so a command can repair it there.
    #[test]
    fn a_command_can_repair_an_inherited_dependency() {
        let (_dir, root) = workspace(
            "[workspace]\nmembers = [\"x*\"]\n[workspace.dependencies]\n\
             helper = { package = \"xtask\", path = \"xtask\" }\n",
        );
        let package = "[package]\nname = \"xa\"\n[dependencies]\n";
        write(
            &root,
            "xa/Cargo.toml",
            &format!("{package}helper.workspace = true\n"),
        );
        for (edited, warnings) in [("Cargo.toml", 1), ("xa/Cargo.toml", 1), ("other.toml", 0)] {
            let mut rules = Rules::default();
            rules.edit.push(edit(edited));
            let found = check(&root, &rules, &DELETED, false);
            assert_eq!(found.warnings.len(), warnings, "{edited}: {found:?}");
            assert_eq!(found.problems.len(), 1 - warnings, "{edited}: {found:?}");
        }
        // The path of this dependency is not in the root manifest.
        let own = format!("{package}helper = {{ path = \"../xtask\" }}\n");
        write(&root, "xa/Cargo.toml", &own);
        let mut rules = Rules::default();
        rules.edit.push(edit("Cargo.toml"));
        let found = check(&root, &rules, &DELETED, false);
        assert_eq!(found.problems.len(), 1, "{found:?}");
    }

    /// After the press, the manifests are read as they are.
    #[test]
    fn a_pressed_project_may_not_need_a_deleted_crate() {
        let dependency = "{ path = \"xtask\" }";
        for (manifest, expected) in [
            ("[workspace]\nmembers = [\"x*\"]\n".to_owned(), None),
            (
                "[workspace]\nmembers = [\"xa\", \"xt*\"]\n".to_owned(),
                Some("workspace members pattern \"xt*\" matches nothing"),
            ),
            (
                "[workspace]\nmembers = [\"x*\"]\ndefault-members = [\"xtask\"]\n".to_owned(),
                Some("workspace default-members names xtask"),
            ),
            (
                format!(
                    "[package]\nname = \"a\"\n[dependencies]\nq.workspace = true\n\
                     [workspace.dependencies]\nq = {dependency}\n"
                ),
                Some("dependency \"q\" is in xtask"),
            ),
        ] {
            let (_dir, root) = workspace(&manifest);
            fs::remove_dir_all(root.join("xtask")).expect("remove");
            let found = crates_still_needed(&root, &Rules::default(), &plan(&DELETED));
            let found = found.expect("check");
            assert_eq!(
                found.len(),
                usize::from(expected.is_some()),
                "{manifest}: {found:?}"
            );
            assert!(
                found
                    .iter()
                    .all(|text| text.contains(expected.unwrap_or_default()))
            );
        }

        let (_dir, root) = workspace("[workspace]\nmembers = [\"xa\", \"xtask\"]\n");
        let found = crates_still_needed(&root, &Rules::default(), &plan(&DELETED));
        // A command has made the crate again.
        assert!(found.expect("check").is_empty());
    }

    #[test]
    fn other_removals_and_other_languages_are_not_checked() {
        let (_dir, root) = workspace("[workspace]\nmembers = [\"xtask\"]\n");
        let mut rules = Rules::default();
        assert!(
            check(&root, &rules, &["xa/src/lib.rs"], false)
                .problems
                .is_empty()
        );
        rules.languages = Some(vec![Language::Python]);
        assert!(check(&root, &rules, &DELETED, false).problems.is_empty());
    }

    #[test]
    fn only_empty_folders_of_crates_are_deleted() {
        let (_dir, root) = workspace("[workspace]\nmembers = [\"x*\"]\n");
        fs::create_dir_all(root.join("xtask/src/empty/deep")).expect("mkdir");
        fs::create_dir_all(root.join("docs/empty")).expect("mkdir");
        for file in DELETED.iter().chain(&["xa/Cargo.toml"]) {
            fs::remove_file(root.join(file)).expect("remove");
        }
        let removed = DELETED.iter().chain(&["xa/Cargo.toml", "docs/notes.md"]);
        remove_empty_crate_folders(&root, removed.copied()).expect("clean");
        assert!(!root.join("xtask").exists());
        assert!(root.join("xa/src/lib.rs").exists() && root.join("docs/empty").exists());
    }

    #[test]
    fn folders_outside_the_root_or_behind_a_link_are_not_cleaned() {
        let (dir, root) = workspace("[workspace]\nmembers = [\"x*\"]\n");
        let root = root.join("xa");
        let outside = resolve_target_path(Path::new("."), dir.path()).join("other");
        fs::create_dir_all(outside.join("empty")).expect("mkdir");
        create_symlink_auto(&outside, &root.join("linked"), true).expect("symlink");
        for manifest in ["linked/Cargo.toml", "../other/Cargo.toml"] {
            let result = remove_empty_crate_folders(&root, [manifest]);
            assert!(result.is_err(), "{manifest}");
            assert!(outside.join("empty").is_dir(), "{manifest}");
        }
    }
}
