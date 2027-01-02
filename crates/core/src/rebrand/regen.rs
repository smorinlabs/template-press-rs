//! Declared-command regeneration and in-place edits: preflight, execution, and post-validation.
//!
//! Ported from `template_press.rebrand.regen` (P04 D1/D2/D3/D5, E4, E11).

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::clean::{py_repr, shlex_join};
use super::engine::{ApplyReport, rendered_replace_rules};
use super::identity::{
    DISPLAY_FORM_NAMES, Identity, ValidationError, cargo_name_pairs, display_forms,
};
use super::inventory::{
    GitConfigInput, IndexKind, SurfaceSnapshot, VisibilityInput, capture_surface_snapshot,
    rule_file_paths, tracked_path_strings,
};
use super::keep_names::{find_outside_kept, kept_spans, literal_occurs};
use super::matcher::MatchMode;
use super::pathing::{ROOT_CONTROL, posix_normpath, translate_path};
use super::rules::{
    EditRule, RegenerateRule, RegenerateScanMode, ReplaceRule, ResetRule, Rules,
    regenerate_suggestion, rule_matches_path,
};
use super::safety::{
    HardlinkPolicy, SafeRelPath, SafetyError, assert_ancestors_real, assert_under_root,
    file_identity_nofollow, git_hardening_args, is_regular_lstat, read_bytes_io, safe_write,
    scrubbed_git_env,
};
use super::substitutions::{
    HuntConsumer, ProvenanceKind, SubstitutionError, SubstitutionTable, Surface, matching_hunts,
};
use super::verifier::decode_text;

/// Fixed platform-specific deny-by-default child environment base variables.
#[cfg(not(windows))]
pub const COMMAND_ENV_BASE: &[&str] = &["PATH", "HOME", "LANG", "TMPDIR"];

/// Fixed platform-specific deny-by-default child environment base variables.
#[cfg(windows)]
pub const COMMAND_ENV_BASE: &[&str] = &[
    "PATH",
    "SystemRoot",
    "PATHEXT",
    "USERPROFILE",
    "TEMP",
    "TMP",
];

/// Shared identity, rules, rename map, and optional compiled table for post-command scans.
#[derive(Debug, Clone, Copy)]
pub struct ScanContext<'a> {
    /// Source (`FROM`) identity.
    pub source: &'a Identity,
    /// Destination (`TO`) identity.
    pub dest: &'a Identity,
    /// Active rebrand rules.
    pub rules: &'a Rules,
    /// Executed or planned source -> destination rename mapping.
    pub renames: &'a BTreeMap<String, String>,
    /// Optional pre-rendered `[[replace]]` triples.
    pub rendered_rules: Option<&'a [(ReplaceRule, String, String)]>,
    /// Optional compiled substitution table.
    pub table: Option<&'a SubstitutionTable>,
}

/// One resolved `[[regenerate]]` command carrying its pinned absolute executable and env split.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegenerationPlan {
    /// Source tree pinned before any edits, rechecked immediately before deletion.
    directory_state: Option<TreeState>,
    /// Source rule declaration.
    pub rule: RegenerateRule,
    /// Pinned absolute path to the executable that will launch.
    pub executable: String,
    /// Declared env names present in the operator's environment.
    pub env_present: Vec<String>,
    /// Declared env names absent from the operator's environment.
    pub env_absent: Vec<String>,
}

/// One resolved `[[edit]]` command carrying its pinned absolute executable and env split.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditPlan {
    /// Source rule declaration.
    pub rule: EditRule,
    /// Pinned absolute path to the executable that will launch.
    pub executable: String,
    /// Declared env names present in the operator's environment.
    pub env_present: Vec<String>,
    /// Declared env names absent from the operator's environment.
    pub env_absent: Vec<String>,
}

/// Git policy and index fingerprint captured before declared commands run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitVisibilityState {
    /// Captured exclusion file fingerprints.
    pub exclusion_inputs: Vec<VisibilityInput>,
    /// Captured Git config file fingerprints.
    pub config_inputs: Vec<GitConfigInput>,
    /// Effective Git config SHA-256 digest.
    pub config_effective_sha256: String,
    /// Tracked index `(rel, index_kind)` pairs.
    pub index_entries: Vec<(PathBuf, IndexKind)>,
}

fn executed_step_ids(
    table: &SubstitutionTable,
    renames: &BTreeMap<String, String>,
) -> BTreeSet<String> {
    let pairs: Vec<(String, String)> = renames
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    table.rename_plan.executed_ids_for(&pairs)
}

pub(crate) fn translate_output_path(
    rel: &str,
    renames: &BTreeMap<String, String>,
    table: Option<&SubstitutionTable>,
) -> Result<String, ValidationError> {
    match table {
        None => translate_path(rel, renames),
        Some(t) => {
            let executed = executed_step_ids(t, renames);
            Ok(t.rename_plan.translate(rel, Some(&executed)))
        }
    }
}

fn reverse_output_path(
    rel: &str,
    renames: &BTreeMap<String, String>,
    table: Option<&SubstitutionTable>,
) -> Result<String, ValidationError> {
    match table {
        None => {
            let reverse: BTreeMap<String, String> = renames
                .iter()
                .map(|(old, new)| (new.clone(), old.clone()))
                .collect();
            translate_path(rel, &reverse)
        }
        Some(t) => {
            let executed = executed_step_ids(t, renames);
            Ok(t.rename_plan.reverse_translate(rel, Some(&executed)))
        }
    }
}

fn env_map_get<'a>(map: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    if let Some(val) = map.get(key) {
        return Some(val.as_str());
    }
    #[cfg(windows)]
    {
        map.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Build the deny-by-default effective child environment for one declared command.
#[must_use]
pub fn command_env(
    declared: &[String],
    base_env: Option<&BTreeMap<String, String>>,
) -> BTreeMap<String, String> {
    let mut env_out = BTreeMap::new();
    let names = COMMAND_ENV_BASE
        .iter()
        .copied()
        .chain(declared.iter().map(String::as_str));
    for name in names {
        let val = match base_env {
            Some(map) => env_map_get(map, name).map(ToOwned::to_owned),
            None => env::var(name).ok(),
        };
        if let Some(v) = val {
            env_out.insert(name.to_owned(), v);
        }
    }
    env_out
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111) != 0)
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file())
}

#[cfg(windows)]
fn resolve_windows_candidate(
    candidate: &Path,
    env_map: &BTreeMap<String, String>,
) -> Option<PathBuf> {
    let pathext = env_map_get(env_map, "PATHEXT").unwrap_or(".COM;.EXE;.BAT;.CMD");
    let exts: Vec<&str> = pathext.split(';').filter(|e| !e.is_empty()).collect();
    if let Some(ext) = candidate.extension().and_then(|e| e.to_str()) {
        let dotted = format!(".{ext}");
        if exts
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(&dotted))
            && is_executable_file(candidate)
        {
            return Some(
                std::path::absolute(candidate).unwrap_or_else(|_| candidate.to_path_buf()),
            );
        }
    }
    let raw = candidate.as_os_str();
    for ext in exts {
        let mut with_ext = raw.to_os_string();
        with_ext.push(ext);
        let p = PathBuf::from(with_ext);
        if is_executable_file(&p) {
            return Some(std::path::absolute(&p).unwrap_or(p));
        }
    }
    None
}

/// Resolve `argv0` against `target` (if path-qualified) or `env["PATH"]` (if bare).
#[must_use]
pub fn resolve_executable(
    target: &Path,
    argv0: &str,
    env_map: &BTreeMap<String, String>,
) -> Option<PathBuf> {
    let text = argv0.replace('\\', "/");
    if text.contains('/') {
        let candidate = if Path::new(argv0).is_absolute() || text.starts_with('/') {
            PathBuf::from(argv0)
        } else {
            target.join(&text)
        };
        #[cfg(windows)]
        {
            return resolve_windows_candidate(&candidate, env_map);
        }
        #[cfg(not(windows))]
        {
            if is_executable_file(&candidate) {
                return Some(std::path::absolute(&candidate).unwrap_or(candidate));
            }
            return None;
        }
    }
    let path_var = env_map_get(env_map, "PATH").unwrap_or("");
    for dir in env::split_paths(path_var) {
        let candidate = if dir.as_os_str().is_empty() {
            PathBuf::from(argv0)
        } else {
            dir.join(argv0)
        };
        #[cfg(windows)]
        {
            if let Some(found) = resolve_windows_candidate(&candidate, env_map) {
                return Some(found);
            }
        }
        #[cfg(not(windows))]
        {
            if is_executable_file(&candidate) {
                return Some(std::path::absolute(&candidate).unwrap_or(candidate));
            }
        }
    }
    None
}

/// Return argv elements naming a path equal to or beneath any path in `renamed`.
#[must_use]
pub fn stale_argv_elements(command: &[String], renamed: &BTreeSet<String>) -> Vec<String> {
    let renamed_set: BTreeSet<&str> = renamed.iter().map(|r| r.trim_end_matches('/')).collect();
    if renamed_set.is_empty() {
        return Vec::new();
    }
    let mut stale = Vec::new();
    for element in command {
        let norm = posix_normpath(&element.replace('\\', "/"));
        if norm.starts_with('/') || norm == ".." || norm.starts_with("../") || norm.contains(':') {
            continue;
        }
        if renamed_set.contains(norm.as_str())
            || renamed_set
                .iter()
                .any(|prefix| norm.starts_with(&format!("{prefix}/")))
        {
            stale.push(element.clone());
        }
    }
    stale
}

struct CommandResolution {
    executable: String,
    env_present: Vec<String>,
    env_absent: Vec<String>,
}

