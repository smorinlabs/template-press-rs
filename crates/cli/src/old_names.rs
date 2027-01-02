//! Search a pressed project for the template's names, as strictly as `press verify` does.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;
use std::process::Command;

use anyhow::{Result, bail};
use template_press::{
    FindLeaksOptions, Finding, Identity, Leak, Rules, ScanContext, ScanOptions, SubstitutionTable,
    SurfaceSnapshot, VerifyConfig, apply_ignores, build_forward_map, capture_surface_snapshot,
    decode_text, find_leaks_with_snapshot, git_hardening_args, gitlink_path_strings,
    is_regular_lstat, load_verify_config, scan_pressed, scan_regenerated_output, scrubbed_git_env,
    translate_path,
};

use crate::verify_cmd::{scan_scope, splitlines_py, write_findings};

/// Every file the command creates inherits the output folder's name. Check the resolved
/// path now, even if the folder does not exist yet, using the same scan as after the command.
pub(crate) fn stale_generated_folders(ctx: &ScanContext<'_>) -> Result<Vec<String>> {
    let mut problems = Vec::new();
    let package = &ctx.source.package_name;
    if package == &ctx.dest.package_name {
        return Ok(problems);
    }
    for rule in &ctx.rules.regenerate {
        let Some(raw) = &rule.raw_dir else {
            continue;
        };
        if !raw.split('/').any(|part| part == package) {
            continue;
        }
        let moved = translate_path(&rule.file, ctx.renames)?;
        let folder = rule.destination(&moved, ctx.dest)?;
        if folder.split('/').any(|part| part == package)
            && !scan_regenerated_output("", &folder, ctx, rule.scan)?.is_empty()
        {
            problems.push(format!(
                "regenerate {raw}: the output folder keeps the old package name. \
                 Write {{package_name}} instead of {package} in the folder path."
            ));
        }
    }
    Ok(problems)
}

/// What the search needs from the template, read before the press changes it.
pub(crate) struct OldNameSearch {
    config: VerifyConfig,
    template: SurfaceSnapshot,
    /// Lines of each file that `[[verify.ignore]]` names, because `anchor` refers to them.
    ignored_files: BTreeMap<String, Vec<String>>,
}

impl OldNameSearch {
    pub(crate) fn prepare(target: &Path) -> Result<Self> {
        let config = load_verify_config(target)?;
        let mut ignored_files = BTreeMap::new();
        for ignore in &config.ignores {
            let path = target.join(&ignore.file);
            if is_regular_lstat(&path)
                && let Some(text) = decode_text(std::fs::read(&path)?)
            {
                ignored_files.insert(ignore.file.clone(), splitlines_py(&text));
            }
        }
        Ok(Self {
            config,
            template: capture_surface_snapshot(target)?,
            ignored_files,
        })
    }

    /// Find the old names left in `target`.
    pub(crate) fn run(
        &self,
        target: &Path,
        source: &Identity,
        dest: &Identity,
        rules: &Rules,
        renamed: &[(String, String)],
    ) -> Result<OldNames> {
        let (fields, substring_fields): (Vec<String>, BTreeSet<String>) =
            scan_scope(&self.config, source, rules);
        let findings = scan_pressed(
            target,
            source,
            dest,
            &ScanOptions {
                fields: &fields,
                substring_fields: &substring_fields,
                rules,
                renamed,
                source_snapshot: Some(&self.template),
            },
        )?;
        // An unused entry is not a problem here: `press verify` reports it on the template.
        let (leftovers, _unused) = apply_ignores(
            &findings,
            &self.config.ignores,
            build_forward_map(renamed),
            |file, line| {
                self.ignored_files
                    .get(file)?
                    .get(line.checked_sub(1)?)
                    .cloned()
            },
        )?;
        Ok(OldNames::new(&findings, leftovers))
    }
}

/// A file and the kind of old name in it.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Place {
    path: String,
    field: String,
    /// The text of a `[[replace]]` rule, because all those rules share one field name.
    replaced: Option<String>,
}

impl Place {
    fn new(path: &str, field: &str, value: &str) -> Self {
        Self {
            path: path.to_owned(),
            field: field.to_owned(),
            replaced: (field == "replace_rule").then(|| value.to_owned()),
        }
    }
}

