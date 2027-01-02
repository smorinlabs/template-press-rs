//! Declared file and frozen directory removal (P08 T2 and P11).
//!
//! Ported from `template_press.rebrand.remove`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::cargo_removal::remove_empty_crate_folders;
use super::clean::py_repr;
use super::identity::Identity;
use super::inventory::{IndexKind, SurfaceSnapshot, capture_surface_snapshot, rule_file_paths};
use super::pathing::{posix_normpath, translate_path};
use super::receipt::{
    REMOVE_HISTORY_MAX_BYTES, read_receipt, removed_files_from_receipt, selected_directory_history,
    validate_directory_history,
};
use super::regen::is_clean_tracked_file;
use super::removal_types::{DirectoryRemoval, RemovalMember, RemovalPlan};
use super::rules::{
    RemoveDirRule, RemoveRule, Rules, SELF_REMOVE_REASON, control_alias_key, reject_reserved,
};
use super::safety::{
    SafetyError, assert_ancestors_real, assert_under_root, file_identity_follow,
    file_identity_nofollow, git_hardening_args, is_regular_lstat, is_reparse_or_symlink, lstat_io,
    read_dir_entries_io, remove_file_io, scrubbed_git_env,
};
use super::substitutions::SubstitutionError;

/// Mode for [`plan_removals`]: live `press` or hermetic `verify`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoveMode {
    /// Real rebrand press (`"press"`).
    Press,
    /// Hermetic sandbox verification (`"verify"`).
    Verify,
}

/// One planned file removal: SOURCE-coordinate path and reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovePreview {
    /// Target-relative POSIX path in SOURCE coordinates.
    pub rel: String,
    /// Human rationale from `[[remove]]`.
    pub reason: String,
}

fn directory_git_bytes(target: &Path, args: &[&str]) -> Result<Vec<u8>, SafetyError> {
    let abs_target = std::path::absolute(target).unwrap_or_else(|_| target.to_path_buf());
    let output = Command::new("git")
        .arg("--no-optional-locks")
        .arg("--literal-pathspecs")
        .arg("-C")
        .arg(target)
        .arg(format!("--work-tree={}", abs_target.to_string_lossy()))
        .args(git_hardening_args())
        .args(args)
        .env_clear()
        .envs(scrubbed_git_env(None, None))
        .output()
        .map_err(|err| SafetyError::Io {
            context: format!("spawn git {:?} in {}", args, target.display()),
            source: err,
        })?;
    if !output.status.success() {
        return Err(SafetyError::Violation {
            detail: format!(
                "git {:?} failed in {}: {}",
                args,
                target.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        });
    }
    Ok(output.stdout)
}

fn directory_status_problems(
    target: &Path,
    root: &str,
    missing_recorded: &BTreeSet<String>,
    present_members: &BTreeSet<String>,
) -> Result<Vec<String>, SafetyError> {
    let mut problems = Vec::new();
    let raw_status = directory_git_bytes(
        target,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--",
            root,
        ],
    )?;
    let records: Vec<&[u8]> = raw_status.split(|&b| b == 0).collect();
    let mut index = 0usize;
    while index < records.len() {
        let record = records[index];
        index += 1;
        if record.is_empty() {
            continue;
        }
        if record.len() < 4 || record[2] != b' ' {
            return Err(SafetyError::Violation {
                detail: "malformed directory status record".to_owned(),
            });
        }
        let code = &record[..2];
        let rel = String::from_utf8_lossy(&record[3..]).into_owned();
        let has_second_path = code.contains(&b'R') || code.contains(&b'C');
        if has_second_path {
            if index >= records.len() || records[index].is_empty() {
                return Err(SafetyError::Violation {
                    detail: "malformed directory rename status record".to_owned(),
                });
            }
            index += 1;
        }
        let missing_history = !has_second_path
            && (code == b" D" || code == b"D ")
            && missing_recorded.contains(&rel)
            && fs::symlink_metadata(target.join(&rel)).is_err();
        if !missing_history {
            problems.push(format!(
                "remove directory {}: dirty path {}",
                py_repr(root),
                py_repr(&rel)
            ));
        }
    }

    let raw_flags = directory_git_bytes(target, &["ls-files", "-v", "-z", "--", root])?;
    for record in raw_flags.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        if record.len() < 3 || record[1] != b' ' {
            return Err(SafetyError::Violation {
                detail: "malformed directory index-flag record".to_owned(),
            });
        }
        let tag = record[0];
        let rel = String::from_utf8_lossy(&record[2..]).into_owned();
        if present_members.contains(&rel) && (tag.is_ascii_lowercase() || tag == b'S') {
            problems.push(format!(
                "remove directory {}: {} has uncommitted changes \
                 (assume-unchanged/skip-worktree) \u{2014} refused even under --allow-dirty",
                py_repr(root),
                py_repr(&rel)
            ));
        }
    }
    Ok(problems)
}

fn same_existing_directory(left: &Path, right: &Path) -> bool {
    let (Ok(lm), Ok(rm)) = (fs::symlink_metadata(left), fs::symlink_metadata(right)) else {
        return false;
    };
    if is_reparse_or_symlink(&lm)
        || is_reparse_or_symlink(&rm)
        || !lm.file_type().is_dir()
        || !rm.file_type().is_dir()
    {
        return false;
    }
    let (Ok(li), Ok(ri)) = (file_identity_nofollow(left), file_identity_nofollow(right)) else {
        return false;
    };
    li.dev == ri.dev && li.ino == ri.ino
}

fn require_exact_stored_directory_spelling(
    target: &Path,
    current_dir: &str,
) -> Result<(), SafetyError> {
    let mut parent = target.to_path_buf();
    for component in current_dir.split('/').filter(|p| !p.is_empty()) {
        let stored: Vec<(String, PathBuf)> = read_dir_entries_io(&parent)?
            .into_iter()
            .map(|entry| {
                (
                    entry.file_name().to_string_lossy().into_owned(),
                    entry.path(),
                )
            })
            .collect();
        if stored.iter().any(|(name, _)| name == component) {
            parent.push(component);
            continue;
        }
        let candidate = parent.join(component);
        let stored_alias = stored
            .iter()
            .find(|(_, stored_path)| same_existing_directory(stored_path, &candidate))
            .map(|(name, _)| name.as_str());
        let detail = stored_alias.map_or_else(
            || " on the filesystem".to_owned(),
            |name| format!(" {}", py_repr(name)),
        );
        return Err(SafetyError::Violation {
            detail: format!(
                "remove directory {}: component {} does not use exact stored spelling{detail}",
                py_repr(current_dir),
                py_repr(component)
            ),
        });
    }
    Ok(())
}

fn guard_directory_inputs(
    target: &Path,
    current_dir: &str,
    member_paths: &BTreeSet<String>,
    snapshot: &SurfaceSnapshot,
) -> Result<(), SafetyError> {
    let root = target.join(current_dir);
    let mut protected_inputs: Vec<(&str, &Path)> = Vec::new();
    for item in &snapshot.visibility_inputs {
        protected_inputs.push(("configured visibility input", item.path.as_path()));
    }
    for item in &snapshot.git_config_inputs {
        protected_inputs.push(("Git config input", item.path.as_path()));
    }
    for path in &snapshot.git_config_include_paths {
        protected_inputs.push(("declared Git config include", path.as_path()));
    }

    let resolved_root = crate::rebrand::safety::canonicalize_clean(&root)
        .unwrap_or_else(|_| std::path::absolute(&root).unwrap_or_else(|_| root.clone()));
    let root_stat = file_identity_follow(&root).ok();

    for &(origin, input_path) in &protected_inputs {
        if fs::symlink_metadata(input_path).is_err() {
            continue;
        }
        let resolved_input =
            crate::rebrand::safety::canonicalize_clean(input_path).unwrap_or_else(|_| {
                std::path::absolute(input_path).unwrap_or_else(|_| input_path.to_path_buf())
            });
        let mut under_root = resolved_input.starts_with(&resolved_root);
        if !under_root
            && let Some(rstat) = root_stat
            && rstat.dev != 0
            && rstat.ino != 0
        {
            for parent in resolved_input.ancestors().skip(1) {
                if let Ok(pstat) = file_identity_follow(parent)
                    && pstat.dev == rstat.dev
                    && pstat.ino == rstat.ino
                {
                    under_root = true;
                    break;
                }
            }
        }
        if under_root {
            return Err(SafetyError::Violation {
                detail: format!(
                    "remove directory {}: {origin} {}",
                    py_repr(current_dir),
                    py_repr(&input_path.to_string_lossy())
                ),
            });
        }
    }

    for relative in member_paths {
        let member_path = target.join(relative);
        if fs::symlink_metadata(&member_path).is_err() {
            continue;
        }
        for &(origin, input_path) in &protected_inputs {
            if fs::symlink_metadata(input_path).is_err() {
                continue;
            }
            let (Ok(mstat), Ok(istat)) = (
                file_identity_follow(&member_path),
                file_identity_follow(input_path),
            ) else {
                continue;
            };
            let same_resolved = fs::canonicalize(&member_path).ok()
                == fs::canonicalize(input_path).ok()
                && fs::canonicalize(&member_path).is_ok();
            let same_node = mstat.dev == istat.dev
                && mstat.ino == istat.ino
                && mstat.dev != 0
                && mstat.ino != 0;
            if same_resolved || same_node {
                return Err(SafetyError::Violation {
                    detail: format!(
                        "remove directory {}: {origin} {}",
                        py_repr(current_dir),
                        py_repr(relative)
                    ),
                });
            }
        }
    }
    Ok(())
}

