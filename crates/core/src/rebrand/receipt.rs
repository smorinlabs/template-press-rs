//! Rebrand receipt writer, bounded reader, identity binding, and directory-history schema.
//!
//! Ported from `template_press.rebrand.receipt`. The receipt is written into the target
//! ONLY after no-leak verification passes; its presence guards re-runs unless `--force`
//! is passed.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use super::clean::is_printable_char;
use super::engine::ApplyReport;
use super::identity::{Identity, ValidationError};
use super::pathing::ROOT_CONTROL;
use super::press_config::{cargo_names_lines, toml_string};
use super::removal_types::{DirectoryRemoval, RemovalMember};
use super::rules::{RULES_REL, control_alias_key, declared_rel_path_str, reject_reserved};
use super::safety::{
    SafeRelPath, SafetyError, assert_ancestors_real, assert_under_root,
    read_bounded_regular_nofollow, read_bytes_io, remove_file_io, write_control,
};
use super::substitutions::SubstitutionError;

/// Relative path of the rebrand receipt inside a target repository.
pub const RECEIPT_REL: &str = "press/press-receipt.toml";

/// Maximum serialized byte size for directory-history receipts (16 MiB).
pub const REMOVE_HISTORY_MAX_BYTES: usize = 16 * 1024 * 1024;
/// Maximum number of `[[press.remove_dir]]` rows allowed.
pub const REMOVE_HISTORY_MAX_DIRS: usize = 1024;
/// Maximum total members across all `[[press.remove_dir]]` rows.
pub const REMOVE_HISTORY_MAX_MEMBERS: usize = 100_000;
/// Maximum UTF-8 byte length of any single directory-history text/path field.
pub const REMOVE_HISTORY_MAX_TEXT_BYTES: usize = 4096;

/// Outcome of the `git remote origin` identity guard (spec E1).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OriginDecision {
    /// Fields (`"owner"` / `"repo_name"`) where origin already matched the destination.
    pub named_destination: Vec<String>,
    /// `(field, discovered_value)` pairs accepted via `--accept-origin-mismatch`.
    pub mismatch_accepted: Vec<(String, String)>,
}

/// What `press` removed of itself, as recorded in the receipt.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SelfRemoveRecord {
    /// `press` deleted its rules file, so it cannot run in this project.
    pub removed: bool,
    /// Deleted `press` files.
    pub press_files: Vec<String>,
    /// Files that had marked blocks cut out.
    pub blocks: Vec<String>,
}

/// Structured phase metadata rendered into `press/press-receipt.toml`.
#[derive(Debug, Clone, Default)]
pub struct ReceiptData<'a> {
    /// `(file, resolved_argv)` rows for `[[press.regenerate]]`.
    pub regenerations: &'a [(String, Vec<String>)],
    /// Directory outputs as (destination, source, resolved command, exemption reason).
    pub regenerate_dirs: &'a [(String, String, Vec<String>, String)],
    /// Declared `[[reset]]` source paths for `[[press.reset]]`.
    pub resets: &'a [String],
    /// `(file, reason)` rows for `[[press.remove]]`.
    pub removals: &'a [(String, String)],
    /// `(file, reason)` rows for `[[press.exempt]]`.
    pub exempt: &'a [(String, String)],
    /// `(file, resolved_argv, expect)` rows for `[[press.edit]]`.
    pub edits: &'a [(String, Vec<String>, String)],
    /// Active platform name (`"linux"`, `"macos"`, `"windows"`), if recorded.
    pub platform: Option<&'a str>,
    /// Recorded origin guard decision, if any.
    pub origin: Option<&'a OriginDecision>,
    /// Declared `[[clean]]` path lists for `[[press.clean]]`.
    pub clean: &'a [Vec<String>],
    /// Complete frozen/retained directory-removal records for `[[press.remove_dir]]`.
    pub remove_dirs: &'a [DirectoryRemoval],
    /// Declared `keep_names` list.
    pub keep_names: &'a [String],
    /// Self-removal record for `self_removed` and `[press.self_remove]`, if any.
    pub self_remove: Option<&'a SelfRemoveRecord>,
}

/// Return `true` when `press/press-receipt.toml` exists as a regular file (following symlinks,
/// matching Python `Path.is_file()`).
#[must_use]
pub fn receipt_present(target: &Path) -> bool {
    target.join(RECEIPT_REL).is_file()
}

/// Zero-dependency UTC RFC-3339 seconds timestamp (`"YYYY-MM-DDTHH:MM:SS+00:00"`, 25 bytes).
#[must_use]
pub(crate) fn receipt_stamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    format_utc_seconds(secs)
}

#[must_use]
fn format_utc_seconds(unix_secs: u64) -> String {
    // Howard Hinnant's civil-from-days algorithm (exact for all proleptic Gregorian dates).
    let days = (unix_secs / 86_400).cast_signed();
    let rem = unix_secs % 86_400;
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097).cast_unsigned(); // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe.cast_signed() + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = y + i64::from(m <= 2);
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}+00:00")
}

fn read_bounded_receipt(
    target: &Path,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>, SubstitutionError> {
    let path = target.join(RECEIPT_REL);
    assert_under_root(&path, target)?;
    assert_ancestors_real(&path, target)?;
    let data = match read_bounded_regular_nofollow(&path, max_bytes) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Ok(None),
        Err(SafetyError::NonRegularFile { .. }) => {
            return Err(SafetyError::Violation {
                detail: "directory receipt must be a regular file (no-follow check)".to_owned(),
            }
            .into());
        }
        Err(err) => return Err(err.into()),
    };
    assert_under_root(&path, target)?;
    assert_ancestors_real(&path, target)?;
    if data.len() > max_bytes {
        return Err(ValidationError::new(format!(
            "directory receipt byte limit {max_bytes} exceeded"
        ))
        .into());
    }
    Ok(Some(data))
}

/// Read `press/press-receipt.toml`, using bounded no-follow I/O when `max_bytes` is `Some`.
pub fn read_receipt(
    target: &Path,
    max_bytes: Option<usize>,
) -> Result<Option<String>, SubstitutionError> {
    let path = target.join(RECEIPT_REL);
    if let Some(limit) = max_bytes {
        let Some(data) = read_bounded_receipt(target, limit)? else {
            return Ok(None);
        };
        return String::from_utf8(data)
            .map(Some)
            .map_err(|_| ValidationError::new("directory receipt is not valid UTF-8").into());
    }
    if !path.is_file() {
        return Ok(None);
    }
    let data = read_bytes_io(&path, "read receipt")?;
    String::from_utf8(data).map(Some).map_err(|err| {
        ValidationError::new(format!(
            "{RECEIPT_REL}: receipt is not valid UTF-8 ({}): {err}",
            path.display()
        ))
        .into()
    })
}

/// Remove a prior regular receipt without following symlinks; return `true` if removed.
pub fn invalidate_receipt(target: &Path) -> Result<bool, SafetyError> {
    let press_dir = target.join("press");
    let path = target.join(RECEIPT_REL);
    let dir_is_link = fs::symlink_metadata(&press_dir).is_ok_and(|m| m.file_type().is_symlink());
    let file_meta = fs::symlink_metadata(&path);
    if dir_is_link {
        return Ok(false);
    }
    let Ok(meta) = file_meta else {
        return Ok(false);
    };
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Ok(false);
    }
    remove_file_io(&path, "remove prior receipt")?;
    Ok(true)
}

fn identity_table_lines(name: &str, identity: &Identity) -> Vec<String> {
    let mut lines = vec![format!("[press.{name}]")];
    for (k, v) in identity.as_prompted_fields() {
        lines.push(format!("{k} = {}", toml_string(&v)));
    }
    lines.extend(cargo_names_lines(&format!("press.{name}"), identity));
    lines
}

fn history_text(value: &str, context: &str) -> Result<String, ValidationError> {
    if value.is_empty() || value.trim().is_empty() {
        return Err(ValidationError::new(format!(
            "directory {context} must be a nonempty string"
        )));
    }
    if value.len() > REMOVE_HISTORY_MAX_TEXT_BYTES {
        return Err(ValidationError::new(format!(
            "directory text byte limit {REMOVE_HISTORY_MAX_TEXT_BYTES} exceeded"
        )));
    }
    if value.chars().any(|ch| !is_printable_char(ch)) {
        return Err(ValidationError::new(format!(
            "directory {context} must be printable"
        )));
    }
    Ok(value.to_owned())
}