/// Find every value that `press` should have replaced, such as the author, in excluded files too.
///
/// Leaves out the places that `found` accepts.
pub(crate) fn find_unreplaced(
    target: &Path,
    source: &Identity,
    rules: &Rules,
    table: &SubstitutionTable,
    renamed: &[(String, String)],
    found: &OldNames,
    snapshot: Option<&SurfaceSnapshot>,
) -> Result<Vec<Leak>> {
    let options = FindLeaksOptions {
        renamed,
        table: Some(table),
        ..FindLeaksOptions::default()
    };
    let mut leaks = find_leaks_with_snapshot(target, source, rules, &options, snapshot)?;
    leaks.retain(|leak| !found.accepts(leak));
    Ok(leaks)
}

/// Find submodules whose path the press changed in `.gitmodules`, because it cannot move them.
pub(crate) fn find_moved_submodules(
    target: &Path,
    pressed: &Path,
    snapshot: &SurfaceSnapshot,
) -> Result<Vec<Finding>> {
    let (before, after) = (submodule_paths(target)?, submodule_paths(pressed)?);
    Ok(gitlink_path_strings(snapshot)
        .into_iter()
        .filter(|path| {
            !pressed.join(path).exists() || (before.contains(path) && !after.contains(path))
        })
        .map(|path| Finding {
            field: "submodule".to_owned(),
            value: path.clone(),
            path,
            where_kind: "filename".to_owned(),
            line: None,
            col: None,
            context: String::new(),
            note: Some("press cannot move a submodule to a path with the new name".to_owned()),
        })
        .collect())
}

/// The paths that `.gitmodules` lists.
fn submodule_paths(root: &Path) -> Result<BTreeSet<String>> {
    if !is_regular_lstat(&root.join(".gitmodules")) {
        return Ok(BTreeSet::new());
    }
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(git_hardening_args())
        .args(["config", "--file", ".gitmodules", "--null"])
        .args(["--get-regexp", r"^submodule\..*\.path$"])
        .env_clear()
        .envs(scrubbed_git_env(None, None))
        .output()?;
    // Git exits with 1 when nothing matches.
    if !matches!(output.status.code(), Some(0 | 1)) {
        bail!(
            "cannot read .gitmodules: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .split('\0')
        .filter_map(|entry| entry.split_once('\n'))
        .map(|(_, path)| path.to_owned())
        .collect())
}

/// The files and folders that the commands in the rules change, at their new paths.
pub(crate) fn files_that_commands_change(
    rules: &Rules,
    renamed: &BTreeMap<String, String>,
) -> Result<BTreeSet<String>> {
    let edits = rules.edit.iter().map(|r| &r.file);
    let outputs = rules.regenerate.iter().map(|r| &r.file);
    edits
        .chain(outputs)
        .map(|file| Ok(translate_path(file, renamed)?))
        .collect()
}

/// Whether a command writes `path`, or a folder above it.
pub(crate) fn is_unfinished(path: &str, unfinished: &BTreeSet<String>) -> bool {
    Path::new(path)
        .ancestors()
        .any(|p| p.to_str().is_some_and(|p| unfinished.contains(p)))
}

/// Old names found in a pressed project.
pub(crate) struct OldNames {
    pub(crate) leftovers: Vec<Finding>,
    /// The places where `[[verify.ignore]]` accepts every old name.
    accepted: BTreeSet<Place>,
}

impl OldNames {
    /// `leftovers` are the `findings` that no `[[verify.ignore]]` accepts.
    pub(crate) fn new(findings: &[Finding], leftovers: Vec<Finding>) -> Self {
        let place = |f: &Finding| Place::new(&f.path, &f.field, &f.value);
        let mut accepted: BTreeSet<Place> = findings.iter().map(place).collect();
        for finding in &leftovers {
            accepted.remove(&place(finding));
        }
        Self {
            leftovers,
            accepted,
        }
    }

    fn accepts(&self, leak: &Leak) -> bool {
        self.accepted
            .contains(&Place::new(&leak.path, &leak.field, &leak.value))
    }

    pub(crate) fn write(&self, source: &Identity, stderr: &mut dyn Write) {
        let _ = writeln!(
            stderr,
            "error: old names remain in the new project \u{2014} no receipt written:"
        );
        write_findings(&self.leftovers, source, stderr);
    }
}