fn format_capped_problems(problems: &[String]) -> String {
    let shown = problems.len().min(20);
    let omitted = problems.len().saturating_sub(shown);
    let mut out = problems[..shown].join("; ");
    if omitted > 0 {
        out.push_str(&format!("; {omitted} additional path(s) omitted"));
    }
    out
}

fn ensure_surface_snapshot<'a>(
    target: &Path,
    provided: Option<&'a SurfaceSnapshot>,
    lazy: &'a mut Option<SurfaceSnapshot>,
) -> Result<&'a SurfaceSnapshot, SafetyError> {
    if let Some(existing) = provided {
        return Ok(existing);
    }
    if lazy.is_none() {
        *lazy = Some(capture_surface_snapshot(target)?);
    }
    lazy.as_ref().ok_or_else(|| SafetyError::Violation {
        detail: "surface snapshot unavailable".to_owned(),
    })
}

fn freeze_directory(
    target: &Path,
    declaration: &RemoveDirRule,
    current_dir: &str,
    prior: Option<&DirectoryRemoval>,
    provided_snapshot: Option<&SurfaceSnapshot>,
    lazy_snapshot: &mut Option<SurfaceSnapshot>,
) -> Result<DirectoryRemoval, SubstitutionError> {
    let root = target.join(current_dir);
    assert_under_root(&root, target)?;
    assert_ancestors_real(&root, target)?;

    if fs::symlink_metadata(&root).is_err() {
        if let Some(prev) = prior {
            let recorded: BTreeSet<String> = prev
                .members
                .iter()
                .map(|m| m.current_file.clone())
                .collect();
            let indexed = directory_git_bytes(target, &["ls-files", "-z", "--", current_dir])?;
            for raw in indexed.split(|&b| b == 0) {
                if raw.is_empty() {
                    continue;
                }
                let rel = String::from_utf8_lossy(raw).into_owned();
                if !recorded.contains(&rel) {
                    return Err(SafetyError::Violation {
                        detail: format!(
                            "remove directory {}: tracked member {} is missing without \
                             validated prior absence history",
                            py_repr(current_dir),
                            py_repr(&rel)
                        ),
                    }
                    .into());
                }
            }
            let problems =
                directory_status_problems(target, current_dir, &recorded, &BTreeSet::new())?;
            if !problems.is_empty() {
                return Err(SafetyError::Violation {
                    detail: format_capped_problems(&problems),
                }
                .into());
            }
            let retained = prev
                .members
                .iter()
                .map(|m| RemovalMember {
                    file: m.file.clone(),
                    current_file: m.current_file.clone(),
                    reason: declaration.reason.clone(),
                    source_dir: m.source_dir.clone(),
                    missing_ok: true,
                })
                .collect();
            return Ok(DirectoryRemoval {
                dir: declaration.dir.clone(),
                current_dir: current_dir.to_owned(),
                reason: declaration.reason.clone(),
                members: retained,
            });
        }
        return Err(SafetyError::Violation {
            detail: format!(
                "remove directory {} does not exist \u{2014} stale declaration",
                py_repr(current_dir)
            ),
        }
        .into());
    }

    let root_meta = lstat_io(&root, "lstat remove directory")?;
    if !root_meta.file_type().is_dir() || root_meta.file_type().is_symlink() {
        return Err(SafetyError::Violation {
            detail: format!(
                "remove directory {} is not a real directory",
                py_repr(current_dir)
            ),
        }
        .into());
    }
    require_exact_stored_directory_spelling(target, current_dir)?;

    let mut stack = vec![root.clone()];
    while let Some(dir) = stack.pop() {
        for entry in read_dir_entries_io(&dir)? {
            let entry_path = entry.path();
            let rel = entry_path
                .strip_prefix(target)
                .unwrap_or(&entry_path)
                .to_string_lossy()
                .replace('\\', "/");
            let ft = lstat_io(&entry_path, "lstat")?.file_type();
            let name = entry.file_name().to_string_lossy().into_owned();
            if ft.is_symlink() {
                return Err(SafetyError::Violation {
                    detail: format!(
                        "remove directory {}: symlink {}",
                        py_repr(current_dir),
                        py_repr(&rel)
                    ),
                }
                .into());
            }
            if name == ".git" {
                return Err(SafetyError::Violation {
                    detail: format!(
                        "remove directory {}: embedded git boundary {}",
                        py_repr(current_dir),
                        py_repr(&rel)
                    ),
                }
                .into());
            }
            if ft.is_dir() {
                stack.push(entry_path);
            } else if !ft.is_file() {
                return Err(SafetyError::Violation {
                    detail: format!(
                        "remove directory {}: unsafe node {}",
                        py_repr(current_dir),
                        py_repr(&rel)
                    ),
                }
                .into());
            }
            if matches!(
                name.as_str(),
                ".gitignore" | ".gitattributes" | ".gitmodules"
            ) {
                return Err(SafetyError::Violation {
                    detail: format!(
                        "remove directory {}: Git visibility input {}",
                        py_repr(current_dir),
                        py_repr(&rel)
                    ),
                }
                .into());
            }
        }
    }

    let snapshot = ensure_surface_snapshot(target, provided_snapshot, lazy_snapshot)?;
    let prefix = format!("{current_dir}/");
    let root_part_count = current_dir.split('/').filter(|p| !p.is_empty()).count();
    let mut checked_prefixes: BTreeSet<String> = BTreeSet::new();
    for entry in &snapshot.entries {
        let rel = entry.rel_posix();
        let entry_parts: Vec<&str> = rel.split('/').collect();
        if !entry.tracked
            || rel == current_dir
            || rel.starts_with(&prefix)
            || entry_parts.len() < root_part_count
        {
            continue;
        }
        let candidate_prefix = entry_parts[..root_part_count].join("/");
        if !checked_prefixes.insert(candidate_prefix.clone()) {
            continue;
        }
        let indexed_root = target.join(&candidate_prefix);
        if same_existing_directory(&indexed_root, &root) {
            return Err(SafetyError::Violation {
                detail: format!(
                    "remove directory {}: tracked path {} does not use the exact directory root spelling",
                    py_repr(current_dir),
                    py_repr(&rel)
                ),
            }
            .into());
        }
    }

    let mut present = BTreeSet::new();
    let mut selected_tracked = BTreeSet::new();
    for entry in &snapshot.entries {
        let rel = entry.rel_posix();
        if !entry.tracked || !rel.starts_with(&prefix) {
            continue;
        }
        if entry.index_kind != Some(IndexKind::File) {
            let kind_str = entry.index_kind.map_or("unknown", IndexKind::as_str);
            return Err(SafetyError::Violation {
                detail: format!(
                    "remove directory {}: unsafe tracked node {}",
                    py_repr(current_dir),
                    py_repr(&format!("{rel} ({kind_str})"))
                ),
            }
            .into());
        }
        selected_tracked.insert(rel.clone());
        let p = target.join(&entry.rel);
        if fs::symlink_metadata(&p).is_ok() && is_regular_lstat(&p) {
            present.insert(rel);
        }
    }

    let prior_missing: BTreeSet<String> = prior
        .into_iter()
        .flat_map(|p| p.members.iter())
        .filter(|m| fs::symlink_metadata(target.join(&m.current_file)).is_err())
        .map(|m| m.current_file.clone())
        .collect();
    if let Some(missing) = selected_tracked
        .iter()
        .find(|p| !present.contains(*p) && !prior_missing.contains(*p))
    {
        return Err(SafetyError::Violation {
            detail: format!(
                "remove directory {}: tracked member {} is missing without validated prior \
                 absence history",
                py_repr(current_dir),
                py_repr(missing)
            ),
        }
        .into());
    }
    let all_members_set: BTreeSet<String> = present.union(&prior_missing).cloned().collect();
    guard_directory_inputs(target, current_dir, &all_members_set, snapshot)?;

    let problems = directory_status_problems(target, current_dir, &prior_missing, &present)?;
    if !problems.is_empty() {
        return Err(SafetyError::Violation {
            detail: format_capped_problems(&problems),
        }
        .into());
    }

    if snapshot
        .entries
        .iter()
        .any(|e| e.rel_posix() == current_dir && e.index_kind == Some(IndexKind::Gitlink))
    {
        return Err(SafetyError::Violation {
            detail: format!("remove directory {}: root gitlink", py_repr(current_dir)),
        }
        .into());
    }

    let mut combined: Vec<RemovalMember> = present
        .iter()
        .map(|rel| RemovalMember {
            file: rel.clone(),
            current_file: rel.clone(),
            reason: declaration.reason.clone(),
            source_dir: Some(current_dir.to_owned()),
            missing_ok: false,
        })
        .collect();
    if let Some(prev) = prior {
        for member in &prev.members {
            if prior_missing.contains(&member.current_file) {
                combined.push(RemovalMember {
                    file: member.file.clone(),
                    current_file: member.current_file.clone(),
                    reason: declaration.reason.clone(),
                    source_dir: member.source_dir.clone(),
                    missing_ok: true,
                });
            }
        }
    }

    let mut seen_current: BTreeMap<String, String> = BTreeMap::new();
    let mut seen_audit: BTreeMap<String, String> = BTreeMap::new();
    for member in &combined {
        if member
            .file
            .chars()
            .any(|ch| (ch as u32) < 0x20 || ch == '\x7f')
        {
            return Err(SafetyError::Violation {
                detail: format!(
                    "remove directory {}: unsafe member path {}",
                    py_repr(current_dir),
                    py_repr(&member.file)
                ),
            }
            .into());
        }
        reject_reserved("[[remove]] directory member", &member.file)?;
        if let Some(leaf) = member.file.rsplit('/').next()
            && matches!(leaf, ".gitignore" | ".gitattributes" | ".gitmodules")
        {
            return Err(SafetyError::Violation {
                detail: format!(
                    "remove directory {}: Git visibility input {}",
                    py_repr(current_dir),
                    py_repr(&member.file)
                ),
            }
            .into());
        }
        let alias = control_alias_key(&member.current_file);
        if let Some(prev_file) = seen_current.insert(alias, member.current_file.clone()) {
            return Err(SafetyError::Violation {
                detail: format!(
                    "remove directory {}: alias-colliding members {} and {}",
                    py_repr(current_dir),
                    py_repr(&prev_file),
                    py_repr(&member.current_file)
                ),
            }
            .into());
        }
        let audit_alias = control_alias_key(&member.file);
        if let Some(prev_audit) = seen_audit.insert(audit_alias, member.file.clone()) {
            return Err(SafetyError::Violation {
                detail: format!(
                    "remove directory {}: alias-colliding audit members {} and {}",
                    py_repr(current_dir),
                    py_repr(&prev_audit),
                    py_repr(&member.file)
                ),
            }
            .into());
        }
    }

    combined.sort_by(|a, b| {
        a.file
            .cmp(&b.file)
            .then(a.current_file.cmp(&b.current_file))
    });
    Ok(DirectoryRemoval {
        dir: declaration.dir.clone(),
        current_dir: current_dir.to_owned(),
        reason: declaration.reason.clone(),
        members: combined,
    })
}