fn history_path(value: &str, context: &str, is_directory: bool) -> Result<String, ValidationError> {
    let text = history_text(value, context)?;
    let canonical = declared_rel_path_str(&format!("directory {context}"), &text)
        .and_then(|canon| {
            if canon != text {
                return Err(ValidationError::new(
                    "directory paths must use canonical POSIX spelling",
                ));
            }
            reject_reserved("directory history", &text)?;
            Ok(canon)
        })
        .map_err(|_| {
            ValidationError::new(format!("directory {context} is not a safe canonical path"))
        })?;
    let alias = control_alias_key(&canonical);
    if alias
        .split('/')
        .any(|part| part.is_empty() || part == ".git")
    {
        return Err(ValidationError::new(format!(
            "directory {context} contains an unsafe alias"
        )));
    }
    if is_directory {
        if canonical.chars().any(|ch| matches!(ch, '*' | '?' | '[')) {
            return Err(ValidationError::new(format!(
                "directory {context} must not contain glob characters"
            )));
        }
        let alias_slash = format!("{alias}/");
        if ROOT_CONTROL
            .iter()
            .any(|ctrl| *ctrl == alias || ctrl.starts_with(&alias_slash))
        {
            return Err(ValidationError::new(format!(
                "directory {context} contains a press control path"
            )));
        }
    } else if let Some(leaf) = alias.rsplit('/').next()
        && matches!(leaf, ".gitignore" | ".gitattributes" | ".gitmodules")
    {
        return Err(ValidationError::new(format!(
            "directory {context} names a Git visibility input"
        )));
    }
    Ok(canonical)
}

fn directory_lines(directories: &[DirectoryRemoval]) -> Result<Vec<String>, ValidationError> {
    let mut lines = Vec::new();
    let mut used_bytes = 0usize;
    for directory in directories {
        let header = [
            String::new(),
            "[[press.remove_dir]]".to_owned(),
            format!("dir = {}", toml_string(&directory.dir)),
            format!("current_dir = {}", toml_string(&directory.current_dir)),
            format!("reason = {}", toml_string(&directory.reason)),
            "complete = true".to_owned(),
        ];
        used_bytes += header.iter().map(|line| line.len() + 1).sum::<usize>();
        used_bytes += "members = []\n".len();
        let mut rendered_members = Vec::with_capacity(directory.members.len());
        for member in &directory.members {
            let Some(ref source_dir) = member.source_dir else {
                return Err(ValidationError::new("directory member requires source_dir"));
            };
            let rendered = format!(
                "{{ file = {}, source_dir = {}, current_file = {} }}",
                toml_string(&member.file),
                toml_string(source_dir),
                toml_string(&member.current_file)
            );
            used_bytes += rendered.len() + if rendered_members.is_empty() { 0 } else { 2 };
            if used_bytes > REMOVE_HISTORY_MAX_BYTES {
                return Err(ValidationError::new(format!(
                    "directory receipt byte limit {REMOVE_HISTORY_MAX_BYTES} exceeded"
                )));
            }
            rendered_members.push(rendered);
        }
        if used_bytes > REMOVE_HISTORY_MAX_BYTES {
            return Err(ValidationError::new(format!(
                "directory receipt byte limit {REMOVE_HISTORY_MAX_BYTES} exceeded"
            )));
        }
        lines.extend(header);
        lines.push(format!("members = [{}]", rendered_members.join(", ")));
    }
    Ok(lines)
}

fn reject_root_overlaps(roots: &[&str]) -> Result<(), ValidationError> {
    let mut keys: Vec<String> = roots.iter().map(|r| control_alias_key(r)).collect();
    keys.sort();
    let mut seen = BTreeSet::new();
    for key in keys {
        let parts: Vec<&str> = key.split('/').collect();
        if seen.contains(&key) || (1..parts.len()).any(|i| seen.contains(&parts[..i].join("/"))) {
            return Err(ValidationError::new(
                "directory roots overlap or have duplicate aliases",
            ));
        }
        seen.insert(key);
    }
    Ok(())
}

/// Validate frozen/output directory history and flat removal rows against schema and byte limits.
pub fn validate_directory_history(
    directories: &[DirectoryRemoval],
    removals: &[(String, String)],
) -> Result<(), ValidationError> {
    if directories.len() > REMOVE_HISTORY_MAX_DIRS {
        return Err(ValidationError::new(format!(
            "directory row limit {REMOVE_HISTORY_MAX_DIRS} exceeded"
        )));
    }
    let total_members: usize = directories.iter().map(|d| d.members.len()).sum();
    if total_members > REMOVE_HISTORY_MAX_MEMBERS {
        return Err(ValidationError::new(format!(
            "directory member limit {REMOVE_HISTORY_MAX_MEMBERS} exceeded"
        )));
    }
    let mut flat: BTreeMap<String, String> = BTreeMap::new();
    let mut flat_aliases = BTreeSet::new();
    for (file, reason) in removals {
        let file = history_path(file, "flat file", false)?;
        let reason = history_text(reason, "flat reason")?;
        let alias = control_alias_key(&file);
        if !flat_aliases.insert(alias) {
            return Err(ValidationError::new(
                "directory receipt has duplicate or alias flat removal rows",
            ));
        }
        flat.insert(file, reason);
    }
    let mut audit_aliases = BTreeSet::new();
    let mut current_aliases = BTreeSet::new();
    for row in directories {
        let _ = history_path(&row.dir, "dir", true)?;
        let root = history_path(&row.current_dir, "current_dir", true)?;
        let reason = history_text(&row.reason, "reason")?;
        let root_slash = format!("{root}/");
        for member in &row.members {
            let file = history_path(&member.file, "member file", false)?;
            let current = history_path(&member.current_file, "member current_file", false)?;
            let source_dir_raw = member.source_dir.as_deref().ok_or_else(|| {
                ValidationError::new("directory member source_dir must be a nonempty string")
            })?;
            let source_dir = history_path(source_dir_raw, "member source_dir", true)?;
            if !file.starts_with(&format!("{source_dir}/")) {
                return Err(ValidationError::new(
                    "directory member file is outside source_dir",
                ));
            }
            if !current.starts_with(&root_slash) {
                return Err(ValidationError::new(
                    "directory member current_file is outside current_dir",
                ));
            }
            let audit_alias = control_alias_key(&file);
            let current_alias = control_alias_key(&current);
            if !audit_aliases.insert(audit_alias) || !current_aliases.insert(current_alias) {
                return Err(ValidationError::new(
                    "directory members have duplicate or alias paths",
                ));
            }
            if member.reason != reason
                || flat.get(&file).map(String::as_str) != Some(reason.as_str())
            {
                return Err(ValidationError::new(
                    "directory member requires one matching flat removal reason",
                ));
            }
        }
    }
    let orig_roots: Vec<&str> = directories.iter().map(|r| r.dir.as_str()).collect();
    let cur_roots: Vec<&str> = directories.iter().map(|r| r.current_dir.as_str()).collect();
    reject_root_overlaps(&orig_roots)?;
    reject_root_overlaps(&cur_roots)?;

    let mut roots_by_alias: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    for (idx, row) in directories.iter().enumerate() {
        roots_by_alias
            .entry(control_alias_key(&row.dir))
            .or_default()
            .insert(idx);
        roots_by_alias
            .entry(control_alias_key(&row.current_dir))
            .or_default()
            .insert(idx);
    }
    for (root, owners) in &roots_by_alias {
        let parts: Vec<&str> = root.split('/').collect();
        let ancestor_conflict = (1..parts.len()).any(|i| {
            roots_by_alias
                .get(&parts[..i].join("/"))
                .is_some_and(|ancestor| ancestor.iter().any(|owner| !owners.contains(owner)))
        });
        if owners.len() > 1 || ancestor_conflict {
            return Err(ValidationError::new(
                "directory original/current roots overlap across rows",
            ));
        }
    }

    let mut used_bytes = "[press]\nverified = true\nremove_dirs_version = 1\n".len();
    used_bytes += directory_lines(directories)?
        .iter()
        .map(|l| l.len() + 1)
        .sum::<usize>();
    for (file, reason) in removals {
        let rendered = format!(
            "\n[[press.remove]]\nfile = {}\nreason = {}\n",
            toml_string(file),
            toml_string(reason)
        );
        used_bytes += rendered.len();
        if used_bytes > REMOVE_HISTORY_MAX_BYTES {
            return Err(ValidationError::new(format!(
                "directory receipt byte limit {REMOVE_HISTORY_MAX_BYTES} exceeded"
            )));
        }
    }
    if used_bytes > REMOVE_HISTORY_MAX_BYTES {
        return Err(ValidationError::new(format!(
            "directory receipt byte limit {REMOVE_HISTORY_MAX_BYTES} exceeded"
        )));
    }
    Ok(())
}

