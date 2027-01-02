//! Find names that the new project has only if a command writes them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::Result;
use serde::Serialize;
use template_press::{
    FsyncPolicy, Identity, Ignore, OwnedSandbox, RemovalPlan, ResetRule, Rules, SurfaceSnapshot,
    apply_removal_plan, apply_resets, exempt_regenerated_paths, find_absent_values_with_snapshot,
    load_verify_config, make_sandbox_with_options, py_repr,
};

use crate::rebrand_cmd::add_origin;
use crate::self_removal::{remove_listed_text, stand_in_for_removed_crates};
use crate::verify_cmd::{absent_names, restage_sandbox, scan_scope};

/// One entry of `name_warnings` in the JSON output of `press verify`.
#[derive(Serialize)]
pub(crate) struct NameWarning {
    field: String,
    value: String,
    /// The generated files and folders that have the name in the template.
    files: Vec<String>,
}

impl std::fmt::Display for NameWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let files = self.files.join(" or ");
        write!(
            f,
            "the new project will have {} only if a command writes it. In the template, {} is \
             only in {files}, and in files that the rules delete or replace. If no command writes \
             the new name to {files}, press rebrand fails after it has changed files.",
            self.field,
            py_repr(&self.value),
        )
    }
}

/// The outputs of `[[regenerate]]` that the last check searches, and where it accepts a new name.
pub(crate) fn outputs_that_may_hold_names<'a>(
    rules: &'a Rules,
    accepted: &[Ignore],
) -> Result<Vec<&'a str>> {
    let not_searched: BTreeSet<String> = exempt_regenerated_paths(rules, &BTreeMap::new())?
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    let outputs = rules.regenerate.iter().filter(|rule| {
        let folder = format!("{}/", rule.file);
        let output = if rule.raw_dir.is_some() {
            &folder
        } else {
            &rule.file
        };
        !not_searched.contains(output)
            && accepted.iter().any(|entry| {
                entry.file == rule.file
                    || (rule.raw_dir.is_some() && entry.file.starts_with(&folder))
            })
    });
    Ok(outputs.map(|rule| &*rule.file).collect())
}

/// A name that is only in files that `[[remove]]` or `[[reset]]` rules delete or replace, whether or
/// not the new project keeps `press`. It is one entry of `lost_names` in the JSON output.
#[derive(Serialize)]
pub(crate) struct LostName {
    pub(crate) field: String,
    value: String,
    files: Vec<String>,
}

impl std::fmt::Display for LostName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        const SHOWN: usize = 5;
        let shown = &self.files[..self.files.len().min(SHOWN)];
        write!(
            f,
            "{} {} is only in {}",
            self.field,
            py_repr(&self.value),
            shown.join(", ")
        )?;
        if self.files.len() > SHOWN {
            write!(f, " and {} more files", self.files.len() - SHOWN)?;
        }
        f.write_str(". [[remove]] or [[reset]] rules delete or replace that text.")
    }
}

#[derive(Default)]
pub(crate) struct LostNames {
    pub(crate) names: Vec<LostName>,
    /// A command may write the names again.
    pub(crate) may_come_back: bool,
}

/// Find the names that are nowhere after the `[[remove]]` and `[[reset]]` rules are applied.
/// `plan` has only the `[[remove]]` rules.
pub(crate) fn find_lost(
    target: &Path,
    source: &Identity,
    rules: &Rules,
    plan: &RemovalPlan,
    resets: &[(ResetRule, String)],
    snapshot: &SurfaceSnapshot,
) -> Result<LostNames> {
    if plan.members().is_empty() && resets.is_empty() {
        return Ok(LostNames::default());
    }
    let accepted = load_verify_config(target)?.ignores;
    let writes_manifest = rules.regenerate.iter().any(|rule| is_manifest(&rule.file));
    let may_come_back = !rules.edit.is_empty()
        || writes_manifest
        || !outputs_that_may_hold_names(rules, &accepted)?.is_empty();

    let owned = OwnedSandbox::new(Some(target))?;
    let fsync = FsyncPolicy::SkipSync;
    let copy = make_sandbox_with_options(target, owned.path(), fsync, Some(snapshot))?.path;
    let _ = apply_resets(&copy, resets)?;
    let _ = apply_removal_plan(&copy, plan, &BTreeMap::new())?;
    restage_sandbox(&copy)?;
    add_origin(&copy, source)?;
    let absent = match absent_names(&copy, source, rules) {
        // A manifest that a command still changes may be unreadable before.
        Err(_) if may_come_back => Vec::new(),
        found => found?,
    };
    let (_, substring) = scan_scope(&load_verify_config(target)?, source, rules);
    let removed = plan.members().into_iter().map(|member| &member.file);
    let files: BTreeSet<&String> = removed.chain(resets.iter().map(|(r, _)| &r.file)).collect();
    let mut names = Vec::new();
    for field in absent {
        let value = source.field_value(&field).unwrap_or_default();
        let mut holders = Vec::new();
        for file in &files {
            let mut only = snapshot.clone();
            only.entries.retain(|entry| entry.rel_posix() == **file);
            let needle = [(&*field, &*value)];
            let absent =
                find_absent_values_with_snapshot(target, rules, &needle, &substring, Some(&only))?;
            if absent.is_empty() {
                holders.push((*file).clone());
            }
        }
        names.push(LostName {
            field,
            value,
            files: holders,
        });
    }
    Ok(LostNames {
        names,
        may_come_back,
    })
}