fn paths_overlap(left: &str, right: &str) -> bool {
    let lk = control_alias_key(left);
    let rk = control_alias_key(right);
    lk == rk || lk.starts_with(&format!("{rk}/")) || rk.starts_with(&format!("{lk}/"))
}

fn guard_frozen_remove_path(path: &Path, target: &Path) -> Result<(), SafetyError> {
    assert_under_root(path, target)?;
    assert_ancestors_real(path, target)?;
    Ok(())
}

fn guard_directory_history(target: &Path, prior: &DirectoryRemoval) -> Result<(), SafetyError> {
    let root = target.join(&prior.current_dir);
    guard_frozen_remove_path(&root, target)?;
    if let Ok(meta) = fs::symlink_metadata(&root)
        && !meta.file_type().is_dir()
    {
        return Err(SafetyError::Violation {
            detail: format!(
                "remove directory {} is not a real directory",
                py_repr(&prior.current_dir)
            ),
        });
    }
    for member in &prior.members {
        let path = target.join(&member.current_file);
        guard_frozen_remove_path(&path, target)?;
        if fs::symlink_metadata(&path).is_ok() && !is_regular_lstat(&path) {
            return Err(SafetyError::Violation {
                detail: format!(
                    "remove target {} is not a regular file",
                    py_repr(&member.current_file)
                ),
            });
        }
    }
    Ok(())
}

/// Freeze active file/directory removals and retain validated inactive directory history.
pub fn plan_removals(
    target: &Path,
    rules: &Rules,
    source: &Identity,
    receipt_text: Option<&str>,
    mode: RemoveMode,
    legacy_removed: Option<&BTreeMap<String, String>>,
) -> Result<RemovalPlan, SubstitutionError> {
    plan_removals_with_snapshot(
        target,
        rules,
        source,
        receipt_text,
        mode,
        legacy_removed,
        None,
    )
}

/// Snapshot-reusing variant of [`plan_removals`].
pub fn plan_removals_with_snapshot(
    target: &Path,
    rules: &Rules,
    source: &Identity,
    receipt_text: Option<&str>,
    mode: RemoveMode,
    legacy_removed: Option<&BTreeMap<String, String>>,
    snapshot: Option<&SurfaceSnapshot>,
) -> Result<RemovalPlan, SubstitutionError> {
    let history = selected_directory_history(receipt_text, source, !rules.remove_dirs.is_empty())?;
    let history_by_dir: BTreeMap<&str, &DirectoryRemoval> =
        history.iter().map(|row| (row.dir.as_str(), row)).collect();
    let mut directories = Vec::new();
    if !rules.remove_dirs.is_empty() {
        let mut lazy_snapshot: Option<SurfaceSnapshot> = None;
        for declaration in &rules.remove_dirs {
            for row in &history {
                if declaration.dir != row.dir
                    && (paths_overlap(&declaration.dir, &row.dir)
                        || paths_overlap(&declaration.dir, &row.current_dir))
                {
                    return Err(SafetyError::Violation {
                        detail: "directory declaration conflicts with recorded history aliases"
                            .to_owned(),
                    }
                    .into());
                }
            }
            let prior = history_by_dir
                .get(declaration.dir.as_str())
                .map(|row| DirectoryRemoval {
                    dir: row.dir.clone(),
                    current_dir: row.current_dir.clone(),
                    reason: declaration.reason.clone(),
                    members: row
                        .members
                        .iter()
                        .map(|m| RemovalMember {
                            reason: declaration.reason.clone(),
                            ..m.clone()
                        })
                        .collect(),
                });
            if let Some(ref prev) = prior {
                guard_directory_history(target, prev)?;
            }
            if mode == RemoveMode::Verify
                && let Some(prev) = prior
            {
                let members: BTreeSet<String> = prev
                    .members
                    .iter()
                    .map(|m| m.current_file.clone())
                    .collect();
                let shared_dir_snapshot =
                    ensure_surface_snapshot(target, snapshot, &mut lazy_snapshot)?;
                guard_directory_inputs(target, &prev.current_dir, &members, shared_dir_snapshot)?;
                directories.push(prev);
                continue;
            }
            let mut current_dir = declaration.dir.clone();
            if let Some(ref prev) = prior
                && prev.current_dir != declaration.dir
            {
                let declared_path = target.join(&declaration.dir);
                guard_frozen_remove_path(&declared_path, target)?;
                if fs::symlink_metadata(&declared_path).is_ok() {
                    return Err(SafetyError::Violation {
                        detail: format!(
                            "remove directory {} conflicts with recorded current root {}; \
                             restore a coherent root",
                            py_repr(&declaration.dir),
                            py_repr(&prev.current_dir)
                        ),
                    }
                    .into());
                }
                current_dir = prev.current_dir.clone();
            }
            directories.push(freeze_directory(
                target,
                declaration,
                &current_dir,
                prior.as_ref(),
                snapshot,
                &mut lazy_snapshot,
            )?);
        }
    }

    let owned_legacy;
    let legacy = match legacy_removed {
        Some(l) => l,
        None => {
            owned_legacy = removed_files_from_receipt(receipt_text);
            &owned_legacy
        }
    };
    let file_members: Vec<RemovalMember> = rules
        .remove
        .iter()
        .map(|rule| RemovalMember {
            file: rule.file.clone(),
            current_file: rule.file.clone(),
            reason: rule.reason.clone(),
            source_dir: None,
            missing_ok: legacy.contains_key(&rule.file),
        })
        .collect();
    let declared: BTreeSet<&str> = rules.remove_dirs.iter().map(|r| r.dir.as_str()).collect();
    let retained_history: Vec<DirectoryRemoval> = history
        .into_iter()
        .filter(|row| !declared.contains(row.dir.as_str()))
        .collect();
    let plan = RemovalPlan {
        files: file_members,
        directories,
        retained_history,
    };
    validate_removal_plan(&plan)?;
    validate_removal_conflicts(rules, &plan, &BTreeMap::new())?;
    Ok(plan)
}

/// Expose frozen members to file-oriented plan gates without mutating `rules` unnecessarily.
#[must_use]
pub fn removal_rules_view(rules: &Rules, plan: &RemovalPlan) -> Rules {
    let files: Vec<RemoveRule> = plan
        .members()
        .into_iter()
        .map(|m| RemoveRule {
            file: m.current_file.clone(),
            reason: m.reason.clone(),
        })
        .collect();
    let dirs: Vec<RemoveDirRule> = plan
        .directories
        .iter()
        .map(|d| RemoveDirRule {
            dir: d.current_dir.clone(),
            reason: d.reason.clone(),
        })
        .collect();
    let mut updated = rules.clone();
    updated.remove = files;
    updated.remove_dirs = dirs;
    updated
}

/// Refuse resolved active removal overlaps against writers, reset stubs, and files.
pub fn validate_removal_conflicts(
    rules: &Rules,
    plan: &RemovalPlan,
    renamed: &BTreeMap<String, String>,
) -> Result<(), SubstitutionError> {
    let translated = translate_removal_plan(plan, renamed)?;
    validate_removal_plan(&translated)?;
    let has_history = !translated.directories.is_empty() || !translated.retained_history.is_empty();
    if has_history {
        let mut seen_current = BTreeSet::new();
        for member in translated.files.iter().chain(
            translated
                .directories
                .iter()
                .chain(translated.retained_history.iter())
                .flat_map(|d| d.members.iter()),
        ) {
            if !seen_current.insert(control_alias_key(&member.current_file)) {
                return Err(SafetyError::Violation {
                    detail: "removal plan has duplicate or alias current paths".to_owned(),
                }
                .into());
            }
        }
    }
    let mut writers: Vec<(&str, String)> = Vec::new();
    for rule in &rules.edit {
        writers.push(("edit", translate_path(&rule.file, renamed)?));
    }
    for rule in &rules.regenerate {
        writers.push(("regenerate", translate_path(&rule.file, renamed)?));
    }
    for rule in &rules.reset {
        writers.push(("reset", translate_path(&rule.file, renamed)?));
    }
    let mut stubs = Vec::new();
    for rule in &rules.reset {
        if let super::rules::ResetStub::File(ref sf) = rule.stub_source {
            stubs.push(translate_path(sf, renamed)?);
        }
    }

    for directory in &translated.directories {
        for &(kind, ref path) in &writers {
            if paths_overlap(&directory.current_dir, path) {
                return Err(SafetyError::Violation {
                    detail: format!(
                        "remove directory {} has resolved {kind} writer overlap at {}",
                        py_repr(&directory.current_dir),
                        py_repr(path)
                    ),
                }
                .into());
            }
        }
        for path in &stubs {
            if paths_overlap(&directory.current_dir, path) {
                return Err(SafetyError::Violation {
                    detail: format!(
                        "remove directory {} has resolved stub_file overlap at {}",
                        py_repr(&directory.current_dir),
                        py_repr(path)
                    ),
                }
                .into());
            }
        }
        for member in &translated.files {
            if paths_overlap(&directory.current_dir, &member.current_file) {
                return Err(SafetyError::Violation {
                    detail: "resolved file/directory removal overlap".to_owned(),
                }
                .into());
            }
        }
    }
    Ok(())
}