fn resolve_declared_command(
    target: &Path,
    kind: &str,
    file: &str,
    command: &[String],
    declared_env: &[String],
    renamed: &BTreeSet<String>,
    ambient: Option<&BTreeMap<String, String>>,
) -> Result<CommandResolution, String> {
    let stale = stale_argv_elements(command, renamed);
    if !stale.is_empty() {
        let rendered: Vec<String> = stale.iter().map(|s| py_repr(s)).collect();
        return Err(format!(
            "{kind} {file}: argv element(s) {} name path(s) this press renames \u{2014} \
             they would go stale mid-press; write the command rename-independent \
             (it runs from the target root, so cwd carries the location)",
            rendered.join(", ")
        ));
    }
    let effective = command_env(declared_env, ambient);
    let argv0 = command.first().map_or("", String::as_str);
    let Some(resolved) = resolve_executable(target, argv0, &effective) else {
        let where_desc = if argv0.replace('\\', "/").contains('/') {
            "relative to the target root"
        } else {
            "on PATH under the deny-by-default environment"
        };
        return Err(format!(
            "{kind} {file}: executable {} not found {where_desc} \u{2014} \
             install it or fix the declaration (`press check-tools` reports every declared tool)",
            py_repr(argv0)
        ));
    };
    let mut env_present = Vec::new();
    let mut env_absent = Vec::new();
    for name in declared_env {
        let present = match ambient {
            Some(map) => env_map_get(map, name).is_some(),
            None => env::var_os(name).is_some(),
        };
        if present {
            env_present.push(name.clone());
        } else {
            env_absent.push(name.clone());
        }
    }
    Ok(CommandResolution {
        executable: resolved.to_string_lossy().into_owned(),
        env_present,
        env_absent,
    })
}

/// Resolve every declared `[[regenerate]]` command at plan time; returns `(plans, problems)`.
#[must_use]
pub fn plan_regenerate_commands(
    target: &Path,
    regenerate: &[RegenerateRule],
    renamed: &BTreeSet<String>,
    base_env: Option<&BTreeMap<String, String>>,
) -> (Vec<RegenerationPlan>, Vec<String>) {
    let mut plans = Vec::new();
    let mut problems = Vec::new();
    for rule in regenerate {
        match resolve_declared_command(
            target,
            "regenerate",
            &rule.file,
            &rule.command,
            &rule.env,
            renamed,
            base_env,
        ) {
            Ok(res) => plans.push(RegenerationPlan {
                directory_state: if rule.raw_dir.is_some() {
                    match directory_tree(target, &rule.file, true) {
                        Ok(tree) => Some(tree),
                        Err(problem) => {
                            problems.push(problem);
                            continue;
                        }
                    }
                } else {
                    None
                },
                rule: rule.clone(),
                executable: res.executable,
                env_present: res.env_present,
                env_absent: res.env_absent,
            }),
            Err(problem) => problems.push(problem),
        }
    }
    (plans, problems)
}

/// Resolve every declared `[[edit]]` command at plan time; returns `(plans, problems)`.
#[must_use]
pub fn plan_edits(
    target: &Path,
    edit: &[EditRule],
    renamed: &BTreeSet<String>,
    base_env: Option<&BTreeMap<String, String>>,
) -> (Vec<EditPlan>, Vec<String>) {
    let mut plans = Vec::new();
    let mut problems = Vec::new();
    for rule in edit {
        match resolve_declared_command(
            target,
            "edit",
            &rule.file,
            &rule.command,
            &rule.env,
            renamed,
            base_env,
        ) {
            Ok(res) => plans.push(EditPlan {
                rule: rule.clone(),
                executable: res.executable,
                env_present: res.env_present,
                env_absent: res.env_absent,
            }),
            Err(problem) => problems.push(problem),
        }
    }
    (plans, problems)
}

struct DeclaredCommandSpec<'a> {
    kind: &'a str,
    file: &'a str,
    executable: &'a str,
    command: &'a [String],
    declared_env: &'a [String],
    scan_mode: RegenerateScanMode,
    expect: Option<&'a str>,
}

fn run_declared_command(
    target: &Path,
    spec: &DeclaredCommandSpec<'_>,
    ctx: &ScanContext<'_>,
    report: &mut ApplyReport,
) -> Result<bool, SubstitutionError> {
    let kind = spec.kind;
    let file = spec.file;
    let out_rel = translate_output_path(file, ctx.renames, ctx.table)?;
    let out_path = target.join(&out_rel);
    if let Err(err) =
        assert_under_root(&out_path, target).and_then(|()| assert_ancestors_real(&out_path, target))
    {
        report
            .skipped
            .push(format!("{kind} {file} (sink guard: {err})"));
        return Ok(false);
    }
    if !is_regular_lstat(&out_path) {
        report.skipped.push(format!(
            "{kind} {file} (sink guard: {out_rel} is not a regular file \u{2014} no-follow check)"
        ));
        return Ok(false);
    }
    let id = file_identity_nofollow(&out_path)?;
    if id.nlink > 1 {
        report.skipped.push(format!(
            "{kind} {file} (sink guard: {out_rel} is hardlinked)"
        ));
        return Ok(false);
    }

    run_and_scan(target, spec, ctx, report, &out_rel, false)
}

fn run_and_scan(
    target: &Path,
    spec: &DeclaredCommandSpec<'_>,
    ctx: &ScanContext<'_>,
    report: &mut ApplyReport,
    out_rel: &str,
    dir: bool,
) -> Result<bool, SubstitutionError> {
    let file = spec.file;
    let kind = spec.kind;
    let started = std::time::Instant::now();
    tracing::info!(
        kind,
        file,
        executable = spec.executable,
        "running a declared command"
    );
    let output = Command::new(spec.executable)
        .args(spec.command.get(1..).unwrap_or(&[]))
        .current_dir(target)
        .env_clear()
        .envs(command_env(spec.declared_env, None))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .map_err(|err| SafetyError::Io {
            context: format!("spawn {kind} executable {}", spec.executable),
            source: err,
        })?;
    tracing::info!(
        kind,
        file,
        exit = output.status.code(),
        elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "declared command finished"
    );
    if !output.status.success() {
        let code = output.status.code().unwrap_or(-1);
        report
            .skipped
            .push(format!("{kind} {file} (command exited {code})"));
        return Ok(false);
    }

    let problems = if dir {
        directory_problems(target, out_rel, ctx, spec.scan_mode)?
    } else {
        postcondition_problems(target, out_rel, ctx, spec.scan_mode, spec.expect)?
    };
    if !problems.is_empty() {
        for problem in problems {
            report.skipped.push(format!("{kind} {file} ({problem})"));
        }
        return Ok(false);
    }
    Ok(true)
}

/// Run each declared `[[regenerate]]` command; returns the list of FAILED source file paths.
pub fn execute_regenerations(
    target: &Path,
    plans: &[RegenerationPlan],
    ctx: &ScanContext<'_>,
    report: &mut ApplyReport,
) -> Result<Vec<String>, SubstitutionError> {
    let mut failed = Vec::new();
    for plan in plans {
        let spec = DeclaredCommandSpec {
            kind: "regenerate",
            file: &plan.rule.file,
            executable: &plan.executable,
            command: &plan.rule.command,
            declared_env: &plan.rule.env,
            scan_mode: plan.rule.scan,
            expect: None,
        };
        let success = if let Some(expected) = &plan.directory_state {
            let moved = translate_output_path(&plan.rule.file, ctx.renames, ctx.table)?;
            let out = plan.rule.destination(&moved, ctx.dest)?;
            match clear_generated_tree(target, &moved, &out, expected) {
                Ok(()) => run_and_scan(target, &spec, ctx, report, &out, true)?,
                Err(reason) => {
                    report.skipped.push(reason);
                    false
                }
            }
        } else {
            run_declared_command(target, &spec, ctx, report)?
        };
        if success {
            report.regenerated.push(plan.rule.file.clone());
        } else {
            failed.push(plan.rule.file.clone());
        }
    }
    Ok(failed)
}

/// Run each declared `[[edit]]` command; returns the list of FAILED source file paths.
pub fn execute_edits(
    target: &Path,
    plans: &[EditPlan],
    ctx: &ScanContext<'_>,
    report: &mut ApplyReport,
) -> Result<Vec<String>, SubstitutionError> {
    let mut failed = Vec::new();
    for plan in plans {
        let spec = DeclaredCommandSpec {
            kind: "edit",
            file: &plan.rule.file,
            executable: &plan.executable,
            command: &plan.rule.command,
            declared_env: &plan.rule.env,
            scan_mode: RegenerateScanMode::Strict,
            expect: Some(plan.rule.expect.as_str()),
        };
        if run_declared_command(target, &spec, ctx, report)? {
            report.edited.push(plan.rule.file.clone());
        } else {
            failed.push(plan.rule.file.clone());
        }
    }
    Ok(failed)
}