/// Whether `path` is a manifest, which also says what the project is.
fn is_manifest(path: &str) -> bool {
    matches!(path, "pyproject.toml" | "package.json") || path.ends_with("Cargo.toml")
}

/// Why [`find`] has no result.
pub(crate) enum FindError {
    /// The manifests cannot be read before a command changes them.
    Unreadable(anyhow::Error),
    Other(anyhow::Error),
}

impl<E: Into<anyhow::Error>> From<E> for FindError {
    fn from(err: E) -> Self {
        Self::Other(err.into())
    }
}

/// Find the names that are only in generated files after the other rules are applied.
///
/// `plan` has only the `[[remove]]` rules. `removes_press` is whether `[self_remove]` applies too.
/// With `may_fix_manifest`, a manifest still names a deleted crate, but a command may change that.
#[expect(clippy::too_many_arguments, reason = "the state of one verify run")]
pub(crate) fn find(
    target: &Path,
    source: &Identity,
    rules: &Rules,
    plan: &RemovalPlan,
    resets: &[(ResetRule, String)],
    removes_press: bool,
    may_fix_manifest: bool,
    snapshot: &SurfaceSnapshot,
) -> Result<Vec<NameWarning>, FindError> {
    let config = load_verify_config(target)?;
    let outputs = outputs_that_may_hold_names(rules, &config.ignores)?;
    let (fields, substring) = scan_scope(&config, source, rules);
    let values: Vec<(&str, String)> = fields
        .iter()
        .filter_map(|field| Some((&**field, source.field_value(field)?)))
        .collect();
    let needles: Vec<(&str, &str)> = values.iter().map(|(field, v)| (*field, &**v)).collect();
    let mut holders: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for output in &outputs {
        let mut files = snapshot.clone();
        files
            .entries
            .retain(|entry| Path::new(&entry.rel_posix()).starts_with(output));
        let absent =
            find_absent_values_with_snapshot(target, rules, &needles, &substring, Some(&files))?;
        for (field, _) in &needles {
            if !absent.iter().any(|name| name == field) {
                holders.entry(field).or_default().push((*output).to_owned());
            }
        }
    }
    if holders.is_empty() {
        return Ok(Vec::new());
    }

    let owned = OwnedSandbox::new(Some(target))?;
    let fsync = FsyncPolicy::SkipSync;
    let copy = make_sandbox_with_options(target, owned.path(), fsync, Some(snapshot))?.path;
    let _ = apply_resets(&copy, resets)?;
    let _ = apply_removal_plan(&copy, plan, &BTreeMap::new())?;
    if removes_press {
        remove_listed_text(&copy, rules, fsync)?;
    }
    if may_fix_manifest {
        let removed = plan.members().into_iter().map(|file| &file.current_file);
        let listed = rules.self_remove.files.iter().filter(|_| removes_press);
        stand_in_for_removed_crates(&copy, removed.chain(listed))?;
    }
    restage_sandbox(&copy)?;
    add_origin(&copy, source)?;
    let absent = || {
        absent_names(&copy, source, rules).map_err(|err| {
            if may_fix_manifest {
                FindError::Unreadable(err)
            } else {
                FindError::Other(err)
            }
        })
    };
    let before = absent()?;
    for output in outputs {
        // The check needs the manifests.
        if is_manifest(output) {
            continue;
        }
        let path = copy.join(output);
        if path.is_dir() {
            std::fs::remove_dir_all(path)?;
        } else if path.exists() {
            std::fs::remove_file(path)?;
        }
    }
    restage_sandbox(&copy)?;
    let after = absent()?;
    Ok(values
        .into_iter()
        .filter(|(field, _)| {
            after.iter().any(|name| name == field) && !before.iter().any(|name| name == field)
        })
        .filter_map(|(field, value)| {
            Some(NameWarning {
                files: holders.remove(field)?,
                field: field.to_owned(),
                value,
            })
        })
        .collect())
}