/// Render every frozen file and directory member before mutation.
#[must_use]
pub fn render_frozen_remove_plan(plan: &RemovalPlan) -> String {
    let mut lines =
        vec!["Remove (frozen declared deletions, applied after the rewrite pass):".to_owned()];
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for member in &plan.files {
        let location = if member.file == member.current_file {
            String::new()
        } else {
            format!(" \u{2192} {}", member.current_file)
        };
        lines.push(format!(
            "  [remove ] {}{location}  \u{2014}  {}",
            member.file, member.reason
        ));
        if let Some((head, _)) = member.file.split_once('/') {
            *counts.entry(head.to_owned()).or_insert(0) += 1;
        }
    }
    for directory in &plan.directories {
        let count = directory.members.len();
        let noun = if count == 1 { "file" } else { "files" };
        lines.push(format!(
            "  [remove ] {}/ ({count} {noun}, dir) \u{2014} {}",
            directory.current_dir, directory.reason
        ));
        for member in &directory.members {
            let location = if member.file == member.current_file {
                String::new()
            } else {
                format!(" \u{2192} {}", member.current_file)
            };
            lines.push(format!("    member {}{location}", member.file));
        }
    }
    for (dirname, count) in counts {
        let noun = if count == 1 { "file" } else { "files" };
        lines.push(format!("  removing {count} {noun} under {dirname}/"));
    }
    lines.join("\n")
}

/// Render file-only removal plan with per-top-level-directory summaries (spec E5(b)).
#[must_use]
pub fn render_remove_plan(rules: &Rules) -> String {
    let mut lines = vec!["Remove (declared deletions, applied after the rewrite pass):".to_owned()];
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for rule in &rules.remove {
        lines.push(format!(
            "  [remove ] {}  \u{2014}  {}",
            rule.file, rule.reason
        ));
        if let Some((head, _)) = rule.file.split_once('/') {
            *counts.entry(head.to_owned()).or_insert(0) += 1;
        }
    }
    for (dirname, count) in counts {
        let noun = if count == 1 { "file" } else { "files" };
        lines.push(format!("  removing {count} {noun} under {dirname}/"));
    }
    lines.join("\n")
}

/// Refuse standalone target-relative argv paths deleted by active file `[[remove]]` rules.
pub fn remove_command_conflicts(
    rules: &Rules,
    renamed: &BTreeMap<String, String>,
) -> Result<Vec<String>, super::identity::ValidationError> {
    let mut removed: BTreeMap<String, &str> = BTreeMap::new();
    for r in &rules.remove {
        removed.insert(control_alias_key(&r.file), r.file.as_str());
        removed.insert(
            control_alias_key(&translate_path(&r.file, renamed)?),
            r.file.as_str(),
        );
    }
    if removed.is_empty() {
        return Ok(Vec::new());
    }
    let mut problems = Vec::new();
    let command_sets: Vec<(&str, &str, &[String])> = rules
        .edit
        .iter()
        .map(|d| ("edit", d.file.as_str(), d.command.as_slice()))
        .chain(
            rules
                .regenerate
                .iter()
                .map(|d| ("regenerate", d.file.as_str(), d.command.as_slice())),
        )
        .collect();
    for (kind, file, command) in command_sets {
        for element in command {
            let norm = posix_normpath(&element.replace('\\', "/"));
            if let Some(&removed_file) = removed.get(&control_alias_key(&norm)) {
                problems.push(format!(
                    "remove target {}: argv element {} in the [[{kind}]] command for {} \
                     names its original or renamed location (including filesystem aliases) \
                     \u{2014} the removal would delete it before the command runs; drop one declaration",
                    py_repr(removed_file),
                    py_repr(element),
                    py_repr(file)
                ));
            }
        }
    }
    Ok(problems)
}

/// Find command argv paths removed by the frozen removal plan (files and directories).
pub fn frozen_remove_command_conflicts(
    rules: &Rules,
    plan: &RemovalPlan,
    renamed: &BTreeMap<String, String>,
) -> Result<Vec<String>, super::identity::ValidationError> {
    if plan.directories.is_empty() {
        return remove_command_conflicts(&removal_rules_view(rules, plan), renamed);
    }
    let mut removed: BTreeMap<String, String> = BTreeMap::new();
    for member in plan.members() {
        let current = translate_path(&member.current_file, renamed)?;
        removed.insert(
            control_alias_key(&member.current_file),
            member.current_file.clone(),
        );
        removed.insert(control_alias_key(&current), member.current_file.clone());
    }
    let mut directory_roots: Vec<(String, String)> = Vec::new();
    for directory in &plan.directories {
        let current_dir = translate_path(&directory.current_dir, renamed)?;
        directory_roots.push((directory.current_dir.clone(), directory.current_dir.clone()));
        directory_roots.push((current_dir.clone(), directory.current_dir.clone()));
        removed.insert(
            control_alias_key(&directory.current_dir),
            directory.current_dir.clone(),
        );
        removed.insert(
            control_alias_key(&current_dir),
            directory.current_dir.clone(),
        );
    }

    let mut problems = Vec::new();
    let command_sets: Vec<(&str, &str, &[String])> = rules
        .edit
        .iter()
        .map(|d| ("edit", d.file.as_str(), d.command.as_slice()))
        .chain(
            rules
                .regenerate
                .iter()
                .map(|d| ("regenerate", d.file.as_str(), d.command.as_slice())),
        )
        .collect();
    for (kind, file, command) in command_sets {
        for element in command {
            let norm = posix_normpath(&element.replace('\\', "/"));
            let alias = control_alias_key(&norm);
            let matching_root = directory_roots.iter().find_map(|(root, declared)| {
                let rk = control_alias_key(root);
                (alias == rk || alias.starts_with(&format!("{rk}/"))).then_some(declared.as_str())
            });
            let hit = removed.get(&alias).map(String::as_str).or(matching_root);
            if let Some(target_name) = hit {
                problems.push(format!(
                    "frozen removal {}: argv element {} in the [[{kind}]] command for {} \
                     names a removed path",
                    py_repr(target_name),
                    py_repr(element),
                    py_repr(file)
                ));
            }
        }
    }
    Ok(problems)
}

/// Plan-time preflight for declared `[[remove]]` file targets.
pub fn preflight_remove_targets(
    target: &Path,
    rules: &Rules,
    previously_removed: &BTreeSet<String>,
) -> Result<Vec<String>, SafetyError> {
    preflight_remove_targets_with_snapshot(target, rules, previously_removed, None)
}

/// Snapshot-reusing variant of [`preflight_remove_targets`].
pub fn preflight_remove_targets_with_snapshot(
    target: &Path,
    rules: &Rules,
    previously_removed: &BTreeSet<String>,
    snapshot: Option<&SurfaceSnapshot>,
) -> Result<Vec<String>, SafetyError> {
    check_remove_targets(target, rules, previously_removed, snapshot, true)
}

/// Check the `[[remove]]` file targets. Only if `committed`, they must be tracked and have no
/// uncommitted changes. Otherwise, Git must only not ignore them.
pub fn check_remove_targets(
    target: &Path,
    rules: &Rules,
    previously_removed: &BTreeSet<String>,
    snapshot: Option<&SurfaceSnapshot>,
    committed: bool,
) -> Result<Vec<String>, SafetyError> {
    if rules.remove.is_empty() {
        return Ok(Vec::new());
    }
    let mut problems = Vec::new();
    let tracked = rule_file_paths(target, snapshot, committed)?;
    for rule in &rules.remove {
        let by_press = rule.reason == SELF_REMOVE_REASON;
        let table = if by_press {
            "[self_remove] files:"
        } else {
            "remove target"
        };
        let prefix = format!("{table} {}: ", rule.file);
        let path = target.join(&rule.file);
        let is_missing = fs::symlink_metadata(&path).is_err();
        // Before the other checks, because some systems refuse to look for such a name.
        if by_press
            && is_missing
            && rule.file.contains(['*', '?', '['])
            && !previously_removed.contains(&rule.file)
        {
            problems.push(format!(
                "{prefix}does not exist. A pattern does not work here, so list each file"
            ));
            continue;
        }
        if let Err(err) =
            assert_under_root(&path, target).and_then(|()| assert_ancestors_real(&path, target))
        {
            problems.push(format!("{prefix}{err}"));
            continue;
        }
        if is_missing {
            if previously_removed.contains(&rule.file) {
                continue;
            }
            if by_press {
                problems.push(format!(
                    "{prefix}does not exist. Delete the entry or restore the file"
                ));
                continue;
            }
            problems.push(format!(
                "{prefix}does not exist \u{2014} a stale [[remove]] is config drift, \
                 never a silent no-op; delete the declaration or restore the file"
            ));
            continue;
        }
        if !tracked.contains(&rule.file) {
            if path.is_dir() {
                let advice = if by_press {
                    "List each file in it".to_owned()
                } else {
                    format!("Write dir = \"{}\" instead of file", rule.file)
                };
                problems.push(format!("{prefix}is a folder. {advice}"));
                continue;
            }
            let mut folders = path.ancestors().skip(1).take_while(|dir| *dir != target);
            if folders.any(|dir| dir.join(".git").exists()) {
                problems.push(format!(
                    "{prefix}is in another Git repository (a submodule), so press cannot delete it"
                ));
                continue;
            }
            problems.push(format!(
                "{prefix}not git-tracked (targets must be committed so git provides the undo path)"
            ));
            continue;
        }
        if !is_regular_lstat(&path) {
            problems.push(format!("{prefix}not a regular file (no-follow check)"));
            continue;
        }
        if committed && !is_clean_tracked_file(target, &rule.file)? {
            problems.push(format!(
                "{prefix}has uncommitted changes \u{2014} refused even under --allow-dirty \
                 (git restores only committed content)"
            ));
        }
    }
    Ok(problems)
}