fn render_receipt(
    source: &Identity,
    dest: &Identity,
    report: Option<&ApplyReport>,
    data: &ReceiptData<'_>,
    stamp: &str,
) -> Result<String, ValidationError> {
    if !data.remove_dirs.is_empty() {
        validate_directory_history(data.remove_dirs, data.removals)?;
    }
    let mut origin_lines = Vec::new();
    if let Some(origin) = data.origin {
        if !origin.named_destination.is_empty() {
            let mut sorted = origin.named_destination.clone();
            sorted.sort();
            let rendered: Vec<String> = sorted.iter().map(|f| toml_string(f)).collect();
            origin_lines.push(format!(
                "origin_named_destination = [{}]",
                rendered.join(", ")
            ));
        }
        if !origin.mismatch_accepted.is_empty() {
            let mut sorted = origin.mismatch_accepted.clone();
            sorted.sort();
            let rendered: Vec<String> = sorted
                .iter()
                .map(|(f, v)| format!("{f} = {}", toml_string(v)))
                .collect();
            origin_lines.push(format!(
                "origin_mismatch_accepted = {{ {} }}",
                rendered.join(", ")
            ));
        }
    }

    let removed = data.self_remove.is_some_and(|record| record.removed);
    let press_again = if removed {
        "To press again, restore press/press-rules.toml and its stubs from Git, and use --force."
    } else {
        "Delete it (or use --force) to press again."
    };
    let mut lines = vec![
        "# press/press-receipt.toml \u{2014} written by template-press AFTER the no-leak"
            .to_owned(),
        "# verification pass. Presence means: this rebrand completed and was".to_owned(),
        format!("# verified. {press_again}"),
        "[press]".to_owned(),
        "verified = true".to_owned(),
    ];
    if !data.remove_dirs.is_empty() {
        lines.push("remove_dirs_version = 1".to_owned());
    }
    if let Some(platform) = data.platform {
        lines.push(format!("platform = {}", toml_string(platform)));
    }
    lines.push(format!("completed_at = \"{stamp}\""));
    lines.extend(origin_lines);
    if !data.keep_names.is_empty() {
        let rendered: Vec<String> = data.keep_names.iter().map(|n| toml_string(n)).collect();
        lines.push(format!("keep_names = [{}]", rendered.join(", ")));
    }
    if removed {
        lines.push("self_removed = true".to_owned());
    }
    lines.push(String::new());
    lines.extend(identity_table_lines("from", source));
    lines.push(String::new());
    lines.extend(identity_table_lines("to", dest));
    lines.push(String::new());
    lines.push("[press.counts]".to_owned());
    let max_count = i64::MAX.cast_unsigned();
    let counts = [
        (
            "replaced",
            report.map_or(max_count, |r| r.replaced.len() as u64),
        ),
        (
            "renamed",
            report.map_or(max_count, |r| r.renamed.len() as u64),
        ),
        ("reset", report.map_or(max_count, |r| r.reset.len() as u64)),
        (
            "removed",
            report.map_or(max_count, |r| r.removed.len() as u64),
        ),
        (
            "edited",
            report.map_or(max_count, |r| r.edited.len() as u64),
        ),
        (
            "regenerated",
            report.map_or(max_count, |r| r.regenerated.len() as u64),
        ),
        (
            "skipped",
            report.map_or(max_count, |r| r.skipped.len() as u64),
        ),
    ];
    for (name, count) in counts {
        lines.push(format!("{name} = {count}"));
    }
    if let Some(record) = data.self_remove {
        lines.push(String::new());
        lines.push("[press.self_remove]".to_owned());
        for (key, paths) in [
            ("press_files", &record.press_files),
            ("blocks", &record.blocks),
        ] {
            let rendered: Vec<String> = paths.iter().map(|p| toml_string(p)).collect();
            lines.push(format!("{key} = [{}]", rendered.join(", ")));
        }
    }

    for (file, argv, expect) in data.edits {
        let rendered_argv: Vec<String> = argv.iter().map(|a| toml_string(a)).collect();
        lines.push(String::new());
        lines.push("[[press.edit]]".to_owned());
        lines.push(format!("file = {}", toml_string(file)));
        lines.push(format!("argv = [{}]", rendered_argv.join(", ")));
        lines.push(format!("expect = {}", toml_string(expect)));
    }
    for (file, argv) in data.regenerations {
        let rendered_argv: Vec<String> = argv.iter().map(|a| toml_string(a)).collect();
        lines.push(String::new());
        lines.push("[[press.regenerate]]".to_owned());
        lines.push(format!("file = {}", toml_string(file)));
        lines.push(format!("argv = [{}]", rendered_argv.join(", ")));
    }
    for (dir, source_dir, argv, reason) in data.regenerate_dirs {
        let args: Vec<_> = argv.iter().map(|a| toml_string(a)).collect();
        lines.push(String::new());
        lines.push("[[press.regenerate_dir]]".to_owned());
        lines.push(format!("dir = {}", toml_string(dir)));
        lines.push(format!("source_dir = {}", toml_string(source_dir)));
        lines.push(format!("argv = [{}]", args.join(", ")));
        if !reason.is_empty() {
            lines.push(format!("reason = {}", toml_string(reason)));
            lines.push(String::new());
            lines.push("[[press.exempt]]".to_owned());
            lines.push(format!("dir = {}", toml_string(dir)));
            lines.push(format!("reason = {}", toml_string(reason)));
        }
    }
    for file in data.resets {
        lines.push(String::new());
        lines.push("[[press.reset]]".to_owned());
        lines.push(format!("file = {}", toml_string(file)));
    }
    for (file, reason) in data.removals {
        lines.push(String::new());
        lines.push("[[press.remove]]".to_owned());
        lines.push(format!("file = {}", toml_string(file)));
        lines.push(format!("reason = {}", toml_string(reason)));
    }
    lines.extend(directory_lines(data.remove_dirs)?);
    for paths in data.clean {
        let rendered: Vec<String> = paths.iter().map(|p| toml_string(p)).collect();
        lines.push(String::new());
        lines.push("[[press.clean]]".to_owned());
        lines.push(format!("paths = [{}]", rendered.join(", ")));
    }
    for (file, reason) in data.exempt {
        lines.push(String::new());
        lines.push("[[press.exempt]]".to_owned());
        lines.push(format!("file = {}", toml_string(file)));
        lines.push(format!("reason = {}", toml_string(reason)));
    }

    let mut text = lines.join("\n");
    text.push('\n');
    if !data.remove_dirs.is_empty() && text.len() > REMOVE_HISTORY_MAX_BYTES {
        return Err(ValidationError::new(format!(
            "directory receipt byte limit {REMOVE_HISTORY_MAX_BYTES} exceeded"
        )));
    }
    Ok(text)
}

/// Write `press/press-receipt.toml` atomically through [`write_control`].
pub fn write_receipt(
    target: &Path,
    source: &Identity,
    dest: &Identity,
    report: &ApplyReport,
    data: &ReceiptData<'_>,
) -> Result<PathBuf, SubstitutionError> {
    let text = render_receipt(source, dest, Some(report), data, &receipt_stamp())?;
    let rel = SafeRelPath::new(RECEIPT_REL)?;
    Ok(write_control(target, &rel, &text)?)
}

fn validate_current_path_text_limits(
    directories: &[DirectoryRemoval],
    renames: &BTreeMap<String, String>,
) -> Result<(), ValidationError> {
    let largest_delta = renames
        .iter()
        .map(|(old, new)| new.len().cast_signed() - old.len().cast_signed())
        .max()
        .unwrap_or(0);
    if largest_delta <= 0 {
        return Ok(());
    }
    let depth_preserving = renames
        .iter()
        .all(|(old, new)| old.matches('/').count() == new.matches('/').count());
    let mut edges: BTreeMap<(usize, String), BTreeSet<String>> = BTreeMap::new();
    if depth_preserving {
        for (old, new) in renames {
            for (idx, (before, after)) in old.split('/').zip(new.split('/')).enumerate() {
                if before != after {
                    edges
                        .entry((idx, before.to_owned()))
                        .or_default()
                        .insert(after.to_owned());
                }
            }
        }
    }
    let mut widths: BTreeMap<(usize, String), usize> = BTreeMap::new();
    let mut component_width = |index: usize, initial: &str| -> usize {
        let key = (index, initial.to_owned());
        if let Some(&w) = widths.get(&key) {
            return w;
        }
        let mut pending = vec![initial.to_owned()];
        let mut seen = BTreeSet::new();
        let mut maximum = 0usize;
        while let Some(val) = pending.pop() {
            if !seen.insert(val.clone()) {
                continue;
            }
            maximum = maximum.max(val.len());
            if let Some(nexts) = edges.get(&(index, val)) {
                pending.extend(nexts.iter().cloned());
            }
        }
        widths.insert(key, maximum);
        maximum
    };

    for directory in directories {
        let paths = std::iter::once(directory.current_dir.as_str())
            .chain(directory.members.iter().map(|m| m.current_file.as_str()));
        for path in paths {
            let parts: Vec<&str> = path.split('/').collect();
            if !(1..=parts.len()).any(|i| renames.contains_key(&parts[..i].join("/"))) {
                continue;
            }
            let size = if depth_preserving {
                parts.len().saturating_sub(1)
                    + parts
                        .iter()
                        .enumerate()
                        .map(|(idx, val)| component_width(idx, val))
                        .sum::<usize>()
            } else {
                path.len()
                    .saturating_add(renames.len().saturating_mul(largest_delta.cast_unsigned()))
            };
            if size > REMOVE_HISTORY_MAX_TEXT_BYTES {
                return Err(ValidationError::new(format!(
                    "directory text byte limit {REMOVE_HISTORY_MAX_TEXT_BYTES} \
                     exceeded by conservative rename-growth preflight bound"
                )));
            }
        }
    }
    Ok(())
}