fn render_command_rows<'a, I>(heading: &str, tag: &str, rows: I) -> String
where
    I: IntoIterator<Item = (&'a str, &'a [String], &'a str, &'a [String], &'a [String])>,
{
    let mut lines = vec![heading.to_owned()];
    for (file, command, executable, env_decl, env_present) in rows {
        lines.push(format!(
            "  [{tag}] {file}  \u{2014}  {}",
            shlex_join(command)
        ));
        lines.push(format!("            executable: {executable}"));
        if !env_decl.is_empty() {
            let marks: Vec<String> = env_decl
                .iter()
                .map(|name| {
                    if env_present.contains(name) {
                        name.clone()
                    } else {
                        format!("{name} (absent)")
                    }
                })
                .collect();
            lines.push(format!("            env: {}", marks.join(", ")));
        }
    }
    lines.join("\n")
}

/// Render the plan's `[[regenerate]]` section.
#[must_use]
pub fn render_regenerate_plan(plans: &[RegenerationPlan]) -> String {
    render_command_rows(
        "Regenerate (declared commands, run after apply):",
        "regen  ",
        plans.iter().map(|p| {
            (
                p.rule.file.as_str(),
                p.rule.command.as_slice(),
                p.executable.as_str(),
                p.rule.env.as_slice(),
                p.env_present.as_slice(),
            )
        }),
    )
}

/// Render the plan's `[[edit]]` section.
#[must_use]
pub fn render_edit_plan(plans: &[EditPlan]) -> String {
    render_command_rows(
        "Edit (declared in-place edits, run after apply, before regenerations):",
        "edit   ",
        plans.iter().map(|p| {
            (
                p.rule.file.as_str(),
                p.rule.command.as_slice(),
                p.executable.as_str(),
                p.rule.env.as_slice(),
                p.env_present.as_slice(),
            )
        }),
    )
}

fn git_stdout_lossy(target: &Path, args: &[&str]) -> Result<String, SafetyError> {
    let output = Command::new("git")
        .arg("-C")
        .arg(target)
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
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Return every tracked path in `target`'s Git index.
pub fn tracked_paths(target: &Path) -> Result<BTreeSet<String>, SafetyError> {
    Ok(tracked_path_strings(&capture_surface_snapshot(target)?))
}

// An ignored file and a clean tracked file both have empty status. Keep the
// live index record so write preflights can positively establish tracking.
fn clean_index_entries(target: &Path, rel: &str) -> Result<Option<String>, SafetyError> {
    let status = git_stdout_lossy(
        target,
        &[
            "--literal-pathspecs",
            "status",
            "--porcelain",
            "--untracked-files=all",
            "--",
            rel,
        ],
    )?;
    if !status.is_empty() {
        return Ok(None);
    }
    git_stdout_lossy(
        target,
        &["--literal-pathspecs", "ls-files", "-v", "-z", "--", rel],
    )
    .map(Some)
}

/// Require exactly one normal tracked file, even if planning used an earlier index.
pub(super) fn is_clean_tracked_file(target: &Path, rel: &str) -> Result<bool, SafetyError> {
    Ok(clean_index_entries(target, rel)?.is_some_and(|entries| entries == format!("H {rel}\0")))
}

/// Return `true` if `rel` has staged/unstaged changes or assume-unchanged / skip-worktree bits.
pub fn has_uncommitted_changes(target: &Path, rel: &str) -> Result<bool, SafetyError> {
    let Some(flags) = clean_index_entries(target, rel)? else {
        return Ok(true);
    };
    Ok(flags.split('\0').any(|line| {
        line.as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_lowercase() || *b == b'S')
    }))
}

type TreeState = BTreeMap<String, super::safety::FileIdentity>;

// A directory output is owned as a unit. Enumerate without descending
// through links, even when Git ignores the entire tree.
fn directory_tree(root: &Path, rel: &str, missing_ok: bool) -> Result<TreeState, String> {
    let path = root.join(rel);
    assert_under_root(&path, root).map_err(|e| e.to_string())?;
    let mut nodes = BTreeMap::new();
    if missing_ok && !path.try_exists().map_err(|e| e.to_string())? {
        return Ok(nodes);
    }
    let mut queue = vec![path.clone()];
    while let Some(dir) = queue.pop() {
        assert_under_root(&dir, root).map_err(|e| e.to_string())?;
        let tail = dir
            .strip_prefix(&path)
            .map_err(|e| e.to_string())?
            .to_str()
            .ok_or("invalid directory name")?
            .replace('\\', "/");
        nodes.insert(
            format!("{tail}/"),
            file_identity_nofollow(&dir).map_err(|e| e.to_string())?,
        );
        for entry in fs::read_dir(&dir).map_err(|e| format!("{rel}: directory unavailable: {e}"))? {
            let entry = entry.map_err(|e| e.to_string())?;
            let child = entry.path();
            let name = child
                .strip_prefix(&path)
                .map_err(|e| e.to_string())?
                .to_str()
                .ok_or("invalid output filename")?
                .replace('\\', "/");
            SafeRelPath::new(&name).map_err(|e| e.to_string())?;
            assert_under_root(&child, root).map_err(|e| e.to_string())?;
            let kind = entry.file_type().map_err(|e| e.to_string())?;
            if kind.is_dir() {
                queue.push(child);
                continue;
            }
            let id = file_identity_nofollow(&child).map_err(|e| e.to_string())?;
            if !kind.is_file() || id.nlink > 1 {
                return Err(format!("{rel}/{name}: linked or special file"));
            }
            nodes.insert(name, id);
        }
    }
    Ok(nodes)
}

fn check_directory(
    target: &Path,
    rule: &RegenerateRule,
    snapshot: &SurfaceSnapshot,
    committed: bool,
) -> Result<(), String> {
    let rel = &rule.file;
    let path = target.join(rel);
    let prefix = format!("{rel}/");
    let tree = directory_tree(target, rel, true)?;
    for entry in &snapshot.entries {
        let name = entry.rel_posix();
        if name == *rel
            || (name.starts_with(&prefix)
                && entry.tracked
                && (committed || entry.worktree_kind != super::inventory::WorktreeKind::Missing)
                && (entry.index_kind != Some(IndexKind::File)
                    || !tree.contains_key(&name[prefix.len()..])))
        {
            return Err(format!("missing or unsafe tracked path {name}"));
        }
    }
    for input in snapshot
        .visibility_inputs
        .iter()
        .map(|i| &i.path)
        .chain(snapshot.git_config_inputs.iter().map(|i| &i.path))
        .chain(&snapshot.git_config_include_paths)
    {
        if input.starts_with(&path)
            || file_identity_nofollow(input).is_ok_and(|id| {
                id.ino != 0 && tree.values().any(|n| id.dev == n.dev && id.ino == n.ino)
            })
        {
            return Err("contains an active Git visibility input".to_owned());
        }
    }
    if committed && has_uncommitted_changes(target, rel).map_err(|e| e.to_string())? {
        return Err(
            "has uncommitted or untracked changes, refused even under --allow-dirty".to_owned(),
        );
    }
    Ok(())
}

impl RegenerateRule {
    /// Refuse a package placeholder resolving to a different, occupied directory.
    pub fn check_destination(
        &self,
        target: &Path,
        renames: &BTreeMap<String, String>,
        dest: &Identity,
    ) -> Result<(), ValidationError> {
        if self.raw_dir.is_none() {
            return Ok(());
        }
        let moved = translate_path(&self.file, renames)?;
        let output = self.destination(&moved, dest)?;
        let path = target.join(&output);
        assert_under_root(&path, target).map_err(|e| ValidationError::new(e.to_string()))?;
        if output != moved
            && output != self.file
            && path
                .try_exists()
                .map_err(|e| ValidationError::new(e.to_string()))?
        {
            return Err(ValidationError::new(format!(
                "regenerate dir {output} already exists on disk"
            )));
        }
        Ok(())
    }
}

fn clear_generated_tree(
    root: &Path,
    moved: &str,
    out: &str,
    expected: &TreeState,
) -> Result<(), String> {
    let dest = root.join(out);
    assert_under_root(&dest, root).map_err(|e| e.to_string())?;
    if out != moved && dest.try_exists().map_err(|e| e.to_string())? {
        return Err(format!("{out} already exists"));
    }
    let current = directory_tree(root, moved, true)?;
    if current != *expected {
        return Err(format!("regenerate dir {moved} changed after preflight"));
    }
    if !current.is_empty() {
        // Only remove nodes we checked. A late addition makes remove_dir fail.
        let mut names: Vec<_> = current.keys().collect();
        names.sort_by_key(|name| std::cmp::Reverse(name.len()));
        for name in names {
            let path = if name == "/" {
                root.join(moved)
            } else {
                root.join(moved).join(name.trim_end_matches('/'))
            };
            assert_under_root(&path, root).map_err(|e| e.to_string())?;
            if name.ends_with('/') {
                fs::remove_dir(&path)
            } else {
                fs::remove_file(&path)
            }
            .map_err(|e| format!("cannot clear {moved}/{name}: {e}"))?;
        }
        // A placeholder can move the package without moving its parent.
        // Prune only empty, superseded ancestors, stopping at the shared tree.
        if moved != out {
            let mut stale = Path::new(moved).parent();
            while let Some(parent) = stale {
                if parent.as_os_str().is_empty() || Path::new(out).starts_with(parent) {
                    break;
                }
                let path = root.join(parent);
                assert_under_root(&path, root).map_err(|e| e.to_string())?;
                if fs::remove_dir(&path).is_err() {
                    break;
                }
                stale = parent.parent();
            }
        }
    }
    Ok(())
}

fn directory_problems(
    target: &Path,
    out: &str,
    ctx: &ScanContext<'_>,
    mode: RegenerateScanMode,
) -> Result<Vec<String>, SubstitutionError> {
    let nodes = match directory_tree(target, out, false) {
        Ok(tree) => tree,
        Err(e) => return Ok(vec![e]),
    };
    let mut problems = Vec::new();
    for name in nodes.keys().filter(|n| !n.ends_with('/')) {
        let rel = format!("{out}/{name}");
        for problem in postcondition_problems(target, &rel, ctx, mode, None)? {
            problems.push(format!("{rel}: {problem}"));
        }
    }
    Ok(problems)
}

/// Plan-time state preflight for declared `[[regenerate]]` outputs.
pub fn preflight_regenerate_outputs(
    target: &Path,
    rules: &Rules,
) -> Result<Vec<String>, SafetyError> {
    preflight_regenerate_outputs_with_snapshot(target, rules, None)
}

/// Snapshot-reusing variant of [`preflight_regenerate_outputs`].
pub fn preflight_regenerate_outputs_with_snapshot(
    target: &Path,
    rules: &Rules,
    snapshot: Option<&SurfaceSnapshot>,
) -> Result<Vec<String>, SafetyError> {
    check_regenerate_outputs(target, rules, snapshot, true)
}

pub(super) fn check_regenerate_outputs(
    target: &Path,
    rules: &Rules,
    snapshot: Option<&SurfaceSnapshot>,
    committed: bool,
) -> Result<Vec<String>, SafetyError> {
    if rules.regenerate.is_empty() {
        return Ok(Vec::new());
    }
    let mut problems = Vec::new();
    let tracked = rule_file_paths(target, snapshot, committed)?;
    for rule in &rules.regenerate {
        if rule.raw_dir.is_some() {
            let owned;
            let snapshot = if let Some(snap) = snapshot {
                snap
            } else {
                owned = capture_surface_snapshot(target)?;
                &owned
            };
            if let Err(problem) = check_directory(target, rule, snapshot, committed) {
                problems.push(format!("regenerate dir {}: {problem}", rule.file));
            }
            continue;
        }
        let prefix = format!("regenerate output {}: ", rule.file);
        let path = target.join(&rule.file);
        if let Err(err) = assert_under_root(&path, target) {
            problems.push(format!("{prefix}{err}"));
            continue;
        }
        if !tracked.contains(&rule.file) {
            problems.push(format!(
                "{prefix}not git-tracked (outputs must be committed so git provides the undo path)"
            ));
            continue;
        }
        if !is_regular_lstat(&path) {
            problems.push(format!("{prefix}not a regular file (no-follow check)"));
            continue;
        }
        let st = file_identity_nofollow(&path)?;
        if st.nlink > 1 {
            problems.push(format!(
                "{prefix}hardlinked (st_nlink={}) \u{2014} an in-place-truncating regenerator \
                 would corrupt the external inode",
                st.nlink
            ));
            continue;
        }
        if committed && !is_clean_tracked_file(target, &rule.file)? {
            problems.push(format!(
                "{prefix}has uncommitted changes \u{2014} refused even under --allow-dirty \
                 (git restores only committed content)"
            ));
            continue;
        }
        let bytes = read_bytes_io(&path, "read regenerate output")?;
        if decode_text(bytes).is_none() {
            problems.push(format!(
                "{prefix}tracked pre-state is not valid UTF-8, or UTF-16 with a byte order mark \u{2014} a file the text scan \
                 cannot read cannot earn the exemption (fail closed; use verify_ignore for \
                 deliberate binaries)"
            ));
        }
    }
    Ok(problems)
}

/// Plan-time state preflight for declared `[[edit]]` targets (E4).
pub fn preflight_edit_targets(target: &Path, rules: &Rules) -> Result<Vec<String>, SafetyError> {
    preflight_edit_targets_with_snapshot(target, rules, None)
}

/// Snapshot-reusing variant of [`preflight_edit_targets`].
pub fn preflight_edit_targets_with_snapshot(
    target: &Path,
    rules: &Rules,
    snapshot: Option<&SurfaceSnapshot>,
) -> Result<Vec<String>, SafetyError> {
    check_edit_targets(target, rules, snapshot, true)
}

pub(super) fn check_edit_targets(
    target: &Path,
    rules: &Rules,
    snapshot: Option<&SurfaceSnapshot>,
    committed: bool,
) -> Result<Vec<String>, SafetyError> {
    if rules.edit.is_empty() {
        return Ok(Vec::new());
    }
    let mut problems = Vec::new();
    let owned_snapshot;
    let snapshot = match snapshot {
        Some(existing) => existing,
        None => {
            owned_snapshot = capture_surface_snapshot(target)?;
            &owned_snapshot
        }
    };
    let tracked = rule_file_paths(target, Some(snapshot), committed)?;
    let mut visibility_nodes: BTreeMap<(u64, u64), &VisibilityInput> = BTreeMap::new();
    let mut visibility_paths: BTreeMap<PathBuf, &VisibilityInput> = BTreeMap::new();
    for item in &snapshot.visibility_inputs {
        if item.kind != super::inventory::WorktreeKind::File {
            continue;
        }
        let info = match file_identity_nofollow(&item.path) {
            Ok(m) => m,
            Err(err) => {
                return Ok(vec![format!(
                    "cannot inspect Git visibility input {:?}: {err:?}",
                    item.path
                )]);
            }
        };
        let abs = std::path::absolute(&item.path).unwrap_or_else(|_| item.path.clone());
        visibility_paths.insert(abs, item);
        if info.ino != 0 {
            visibility_nodes.insert((info.dev, info.ino), item);
        }
    }

    for rule in &rules.edit {
        let prefix = format!("edit target {}: ", rule.file);
        let path = target.join(&rule.file);
        if let Err(err) = assert_under_root(&path, target) {
            problems.push(format!("{prefix}{err}"));
            continue;
        }
        if !tracked.contains(&rule.file) {
            problems.push(format!(
                "{prefix}not git-tracked (edit targets must be committed so git provides the undo path)"
            ));
            continue;
        }
        if !is_regular_lstat(&path) {
            problems.push(format!("{prefix}not a regular file (no-follow check)"));
            continue;
        }
        let st = file_identity_nofollow(&path)?;
        if st.nlink > 1 {
            problems.push(format!(
                "{prefix}hardlinked (st_nlink={}) \u{2014} an in-place editor would corrupt \
                 the external inode",
                st.nlink
            ));
            continue;
        }
        let abs = std::path::absolute(&path).unwrap_or_else(|_| path.clone());
        let visibility = visibility_paths.get(&abs).copied().or_else(|| {
            (st.ino != 0)
                .then(|| visibility_nodes.get(&(st.dev, st.ino)).copied())
                .flatten()
        });
        if let Some(vis) = visibility {
            problems.push(format!(
                "{prefix}active Git visibility input ({}) \u{2014} declared commands must \
                 preserve ignore inputs; make intentional ignore-policy changes in a separate commit",
                vis.origin.as_str()
            ));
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

fn suggestion_note(rel: &str) -> String {
    match regenerate_suggestion(rel) {
        None => String::new(),
        Some(block) => format!(
            "\nsuggested block for press/press-rules.toml (press does not run it; \
             review the command first):\n{block}"
        ),
    }
}

/// Plan-time excluded-file contract preflight (P04 D5): every tracked excluded file must
/// be regenerated, reset, removed, or listed under `verify_ignore`.
pub fn preflight_excluded_files(target: &Path, rules: &Rules) -> Result<Vec<String>, SafetyError> {
    preflight_excluded_files_with_snapshot(target, rules, None)
}

/// Snapshot-reusing variant of [`preflight_excluded_files`].
pub fn preflight_excluded_files_with_snapshot(
    target: &Path,
    rules: &Rules,
    snapshot: Option<&SurfaceSnapshot>,
) -> Result<Vec<String>, SafetyError> {
    let regenerated: BTreeSet<&str> = rules.regenerate.iter().map(|r| r.file.as_str()).collect();
    let reset_files: BTreeSet<&str> = rules.reset.iter().map(|r| r.file.as_str()).collect();
    let removed_files: BTreeSet<&str> = rules.remove.iter().map(|r| r.file.as_str()).collect();
    let mut problems = Vec::new();
    let tracked = match snapshot {
        Some(existing) => tracked_path_strings(existing),
        None => tracked_paths(target)?,
    };
    for rel in tracked {
        if !rules.exclude_files.contains(&rel) {
            continue;
        }
        if regenerated.contains(rel.as_str())
            || reset_files.contains(rel.as_str())
            || removed_files.contains(rel.as_str())
        {
            continue;
        }
        if rel
            .split('/')
            .any(|part| rules.verify_ignore.contains(part))
        {
            continue;
        }
        if fs::symlink_metadata(target.join(&rel)).is_err() {
            continue;
        }
        let only_kept = if rules.self_remove.files.contains(&rel) {
            ". [self_remove] deletes this file, so this is only about a new project that keeps \
             press, as with --keep-press"
        } else {
            ""
        };
        problems.push(format!(
            "excluded file {rel} is neither regenerated, reset, removed, nor ignored \
             \u{2014} it would survive the press unrewritten AND unscanned; declare a \
             [[regenerate]] command, a [[reset]] stub, or a [[remove]] in \
             press/press-rules.toml, or list it under [rules] verify_ignore (the \
             deliberate, committed exemption){only_kept}{}",
            suggestion_note(&rel)
        ));
    }
    Ok(problems)
}

fn expanded_fields(identity: &Identity) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (k, v) in identity.as_ordered_fields() {
        if k == "display_name" {
            let forms = display_forms(&v);
            for form in DISPLAY_FORM_NAMES {
                if let Some(fv) = forms.get(form) {
                    out.push((format!("display_name_{form}"), fv.to_owned()));
                }
            }
        } else {
            out.push((k.to_owned(), v));
        }
    }
    out
}

/// `(field, source_value)` pairs for fields present on both sides that actually changed.
#[must_use]
pub fn changed_identity_pairs(source: &Identity, dest: &Identity) -> Vec<(String, String)> {
    let dst: BTreeMap<String, String> = expanded_fields(dest).into_iter().collect();
    let mut changed: Vec<(String, String)> = expanded_fields(source)
        .into_iter()
        .filter(|(f, sv)| dst.get(f).is_some_and(|dv| dv != sv))
        .collect();
    for (tag, cur, _new) in cargo_name_pairs(source, dest) {
        changed.push((tag, cur));
    }
    changed
}

/// Paranoid changed-fields scan of one command-produced output (content + translated path).
pub fn scan_regenerated_output(
    text: &str,
    translated_rel: &str,
    ctx: &ScanContext<'_>,
    scan_mode: RegenerateScanMode,
) -> Result<Vec<String>, ValidationError> {
    let mut problems = Vec::new();
    let source_scope = reverse_output_path(translated_rel, ctx.renames, ctx.table)?;
    let boundary_only = scan_mode == RegenerateScanMode::Boundary;

    if let Some(table) = ctx.table {
        let kept_text = kept_spans(text, &table.keep_names);
        for (row, policy) in matching_hunts(
            table,
            HuntConsumer::Regeneration,
            Surface::Content,
            text,
            &source_scope,
            boundary_only,
        )? {
            if row.provenance[0].kind == ProvenanceKind::ReplaceRule {
                problems.push(format!(
                    "output contains rendered [[replace]] literal {} ({})",
                    py_repr(&row.from_value),
                    row.provenance[0].reason.as_deref().unwrap_or("")
                ));
            } else {
                let field = policy
                    .matcher
                    .identity_field
                    .as_deref()
                    .unwrap_or(row.provenance[0].name.as_str());
                let mode = if policy.matcher.substring && !boundary_only {
                    MatchMode::Substring
                } else {
                    MatchMode::Boundary
                };
                let spans = find_outside_kept(text, field, &row.from_value, mode, &kept_text);
                if spans.is_empty() {
                    continue;
                }
                problems.push(format!(
                    "output still carries source {field} {} ({} occurrence(s))",
                    py_repr(&row.from_value),
                    spans.len()
                ));
            }
        }
        for (row, policy) in matching_hunts(
            table,
            HuntConsumer::Regeneration,
            Surface::Path,
            translated_rel,
            &source_scope,
            false,
        )? {
            if row.provenance[0].kind == ProvenanceKind::ReplaceRule {
                problems.push(format!(
                    "its path ({translated_rel}) carries rendered [[replace]] literal {} ({})",
                    py_repr(&row.from_value),
                    row.provenance[0].reason.as_deref().unwrap_or("")
                ));
            } else {
                let field = policy
                    .matcher
                    .identity_field
                    .as_deref()
                    .unwrap_or(row.provenance[0].name.as_str());
                problems.push(format!(
                    "its path ({translated_rel}) carries source {field} {} \u{2014} \
                     downstream inventories never look at an excluded filename",
                    py_repr(&row.from_value)
                ));
            }
        }
        return Ok(problems);
    }

    let text_kept = kept_spans(text, &ctx.rules.keep_names);
    let path_kept = kept_spans(translated_rel, &ctx.rules.keep_names);
    for (field, value) in changed_identity_pairs(ctx.source, ctx.dest) {
        let is_sub = ctx.rules.substring_rewrite_fields.contains(&field);
        let content_mode = if is_sub && !boundary_only {
            MatchMode::Substring
        } else {
            MatchMode::Boundary
        };
        let spans = find_outside_kept(text, &field, &value, content_mode, &text_kept);
        if !spans.is_empty() {
            problems.push(format!(
                "output still carries source {field} {} ({} occurrence(s))",
                py_repr(&value),
                spans.len()
            ));
        }
        let path_mode = if is_sub {
            MatchMode::Substring
        } else {
            MatchMode::Boundary
        };
        if !find_outside_kept(translated_rel, &field, &value, path_mode, &path_kept).is_empty() {
            problems.push(format!(
                "its path ({translated_rel}) carries source {field} {} \u{2014} \
                 downstream inventories never look at an excluded filename",
                py_repr(&value)
            ));
        }
    }

    let owned_rules;
    let effective_rules: &[(ReplaceRule, String, String)] = match ctx.rendered_rules {
        Some(r) => r,
        None => {
            owned_rules = rendered_replace_rules(ctx.rules, ctx.source, ctx.dest)?;
            &owned_rules
        }
    };
    for (rule, frm, _to) in effective_rules {
        if rule.content
            && rule_matches_path(rule, &source_scope)
            && literal_occurs(text, frm, &text_kept)
        {
            problems.push(format!(
                "output contains rendered [[replace]] literal {} ({})",
                py_repr(frm),
                rule.reason
            ));
        }
        if rule.paths
            && rule_matches_path(rule, &source_scope)
            && literal_occurs(translated_rel, frm, &path_kept)
        {
            problems.push(format!(
                "its path ({translated_rel}) carries rendered [[replace]] literal {} ({})",
                py_repr(frm),
                rule.reason
            ));
        }
    }
    Ok(problems)
}

fn postcondition_problems(
    target: &Path,
    translated_rel: &str,
    ctx: &ScanContext<'_>,
    scan_mode: RegenerateScanMode,
    expect: Option<&str>,
) -> Result<Vec<String>, SubstitutionError> {
    let path = target.join(translated_rel);
    if let Err(err) =
        assert_under_root(&path, target).and_then(|()| assert_ancestors_real(&path, target))
    {
        return Ok(vec![err.to_string()]);
    }
    if !is_regular_lstat(&path) {
        return Ok(vec![format!(
            "{translated_rel} is not a regular file after the command (deleted, symlink, \
             or special \u{2014} the command did not leave its declared file as a regular file)"
        )]);
    }
    let data = read_bytes_io(&path, "read postcondition output")?;
    let text = if expect.is_some() {
        String::from_utf8(data).ok()
    } else {
        decode_text(data)
    };
    let Some(text) = text else {
        return Ok(vec![if expect.is_some() {
            format!(
                "{translated_rel} is not valid UTF-8 after the command \u{2014} a declared \
                 edit must leave UTF-8 text for its expect and strict identity scans, fail closed"
            )
        } else {
            format!(
                "{translated_rel} is not valid UTF-8, or UTF-16 with a byte order mark, after the \
                 command \u{2014} the \
                 exemption is bought with the text scan, fail closed"
            )
        }]);
    };
    let mut problems = Vec::new();
    if let Some(exp) = expect
        && !text.contains(exp)
    {
        problems.push(format!(
            "{translated_rel} does not contain the declared expect string {} after the \
             command \u{2014} the command exited 0 but left the file unchanged in the way \
             the declaration promised",
            py_repr(exp)
        ));
    }
    problems.extend(scan_regenerated_output(
        &text,
        translated_rel,
        ctx,
        scan_mode,
    )?);
    Ok(problems)
}

/// Re-validate every `[[edit]]`, `[[regenerate]]`, and `[[reset]]` target after all commands finish.
pub fn final_validation_pass(
    target: &Path,
    plans: &[RegenerationPlan],
    resets: &[(ResetRule, String)],
    edits: &[EditPlan],
    ctx: &ScanContext<'_>,
) -> Result<Vec<String>, SubstitutionError> {
    let mut problems = Vec::new();
    for edit in edits {
        let translated = translate_output_path(&edit.rule.file, ctx.renames, ctx.table)?;
        for problem in postcondition_problems(
            target,
            &translated,
            ctx,
            RegenerateScanMode::Strict,
            Some(edit.rule.expect.as_str()),
        )? {
            problems.push(format!("final pass: edit {}: {problem}", edit.rule.file));
        }
    }
    for plan in plans {
        let translated = translate_output_path(&plan.rule.file, ctx.renames, ctx.table)?;
        let checks = if plan.rule.raw_dir.is_some() {
            let out = plan.rule.destination(&translated, ctx.dest)?;
            directory_problems(target, &out, ctx, plan.rule.scan)?
        } else {
            postcondition_problems(target, &translated, ctx, plan.rule.scan, None)?
        };
        for problem in checks {
            problems.push(format!("final pass: {}: {problem}", plan.rule.file));
        }
    }
    for (rule, stub) in resets {
        let translated = translate_output_path(&rule.file, ctx.renames, ctx.table)?;
        let path = target.join(&translated);
        let prefix = format!("final pass: reset {}: ", rule.file);
        if let Err(err) =
            assert_under_root(&path, target).and_then(|()| assert_ancestors_real(&path, target))
        {
            problems.push(format!("{prefix}{err}"));
            continue;
        }
        if !is_regular_lstat(&path) {
            problems.push(format!(
                "{prefix}{translated} is not a regular file after the declared commands \
                 (no-follow check)"
            ));
            continue;
        }
        let current = read_bytes_io(&path, "read reset stub")?;
        if current != stub.as_bytes() {
            problems.push(format!(
                "{prefix}stub content at {translated} was modified after the reset \u{2014} \
                 a later command altered it"
            ));
        }
    }
    Ok(problems)
}

/// Build a [`GitVisibilityState`] projection from an already-captured [`SurfaceSnapshot`].
#[must_use]
pub fn git_visibility_state_from_snapshot(snapshot: &SurfaceSnapshot) -> GitVisibilityState {
    let index_entries = snapshot
        .entries
        .iter()
        .filter_map(|entry| {
            entry
                .tracked
                .then_some(entry.index_kind)
                .flatten()
                .map(|kind| (entry.rel.clone(), kind))
        })
        .collect();
    GitVisibilityState {
        exclusion_inputs: snapshot.visibility_inputs.clone(),
        config_inputs: snapshot.git_config_inputs.clone(),
        config_effective_sha256: snapshot.git_config_effective_sha256.clone(),
        index_entries,
    }
}

/// Fingerprint effective Git visibility state before the first declared command runs.
pub fn snapshot_visibility_state(target: &Path) -> Result<GitVisibilityState, SafetyError> {
    let snapshot = capture_surface_snapshot(target)?;
    Ok(git_visibility_state_from_snapshot(&snapshot))
}

fn relative_to_posix(target: &Path, path: &Path) -> String {
    path.strip_prefix(target).map_or_else(
        |_| path.to_string_lossy().into_owned(),
        |rel| rel.to_string_lossy().replace('\\', "/"),
    )
}

fn visibility_delta(
    target: &Path,
    before: &GitVisibilityState,
    after: &GitVisibilityState,
) -> String {
    let mut changed = Vec::new();
    let ignore_before: BTreeMap<&Path, &VisibilityInput> = before
        .exclusion_inputs
        .iter()
        .map(|i| (i.path.as_path(), i))
        .collect();
    let ignore_after: BTreeMap<&Path, &VisibilityInput> = after
        .exclusion_inputs
        .iter()
        .map(|i| (i.path.as_path(), i))
        .collect();
    let ignore_keys: BTreeSet<&Path> = ignore_before
        .keys()
        .chain(ignore_after.keys())
        .copied()
        .collect();
    for path in ignore_keys {
        if ignore_before.get(path) != ignore_after.get(path) {
            changed.push(py_repr(&relative_to_posix(target, path)));
        }
    }

    let cfg_before: BTreeMap<&Path, &GitConfigInput> = before
        .config_inputs
        .iter()
        .map(|c| (c.path.as_path(), c))
        .collect();
    let cfg_after: BTreeMap<&Path, &GitConfigInput> = after
        .config_inputs
        .iter()
        .map(|c| (c.path.as_path(), c))
        .collect();
    let cfg_keys: BTreeSet<&Path> = cfg_before.keys().chain(cfg_after.keys()).copied().collect();
    for path in cfg_keys {
        if cfg_before.get(path) != cfg_after.get(path) {
            changed.push(py_repr(&relative_to_posix(target, path)));
        }
    }
    if before.config_effective_sha256 != after.config_effective_sha256 {
        changed.push("effective git config".to_owned());
    }
    if before.index_entries != after.index_entries {
        changed.push("the git index".to_owned());
    }
    if changed.is_empty() {
        String::new()
    } else {
        format!("; changed: {}", changed.join(", "))
    }
}

/// Refuse any command-phase mutation to Git ignore policy, repository config, or index.
#[must_use]
pub fn validate_visibility_state(target: &Path, snapshot: &GitVisibilityState) -> Vec<String> {
    match capture_surface_snapshot(target) {
        Ok(current_surface) => {
            validate_visibility_state_with_snapshot(target, snapshot, &current_surface)
        }
        Err(err) => vec![format!(
            "effective Git visibility could not be revalidated after declared commands: {err}"
        )],
    }
}

/// Snapshot-reusing variant of [`validate_visibility_state`].
#[must_use]
pub fn validate_visibility_state_with_snapshot(
    target: &Path,
    snapshot: &GitVisibilityState,
    current_surface: &SurfaceSnapshot,
) -> Vec<String> {
    let current = git_visibility_state_from_snapshot(current_surface);
    if current == *snapshot {
        return Vec::new();
    }
    vec![format!(
        "effective Git visibility changed during declared commands \u{2014} restore the \
         target's ignore policy, repository config, and index before re-running. Make \
         intentional Git visibility changes in a separate commit{}",
        visibility_delta(target, snapshot, &current)
    )]
}

/// Capture presence and byte contents of every press-owned control file (`ROOT_CONTROL`).
pub fn snapshot_control_files(
    target: &Path,
) -> Result<BTreeMap<String, Option<Vec<u8>>>, SafetyError> {
    let mut snapshot = BTreeMap::new();
    let mut sorted: Vec<&str> = ROOT_CONTROL.to_vec();
    sorted.sort_unstable();
    for rel in sorted {
        let path = target.join(rel);
        let data = if is_regular_lstat(&path) {
            Some(read_bytes_io(&path, "read control file")?)
        } else {
            None
        };
        snapshot.insert(rel.to_owned(), data);
    }
    Ok(snapshot)
}

/// Best-effort restore of every `ROOT_CONTROL` entry to its pre-command snapshot; never panics/raises.
#[must_use]
pub fn restore_control_files(
    target: &Path,
    snapshot: &BTreeMap<String, Option<Vec<u8>>>,
) -> Vec<String> {
    let mut problems = Vec::new();
    for (rel, data) in snapshot {
        let path = target.join(rel);
        let step: Result<(), String> = (|| {
            assert_under_root(&path, target).map_err(|e| format!("{e:?}"))?;
            assert_ancestors_real(&path, target).map_err(|e| format!("{e:?}"))?;
            match data {
                None => match fs::remove_file(&path) {
                    Ok(()) => Ok(()),
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    Err(err) => Err(format!("{err:?}")),
                },
                Some(expected) => {
                    let matches = is_regular_lstat(&path)
                        && fs::read(&path).is_ok_and(|cur| cur == *expected);
                    if !matches {
                        let safe_rel = SafeRelPath::new(rel).map_err(|e| format!("{e:?}"))?;
                        safe_write(target, &safe_rel, expected, HardlinkPolicy::AllowHardlinks)
                            .map_err(|e| format!("{e:?}"))?;
                    }
                    Ok(())
                }
            }
        })();
        if let Err(err) = step {
            problems.push(format!("control file {rel} could not be restored: {err}"));
        }
    }
    problems
}

/// Revalidate type, containment, and exact bytes of every `ROOT_CONTROL` file against `snapshot`.
#[must_use]
pub fn validate_control_files(
    target: &Path,
    snapshot: &BTreeMap<String, Option<Vec<u8>>>,
) -> Vec<String> {
    let mut problems = Vec::new();
    for (rel, before) in snapshot {
        let path = target.join(rel);
        if let Err(err) = assert_under_root(&path, target) {
            problems.push(format!("control file {rel}: {err}"));
            continue;
        }
        if fs::symlink_metadata(&path).is_ok() && !is_regular_lstat(&path) {
            problems.push(format!(
                "control file {rel} is no longer a regular file \u{2014} a declared command replaced it"
            ));
            continue;
        }
        let now = if is_regular_lstat(&path) {
            fs::read(&path).ok()
        } else {
            None
        };
        if now.as_ref() != before.as_ref() {
            problems.push(format!(
                "control file {rel} changed during regeneration \u{2014} the rules that ran \
                 are no longer the rules that were planned and validated"
            ));
        }
    }
    problems
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use tempfile::TempDir;

    use super::{
        ScanContext, changed_identity_pairs, command_env, execute_edits, execute_regenerations,
        final_validation_pass, has_uncommitted_changes, plan_edits, plan_regenerate_commands,
        preflight_edit_targets, preflight_excluded_files, preflight_regenerate_outputs,
        render_edit_plan, render_regenerate_plan, resolve_executable, restore_control_files,
        scan_regenerated_output, snapshot_control_files, snapshot_visibility_state,
        stale_argv_elements, tracked_paths, validate_control_files, validate_visibility_state,
    };
    use crate::rebrand::engine::ApplyReport;
    use crate::rebrand::identity::Identity;
    use crate::rebrand::rules::{
        EditRule, RegenerateRule, RegenerateScanMode, ReplaceRule, ResetRule, ResetStub, Rules,
    };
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
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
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
            display_name: Some("Demo Widget".to_owned()),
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
            display_name: Some("Acme Tool".to_owned()),
            npm_name: None,
            cli_name: None,
            cargo_names: BTreeMap::new(),
        }
    }

    fn write_test_script(repo: &Path, stem: &str, unix_body: &str, win_body: &str) -> String {
        #[cfg(windows)]
        {
            let _ = unix_body;
            let rel = format!("scripts/{stem}.cmd");
            write(&repo.join(&rel), win_body);
            rel
        }
        #[cfg(not(windows))]
        {
            let _ = win_body;
            let rel = format!("scripts/{stem}.sh");
            write(&repo.join(&rel), unix_body);
            #[cfg(unix)]
            fs::set_permissions(repo.join(&rel), fs::Permissions::from_mode(0o755))
                .expect("chmod script");
            rel
        }
    }

    #[test]
    fn command_env_resolution_planning_execution_and_validation_pass() {
        let (_td, base) = canonical_tempdir();
        let repo = base.join("regen_repo");
        init_repo(&repo);
        write(&repo.join("press/press-source.toml"), "[identity]\n");
        write(&repo.join("Cargo.lock"), "old demo_widget\n");
        write(&repo.join("version.txt"), "version = 1.0.0\n");
        write(&repo.join("CHANGELOG.md"), "# clean\n");
        write(&repo.join("bun.lock"), "stale bun\n");
        write(&repo.join(".gitignore"), "ignored/\n");

        // Local executable helper scripts inside repo.
        let edit_script = write_test_script(
            &repo,
            "edit_ver",
            "#!/bin/sh\nprintf 'version = 0.0.0\\n' > version.txt\n",
            "@echo version = 0.0.0>version.txt\r\n",
        );
        let regen_script = write_test_script(
            &repo,
            "regen_lock",
            "#!/bin/sh\nprintf 'fresh acme_tool\\n' > Cargo.lock\n",
            "@echo fresh acme_tool>Cargo.lock\r\n",
        );
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "init"]);

        // command_env & stale_argv_elements
        let ambient_path = std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_owned());
        let ambient = BTreeMap::from([
            ("PATH".to_owned(), ambient_path),
            ("SECRET".to_owned(), "nope".to_owned()),
            ("EXTRA".to_owned(), "yes".to_owned()),
        ]);
        let eff = command_env(&["EXTRA".to_owned(), "MISSING".to_owned()], Some(&ambient));
        assert_eq!(eff.get("EXTRA").map(String::as_str), Some("yes"));
        assert!(!eff.contains_key("SECRET"));
        assert!(resolve_executable(&repo, &edit_script, &eff).is_some());
        assert!(resolve_executable(&repo, "scripts/missing.sh", &eff).is_none());
        let shell_bin = if cfg!(windows) { "cmd" } else { "sh" };
        assert!(resolve_executable(&repo, shell_bin, &eff).is_some());

        let stale = stale_argv_elements(
            &["./src/demo_widget/a.rs".to_owned(), "/abs/path".to_owned()],
            &BTreeSet::from(["src/demo_widget".to_owned()]),
        );
        assert_eq!(stale, vec!["./src/demo_widget/a.rs"]);

        let mut rules = Rules::default();
        rules.edit.push(EditRule {
            file: "version.txt".to_owned(),
            command: vec![format!("./{edit_script}")],
            env: vec!["EXTRA".to_owned(), "MISSING".to_owned()],
            expect: "version = 0.0.0".to_owned(),
        });
        rules.regenerate.push(RegenerateRule {
            raw_dir: None,
            file: "Cargo.lock".to_owned(),
            command: vec![format!("./{regen_script}")],
            env: Vec::new(),
            scan: RegenerateScanMode::Strict,
            verify_exempt: false,
            reason: String::new(),
        });

        assert!(
            tracked_paths(&repo)
                .expect("tracked")
                .contains("Cargo.lock")
        );
        assert!(!has_uncommitted_changes(&repo, "Cargo.lock").expect("clean"));
        assert!(
            preflight_regenerate_outputs(&repo, &rules)
                .expect("pre regen")
                .is_empty()
        );
        assert!(
            preflight_edit_targets(&repo, &rules)
                .expect("pre edit")
                .is_empty()
        );

        // Excluded file bun.lock is not regenerated/reset/removed -> caught with suggestion note.
        let excl = preflight_excluded_files(&repo, &rules).expect("pre excl");
        assert!(
            excl.iter()
                .any(|p| p.contains("bun.lock") && p.contains("suggested block"))
        );

        // Editing .gitignore is refused as active Git visibility input.
        let mut bad_edit_rules = Rules::default();
        bad_edit_rules.edit.push(EditRule {
            file: ".gitignore".to_owned(),
            command: vec!["true".to_owned()],
            env: Vec::new(),
            expect: "ignored".to_owned(),
        });
        assert!(
            preflight_edit_targets(&repo, &bad_edit_rules)
                .expect("vis pre")
                .iter()
                .any(|p| p.contains("active Git visibility input"))
        );

        let (edit_plans, edit_probs) =
            plan_edits(&repo, &rules.edit, &BTreeSet::new(), Some(&ambient));
        assert!(edit_probs.is_empty());
        assert!(render_edit_plan(&edit_plans).contains("MISSING (absent)"));

        let (regen_plans, regen_probs) =
            plan_regenerate_commands(&repo, &rules.regenerate, &BTreeSet::new(), Some(&ambient));
        assert!(regen_probs.is_empty());
        assert!(render_regenerate_plan(&regen_plans).contains("Cargo.lock"));

        // Stale argv & missing binary fail planning cleanly.
        let (_, stale_probs) = plan_edits(
            &repo,
            &rules.edit,
            &BTreeSet::from(["scripts".to_owned()]),
            Some(&ambient),
        );
        assert!(stale_probs[0].contains("go stale mid-press"));

        let ctrl_snap = snapshot_control_files(&repo).expect("ctrl snap");
        let vis_snap = snapshot_visibility_state(&repo).expect("vis snap");

        let src = src_id();
        let dst = dst_id();
        let empty_renames = BTreeMap::new();
        let ctx = ScanContext {
            source: &src,
            dest: &dst,
            rules: &rules,
            renames: &empty_renames,
            rendered_rules: None,
            table: None,
        };
        let mut report = ApplyReport::default();
        assert!(
            execute_edits(&repo, &edit_plans, &ctx, &mut report)
                .expect("exec edits")
                .is_empty()
        );
        assert_eq!(report.edited, vec!["version.txt"]);
        assert!(
            execute_regenerations(&repo, &regen_plans, &ctx, &mut report)
                .expect("exec regen")
                .is_empty()
        );
        assert_eq!(report.regenerated, vec!["Cargo.lock"]);

        let reset_rules = vec![(
            ResetRule {
                file: "CHANGELOG.md".to_owned(),
                stub_source: ResetStub::Inline("# clean\n".to_owned()),
            },
            "# clean\n".to_owned(),
        )];
        assert!(
            final_validation_pass(&repo, &regen_plans, &reset_rules, &edit_plans, &ctx)
                .expect("final pass")
                .is_empty()
        );
        assert!(validate_control_files(&repo, &ctrl_snap).is_empty());
        assert!(validate_visibility_state(&repo, &vis_snap).is_empty());

        // Tamper control file + visibility input -> caught & restored.
        write(&repo.join("press/press-receipt.toml"), "forged\n");
        write(&repo.join(".gitignore"), "changed/\n");
        assert!(!validate_control_files(&repo, &ctrl_snap).is_empty());
        let vis_probs = validate_visibility_state(&repo, &vis_snap);
        assert!(vis_probs[0].contains("changed: '.gitignore'"));
        assert!(restore_control_files(&repo, &ctrl_snap).is_empty());
        assert!(!repo.join("press/press-receipt.toml").exists());

        // changed_identity_pairs + scan_regenerated_output (boundary vs strict & replace rule).
        let changed = changed_identity_pairs(&src, &dst);
        assert!(changed.iter().any(|(f, _)| f == "display_name_pascal"));
        let mut sub_rules = Rules::default();
        sub_rules
            .substring_rewrite_fields
            .insert("app_name".to_owned());
        sub_rules.replace.push(ReplaceRule {
            pattern: "LIT_{app_name}".to_owned(),
            reason: "r".to_owned(),
            files: Vec::new(),
            paths: false,
            content: true,
        });
        let sub_ctx = ScanContext {
            source: &src,
            dest: &dst,
            rules: &sub_rules,
            renames: &empty_renames,
            rendered_rules: None,
            table: None,
        };
        let strict_hits = scan_regenerated_output(
            "xdwy LIT_dw",
            "Cargo.lock",
            &sub_ctx,
            RegenerateScanMode::Strict,
        )
        .expect("strict");
        assert_eq!(strict_hits.len(), 3);
        assert!(strict_hits.iter().any(|h| h.contains("source app_name")));
        assert!(
            strict_hits
                .iter()
                .any(|h| h.contains("source app_name_upper"))
        );
        assert!(
            strict_hits
                .iter()
                .any(|h| h.contains("[[replace]] literal 'LIT_dw'"))
        );
        let boundary_hits =
            scan_regenerated_output("xdwy", "Cargo.lock", &sub_ctx, RegenerateScanMode::Boundary)
                .expect("boundary");
        assert!(boundary_hits.is_empty());
    }

    #[test]
    fn regen_table_hunts_preflight_failures_command_failures_and_guards() {
        use crate::rebrand::inventory::capture_surface_snapshot;
        use crate::rebrand::rules::ReplaceRule;
        use crate::rebrand::substitutions::compile_substitution_table;

        let (_td, base) = canonical_tempdir();
        let repo = base.join("regen_edges");
        init_repo(&repo);
        write(&repo.join("Cargo.lock"), "clean\n");
        write(&repo.join("dirty.lock"), "a\n");
        fs::write(repo.join("bin.lock"), b"\xff\x00").expect("bin");
        write(&repo.join("hard.lock"), "a\n");
        fs::hard_link(repo.join("hard.lock"), repo.join("hard_alias.lock")).expect("hardlink");
        create_symlink_auto("Cargo.lock", &repo.join("sym.lock"), false).expect("sym");
        write(&repo.join(".gitignore"), "ignored.tmp\n");
        write(&repo.join("CHANGELOG.md"), "# stub\n");
        write(&repo.join("config.toml"), "demo_widget = true\n");
        let fail_script = write_test_script(&repo, "fail", "#!/bin/sh\nexit 3\n", "@exit /b 3\r\n");
        let mkbin_script = write_test_script(
            &repo,
            "mkbin",
            "#!/bin/sh\nprintf '\\377\\376' > config.toml\n",
            "@copy /b /y bin.lock config.toml >nul\r\n",
        );
        let noexpect_script = write_test_script(
            &repo,
            "noexpect",
            "#!/bin/sh\nprintf 'updated = true\\n' > config.toml\n",
            "@echo updated = true>config.toml\r\n",
        );
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        write(&repo.join("dirty.lock"), "modified\n");

        // Resolve path-qualified executable + missing executable + non-exec file.
        assert!(resolve_executable(&repo, &fail_script, &BTreeMap::new()).is_some());
        assert!(resolve_executable(&repo, "Cargo.lock", &BTreeMap::new()).is_none());
        assert!(resolve_executable(&repo, "../outside.sh", &BTreeMap::new()).is_none());
        assert!(resolve_executable(&repo, "", &BTreeMap::new()).is_none());

        let src = src_id();
        let dst = dst_id();
        let empty_renames = BTreeMap::new();

        // Missing executable in plan_regenerate_commands & plan_edits.
        let (_, missing_regen) = plan_regenerate_commands(
            &repo,
            &[
                RegenerateRule {
                    raw_dir: None,
                    file: "Cargo.lock".to_owned(),
                    command: vec!["no-such-binary-xyz-999".to_owned()],
                    env: Vec::new(),
                    reason: "r".to_owned(),
                    verify_exempt: true,
                    scan: RegenerateScanMode::Strict,
                },
                RegenerateRule {
                    raw_dir: None,
                    file: "Cargo.lock".to_owned(),
                    command: vec!["scripts/missing.sh".to_owned()],
                    env: Vec::new(),
                    reason: "r".to_owned(),
                    verify_exempt: true,
                    scan: RegenerateScanMode::Strict,
                },
            ],
            &BTreeSet::new(),
            None,
        );
        assert_eq!(missing_regen.len(), 2);

        // Preflight regenerate outputs: empty, escape, untracked, symlink, hardlink, dirty, binary.
        assert!(
            preflight_regenerate_outputs(&repo, &Rules::default())
                .expect("empty regen")
                .is_empty()
        );
        let mut bad_regen = Rules::default();
        for f in [
            "../esc.lock",
            "untracked.lock",
            "sym.lock",
            "hard.lock",
            "dirty.lock",
            "bin.lock",
        ] {
            bad_regen.regenerate.push(RegenerateRule {
                raw_dir: None,
                file: f.to_owned(),
                command: vec!["true".to_owned()],
                env: Vec::new(),
                reason: "r".to_owned(),
                verify_exempt: true,
                scan: RegenerateScanMode::Strict,
            });
        }
        let rp = preflight_regenerate_outputs(&repo, &bad_regen).expect("bad regen");
        assert_eq!(rp.len(), 6);

        // Preflight edit targets: empty, escape, untracked, symlink, hardlink, .gitignore, dirty.
        assert!(
            preflight_edit_targets(&repo, &Rules::default())
                .expect("empty edit")
                .is_empty()
        );
        let mut bad_edit = Rules::default();
        for f in [
            "../esc.toml",
            "untracked.toml",
            "sym.lock",
            "hard.lock",
            ".gitignore",
            "dirty.lock",
        ] {
            bad_edit.edit.push(EditRule {
                file: f.to_owned(),
                command: vec!["true".to_owned()],
                env: Vec::new(),
                expect: "x".to_owned(),
            });
        }
        let ep = preflight_edit_targets(&repo, &bad_edit).expect("bad edit");
        assert_eq!(ep.len(), 6);

        // Table-backed scan_regenerated_output (content + path, identity + replace_rule) & legacy path hits.
        let mut scan_rules = Rules::default();
        scan_rules
            .substring_rewrite_fields
            .insert("app_name".to_owned());
        scan_rules.replace.push(ReplaceRule {
            pattern: "LIT_{app_name}".to_owned(),
            reason: "r".to_owned(),
            files: Vec::new(),
            paths: true,
            content: true,
        });
        let snap = capture_surface_snapshot(&repo).expect("snap");
        let table =
            compile_substitution_table(&src, &dst, &scan_rules, &snap, Some(&repo)).expect("tbl");
        let tbl_ctx = ScanContext {
            source: &src,
            dest: &dst,
            rules: &scan_rules,
            renames: &empty_renames,
            rendered_rules: None,
            table: Some(&table),
        };
        let thits = scan_regenerated_output(
            "xdwy demo_widget LIT_dw",
            "LIT_dw/demo_widget.lock",
            &tbl_ctx,
            RegenerateScanMode::Strict,
        )
        .expect("tbl hits");
        assert!(
            thits
                .iter()
                .any(|h| h.contains("output contains rendered [[replace]]"))
        );
        assert!(
            thits
                .iter()
                .any(|h| h.contains("output still carries source"))
        );
        assert!(thits.iter().any(|h| h.contains("its path")));

        let leg_ctx = ScanContext {
            table: None,
            ..tbl_ctx
        };
        let lhits = scan_regenerated_output(
            "clean",
            "LIT_dw/demo_widget.lock",
            &leg_ctx,
            RegenerateScanMode::Boundary,
        )
        .expect("leg path");
        assert!(lhits.iter().any(|h| h.contains("its path")));

        // Command failure branches: non-zero exit, symlink sink guard, hardlink sink guard, non-UTF-8 output, missing expect.
        let mut report = ApplyReport::default();
        let (fail_plans, _) = plan_regenerate_commands(
            &repo,
            &[
                RegenerateRule {
                    raw_dir: None,
                    file: "Cargo.lock".to_owned(),
                    command: vec![fail_script.clone()],
                    env: Vec::new(),
                    reason: "r".to_owned(),
                    verify_exempt: true,
                    scan: RegenerateScanMode::Strict,
                },
                RegenerateRule {
                    raw_dir: None,
                    file: "sym.lock".to_owned(),
                    command: vec![fail_script.clone()],
                    env: Vec::new(),
                    reason: "r".to_owned(),
                    verify_exempt: true,
                    scan: RegenerateScanMode::Strict,
                },
                RegenerateRule {
                    raw_dir: None,
                    file: "hard.lock".to_owned(),
                    command: vec![fail_script],
                    env: Vec::new(),
                    reason: "r".to_owned(),
                    verify_exempt: true,
                    scan: RegenerateScanMode::Strict,
                },
            ],
            &BTreeSet::new(),
            None,
        );
        let failed = execute_regenerations(&repo, &fail_plans, &leg_ctx, &mut report).expect("run");
        assert_eq!(failed.len(), 3);

        let (edit_plans, _) = plan_edits(
            &repo,
            &[
                EditRule {
                    file: "config.toml".to_owned(),
                    command: vec![noexpect_script],
                    env: Vec::new(),
                    expect: "NEEDED_MARKER".to_owned(),
                },
                EditRule {
                    file: "config.toml".to_owned(),
                    command: vec![mkbin_script],
                    env: Vec::new(),
                    expect: "NEEDED_MARKER".to_owned(),
                },
            ],
            &BTreeSet::new(),
            None,
        );
        let edit_failed = execute_edits(&repo, &edit_plans, &leg_ctx, &mut report).expect("ed");
        assert_eq!(edit_failed.len(), 2);

        // Final validation pass catches altered stub, missing/symlink stub, and failed edit/regen postconditions.
        write(&repo.join("CHANGELOG.md"), "tampered\n");
        let fprobs = final_validation_pass(
            &repo,
            &[fail_plans[1].clone()],
            &[
                (
                    ResetRule {
                        file: "CHANGELOG.md".to_owned(),
                        stub_source: ResetStub::Inline("# stub\n".to_owned()),
                    },
                    "# stub\n".to_owned(),
                ),
                (
                    ResetRule {
                        file: "sym.lock".to_owned(),
                        stub_source: ResetStub::Inline("x".to_owned()),
                    },
                    "x".to_owned(),
                ),
            ],
            &[edit_plans[0].clone()],
            &leg_ctx,
        )
        .expect("final");
        assert!(fprobs.len() >= 3);

        // Visibility delta covers git config and git index changes; control validation catches symlink replacement.
        let vis = snapshot_visibility_state(&repo).expect("vis");
        git(&repo, &["config", "user.name", "Changed"]);
        write(&repo.join("extra_staged.txt"), "x\n");
        git(&repo, &["add", "extra_staged.txt"]);
        let vprobs = validate_visibility_state(&repo, &vis);
        assert!(vprobs[0].contains("effective git config"));
        assert!(vprobs[0].contains("the git index"));

        let ctrl = snapshot_control_files(&repo).expect("ctrl");
        fs::create_dir_all(repo.join("press/press-rules.toml")).expect("mkdir ctrl dir");
        create_symlink_auto("/etc/hosts", &repo.join("press/press-source.toml"), false)
            .expect("ctrl esc sym");
        let cprobs = validate_control_files(&repo, &ctrl);
        assert!(
            cprobs
                .iter()
                .any(|p| p.contains("no longer a regular file"))
        );
        assert!(cprobs.iter().any(|p| p.contains("press/press-source.toml")));
    }

    #[test]
    fn directory_cleanup_rechecks_ownership_before_removing_anything() {
        use super::{clear_generated_tree, directory_tree};

        let (_td, root) = canonical_tempdir();
        let old = "src/old/client";
        let new = "src/new/client";
        let generated = root.join(old).join("nested/code.py");
        assert!(directory_tree(&root, old, true).expect("absent").is_empty());
        write(&generated, "generated");
        let plan = directory_tree(&root, old, false).expect("preflight");
        let pending = root.join(old).join("late.py");
        write(&pending, "unfinished work");
        let error = clear_generated_tree(&root, old, new, &plan).expect_err("late file");
        assert!(error.contains("changed after preflight"), "{error}");
        assert!(generated.is_file() && pending.is_file());

        let plan = directory_tree(&root, old, false).expect("new preflight");
        fs::create_dir_all(root.join(new)).expect("occupied destination");
        let error = clear_generated_tree(&root, old, new, &plan).expect_err("occupied");
        assert!(error.contains("already exists"), "{error}");
        assert!(generated.is_file() && pending.is_file());
        fs::remove_dir(root.join(new)).expect("vacate");
        clear_generated_tree(&root, old, new, &plan).expect("clear approved tree");
        assert!(!root.join("src/old").exists());
        assert!(root.join("src/new").is_dir());

        write(&generated, "generated");
        let sibling = root.join("src/old/keep.py");
        write(&sibling, "handwritten");
        let plan = directory_tree(&root, old, false).expect("preflight");
        clear_generated_tree(&root, old, new, &plan).expect("clear with sibling");
        assert!(sibling.is_file());
        assert!(!generated.exists());
    }

    #[test]
    fn directory_preflight_rejects_missing_files_links_and_git_visibility_inputs() {
        let (_td, root) = canonical_tempdir();
        init_repo(&root);
        let rel = "src/demo_widget/client";
        let generated = root.join(rel).join("client.py");
        write(&generated, "generated");
        write(
            &root.join("press/press-rules.toml"),
            r#"
            [[regenerate]]
            dir = "src/{package_name}/client"
            command = ["git", "version"]
        "#,
        );
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "-q", "-m", "seed"]);
        let rules = crate::rebrand::rules::load_rules(&root)
            .expect("rules")
            .render_package_paths(&src_id())
            .expect("render");
        let problems = || {
            preflight_regenerate_outputs(&root, &rules)
                .expect("preflight")
                .join("\n")
        };
        assert_eq!(problems(), "");
        let dest = root.join("src/acme_tool/client");
        fs::create_dir_all(&dest).expect("occupied");
        let err = rules.regenerate[0]
            .check_destination(&root, &BTreeMap::new(), &dst_id())
            .expect_err("occupied");
        assert!(err.to_string().contains("already exists on disk"), "{err}");

        let alias = root.join("handwritten.py");
        fs::hard_link(&generated, &alias).expect("hard link");
        assert!(problems().contains("linked or special file"));
        fs::remove_file(&alias).expect("unlink alias");
        fs::remove_file(&generated).expect("missing tracked file");
        assert!(problems().contains("missing or unsafe tracked path"));
        write(&generated, "generated");
        write(&root.join(rel).join(".gitignore"), "*.tmp\n");
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "-q", "-m", "keep ignore rules"]);
        assert!(problems().contains("active Git visibility input"));
    }
}