/// Delete declared `[[remove]]` file targets at their post-rename coordinates.
pub fn apply_removals(
    target: &Path,
    rules: &Rules,
    renamed: &BTreeMap<String, String>,
    previously_removed: &BTreeSet<String>,
) -> Result<Vec<String>, SubstitutionError> {
    let mut removed = Vec::new();
    for rule in &rules.remove {
        let rel = translate_path(&rule.file, renamed)?;
        let path = target.join(&rel);
        assert_under_root(&path, target)?;
        assert_ancestors_real(&path, target)?;
        if fs::symlink_metadata(&path).is_err() {
            if previously_removed.contains(&rule.file) {
                continue;
            }
            return Err(SafetyError::Violation {
                detail: format!("remove target {rel} does not exist at apply time"),
            }
            .into());
        }
        if !is_regular_lstat(&path) {
            return Err(SafetyError::Violation {
                detail: format!(
                    "remove target {rel} is not a regular file at apply time (no-follow check)"
                ),
            }
            .into());
        }
        remove_file_io(&path, "unlink remove target")?;
        removed.push(rel);
    }
    Ok(removed)
}

/// Read `press/press-receipt.toml`, bounding allocation whenever `[[remove_dir]]` rules are active.
pub fn removal_receipt_text(
    target: &Path,
    rules: &Rules,
) -> Result<Option<String>, SubstitutionError> {
    let max_bytes = (!rules.remove_dirs.is_empty()).then_some(REMOVE_HISTORY_MAX_BYTES);
    read_receipt(target, max_bytes)
}

/// Translate `current_file` / `current_dir` coordinates while preserving source audit fields.
pub fn translate_removal_plan(
    plan: &RemovalPlan,
    renamed: &BTreeMap<String, String>,
) -> Result<RemovalPlan, super::identity::ValidationError> {
    let map_member =
        |m: &RemovalMember| -> Result<RemovalMember, super::identity::ValidationError> {
            Ok(RemovalMember {
                current_file: translate_path(&m.current_file, renamed)?,
                ..m.clone()
            })
        };
    let map_dir =
        |d: &DirectoryRemoval| -> Result<DirectoryRemoval, super::identity::ValidationError> {
            Ok(DirectoryRemoval {
                current_dir: translate_path(&d.current_dir, renamed)?,
                members: d
                    .members
                    .iter()
                    .map(map_member)
                    .collect::<Result<Vec<_>, _>>()?,
                ..d.clone()
            })
        };
    Ok(RemovalPlan {
        files: plan
            .files
            .iter()
            .map(map_member)
            .collect::<Result<Vec<_>, _>>()?,
        directories: plan
            .directories
            .iter()
            .map(map_dir)
            .collect::<Result<Vec<_>, _>>()?,
        retained_history: plan
            .retained_history
            .iter()
            .map(map_dir)
            .collect::<Result<Vec<_>, _>>()?,
    })
}

/// Flat `[[press.remove]]` rows paired with frozen/retained `[[press.remove_dir]]` rows.
pub type RemovalReceiptMetadata = (Vec<(String, String)>, Vec<DirectoryRemoval>);

/// Build and validate flat `[[press.remove]]` + `[[press.remove_dir]]` receipt metadata.
pub fn removal_receipt_metadata(
    plan: &RemovalPlan,
    legacy_removed: &BTreeMap<String, String>,
    removed: Option<&BTreeSet<String>>,
) -> Result<RemovalReceiptMetadata, super::identity::ValidationError> {
    let mut directories = Vec::with_capacity(plan.directories.len() + plan.retained_history.len());
    directories.extend(plan.directories.iter().cloned());
    directories.extend(plan.retained_history.iter().cloned());

    let mut removals: Vec<(String, String)> = Vec::new();
    let mut emitted = BTreeSet::new();
    for member in &plan.files {
        if removed.is_none()
            || removed.is_some_and(|r| r.contains(&member.current_file))
            || member.missing_ok
        {
            emitted.insert(member.file.clone());
            removals.push((member.file.clone(), member.reason.clone()));
        }
    }
    for dir in &directories {
        for member in &dir.members {
            emitted.insert(member.file.clone());
            removals.push((member.file.clone(), member.reason.clone()));
        }
    }
    for (file, reason) in legacy_removed {
        if !emitted.contains(file) {
            removals.push((file.clone(), reason.clone()));
        }
    }
    if !directories.is_empty() {
        validate_directory_history(&directories, &removals)?;
    }
    Ok((removals, directories))
}

/// Validate all frozen directory history in `plan` before mutation or unlink.
pub fn validate_removal_plan(plan: &RemovalPlan) -> Result<(), super::identity::ValidationError> {
    let mut history = Vec::with_capacity(plan.directories.len() + plan.retained_history.len());
    history.extend(plan.directories.iter().cloned());
    history.extend(plan.retained_history.iter().cloned());
    if history.is_empty() {
        return Ok(());
    }
    let mut rows: Vec<(String, String)> = plan
        .files
        .iter()
        .map(|m| (m.file.clone(), m.reason.clone()))
        .collect();
    for dir in &history {
        for member in &dir.members {
            rows.push((member.file.clone(), member.reason.clone()));
        }
    }
    validate_directory_history(&history, &rows)
}