fn current_path_growth(
    directories: &[DirectoryRemoval],
    renames: &BTreeMap<String, String>,
) -> usize {
    let largest_delta = renames
        .iter()
        .map(|(old, new)| {
            toml_string(new).len().cast_signed() - toml_string(old).len().cast_signed()
        })
        .max()
        .unwrap_or(0);
    if largest_delta <= 0 {
        return 0;
    }
    let mut affected = 0usize;
    for directory in directories {
        let paths = std::iter::once(directory.current_dir.as_str())
            .chain(directory.members.iter().map(|m| m.current_file.as_str()));
        for path in paths {
            let parts: Vec<&str> = path.split('/').collect();
            if (1..=parts.len()).any(|i| renames.contains_key(&parts[..i].join("/"))) {
                affected += 1;
            }
        }
    }
    affected
        .saturating_mul(renames.len())
        .saturating_mul(largest_delta.cast_unsigned())
}

/// Budget complete directory-history receipt size before writes; returns `None` for file-only receipts.
pub fn preflight_receipt(
    source: &Identity,
    dest: &Identity,
    data: &ReceiptData<'_>,
    renames: Option<&BTreeMap<String, String>>,
) -> Result<Option<usize>, ValidationError> {
    if data.remove_dirs.is_empty() {
        return Ok(None);
    }
    let text = render_receipt(source, dest, None, data, &receipt_stamp())?;
    let empty_map = BTreeMap::new();
    let rename_map = renames.unwrap_or(&empty_map);
    validate_current_path_text_limits(data.remove_dirs, rename_map)?;
    let size = text
        .len()
        .saturating_add(current_path_growth(data.remove_dirs, rename_map));
    if size > REMOVE_HISTORY_MAX_BYTES {
        return Err(ValidationError::new(format!(
            "directory receipt byte limit {REMOVE_HISTORY_MAX_BYTES} exceeded"
        )));
    }
    Ok(Some(size))
}

fn press_table(text: Option<&str>) -> toml::Table {
    let Some(raw) = text.filter(|s| !s.is_empty()) else {
        return toml::Table::new();
    };
    let Ok(parsed) = toml::from_str::<toml::Table>(raw) else {
        return toml::Table::new();
    };
    parsed
        .get("press")
        .and_then(toml::Value::as_table)
        .cloned()
        .unwrap_or_default()
}

/// Return why `text` is not bound to `source`, or `None` when it describes a verified press to `source`.
#[must_use]
pub fn receipt_binding_problem(text: Option<&str>, source: &Identity) -> Option<String> {
    let table = press_table(text);
    if table.get("verified").and_then(toml::Value::as_bool) != Some(true) {
        return Some("receipt is not a verified press".to_owned());
    }
    let expected = toml::Value::Table(source.control_mapping());
    if table.get("to") != Some(&expected) {
        return Some("[press.to] does not match press-source.toml".to_owned());
    }
    None
}

/// Parse `[press].origin_mismatch_accepted` as `{field: discovered_value}` (tolerant reader).
#[must_use]
pub fn accepted_origin_from_receipt(text: Option<&str>) -> BTreeMap<String, String> {
    let table = press_table(text);
    let Some(accepted) = table
        .get("origin_mismatch_accepted")
        .and_then(toml::Value::as_table)
    else {
        return BTreeMap::new();
    };
    accepted
        .iter()
        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
        .collect()
}

/// Parse `[[press.remove]]` rows recorded by a prior press (tolerant reader).
#[must_use]
pub fn removed_files_from_receipt(text: Option<&str>) -> BTreeMap<String, String> {
    let table = press_table(text);
    let Some(entries) = table.get("remove").and_then(toml::Value::as_array) else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    for entry in entries {
        let Some(map) = entry.as_table() else {
            continue;
        };
        let Some(file) = map.get("file").and_then(toml::Value::as_str) else {
            continue;
        };
        let reason = map
            .get("reason")
            .and_then(toml::Value::as_str)
            .unwrap_or("recorded by a prior press");
        out.insert(file.to_owned(), reason.to_owned());
    }
    out
}

/// Parse the self-removal record of a prior press (tolerant reader).
#[must_use]
pub fn self_remove_from_receipt(text: Option<&str>) -> SelfRemoveRecord {
    let table = press_table(text);
    let lists = table.get("self_remove").and_then(toml::Value::as_table);
    let strings = |key: &str| -> Vec<String> {
        lists
            .and_then(|map| map.get(key))
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|value| value.as_str().map(str::to_owned))
            .collect()
    };
    SelfRemoveRecord {
        removed: table.get("self_removed").and_then(toml::Value::as_bool) == Some(true),
        press_files: strings("press_files"),
        blocks: strings("blocks"),
    }
}

/// Explain why `press` cannot run: the receipt says it removed itself and the rules file is missing.
pub fn self_removed_problem(target: &Path) -> Result<Option<String>, SubstitutionError> {
    let text = read_receipt(target, None)?;
    if !self_remove_from_receipt(text.as_deref()).removed || target.join(RULES_REL).is_file() {
        return Ok(None);
    }
    Ok(Some(
        "press removed itself from this project (press/press-receipt.toml), \
         so it has no template rules.\n\
         To make another project, start from a fresh copy of the template.\n\
         To use press here anyway, restore press/press-rules.toml and its stubs, \
         and run press rebrand with --force. Find the commit that deleted them with:\n  \
         git log --diff-filter=D -1 -- press/press-rules.toml"
            .to_owned(),
    ))
}

fn require_str<'a>(map: &'a toml::Table, key: &str, ctx: &str) -> Result<&'a str, ValidationError> {
    map.get(key)
        .and_then(toml::Value::as_str)
        .ok_or_else(|| ValidationError::new(format!("directory {ctx} must be a nonempty string")))
}

/// Strictly parse and validate complete identity-bound directory removal history from a receipt.
pub fn directory_history_from_receipt(
    text: Option<&str>,
    source: &Identity,
) -> Result<Vec<DirectoryRemoval>, ValidationError> {
    let Some(raw) = text else {
        return Ok(Vec::new());
    };
    if raw.len() > REMOVE_HISTORY_MAX_BYTES {
        return Err(ValidationError::new(format!(
            "directory receipt byte limit {REMOVE_HISTORY_MAX_BYTES} exceeded"
        )));
    }
    let parsed: toml::Table = toml::from_str(raw).map_err(|err| {
        let mut detail = format!("{err:?}");
        if detail.len() > REMOVE_HISTORY_MAX_TEXT_BYTES {
            detail.truncate(REMOVE_HISTORY_MAX_TEXT_BYTES);
        }
        ValidationError::new(format!("directory receipt TOML is invalid: {detail}"))
    })?;
    let Some(table) = parsed.get("press").and_then(toml::Value::as_table) else {
        return Ok(Vec::new());
    };
    if !table.contains_key("remove_dir") && !table.contains_key("remove_dirs_version") {
        return Ok(Vec::new());
    }
    if table
        .get("remove_dirs_version")
        .and_then(toml::Value::as_integer)
        != Some(1)
    {
        return Err(ValidationError::new(
            "directory receipt requires remove_dirs_version = 1",
        ));
    }
    if table.get("verified").and_then(toml::Value::as_bool) != Some(true) {
        return Err(ValidationError::new(
            "directory receipt is not a verified press",
        ));
    }
    let expected = toml::Value::Table(source.control_mapping());
    if table.get("to") != Some(&expected) {
        return Err(ValidationError::new(
            "directory receipt [press.to] does not match press-source.toml",
        ));
    }
    let Some(entries) = table.get("remove_dir").and_then(toml::Value::as_array) else {
        return Err(ValidationError::new(
            "directory receipt remove_dir must be an array of tables",
        ));
    };
    if entries.len() > REMOVE_HISTORY_MAX_DIRS {
        return Err(ValidationError::new(format!(
            "directory row limit {REMOVE_HISTORY_MAX_DIRS} exceeded"
        )));
    }

    let expected_row_keys = BTreeSet::from(["dir", "current_dir", "reason", "complete", "members"]);
    let expected_member_keys = BTreeSet::from(["file", "source_dir", "current_file"]);
    let mut rows = Vec::with_capacity(entries.len());
    let mut member_count = 0usize;

    for entry in entries {
        let Some(map) = entry.as_table() else {
            return Err(ValidationError::new(
                "directory receipt row has missing or unknown keys",
            ));
        };
        let keys: BTreeSet<&str> = map.keys().map(String::as_str).collect();
        if keys != expected_row_keys {
            return Err(ValidationError::new(
                "directory receipt row has missing or unknown keys",
            ));
        }
        if map.get("complete").and_then(toml::Value::as_bool) != Some(true) {
            return Err(ValidationError::new(
                "directory receipt row must be complete",
            ));
        }
        let Some(members) = map.get("members").and_then(toml::Value::as_array) else {
            return Err(ValidationError::new(
                "directory receipt members must be an array",
            ));
        };
        member_count += members.len();
        if member_count > REMOVE_HISTORY_MAX_MEMBERS {
            return Err(ValidationError::new(format!(
                "directory member limit {REMOVE_HISTORY_MAX_MEMBERS} exceeded"
            )));
        }
        let reason = history_text(require_str(map, "reason", "reason")?, "reason")?;
        let mut parsed_members = Vec::with_capacity(members.len());
        for member in members {
            let Some(mmap) = member.as_table() else {
                return Err(ValidationError::new(
                    "directory receipt member has missing or unknown keys",
                ));
            };
            let mkeys: BTreeSet<&str> = mmap.keys().map(String::as_str).collect();
            if mkeys != expected_member_keys {
                return Err(ValidationError::new(
                    "directory receipt member has missing or unknown keys",
                ));
            }
            parsed_members.push(RemovalMember {
                file: history_path(
                    require_str(mmap, "file", "member file")?,
                    "member file",
                    false,
                )?,
                current_file: history_path(
                    require_str(mmap, "current_file", "member current_file")?,
                    "member current_file",
                    false,
                )?,
                source_dir: Some(history_path(
                    require_str(mmap, "source_dir", "member source_dir")?,
                    "member source_dir",
                    true,
                )?),
                reason: reason.clone(),
                missing_ok: true,
            });
        }
        rows.push(DirectoryRemoval {
            dir: history_path(require_str(map, "dir", "dir")?, "dir", true)?,
            current_dir: history_path(
                require_str(map, "current_dir", "current_dir")?,
                "current_dir",
                true,
            )?,
            reason,
            members: parsed_members,
        });
    }

    let flat_entries = match table.get("remove") {
        None => &[][..],
        Some(val) => val.as_array().map(Vec::as_slice).ok_or_else(|| {
            ValidationError::new("directory receipt flat remove must be an array")
        })?,
    };
    let expected_flat_keys = BTreeSet::from(["file", "reason"]);
    let mut flat = Vec::with_capacity(flat_entries.len());
    for entry in flat_entries {
        let Some(fmap) = entry.as_table() else {
            return Err(ValidationError::new(
                "directory receipt flat row has missing or unknown keys",
            ));
        };
        let fkeys: BTreeSet<&str> = fmap.keys().map(String::as_str).collect();
        if fkeys != expected_flat_keys {
            return Err(ValidationError::new(
                "directory receipt flat row has missing or unknown keys",
            ));
        }
        flat.push((
            history_path(require_str(fmap, "file", "flat file")?, "flat file", false)?,
            history_text(require_str(fmap, "reason", "flat reason")?, "flat reason")?,
        ));
    }
    validate_directory_history(&rows, &flat)?;
    Ok(rows)
}