/// Unlink frozen members and remove only their empty bounded ancestor directories.
pub fn apply_removal_plan(
    target: &Path,
    plan: &RemovalPlan,
    renamed: &BTreeMap<String, String>,
) -> Result<Vec<String>, SubstitutionError> {
    let translated = translate_removal_plan(plan, renamed)?;
    validate_removal_plan(&translated)?;

    let mut cleanup = BTreeSet::new();
    for directory in &translated.directories {
        cleanup.insert(directory.current_dir.clone());
        let root_prefix = format!("{}/", directory.current_dir);
        for member in &directory.members {
            let mut cur = member.current_file.as_str();
            while let Some((parent, _)) = cur.rsplit_once('/') {
                if parent == directory.current_dir {
                    break;
                }
                if !parent.starts_with(&root_prefix) {
                    return Err(SafetyError::Violation {
                        detail: "directory member escaped its recorded current root".to_owned(),
                    }
                    .into());
                }
                cleanup.insert(parent.to_owned());
                cur = parent;
            }
        }
    }

    let mut removed = Vec::new();
    for member in translated.members() {
        let rel = &member.current_file;
        let path = target.join(rel);
        guard_frozen_remove_path(&path, target)?;
        if fs::symlink_metadata(&path).is_err() {
            if member.missing_ok {
                continue;
            }
            return Err(SafetyError::Violation {
                detail: format!(
                    "remove target {} does not exist at apply time",
                    py_repr(rel)
                ),
            }
            .into());
        }
        if !is_regular_lstat(&path) {
            return Err(SafetyError::Violation {
                detail: format!(
                    "remove target {} is not a regular file at apply time (no-follow check)",
                    py_repr(rel)
                ),
            }
            .into());
        }
        remove_file_io(&path, "unlink")?;
        removed.push(rel.clone());
    }

    let mut cleanup_ordered: Vec<String> = cleanup.into_iter().collect();
    cleanup_ordered.sort_by(|a, b| {
        b.matches('/')
            .count()
            .cmp(&a.matches('/').count())
            .then_with(|| a.cmp(b))
    });
    for rel in cleanup_ordered {
        let path = target.join(&rel);
        guard_frozen_remove_path(&path, target)?;
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            return Err(SafetyError::Violation {
                detail: format!("remove directory {} is not a real directory", py_repr(&rel)),
            }
            .into());
        }
        match fs::remove_dir(&path) {
            Ok(()) => {}
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::NotFound
                        | std::io::ErrorKind::DirectoryNotEmpty
                        | std::io::ErrorKind::AlreadyExists
                ) => {}
            Err(err) => {
                return Err(SafetyError::Io {
                    context: format!("rmdir {}", path.display()),
                    source: err,
                }
                .into());
            }
        }
    }
    let files = translated.members().into_iter();
    remove_empty_crate_folders(target, files.map(|member| &*member.current_file))?;
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use tempfile::TempDir;

    use super::{
        RemoveMode, apply_removal_plan, apply_removals, frozen_remove_command_conflicts,
        plan_removals, preflight_remove_targets, removal_receipt_metadata, removal_receipt_text,
        removal_rules_view, remove_command_conflicts, render_frozen_remove_plan,
        render_remove_plan, translate_removal_plan, validate_removal_conflicts,
    };
    use crate::rebrand::engine::ApplyReport;
    use crate::rebrand::identity::Identity;
    use crate::rebrand::receipt::{ReceiptData, write_receipt};
    use crate::rebrand::rules::{EditRule, RemoveDirRule, RemoveRule, Rules};
    use crate::rebrand::safety::{
        create_symlink_auto, git_hardening_args, resolve_target_path, scrubbed_git_env,
    };

    fn canonical_tempdir() -> (TempDir, PathBuf) {
        let td = TempDir::new().expect("tempdir");
        let path = resolve_target_path(Path::new("."), td.path());
        (td, path)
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

    fn write(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }
        fs::write(path, text).expect("write");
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

    fn dst_id() -> Identity {
        Identity {
            package_name: "acme_tool".to_owned(),
            repo_name: "acme-tool".to_owned(),
            app_name: "at".to_owned(),
            author: "Acme Author".to_owned(),
            email: "acme@example.com".to_owned(),
            owner: "acmelabs".to_owned(),
            display_name: None,
            npm_name: None,
            cli_name: None,
            cargo_names: BTreeMap::new(),
        }
    }

    #[test]
    fn removal_refuses_ignored_replacement_after_planning() {
        let (_td, repo) = canonical_tempdir();
        init_repo(&repo);
        let file = "template.txt";
        write(&repo.join(file), "committed\n");
        git(&repo, &["add", file]);
        git(&repo, &["commit", "-q", "-m", "initial"]);
        let snapshot = super::capture_surface_snapshot(&repo).expect("plan");
        let mut rules = Rules::default();
        rules.remove.push(RemoveRule {
            file: file.to_owned(),
            reason: "template only".to_owned(),
        });
        let preflight = || {
            super::preflight_remove_targets_with_snapshot(
                &repo,
                &rules,
                &BTreeSet::new(),
                Some(&snapshot),
            )
            .expect("preflight")
        };
        assert!(preflight().is_empty());

        git(&repo, &["rm", "-q", file]);
        write(&repo.join(".gitignore"), "template.txt\n");
        git(&repo, &["add", ".gitignore"]);
        git(&repo, &["commit", "-q", "-m", "stop tracking"]);
        write(&repo.join(file), "uncommitted replacement\n");
        assert!(
            !preflight().is_empty(),
            "ignored replacement must be refused"
        );
    }

    #[test]
    fn frozen_directory_and_file_removal_plan_conflicts_and_apply() {
        let (_td, base) = canonical_tempdir();
        let repo = base.join("rem_repo");
        init_repo(&repo);
        write(&repo.join("docs/history/sub/a.md"), "old\n");
        write(&repo.join("docs/history/b.md"), "old2\n");
        write(&repo.join("ci/template-only.yml"), "ci\n");
        write(&repo.join("keep.txt"), "keep\n");
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "init"]);

        let src = src_id();
        let dst = dst_id();
        let mut rules = Rules::default();
        rules.remove.push(RemoveRule {
            file: "ci/template-only.yml".to_owned(),
            reason: "template CI".to_owned(),
        });
        rules.remove_dirs.push(RemoveDirRule {
            dir: "docs/history".to_owned(),
            reason: "template history".to_owned(),
        });

        assert!(
            removal_receipt_text(&repo, &rules)
                .expect("no receipt")
                .is_none()
        );
        let plan = plan_removals(&repo, &rules, &src, None, RemoveMode::Press, None).expect("plan");
        assert_eq!(plan.files.len(), 1);
        assert_eq!(plan.directories.len(), 1);
        assert_eq!(plan.directories[0].members.len(), 2);

        let view = removal_rules_view(&rules, &plan);
        assert_eq!(view.remove.len(), 3);
        let rendered_frozen = render_frozen_remove_plan(&plan);
        assert!(rendered_frozen.contains("docs/history/ (2 files, dir)"));
        assert!(rendered_frozen.contains("removing 1 file under ci/"));
        let rendered_plain = render_remove_plan(&rules);
        assert!(rendered_plain.contains("ci/template-only.yml"));

        // Command conflict detection for file and frozen directory targets.
        let mut conflict_rules = rules.clone();
        conflict_rules.edit.push(EditRule {
            file: "keep.txt".to_owned(),
            command: vec![
                "tool".to_owned(),
                "docs/history/b.md".to_owned(),
                "ci/template-only.yml".to_owned(),
            ],
            env: Vec::new(),
            expect: "keep".to_owned(),
        });
        let conflicts = frozen_remove_command_conflicts(&conflict_rules, &plan, &BTreeMap::new())
            .expect("frozen conflicts");
        assert_eq!(conflicts.len(), 2);
        let file_conflicts =
            remove_command_conflicts(&conflict_rules, &BTreeMap::new()).expect("file conflicts");
        assert_eq!(file_conflicts.len(), 1);

        // Writer overlap refusal on translated directory.
        let mut overlap_rules = rules.clone();
        overlap_rules.edit.push(EditRule {
            file: "docs/history/b.md".to_owned(),
            command: vec!["true".to_owned()],
            env: Vec::new(),
            expect: "old".to_owned(),
        });
        assert!(validate_removal_conflicts(&overlap_rules, &plan, &BTreeMap::new()).is_err());

        // Preflight file targets cleanly, then apply frozen plan.
        assert!(
            preflight_remove_targets(&repo, &rules, &BTreeSet::new())
                .expect("pre")
                .is_empty()
        );
        let removed = apply_removal_plan(&repo, &plan, &BTreeMap::new()).expect("apply plan");
        assert_eq!(removed.len(), 3);
        assert!(!repo.join("docs/history").exists());
        assert!(!repo.join("ci/template-only.yml").exists());

        // Write receipt with removal metadata and re-plan in Verify & Press modes (satisfied absence!).
        let removed_set: BTreeSet<String> = removed.into_iter().collect();
        let translated = translate_removal_plan(&plan, &BTreeMap::new()).expect("translate");
        let (flat_rows, dir_rows) =
            removal_receipt_metadata(&translated, &BTreeMap::new(), Some(&removed_set))
                .expect("meta");
        let rdata = ReceiptData {
            removals: &flat_rows,
            remove_dirs: &dir_rows,
            ..ReceiptData::default()
        };
        write_receipt(&repo, &src, &dst, &ApplyReport::default(), &rdata).expect("write receipt");
        let rtext = removal_receipt_text(&repo, &rules)
            .expect("read receipt")
            .expect("some");
        let verify_plan =
            plan_removals(&repo, &rules, &dst, Some(&rtext), RemoveMode::Verify, None)
                .expect("verify plan");
        assert_eq!(verify_plan.directories.len(), 1);
        let press_again = plan_removals(&repo, &rules, &dst, Some(&rtext), RemoveMode::Press, None)
            .expect("press again");
        assert!(
            press_again.directories[0]
                .members
                .iter()
                .all(|m| m.missing_ok)
        );

        // Legacy apply_removals skips previously_removed and refuses missing unrecorded.
        let prev = BTreeSet::from(["ci/template-only.yml".to_owned()]);
        assert!(
            apply_removals(&repo, &rules, &BTreeMap::new(), &prev)
                .expect("skip prev")
                .is_empty()
        );
        assert!(apply_removals(&repo, &rules, &BTreeMap::new(), &BTreeSet::new()).is_err());
        assert!(
            !preflight_remove_targets(&repo, &rules, &BTreeSet::new())
                .expect("stale")
                .is_empty()
        );

        // Refuses symlink inside a directory marked for removal.
        let repo_sym = base.join("rem_sym");
        init_repo(&repo_sym);
        write(&repo_sym.join("bad/a.txt"), "x\n");
        create_symlink_auto("a.txt", &repo_sym.join("bad/link"), false).expect("symlink");
        git(&repo_sym, &["add", "-A"]);
        git(&repo_sym, &["commit", "-q", "-m", "init"]);
        let mut sym_rules = Rules::default();
        sym_rules.remove_dirs.push(RemoveDirRule {
            dir: "bad".to_owned(),
            reason: "r".to_owned(),
        });
        assert!(
            plan_removals(&repo_sym, &sym_rules, &src, None, RemoveMode::Press, None)
                .unwrap_err()
                .to_string()
                .contains("symlink")
        );
    }

    #[test]
    fn remove_edge_cases_dirty_git_visibility_conflicts_and_apply_guards() {
        use crate::rebrand::removal_types::RemovalMember;
        use crate::rebrand::rules::{EditRule, RegenerateRule, ResetRule, ResetStub};

        let (_td, base) = canonical_tempdir();
        let src = src_id();
        let dst = dst_id();

        // Embedded .git, .gitignore, dirty member, missing untracked dir, non-dir root.
        let repo = base.join("rem_edges");
        init_repo(&repo);
        write(&repo.join("visdir/.gitignore"), "*.tmp\n");
        write(&repo.join("visdir/a.txt"), "a\n");
        write(&repo.join("dirtydir/a.txt"), "a\n");
        write(&repo.join("plain.txt"), "file\n");
        write(&repo.join("clean_file.txt"), "ok\n");
        create_symlink_auto("clean_file.txt", &repo.join("sym_file.txt"), false).expect("sym");
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        write(&repo.join("dirtydir/a.txt"), "modified\n");
        write(&repo.join("untracked.txt"), "u\n");

        // .gitignore inside remove_dir refused.
        let mut r_vis = Rules::default();
        r_vis.remove_dirs.push(RemoveDirRule {
            dir: "visdir".to_owned(),
            reason: "r".to_owned(),
        });
        assert!(
            plan_removals(&repo, &r_vis, &src, None, RemoveMode::Press, None)
                .unwrap_err()
                .to_string()
                .contains("Git visibility input")
        );

        // Dirty file inside remove_dir refused.
        let mut r_dirty = Rules::default();
        r_dirty.remove_dirs.push(RemoveDirRule {
            dir: "dirtydir".to_owned(),
            reason: "r".to_owned(),
        });
        assert!(
            plan_removals(&repo, &r_dirty, &src, None, RemoveMode::Press, None)
                .unwrap_err()
                .to_string()
                .contains("dirty path")
        );

        // Missing directory without receipt refused.
        let mut r_miss = Rules::default();
        r_miss.remove_dirs.push(RemoveDirRule {
            dir: "nonexistent".to_owned(),
            reason: "r".to_owned(),
        });
        assert!(
            plan_removals(&repo, &r_miss, &src, None, RemoveMode::Press, None)
                .unwrap_err()
                .to_string()
                .contains("does not exist")
        );

        // Regular file declared as remove_dir refused.
        let mut r_file = Rules::default();
        r_file.remove_dirs.push(RemoveDirRule {
            dir: "plain.txt".to_owned(),
            reason: "r".to_owned(),
        });
        assert!(
            plan_removals(&repo, &r_file, &src, None, RemoveMode::Press, None)
                .unwrap_err()
                .to_string()
                .contains("not a real directory")
        );

        // Nested .git boundary inside remove_dir refused.
        let repo_git = base.join("rem_nested_git");
        init_repo(&repo_git);
        write(&repo_git.join("sub/a.txt"), "a\n");
        git(&repo_git, &["add", "-A"]);
        git(&repo_git, &["commit", "-q", "-m", "init"]);
        fs::create_dir_all(repo_git.join("sub/.git")).expect("nested .git");
        let mut r_git = Rules::default();
        r_git.remove_dirs.push(RemoveDirRule {
            dir: "sub".to_owned(),
            reason: "r".to_owned(),
        });
        assert!(
            plan_removals(&repo_git, &r_git, &src, None, RemoveMode::Press, None)
                .unwrap_err()
                .to_string()
                .contains("embedded git boundary")
        );

        // preflight_remove_targets: empty, escape, previously_removed skip, untracked, symlink, dirty.
        assert!(
            preflight_remove_targets(&repo, &Rules::default(), &BTreeSet::new())
                .expect("empty")
                .is_empty()
        );
        let mut r_pre = Rules::default();
        for f in [
            "../esc.txt",
            "gone_prev.txt",
            "untracked.txt",
            "sym_file.txt",
            "dirtydir/a.txt",
        ] {
            r_pre.remove.push(RemoveRule {
                file: f.to_owned(),
                reason: "r".to_owned(),
            });
        }
        let prev = BTreeSet::from(["gone_prev.txt".to_owned()]);
        let pre_probs = preflight_remove_targets(&repo, &r_pre, &prev).expect("pre");
        assert_eq!(pre_probs.len(), 4);

        // apply_removals happy path + non-regular refusal.
        let mut r_app = Rules::default();
        r_app.remove.push(RemoveRule {
            file: "clean_file.txt".to_owned(),
            reason: "r".to_owned(),
        });
        let removed =
            apply_removals(&repo, &r_app, &BTreeMap::new(), &BTreeSet::new()).expect("apply rem");
        assert_eq!(removed, vec!["clean_file.txt"]);
        let mut r_sym = Rules::default();
        r_sym.remove.push(RemoveRule {
            file: "sym_file.txt".to_owned(),
            reason: "r".to_owned(),
        });
        assert!(apply_removals(&repo, &r_sym, &BTreeMap::new(), &BTreeSet::new()).is_err());

        // validate_removal_conflicts: writer overlaps (edit/regen/reset), stub_file overlap, file/dir overlap, duplicate current paths.
        let repo_conf = base.join("rem_conf");
        init_repo(&repo_conf);
        write(&repo_conf.join("hist/a.txt"), "a\n");
        write(&repo_conf.join("hist/sub/b.txt"), "b\n");
        git(&repo_conf, &["add", "-A"]);
        git(&repo_conf, &["commit", "-q", "-m", "init"]);
        let mut r_dir = Rules::default();
        r_dir.remove_dirs.push(RemoveDirRule {
            dir: "hist".to_owned(),
            reason: "r".to_owned(),
        });
        let plan =
            plan_removals(&repo_conf, &r_dir, &src, None, RemoveMode::Press, None).expect("plan");

        let mut r_edit = r_dir.clone();
        r_edit.edit.push(EditRule {
            file: "hist/a.txt".to_owned(),
            command: vec!["true".to_owned()],
            env: Vec::new(),
            expect: "x".to_owned(),
        });
        assert!(validate_removal_conflicts(&r_edit, &plan, &BTreeMap::new()).is_err());

        let mut r_regen = r_dir.clone();
        r_regen.regenerate.push(RegenerateRule {
            raw_dir: None,
            file: "hist/a.txt".to_owned(),
            command: vec!["true".to_owned()],
            env: Vec::new(),
            reason: "r".to_owned(),
            verify_exempt: true,
            scan: crate::rebrand::rules::RegenerateScanMode::Strict,
        });
        assert!(validate_removal_conflicts(&r_regen, &plan, &BTreeMap::new()).is_err());

        let mut r_stub = r_dir.clone();
        r_stub.reset.push(ResetRule {
            file: "CHANGELOG.md".to_owned(),
            stub_source: ResetStub::File("hist/a.txt".to_owned()),
        });
        assert!(validate_removal_conflicts(&r_stub, &plan, &BTreeMap::new()).is_err());

        // frozen_remove_command_conflicts with empty directories delegates to remove_command_conflicts.
        let empty_dir_plan = crate::rebrand::removal_types::RemovalPlan::default();
        assert!(
            frozen_remove_command_conflicts(&Rules::default(), &empty_dir_plan, &BTreeMap::new())
                .expect("empty")
                .is_empty()
        );
        // render_frozen_remove_plan with renamed paths + removal_receipt_metadata with legacy_removed.
        let ren = BTreeMap::from([("hist".to_owned(), "renamed_hist".to_owned())]);
        let tplan = translate_removal_plan(&plan, &ren).expect("translate");
        assert!(render_frozen_remove_plan(&tplan).contains("\u{2192}"));
        let legacy = BTreeMap::from([("old/legacy.txt".to_owned(), "old reason".to_owned())]);
        let (rows, dirs) = removal_receipt_metadata(&tplan, &legacy, None).expect("meta");
        assert_eq!(dirs.len(), 1);
        assert!(rows.iter().any(|(f, _)| f == "old/legacy.txt"));

        // apply_removal_plan refuses missing member when missing_ok = false, and refuses symlink member.
        fs::remove_file(repo_conf.join("hist/a.txt")).expect("rm");
        assert!(apply_removal_plan(&repo_conf, &plan, &BTreeMap::new()).is_err());
        create_symlink_auto("sub/b.txt", &repo_conf.join("hist/a.txt"), false).expect("sym");
        assert!(apply_removal_plan(&repo_conf, &plan, &BTreeMap::new()).is_err());

        // Validate file/dir overlap + duplicate current paths + missing_ok skip + DirectoryNotEmpty cleanup.
        let mut plan_file_overlap = plan.clone();
        plan_file_overlap.files.push(RemovalMember {
            file: "hist/extra.txt".to_owned(),
            current_file: "hist/extra.txt".to_owned(),
            reason: "r".to_owned(),
            source_dir: None,
            missing_ok: false,
        });
        assert!(validate_removal_conflicts(&r_dir, &plan_file_overlap, &BTreeMap::new()).is_err());

        let mut plan_dup_current = plan;
        plan_dup_current.files.push(RemovalMember {
            file: "other.txt".to_owned(),
            current_file: "hist/a.txt".to_owned(),
            reason: "r".to_owned(),
            source_dir: None,
            missing_ok: false,
        });
        assert!(validate_removal_conflicts(&r_dir, &plan_dup_current, &BTreeMap::new()).is_err());

        // apply_removal_plan skips missing_ok members and tolerates DirectoryNotEmpty on rmdir.
        let repo_keep = base.join("rem_keep");
        init_repo(&repo_keep);
        write(&repo_keep.join("hist/sub/keep_me.txt"), "stay\n");
        let missing_ok_plan = crate::rebrand::removal_types::RemovalPlan {
            files: Vec::new(),
            directories: vec![crate::rebrand::removal_types::DirectoryRemoval {
                dir: "hist".to_owned(),
                current_dir: "hist".to_owned(),
                reason: "r".to_owned(),
                members: vec![RemovalMember {
                    file: "hist/sub/already_gone.txt".to_owned(),
                    current_file: "hist/sub/already_gone.txt".to_owned(),
                    reason: "r".to_owned(),
                    source_dir: Some("hist".to_owned()),
                    missing_ok: true,
                }],
            }],
            retained_history: Vec::new(),
        };
        let done_missing =
            apply_removal_plan(&repo_keep, &missing_ok_plan, &BTreeMap::new()).expect("missing ok");
        assert!(done_missing.is_empty());
        assert!(repo_keep.join("hist/sub/keep_me.txt").is_file());

        // assume-unchanged member in remove_dir is refused, and missing tracked member without receipt is refused.
        let repo_au = base.join("rem_au");
        init_repo(&repo_au);
        write(&repo_au.join("hist/a.txt"), "a\n");
        write(&repo_au.join("hist/b.txt"), "b\n");
        git(&repo_au, &["add", "-A"]);
        git(&repo_au, &["commit", "-q", "-m", "init"]);
        git(
            &repo_au,
            &["update-index", "--assume-unchanged", "hist/a.txt"],
        );
        assert!(
            plan_removals(&repo_au, &r_dir, &src, None, RemoveMode::Press, None)
                .unwrap_err()
                .to_string()
                .contains("assume-unchanged")
        );
        git(
            &repo_au,
            &["update-index", "--no-assume-unchanged", "hist/a.txt"],
        );
        fs::remove_file(repo_au.join("hist/b.txt")).expect("rm b");
        assert!(
            plan_removals(&repo_au, &r_dir, &src, None, RemoveMode::Press, None)
                .unwrap_err()
                .to_string()
                .contains("missing without validated prior")
        );

        // History conflict with overlapping declaration + conflicting original root on renamed current_dir + non-dir prior root.
        let repo_hist = base.join("rem_hist_conf");
        init_repo(&repo_hist);
        write(&repo_hist.join("old_hist/a.txt"), "a\n");
        write(&repo_hist.join("new_hist/b.txt"), "b\n");
        git(&repo_hist, &["add", "-A"]);
        git(&repo_hist, &["commit", "-q", "-m", "init"]);
        let prior_dir = crate::rebrand::removal_types::DirectoryRemoval {
            dir: "old_hist".to_owned(),
            current_dir: "new_hist".to_owned(),
            reason: "r".to_owned(),
            members: vec![RemovalMember {
                file: "old_hist/a.txt".to_owned(),
                current_file: "new_hist/a.txt".to_owned(),
                reason: "r".to_owned(),
                source_dir: Some("old_hist".to_owned()),
                missing_ok: true,
            }],
        };
        let rdata = ReceiptData {
            removals: &[("old_hist/a.txt".to_owned(), "r".to_owned())],
            remove_dirs: &[prior_dir],
            ..ReceiptData::default()
        };
        write_receipt(&repo_hist, &src, &dst, &ApplyReport::default(), &rdata).expect("receipt");
        let rtext = removal_receipt_text(&repo_hist, &r_dir)
            .expect("read")
            .expect("some");
        // Overlapping declaration (old_hist/sub overlaps old_hist) rejected.
        let mut r_overlap = Rules::default();
        r_overlap.remove_dirs.push(RemoveDirRule {
            dir: "old_hist/sub".to_owned(),
            reason: "r".to_owned(),
        });
        assert!(
            plan_removals(
                &repo_hist,
                &r_overlap,
                &dst,
                Some(&rtext),
                RemoveMode::Press,
                None
            )
            .unwrap_err()
            .to_string()
            .contains("conflicts with recorded history")
        );
        // Same declaration with BOTH old_hist and new_hist present rejects conflicting root.
        let mut r_same = Rules::default();
        r_same.remove_dirs.push(RemoveDirRule {
            dir: "old_hist".to_owned(),
            reason: "r".to_owned(),
        });
        assert!(
            plan_removals(
                &repo_hist,
                &r_same,
                &dst,
                Some(&rtext),
                RemoveMode::Press,
                None
            )
            .unwrap_err()
            .to_string()
            .contains("conflicts with recorded current root")
        );
        // Removing old_hist and replacing new_hist with a file triggers guard_directory_history refusal.
        fs::remove_dir_all(repo_hist.join("old_hist")).expect("rm old");
        fs::remove_dir_all(repo_hist.join("new_hist")).expect("rm new");
        write(&repo_hist.join("new_hist"), "not a dir\n");
        assert!(
            plan_removals(
                &repo_hist,
                &r_same,
                &dst,
                Some(&rtext),
                RemoveMode::Press,
                None
            )
            .unwrap_err()
            .to_string()
            .contains("not a real directory")
        );
        // Format capped problems (> 20) helper test.
        let many: Vec<String> = (0..22).map(|i| format!("p{i}")).collect();
        assert!(super::format_capped_problems(&many).contains("2 additional path(s) omitted"));

        // Case-mismatch stored spelling check + core.excludesFile inside remove_dir + partial prior history.
        let repo_case = base.join("rem_case_and_prior");
        init_repo(&repo_case);
        write(&repo_case.join("Hist/a.txt"), "a\n");
        write(&repo_case.join("Hist/b.txt"), "b\n");
        write(&repo_case.join("exc/ignore.rules"), "*.log\n");
        write(&repo_case.join("exc/keep.txt"), "k\n");
        git(&repo_case, &["add", "-A"]);
        git(&repo_case, &["commit", "-q", "-m", "init"]);
        git(
            &repo_case,
            &["config", "core.excludesFile", "exc/ignore.rules"],
        );
        let mut r_exc = Rules::default();
        r_exc.remove_dirs.push(RemoveDirRule {
            dir: "exc".to_owned(),
            reason: "r".to_owned(),
        });
        assert!(
            plan_removals(&repo_case, &r_exc, &src, None, RemoveMode::Press, None)
                .unwrap_err()
                .to_string()
                .contains("visibility input")
        );

        // Partial prior history: Hist/a.txt already removed and recorded, Hist/b.txt still present.
        let partial_prior = crate::rebrand::removal_types::DirectoryRemoval {
            dir: "Hist".to_owned(),
            current_dir: "Hist".to_owned(),
            reason: "r".to_owned(),
            members: vec![RemovalMember {
                file: "Hist/a.txt".to_owned(),
                current_file: "Hist/a.txt".to_owned(),
                reason: "r".to_owned(),
                source_dir: Some("Hist".to_owned()),
                missing_ok: true,
            }],
        };
        let pdata = ReceiptData {
            removals: &[("Hist/a.txt".to_owned(), "r".to_owned())],
            remove_dirs: &[partial_prior],
            ..ReceiptData::default()
        };
        write_receipt(&repo_case, &src, &dst, &ApplyReport::default(), &pdata).expect("pr");
        let ptext = removal_receipt_text(&repo_case, &r_exc)
            .expect("rd")
            .expect("some");
        fs::remove_file(repo_case.join("Hist/a.txt")).expect("rm a");
        let mut r_hist = Rules::default();
        r_hist.remove_dirs.push(RemoveDirRule {
            dir: "Hist".to_owned(),
            reason: "r".to_owned(),
        });
        let merged = plan_removals(
            &repo_case,
            &r_hist,
            &dst,
            Some(&ptext),
            RemoveMode::Press,
            None,
        )
        .expect("merged");
        assert_eq!(merged.directories[0].members.len(), 2);

        // Removing the entire Hist/ dir while Hist/b.txt is tracked and unrecorded fails.
        fs::remove_dir_all(repo_case.join("Hist")).expect("rm hist");
        assert!(
            plan_removals(
                &repo_case,
                &r_hist,
                &dst,
                Some(&ptext),
                RemoveMode::Press,
                None
            )
            .unwrap_err()
            .to_string()
            .contains("missing without validated prior")
        );

        // Directory in place of prior regular member triggers guard_directory_history refusal.
        fs::create_dir_all(repo_case.join("Hist/a.txt")).expect("mk dir member");
        assert!(
            plan_removals(
                &repo_case,
                &r_hist,
                &dst,
                Some(&ptext),
                RemoveMode::Press,
                None
            )
            .unwrap_err()
            .to_string()
            .contains("not a regular file")
        );

        // Exact-spelling error path runs cross-platform for any component absent from stored entries.
        let repo_ci = base.join("rem_ci");
        init_repo(&repo_ci);
        write(&repo_ci.join("UpperDir/x.txt"), "x\n");
        git(&repo_ci, &["add", "-A"]);
        git(&repo_ci, &["commit", "-q", "-m", "init"]);
        assert!(super::require_exact_stored_directory_spelling(&repo_ci, "missing_dir").is_err());
        if fs::symlink_metadata(repo_ci.join("upperdir")).is_ok() {
            assert!(super::require_exact_stored_directory_spelling(&repo_ci, "upperdir").is_err());
        }

        // Staged rename under remove_dir exercises has_second_path in directory_status_problems.
        git(&repo_ci, &["mv", "UpperDir/x.txt", "UpperDir/y.txt"]);
        let probs = super::directory_status_problems(
            &repo_ci,
            "UpperDir",
            &BTreeSet::new(),
            &BTreeSet::new(),
        )
        .expect("status rename");
        assert!(!probs.is_empty());

        // apply_removal_plan refuses a non-directory cleanup root (file where directory was).
        write(&repo_ci.join("not_a_dir"), "plain\n");
        let bad_cleanup_plan = crate::rebrand::removal_types::RemovalPlan {
            files: Vec::new(),
            directories: vec![crate::rebrand::removal_types::DirectoryRemoval {
                dir: "not_a_dir".to_owned(),
                current_dir: "not_a_dir".to_owned(),
                reason: "r".to_owned(),
                members: Vec::new(),
            }],
            retained_history: Vec::new(),
        };
        assert!(apply_removal_plan(&repo_ci, &bad_cleanup_plan, &BTreeMap::new()).is_err());

        // Unrecorded tracked symlink inside remove_dir is rejected during freeze_directory.
        let repo_tlink = base.join("rem_tlink");
        init_repo(&repo_tlink);
        write(&repo_tlink.join("ok.txt"), "ok\n");
        fs::create_dir_all(repo_tlink.join("bad_dir")).expect("mk");
        create_symlink_auto("../ok.txt", &repo_tlink.join("bad_dir/link.txt"), false).expect("sym");
        git(&repo_tlink, &["add", "-A"]);
        git(&repo_tlink, &["commit", "-q", "-m", "init"]);
        let mut r_bad = Rules::default();
        r_bad.remove_dirs.push(RemoveDirRule {
            dir: "bad_dir".to_owned(),
            reason: "r".to_owned(),
        });
        assert!(plan_removals(&repo_tlink, &r_bad, &src, None, RemoveMode::Press, None).is_err());
    }
}