/// Tolerant discovery when no `[[remove_dir]]` is declared; strict validation once history is present.
pub fn selected_directory_history(
    text: Option<&str>,
    source: &Identity,
    directory_declared: bool,
) -> Result<Vec<DirectoryRemoval>, ValidationError> {
    if directory_declared {
        return directory_history_from_receipt(text, source);
    }
    let table = press_table(text);
    if !table.contains_key("remove_dir") && !table.contains_key("remove_dirs_version") {
        return Ok(Vec::new());
    }
    directory_history_from_receipt(text, source)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::Path;

    use tempfile::TempDir;

    use super::{
        OriginDecision, RECEIPT_REL, REMOVE_HISTORY_MAX_BYTES, REMOVE_HISTORY_MAX_TEXT_BYTES,
        ReceiptData, SelfRemoveRecord, accepted_origin_from_receipt,
        directory_history_from_receipt, format_utc_seconds, invalidate_receipt, preflight_receipt,
        read_receipt, receipt_binding_problem, receipt_present, removed_files_from_receipt,
        render_receipt, selected_directory_history, self_remove_from_receipt, self_removed_problem,
        validate_directory_history, write_receipt,
    };
    use crate::rebrand::engine::ApplyReport;
    use crate::rebrand::identity::Identity;
    use crate::rebrand::removal_types::{DirectoryRemoval, RemovalMember};
    use crate::rebrand::safety::{create_symlink_auto, resolve_target_path};

    fn src_id() -> Identity {
        Identity {
            package_name: "demo_widget".to_owned(),
            repo_name: "demo-widget".to_owned(),
            app_name: "dw".to_owned(),
            author: "Demo Author".to_owned(),
            email: "demo@example.com".to_owned(),
            owner: "demolabs".to_owned(),
            display_name: Some("Demo Widget".to_owned()),
            npm_name: None,
            cli_name: None,
            cargo_names: BTreeMap::from([("core".to_owned(), "demo-core".to_owned())]),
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
            display_name: Some("Acme Tool".to_owned()),
            npm_name: None,
            cli_name: None,
            cargo_names: BTreeMap::from([("core".to_owned(), "acme-core".to_owned())]),
        }
    }

    const PLAIN_RECEIPT: &str = concat!(
        "# press/press-receipt.toml \u{2014} written by template-press AFTER the no-leak\n",
        "# verification pass. Presence means: this rebrand completed and was\n",
        "# verified. Delete it (or use --force) to press again.\n",
        "[press]\nverified = true\ncompleted_at = \"STAMP\"\n\n",
        "[press.from]\npackage_name = \"demo_widget\"\nrepo_name = \"demo-widget\"\n",
        "app_name = \"dw\"\nauthor = \"Demo Author\"\nemail = \"demo@example.com\"\n",
        "owner = \"demolabs\"\ndisplay_name = \"Demo Widget\"\n",
        "[press.from.cargo_names]\ncore = \"demo-core\"\n\n",
        "[press.to]\npackage_name = \"acme_tool\"\nrepo_name = \"acme-tool\"\n",
        "app_name = \"at\"\nauthor = \"Acme Author\"\nemail = \"acme@example.com\"\n",
        "owner = \"acmelabs\"\ndisplay_name = \"Acme Tool\"\n",
        "[press.to.cargo_names]\ncore = \"acme-core\"\n\n",
        "[press.counts]\nreplaced = 9223372036854775807\nrenamed = 9223372036854775807\n",
        "reset = 9223372036854775807\nremoved = 9223372036854775807\n",
        "edited = 9223372036854775807\nregenerated = 9223372036854775807\n",
        "skipped = 9223372036854775807\n",
    );

    fn render_plain(data: &ReceiptData<'_>) -> String {
        render_receipt(&src_id(), &dst_id(), None, data, "STAMP").expect("render")
    }

    #[test]
    fn receipt_without_a_record_is_unchanged() {
        assert_eq!(render_plain(&ReceiptData::default()), PLAIN_RECEIPT);
    }

    fn removal_record(removed: bool) -> SelfRemoveRecord {
        SelfRemoveRecord {
            removed,
            press_files: vec!["press/stubs/z".to_owned(), "press/a \"b\"\\c".to_owned()],
            blocks: vec!["lefthook.yml".to_owned(), "Justfile".to_owned()],
        }
    }

    #[test]
    fn self_remove_record_round_trips() {
        for removed in [true, false] {
            let td = TempDir::new().expect("tempdir");
            let target = resolve_target_path(Path::new("."), td.path());
            let record = removal_record(removed);
            let data = ReceiptData {
                self_remove: Some(&record),
                ..ReceiptData::default()
            };
            write_receipt(
                &target,
                &src_id(),
                &dst_id(),
                &ApplyReport::default(),
                &data,
            )
            .expect("write");
            let text = read_receipt(&target, None).expect("read");
            assert_eq!(self_remove_from_receipt(text.as_deref()), record);
        }
    }

    #[test]
    fn self_remove_record_adds_only_its_own_lines_and_header() {
        let table = "\n[press.self_remove]\n\
            press_files = [\"press/stubs/z\", \"press/a \\\"b\\\"\\\\c\"]\n\
            blocks = [\"lefthook.yml\", \"Justfile\"]\n";

        let kept = removal_record(false);
        let text = render_plain(&ReceiptData {
            self_remove: Some(&kept),
            ..ReceiptData::default()
        });
        assert_eq!(text, format!("{PLAIN_RECEIPT}{table}"));

        let removed = removal_record(true);
        let keep_names = ["Keep".to_owned()];
        let text = render_plain(&ReceiptData {
            self_remove: Some(&removed),
            keep_names: &keep_names,
            ..ReceiptData::default()
        });
        let expected = PLAIN_RECEIPT
            .replace(
                "Delete it (or use --force) to press again.",
                "To press again, restore press/press-rules.toml and its stubs from Git, \
                 and use --force.",
            )
            .replace(
                "completed_at = \"STAMP\"\n",
                "completed_at = \"STAMP\"\nkeep_names = [\"Keep\"]\nself_removed = true\n",
            );
        assert_eq!(text, format!("{expected}{table}"));
    }

    #[test]
    fn self_remove_reader_is_tolerant() {
        let empty = SelfRemoveRecord::default();
        for raw in [
            None,
            Some("invalid = ["),
            Some("[press]\nverified = true\n"),
            Some("[press]\nself_removed = \"true\"\nself_remove = 3\n"),
        ] {
            assert_eq!(self_remove_from_receipt(raw), empty);
        }
        let noisy = "[press.self_remove]\npress_files = [1, \"a\"]\nblocks = \"b\"\n";
        assert_eq!(
            self_remove_from_receipt(Some(noisy)),
            SelfRemoveRecord {
                press_files: vec!["a".to_owned()],
                ..empty
            }
        );
    }

    #[test]
    fn self_removed_problem_needs_the_record_and_no_rules_file() {
        let td = TempDir::new().expect("tempdir");
        let target = resolve_target_path(Path::new("."), td.path());
        let problem = || self_removed_problem(&target).expect("check");
        assert_eq!(problem(), None);

        fs::create_dir(target.join("press")).expect("press dir");
        let receipt = target.join(RECEIPT_REL);
        fs::write(&receipt, "[press]\nself_removed = true\n").expect("receipt");
        let message = [
            "press removed itself from this project (press/press-receipt.toml), \
             so it has no template rules.",
            "To make another project, start from a fresh copy of the template.",
            "To use press here anyway, restore press/press-rules.toml and its stubs, \
             and run press rebrand with --force. Find the commit that deleted them with:",
            "  git log --diff-filter=D -1 -- press/press-rules.toml",
        ]
        .join("\n");
        assert_eq!(problem(), Some(message));

        let rules = target.join("press/press-rules.toml");
        fs::write(&rules, "").expect("rules");
        assert_eq!(problem(), None);
        fs::remove_file(&rules).expect("remove rules");

        fs::write(&receipt, "[press]\nverified = true\n").expect("receipt");
        assert_eq!(problem(), None);

        fs::write(&receipt, b"\xff").expect("receipt");
        assert!(self_removed_problem(&target).is_err());
    }

    #[test]
    fn utc_timestamp_formatting_matches_epoch_and_leap_dates() {
        assert_eq!(format_utc_seconds(0), "1970-01-01T00:00:00+00:00");
        assert_eq!(
            format_utc_seconds(1_709_164_799),
            "2024-02-28T23:59:59+00:00"
        );
        assert_eq!(
            format_utc_seconds(1_709_164_800),
            "2024-02-29T00:00:00+00:00"
        );
        assert_eq!(
            format_utc_seconds(1_709_251_200),
            "2024-03-01T00:00:00+00:00"
        );
    }

    #[test]
    fn receipt_write_read_binding_origin_directory_history_and_invalidation() {
        let td = TempDir::new().expect("tempdir");
        let target = resolve_target_path(Path::new("."), td.path());
        let src = src_id();
        let dst = dst_id();

        assert!(!receipt_present(&target));
        assert!(read_receipt(&target, None).expect("missing").is_none());
        assert!(
            read_receipt(&target, Some(REMOVE_HISTORY_MAX_BYTES))
                .expect("bounded missing")
                .is_none()
        );
        assert!(!invalidate_receipt(&target).expect("invalidate missing"));

        let dir_row = DirectoryRemoval {
            dir: "docs/history".to_owned(),
            current_dir: "docs/history".to_owned(),
            reason: "template history".to_owned(),
            members: vec![RemovalMember {
                file: "docs/history/a.md".to_owned(),
                current_file: "docs/history/a.md".to_owned(),
                reason: "template history".to_owned(),
                source_dir: Some("docs/history".to_owned()),
                missing_ok: true,
            }],
        };
        let removals = vec![
            (
                "docs/history/a.md".to_owned(),
                "template history".to_owned(),
            ),
            ("extra.txt".to_owned(), "extra".to_owned()),
        ];
        let edits = vec![(
            "Cargo.toml".to_owned(),
            vec!["/usr/bin/sed".to_owned(), "-i".to_owned()],
            "version = \"0.1.0\"".to_owned(),
        )];
        let regens = vec![(
            "Cargo.lock".to_owned(),
            vec!["/usr/bin/cargo".to_owned(), "generate-lockfile".to_owned()],
        )];
        let resets = vec!["CHANGELOG.md".to_owned()];
        let exempt = vec![("Cargo.lock".to_owned(), "regenerated".to_owned())];
        let clean = vec![vec!["target".to_owned()]];
        let keep_names = vec!["keep-me".to_owned()];
        let origin = OriginDecision {
            named_destination: vec!["owner".to_owned()],
            mismatch_accepted: vec![("repo_name".to_owned(), "third-repo".to_owned())],
        };
        let data = ReceiptData {
            regenerations: &regens,
            regenerate_dirs: &[],
            resets: &resets,
            removals: &removals,
            exempt: &exempt,
            edits: &edits,
            platform: Some("macos"),
            origin: Some(&origin),
            clean: &clean,
            remove_dirs: std::slice::from_ref(&dir_row),
            keep_names: &keep_names,
            self_remove: None,
        };

        let renames = BTreeMap::from([("docs".to_owned(), "documentation".to_owned())]);
        let budget = preflight_receipt(&src, &dst, &data, Some(&renames)).expect("preflight");
        assert!(budget.is_some());
        assert!(
            preflight_receipt(&src, &dst, &ReceiptData::default(), None)
                .expect("file-only preflight")
                .is_none()
        );

        let report = ApplyReport {
            replaced: vec!["a.rs".to_owned()],
            ..ApplyReport::default()
        };
        let written = write_receipt(&target, &src, &dst, &report, &data).expect("write receipt");
        assert_eq!(written, target.join(RECEIPT_REL));
        assert!(receipt_present(&target));

        let raw = read_receipt(&target, Some(REMOVE_HISTORY_MAX_BYTES))
            .expect("bounded read")
            .expect("some");
        assert_eq!(
            read_receipt(&target, None).expect("plain read").as_deref(),
            Some(raw.as_str())
        );
        assert!(read_receipt(&target, Some(10)).is_err());

        assert!(receipt_binding_problem(Some(&raw), &dst).is_none());
        assert!(
            receipt_binding_problem(Some(&raw), &src)
                .unwrap()
                .contains("[press.to]")
        );
        assert!(
            receipt_binding_problem(Some("[press]\nverified = false\n"), &dst)
                .unwrap()
                .contains("not a verified press")
        );
        assert_eq!(
            accepted_origin_from_receipt(Some(&raw))
                .get("repo_name")
                .map(String::as_str),
            Some("third-repo")
        );
        assert_eq!(
            removed_files_from_receipt(Some(&raw))
                .get("extra.txt")
                .map(String::as_str),
            Some("extra")
        );
        assert!(removed_files_from_receipt(Some("invalid = [")).is_empty());

        let parsed_dirs = directory_history_from_receipt(Some(&raw), &dst).expect("parse history");
        assert_eq!(parsed_dirs, vec![dir_row.clone()]);
        assert_eq!(
            selected_directory_history(Some(&raw), &dst, false).expect("selected"),
            vec![dir_row]
        );
        assert!(
            selected_directory_history(Some("[press]\nverified = true\n"), &dst, false)
                .expect("no dir keys")
                .is_empty()
        );

        assert!(invalidate_receipt(&target).expect("invalidate"));
        assert!(!receipt_present(&target));

        // Symlinked receipt refused by bounded reader & ignored by invalidate_receipt.
        fs::create_dir_all(target.join("press")).expect("mkdir press");
        fs::write(target.join("other.toml"), "hi").expect("write");
        create_symlink_auto(target.join("other.toml"), &target.join(RECEIPT_REL), false)
            .expect("symlink");
        assert!(!invalidate_receipt(&target).expect("symlink not unlinked"));
        assert!(read_receipt(&target, Some(REMOVE_HISTORY_MAX_BYTES)).is_err());
    }

    #[test]
    fn directory_history_validation_rejects_malformed_and_overlapping_schemas() {
        let dst = dst_id();
        assert!(
            directory_history_from_receipt(None, &dst)
                .expect("none")
                .is_empty()
        );
        assert!(directory_history_from_receipt(Some("bad = ["), &dst).is_err());
        assert!(
            directory_history_from_receipt(Some("[press]\nremove_dirs_version = 2\n"), &dst)
                .unwrap_err()
                .to_string()
                .contains("remove_dirs_version = 1")
        );
        assert!(
            directory_history_from_receipt(
                Some("[press]\nremove_dirs_version = 1\nverified = false\n"),
                &dst
            )
            .is_err()
        );

        // Rejects glob dir, control dir, git visibility file, outside source_dir, overlapping roots.
        let bad_glob = DirectoryRemoval {
            dir: "docs/*".to_owned(),
            current_dir: "docs/a".to_owned(),
            reason: "r".to_owned(),
            members: Vec::new(),
        };
        assert!(validate_directory_history(&[bad_glob], &[]).is_err());

        let bad_control = DirectoryRemoval {
            dir: "press".to_owned(),
            current_dir: "press".to_owned(),
            reason: "r".to_owned(),
            members: Vec::new(),
        };
        assert!(validate_directory_history(&[bad_control], &[]).is_err());

        let bad_vis = DirectoryRemoval {
            dir: "docs".to_owned(),
            current_dir: "docs".to_owned(),
            reason: "r".to_owned(),
            members: vec![RemovalMember {
                file: "docs/.gitignore".to_owned(),
                current_file: "docs/.gitignore".to_owned(),
                reason: "r".to_owned(),
                source_dir: Some("docs".to_owned()),
                missing_ok: true,
            }],
        };
        assert!(
            validate_directory_history(
                &[bad_vis],
                &[("docs/.gitignore".to_owned(), "r".to_owned())]
            )
            .is_err()
        );

        let overlap_a = DirectoryRemoval {
            dir: "docs".to_owned(),
            current_dir: "docs".to_owned(),
            reason: "r".to_owned(),
            members: Vec::new(),
        };
        let overlap_b = DirectoryRemoval {
            dir: "docs/sub".to_owned(),
            current_dir: "docs/sub".to_owned(),
            reason: "r".to_owned(),
            members: Vec::new(),
        };
        assert!(validate_directory_history(&[overlap_a, overlap_b], &[]).is_err());

        // Conservative rename-growth preflight text limit check.
        let long_dir = DirectoryRemoval {
            dir: "a".to_owned(),
            current_dir: "a".to_owned(),
            reason: "r".to_owned(),
            members: Vec::new(),
        };
        let huge_renames = BTreeMap::from([(
            "a".to_owned(),
            "x".repeat(REMOVE_HISTORY_MAX_TEXT_BYTES + 10),
        )]);
        let data = ReceiptData {
            remove_dirs: &[long_dir],
            ..ReceiptData::default()
        };
        assert!(preflight_receipt(&src_id(), &dst, &data, Some(&huge_renames)).is_err());
    }

    #[test]
    fn receipt_io_edge_cases_and_malformed_directory_schemas() {
        let td = TempDir::new().expect("tempdir");
        let target = resolve_target_path(Path::new("."), td.path());
        let dst = dst_id();

        // Missing receipt -> None, invalidate -> false.
        assert!(read_receipt(&target, None).expect("none").is_none());
        assert!(
            read_receipt(&target, Some(1024))
                .expect("bounded none")
                .is_none()
        );
        assert!(!invalidate_receipt(&target).expect("inv missing"));

        // Non-UTF-8 receipt fails in both bounded and unbounded modes.
        fs::create_dir_all(target.join("press")).expect("mkdir");
        fs::write(target.join(RECEIPT_REL), b"\xff\xfe").expect("write");
        assert!(read_receipt(&target, None).is_err());
        assert!(read_receipt(&target, Some(64)).is_err());

        // Symlink receipt refused by bounded read and skipped by invalidate.
        fs::remove_file(target.join(RECEIPT_REL)).expect("rm");
        create_symlink_auto("elsewhere", &target.join(RECEIPT_REL), false).expect("sym");
        assert!(read_receipt(&target, Some(64)).is_err());
        assert!(!invalidate_receipt(&target).expect("inv sym"));

        // Symlinked press/ directory skipped by invalidate.
        let td2 = TempDir::new().expect("td2");
        let t2 = resolve_target_path(Path::new("."), td2.path());
        fs::create_dir_all(t2.join("real")).expect("mkdir real");
        create_symlink_auto("real", &t2.join("press"), true).expect("sym press");
        assert!(!invalidate_receipt(&t2).expect("inv sym dir"));

        // Tolerant helpers handle absent/malformed entries cleanly.
        assert!(accepted_origin_from_receipt(None).is_empty());
        assert!(removed_files_from_receipt(None).is_empty());
        let noisy = "[press]\nremove = [123, { reason = \"x\" }, { file = \"a.txt\" }]\n";
        let map = removed_files_from_receipt(Some(noisy));
        assert_eq!(
            map.get("a.txt").map(String::as_str),
            Some("recorded by a prior press")
        );

        // Malformed directory_history_from_receipt rejections.
        assert!(directory_history_from_receipt(Some("not = [toml"), &dst).is_err());
        assert!(
            directory_history_from_receipt(Some("x = 1\n"), &dst)
                .expect("no press")
                .is_empty()
        );
        assert!(
            directory_history_from_receipt(Some("[press]\nverified = true\n"), &dst)
                .expect("no remove_dir")
                .is_empty()
        );
        assert!(
            directory_history_from_receipt(
                Some(&"a".repeat(super::REMOVE_HISTORY_MAX_BYTES + 1)),
                &dst
            )
            .is_err()
        );
        assert!(
            directory_history_from_receipt(
                Some("[press]\nremove_dirs_version = 1\nverified = false\n"),
                &dst
            )
            .is_err()
        );
        assert!(
            directory_history_from_receipt(
                Some("[press]\nremove_dirs_version = 1\nverified = true\n[press.to]\npackage_name = \"wrong\"\n"),
                &dst
            )
            .is_err()
        );

        let valid_to = super::identity_table_lines("to", &dst).join("\n");
        let make_receipt = |body: &str| {
            format!("[press]\nverified = true\nremove_dirs_version = 1\n{body}\n{valid_to}\n")
        };
        assert!(
            directory_history_from_receipt(Some(&make_receipt("remove_dir = \"not-array\"")), &dst)
                .is_err()
        );
        assert!(
            directory_history_from_receipt(Some(&make_receipt("remove_dir = [123]")), &dst)
                .is_err()
        );
        assert!(
            directory_history_from_receipt(
                Some(&make_receipt("[[press.remove_dir]]\ndir = \"d\"\n")),
                &dst
            )
            .is_err()
        );
        assert!(
            directory_history_from_receipt(
                Some(&make_receipt(
                    "[[press.remove_dir]]\ndir = \"d\"\ncurrent_dir = \"d\"\nreason = \"r\"\ncomplete = false\nmembers = []\n"
                )),
                &dst
            )
            .is_err()
        );
        assert!(
            directory_history_from_receipt(
                Some(&make_receipt(
                    "[[press.remove_dir]]\ndir = \"d\"\ncurrent_dir = \"d\"\nreason = \"r\"\ncomplete = true\nmembers = \"bad\"\n"
                )),
                &dst
            )
            .is_err()
        );
        assert!(
            directory_history_from_receipt(
                Some(&make_receipt(
                    "[[press.remove_dir]]\ndir = \"d\"\ncurrent_dir = \"d\"\nreason = \"r\"\ncomplete = true\nmembers = [123]\n"
                )),
                &dst
            )
            .is_err()
        );
        assert!(
            directory_history_from_receipt(
                Some(&make_receipt(
                    "[[press.remove_dir]]\ndir = \"d\"\ncurrent_dir = \"d\"\nreason = \"r\"\ncomplete = true\nmembers = [{ file = \"d/a\" }]\n"
                )),
                &dst
            )
            .is_err()
        );
        assert!(
            directory_history_from_receipt(
                Some(&make_receipt(
                    "remove = \"bad\"\n[[press.remove_dir]]\ndir = \"d\"\ncurrent_dir = \"d\"\nreason = \"r\"\ncomplete = true\nmembers = []\n"
                )),
                &dst
            )
            .is_err()
        );
        assert!(
            directory_history_from_receipt(
                Some(&make_receipt(
                    "remove = [123]\n[[press.remove_dir]]\ndir = \"d\"\ncurrent_dir = \"d\"\nreason = \"r\"\ncomplete = true\nmembers = []\n"
                )),
                &dst
            )
            .is_err()
        );
        assert!(
            directory_history_from_receipt(
                Some(&make_receipt(
                    "remove = [{ file = \"d/a\" }]\n[[press.remove_dir]]\ndir = \"d\"\ncurrent_dir = \"d\"\nreason = \"r\"\ncomplete = true\nmembers = []\n"
                )),
                &dst
            )
            .is_err()
        );
        // Empty remove = [] with valid empty directory row succeeds, and missing remove_dir with remove_dirs_version = 1 fails.
        assert!(
            directory_history_from_receipt(
                Some(&make_receipt(
                    "[[press.remove_dir]]\ndir = \"d\"\ncurrent_dir = \"d\"\nreason = \"r\"\ncomplete = true\nmembers = []\n"
                )),
                &dst
            )
            .is_ok()
        );
        assert!(directory_history_from_receipt(Some(&make_receipt("")), &dst).is_err());
        // Non-string field in member/row fails require_str.
        assert!(
            directory_history_from_receipt(
                Some(&make_receipt(
                    "[[press.remove_dir]]\ndir = 1\ncurrent_dir = \"d\"\nreason = \"r\"\ncomplete = true\nmembers = []\n"
                )),
                &dst
            )
            .is_err()
        );

        // validate_directory_history edge rejections (empty/overlong/unprintable/outside/duplicate/mismatch).
        assert!(validate_directory_history(&[], &[("a.txt".to_owned(), "  ".to_owned())]).is_err());
        assert!(
            validate_directory_history(
                &[],
                &[(
                    "a.txt".to_owned(),
                    "x".repeat(REMOVE_HISTORY_MAX_TEXT_BYTES + 1)
                )]
            )
            .is_err()
        );
        assert!(
            validate_directory_history(&[], &[("a.txt".to_owned(), "bad\x07".to_owned())]).is_err()
        );
        assert!(
            validate_directory_history(&[], &[("./a.txt".to_owned(), "r".to_owned())]).is_err()
        );
        assert!(
            validate_directory_history(
                &[],
                &[
                    ("a.txt".to_owned(), "r".to_owned()),
                    ("A.txt".to_owned(), "r".to_owned()),
                ]
            )
            .is_err()
        );
        let bad_glob = DirectoryRemoval {
            dir: "docs/*".to_owned(),
            current_dir: "docs/*".to_owned(),
            reason: "r".to_owned(),
            members: Vec::new(),
        };
        assert!(validate_directory_history(&[bad_glob], &[]).is_err());
        let bad_ctrl = DirectoryRemoval {
            dir: "press".to_owned(),
            current_dir: "press".to_owned(),
            reason: "r".to_owned(),
            members: Vec::new(),
        };
        assert!(validate_directory_history(&[bad_ctrl], &[]).is_err());
        let no_src_dir = DirectoryRemoval {
            dir: "docs".to_owned(),
            current_dir: "docs".to_owned(),
            reason: "r".to_owned(),
            members: vec![RemovalMember {
                file: "docs/a.md".to_owned(),
                current_file: "docs/a.md".to_owned(),
                reason: "r".to_owned(),
                source_dir: None,
                missing_ok: true,
            }],
        };
        assert!(
            validate_directory_history(&[no_src_dir], &[("docs/a.md".to_owned(), "r".to_owned())])
                .is_err()
        );
        let outside_src = DirectoryRemoval {
            dir: "docs".to_owned(),
            current_dir: "docs".to_owned(),
            reason: "r".to_owned(),
            members: vec![RemovalMember {
                file: "other/a.md".to_owned(),
                current_file: "docs/a.md".to_owned(),
                reason: "r".to_owned(),
                source_dir: Some("docs".to_owned()),
                missing_ok: true,
            }],
        };
        assert!(
            validate_directory_history(
                &[outside_src],
                &[("other/a.md".to_owned(), "r".to_owned())]
            )
            .is_err()
        );
        let outside_cur = DirectoryRemoval {
            dir: "docs".to_owned(),
            current_dir: "docs".to_owned(),
            reason: "r".to_owned(),
            members: vec![RemovalMember {
                file: "docs/a.md".to_owned(),
                current_file: "other/a.md".to_owned(),
                reason: "r".to_owned(),
                source_dir: Some("docs".to_owned()),
                missing_ok: true,
            }],
        };
        assert!(
            validate_directory_history(&[outside_cur], &[("docs/a.md".to_owned(), "r".to_owned())])
                .is_err()
        );
        let mismatched_reason = DirectoryRemoval {
            dir: "docs".to_owned(),
            current_dir: "docs".to_owned(),
            reason: "r".to_owned(),
            members: vec![RemovalMember {
                file: "docs/a.md".to_owned(),
                current_file: "docs/a.md".to_owned(),
                reason: "r".to_owned(),
                source_dir: Some("docs".to_owned()),
                missing_ok: true,
            }],
        };
        assert!(
            validate_directory_history(
                &[mismatched_reason],
                &[("docs/a.md".to_owned(), "other".to_owned())]
            )
            .is_err()
        );
        // Duplicate/alias members across rows + cross-row dir/current_dir collision + limits.
        let dup_members = DirectoryRemoval {
            dir: "docs".to_owned(),
            current_dir: "docs".to_owned(),
            reason: "r".to_owned(),
            members: vec![
                RemovalMember {
                    file: "docs/a.md".to_owned(),
                    current_file: "docs/a.md".to_owned(),
                    reason: "r".to_owned(),
                    source_dir: Some("docs".to_owned()),
                    missing_ok: true,
                },
                RemovalMember {
                    file: "docs/a.md".to_owned(),
                    current_file: "docs/b.md".to_owned(),
                    reason: "r".to_owned(),
                    source_dir: Some("docs".to_owned()),
                    missing_ok: true,
                },
            ],
        };
        assert!(
            validate_directory_history(&[dup_members], &[("docs/a.md".to_owned(), "r".to_owned())])
                .is_err()
        );
        let row_x = DirectoryRemoval {
            dir: "dir_a".to_owned(),
            current_dir: "dir_b".to_owned(),
            reason: "r".to_owned(),
            members: Vec::new(),
        };
        let row_y = DirectoryRemoval {
            dir: "dir_b".to_owned(),
            current_dir: "dir_c".to_owned(),
            reason: "r".to_owned(),
            members: Vec::new(),
        };
        assert!(validate_directory_history(&[row_x, row_y], &[]).is_err());
        let too_many_dirs: Vec<DirectoryRemoval> = (0..=super::REMOVE_HISTORY_MAX_DIRS)
            .map(|i| DirectoryRemoval {
                dir: format!("d{i}"),
                current_dir: format!("d{i}"),
                reason: "r".to_owned(),
                members: Vec::new(),
            })
            .collect();
        assert!(validate_directory_history(&too_many_dirs, &[]).is_err());

        // receipt_binding_problem covers malformed TOML, missing press, unverified, missing [press.to].
        assert!(receipt_binding_problem(Some("bad = [toml"), &dst).is_some());
        assert!(receipt_binding_problem(Some("x = 1\n"), &dst).is_some());
        assert!(receipt_binding_problem(Some("[press]\nverified = false\n"), &dst).is_some());
        assert!(receipt_binding_problem(Some("[press]\nverified = true\n"), &dst).is_some());
        assert!(
            directory_history_from_receipt(Some(&make_receipt("remove_dirs_version = 2\n")), &dst)
                .is_err()
        );
    }
}
