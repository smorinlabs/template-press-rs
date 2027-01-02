//! `press clean` — standalone declared cleanup of exact ignored files and Git directories.
//!
//! Ported from `template_press.rebrand.clean_cli`.

use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use anyhow::{Result, bail};
use template_press::{
    DEVNULL, FileIdentity, ROOT_CONTROL, RULES_REL, SOURCE_CONFIG_REL, SurfaceSnapshot,
    WorktreeKind, capture_surface_snapshot, clean_argv, command_env, execute_clean,
    file_identity_follow, file_identity_nofollow, git_hardening_args, ignored_directories,
    is_reparse_or_symlink, listed_paths, load_selected_rules, load_source_config, py_repr,
    read_regular_nofollow, render_clean_paths, resolve_executable, resolve_target_path,
    self_removed_problem, shell_join,
};

use crate::exit::Exit;

fn resolve_target(cwd: &Path, raw: &Path) -> PathBuf {
    resolve_target_path(cwd, raw)
}

fn decode_git_path(raw: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(std::ffi::OsStr::from_bytes(raw))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(raw).into_owned())
    }
}

fn remove_git_line_ending(raw: &[u8]) -> &[u8] {
    if let Some(stripped) = raw.strip_suffix(b"\r\n") {
        stripped
    } else if let Some(stripped) = raw.strip_suffix(b"\n") {
        stripped
    } else {
        raw
    }
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn same_file_id(left: &FileIdentity, right: &FileIdentity) -> bool {
    left.dev == right.dev && left.ino == right.ino
}

fn paths_are_same(left: &Path, right: &Path) -> bool {
    let nl = normalize_lexical(left);
    let nr = normalize_lexical(right);
    if nl == nr {
        return true;
    }
    match (file_identity_follow(&nl), file_identity_follow(&nr)) {
        (Ok(ml), Ok(mr)) => same_file_id(&ml, &mr),
        _ => false,
    }
}

fn paths_are_same_entry(left: &Path, right: &Path) -> Result<bool> {
    let al = normalize_lexical(left);
    let ar = normalize_lexical(right);
    if al.as_os_str() == ar.as_os_str() {
        return Ok(true);
    }
    let (Some(pl), Some(pr)) = (al.parent(), ar.parent()) else {
        return Ok(false);
    };
    let (Ok(mpl), Ok(mpr), Ok(ml), Ok(mr)) = (
        file_identity_follow(pl),
        file_identity_follow(pr),
        file_identity_follow(&al),
        file_identity_follow(&ar),
    ) else {
        return Ok(false);
    };
    if !same_file_id(&mpl, &mpr) || !same_file_id(&ml, &mr) {
        return Ok(false);
    }
    let (Some(nl), Some(nr)) = (al.file_name(), ar.file_name()) else {
        return Ok(true);
    };
    if nl == nr {
        return Ok(true);
    }
    let mut stored = BTreeSet::new();
    for entry in fs::read_dir(pl)? {
        stored.insert(entry?.file_name());
    }
    Ok(!(stored.contains(nl) && stored.contains(nr)))
}

fn path_is_same_or_descendant(path: &Path, root: &Path) -> bool {
    let candidate = normalize_lexical(path);
    let normalized_root = normalize_lexical(root);
    if candidate.starts_with(&normalized_root) {
        return true;
    }
    let mut cur: Option<&Path> = Some(&candidate);
    while let Some(ancestor) = cur {
        if paths_are_same(ancestor, &normalized_root) {
            return true;
        }
        cur = ancestor.parent();
    }
    false
}

fn clean_excludes_path(git: &str, target: &Path) -> Result<Option<PathBuf>> {
    let mut query = vec![
        git.to_owned(),
        "-C".to_owned(),
        target.to_string_lossy().into_owned(),
        format!("--work-tree={}", target.display()),
    ];
    query.extend(git_hardening_args().iter().map(|s| (*s).to_owned()));
    query.extend(
        [
            "config",
            "--includes",
            "--path",
            "--null",
            "--get",
            "core.excludesFile",
        ]
        .iter()
        .map(|s| (*s).to_owned()),
    );
    let result = execute_clean(&query, target, None)?;
    if result.status_code == 1 {
        return Ok(None);
    }
    if result.status_code != 0 {
        bail!("cannot resolve configured core.excludesFile");
    }
    let nul_count = result.stdout.iter().filter(|&&b| b == 0).count();
    if !result.stdout.ends_with(&[0]) || nul_count != 1 {
        bail!("malformed NUL-delimited core.excludesFile value");
    }
    let raw = &result.stdout[..result.stdout.len() - 1];
    if raw.is_empty() {
        return Ok(None);
    }
    let mut path = decode_git_path(raw);
    if path == Path::new(DEVNULL) || path == Path::new("/dev/null") {
        return Ok(None);
    }
    if !path.is_absolute() {
        path = target.join(path);
    }
    match read_regular_nofollow(&path) {
        Ok(_) => {}
        Err(template_press::SafetyError::NotFound { .. }) => {}
        Err(template_press::SafetyError::Io { ref source, .. })
            if source.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err.into()),
    }
    Ok(Some(path))
}

fn validate_clean_excludes_disjoint(
    target: &Path,
    paths: &[String],
    core_excludes: Option<&Path>,
) -> Result<()> {
    let Some(excludes) = core_excludes else {
        return Ok(());
    };
    for relative in paths {
        if path_is_same_or_descendant(excludes, &target.join(relative)) {
            bail!(
                "configured core.excludesFile {} overlaps [[clean]] path {}",
                excludes.display(),
                py_repr(relative)
            );
        }
    }
    Ok(())
}

fn validate_clean_preserves_active_inputs(
    target: &Path,
    paths: &[String],
) -> Result<SurfaceSnapshot> {
    let snapshot = capture_surface_snapshot(target)?;
    let protected: Vec<PathBuf> = listed_paths(&snapshot)
        .into_iter()
        .map(|rel| target.join(rel))
        .collect();

    let is_protected = |candidate: &Path| -> Result<bool> {
        for p in &protected {
            if paths_are_same_entry(candidate, p)? {
                return Ok(true);
            }
        }
        Ok(false)
    };

    for vis in &snapshot.visibility_inputs {
        if vis.kind == WorktreeKind::Missing || is_protected(&vis.path)? {
            continue;
        }
        for relative in paths {
            if path_is_same_or_descendant(&vis.path, &target.join(relative)) {
                bail!(
                    "active Git input {} overlaps [[clean]] path {} but is absent from protected surface entries",
                    vis.path.display(),
                    py_repr(relative)
                );
            }
        }
    }
    for cfg in &snapshot.git_config_inputs {
        if cfg.kind == WorktreeKind::Missing || is_protected(&cfg.path)? {
            continue;
        }
        for relative in paths {
            if path_is_same_or_descendant(&cfg.path, &target.join(relative)) {
                bail!(
                    "active Git input {} overlaps [[clean]] path {} but is absent from protected surface entries",
                    cfg.path.display(),
                    py_repr(relative)
                );
            }
        }
    }

    let mut root_controls: Vec<PathBuf> = ROOT_CONTROL.iter().map(|rel| target.join(rel)).collect();
    root_controls.sort();
    let declared_groups: [(&str, &[PathBuf]); 2] = [
        (
            "declared Git config include",
            &snapshot.git_config_include_paths,
        ),
        ("press-owned control file", &root_controls),
    ];
    for (origin, candidates) in declared_groups {
        for path in candidates {
            match fs::symlink_metadata(path) {
                Ok(_) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err.into()),
            }
            if is_protected(path)? {
                continue;
            }
            for relative in paths {
                if path_is_same_or_descendant(path, &target.join(relative)) {
                    bail!(
                        "{origin} {} overlaps [[clean]] path {} but is absent from protected surface entries",
                        path.display(),
                        py_repr(relative)
                    );
                }
            }
        }
    }
    Ok(snapshot)
}

fn validate_git_metadata(git: &str, target: &Path) -> Result<()> {
    let mut query = vec![
        git.to_owned(),
        "-C".to_owned(),
        target.to_string_lossy().into_owned(),
    ];
    query.extend(git_hardening_args().iter().map(|s| (*s).to_owned()));
    query.extend(["rev-parse".to_owned(), "--absolute-git-dir".to_owned()]);
    let result = execute_clean(&query, target, None)?;
    let raw = remove_git_line_ending(&result.stdout);
    if result.status_code != 0 || raw.is_empty() || raw.contains(&0) {
        bail!("cannot resolve .git gitfile");
    }
    let git_dir = decode_git_path(raw);
    if !git_dir.is_absolute() {
        bail!("Git returned a relative Git directory");
    }
    let marker = target.join(".git");
    if marker.is_dir() {
        let resolved = fs::canonicalize(&git_dir)?;
        let expected = fs::canonicalize(&marker).unwrap_or(marker);
        if resolved != expected {
            bail!(".git directory discovery escaped the target");
        }
        return Ok(());
    }

    let backlink_bytes = read_regular_nofollow(&git_dir.join("gitdir"))?;
    let backlink_raw = remove_git_line_ending(&backlink_bytes);
    if backlink_raw.is_empty() || backlink_raw.contains(&0) {
        bail!("invalid linked-worktree gitdir backlink");
    }
    let mut backlink = decode_git_path(backlink_raw);
    if !backlink.is_absolute() {
        backlink = git_dir.join(backlink);
    }
    let backlink_resolved = fs::canonicalize(&backlink).unwrap_or(backlink);
    if !paths_are_same_entry(&backlink_resolved, &marker)? {
        bail!(".git gitfile does not belong to this linked worktree");
    }

    let common_bytes = read_regular_nofollow(&git_dir.join("commondir"))?;
    let common_raw = remove_git_line_ending(&common_bytes);
    if common_raw.is_empty() || common_raw.contains(&0) {
        bail!("invalid linked-worktree commondir");
    }
    let mut common_dir = decode_git_path(common_raw);
    if !common_dir.is_absolute() {
        common_dir = git_dir.join(common_dir);
    }
    let git_dir_resolved = fs::canonicalize(&git_dir)?;
    let common_resolved = fs::canonicalize(&common_dir)?;
    let Some(git_parent) = git_dir_resolved.parent() else {
        bail!(".git gitfile is not registered linked-worktree metadata");
    };
    if !paths_are_same_entry(git_parent, &common_resolved.join("worktrees"))? {
        bail!(".git gitfile is not registered linked-worktree metadata");
    }
    Ok(())
}

type ParentStamp = (PathBuf, u64, u64, u32);
type InspectedCleanPath = (Option<(fs::Metadata, FileIdentity)>, Vec<ParentStamp>);

struct PlannedClean {
    core_excludes: Option<PathBuf>,
    files: Vec<ExactFile>,
    command: Option<Vec<String>>,
}

#[derive(Debug, Clone)]
struct ExactFile {
    relative: String,
    dev: u64,
    ino: u64,
    mode: u32,
    size: u64,
    mtime: i64,
    mtime_nsec: i64,
    parents: Vec<ParentStamp>,
}

fn present(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn check_repository_boundary(path: &Path) -> Result<()> {
    if present(&path.join(".git")) {
        bail!("nested repository boundary: {}", path.display());
    }
    if present(&path.join("HEAD"))
        && (present(&path.join("objects")) || present(&path.join("commondir")))
        && ["refs", "packed-refs", "commondir"]
            .iter()
            .any(|name| present(&path.join(name)))
    {
        bail!("repository metadata-shaped boundary: {}", path.display());
    }
    Ok(())
}

fn inspect_clean_path(target: &Path, relative: &str) -> Result<InspectedCleanPath> {
    let mut current = target.to_path_buf();
    let mut parents = Vec::new();
    let parts: Vec<&str> = relative.split('/').filter(|p| !p.is_empty()).collect();
    for index in 0..=parts.len() {
        let meta = match fs::symlink_metadata(&current) {
            Ok(m) => m,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok((None, parents)),
            Err(err) => return Err(err.into()),
        };
        let leaf = index == parts.len();
        if !leaf {
            if is_reparse_or_symlink(&meta) {
                bail!("symlink ancestor in [[clean]] path: {}", current.display());
            }
            if !meta.file_type().is_dir() {
                bail!("non-directory [[clean]] ancestor: {}", current.display());
            }
        }
        if meta.file_type().is_dir() && !is_reparse_or_symlink(&meta) && current != target {
            check_repository_boundary(&current)?;
        }
        let id = file_identity_nofollow(&current)?;
        if leaf {
            return Ok((Some((meta, id)), parents));
        }
        parents.push((current.clone(), id.dev, id.ino, id.mode));
        current.push(parts[index]);
    }
    bail!("cannot inspect [[clean]] path {}", py_repr(relative))
}

fn clean_query_argv(
    git: &str,
    target: &Path,
    core_excludes: Option<&Path>,
    arguments: &[&str],
) -> Vec<String> {
    let excludes = core_excludes
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| DEVNULL.to_owned());
    let mut argv = vec![
        git.to_owned(),
        "-C".to_owned(),
        target.to_string_lossy().into_owned(),
        format!("--work-tree={}", target.display()),
    ];
    argv.extend(git_hardening_args().iter().map(|s| (*s).to_owned()));
    argv.push("-c".to_owned());
    argv.push(format!("core.excludesFile={excludes}"));
    argv.extend(arguments.iter().map(|s| (*s).to_owned()));
    argv
}

fn ignored_clean_files(
    git: &str,
    target: &Path,
    core_excludes: Option<&Path>,
    paths: &[String],
) -> Result<BTreeSet<String>> {
    if paths.is_empty() {
        return Ok(BTreeSet::new());
    }
    let command = clean_query_argv(
        git,
        target,
        core_excludes,
        &["check-ignore", "-z", "--stdin"],
    );
    let mut payload = Vec::new();
    for path in paths {
        payload.extend_from_slice(path.as_bytes());
        payload.push(0);
    }
    let result = execute_clean(&command, target, Some(&payload))?;
    if result.status_code == 1 && result.stdout.is_empty() {
        return Ok(BTreeSet::new());
    }
    if result.status_code != 0 || result.stdout.is_empty() || !result.stdout.ends_with(&[0]) {
        bail!("invalid exact-file git check-ignore result");
    }
    let raw = &result.stdout[..result.stdout.len() - 1];
    let allowed: BTreeSet<&str> = paths.iter().map(String::as_str).collect();
    let mut records = BTreeSet::new();
    for chunk in raw.split(|&b| b == 0) {
        let s = String::from_utf8(chunk.to_vec())?;
        if !allowed.contains(s.as_str()) || !records.insert(s) {
            bail!("malformed exact-file git check-ignore paths");
        }
    }
    Ok(records)
}

fn current_tracked_paths(
    git: &str,
    target: &Path,
    core_excludes: Option<&Path>,
) -> Result<Vec<PathBuf>> {
    let command = clean_query_argv(git, target, core_excludes, &["ls-files", "-z", "--cached"]);
    let result = execute_clean(&command, target, None)?;
    if result.status_code != 0 || (!result.stdout.is_empty() && !result.stdout.ends_with(&[0])) {
        bail!("invalid exact-file git ls-files result");
    }
    if result.stdout.is_empty() {
        return Ok(Vec::new());
    }
    let raw = &result.stdout[..result.stdout.len() - 1];
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for chunk in raw.split(|&b| b == 0) {
        if seen.insert(chunk.to_vec()) {
            out.push(target.join(decode_git_path(chunk)));
        }
    }
    Ok(out)
}

fn plan_clean(
    git: &str,
    target: &Path,
    paths: &[String],
    core_excludes: Option<&Path>,
    snapshot: &SurfaceSnapshot,
) -> Result<(Vec<ExactFile>, Vec<String>)> {
    let protected: Vec<PathBuf> = listed_paths(snapshot)
        .into_iter()
        .map(|rel| target.join(rel))
        .collect();
    let tracked: Vec<PathBuf> = snapshot
        .entries
        .iter()
        .filter(|e| e.tracked)
        .map(|e| target.join(&e.rel))
        .collect();
    let mut files = Vec::new();
    let mut directories = Vec::new();
    let mut seen: Vec<PathBuf> = Vec::new();

    for relative in paths {
        let (maybe_meta, parents) = inspect_clean_path(target, relative)?;
        let Some((meta, id)) = maybe_meta else {
            continue;
        };
        let path = target.join(relative);
        let mut already = false;
        for prior in &seen {
            if paths_are_same_entry(&path, prior)? {
                already = true;
                break;
            }
        }
        if already {
            continue;
        }
        seen.push(path.clone());
        if !is_reparse_or_symlink(&meta) && meta.file_type().is_dir() {
            directories.push(relative.clone());
        } else if !is_reparse_or_symlink(&meta) && meta.file_type().is_file() {
            let mut is_prot = false;
            for p in &protected {
                if paths_are_same_entry(&path, p)? {
                    is_prot = true;
                    break;
                }
            }
            if !is_prot {
                files.push(ExactFile {
                    relative: relative.clone(),
                    dev: id.dev,
                    ino: id.ino,
                    mode: id.mode,
                    size: id.size,
                    mtime: id.mtime_sec,
                    mtime_nsec: id.mtime_nsec,
                    parents,
                });
            }
        } else {
            let mut is_tracked = false;
            for t in &tracked {
                if paths_are_same_entry(&path, t)? {
                    is_tracked = true;
                    break;
                }
            }
            if !is_tracked {
                bail!(
                    "unsupported non-regular [[clean]] file: {}",
                    py_repr(relative)
                );
            }
        }
    }

    let roots: Vec<String> = directories
        .iter()
        .filter(|relative| {
            !directories.iter().any(|other| {
                other != *relative
                    && path_is_same_or_descendant(&target.join(relative), &target.join(other))
            })
        })
        .cloned()
        .collect();

    files.retain(|item| {
        !roots.iter().any(|root| {
            path_is_same_or_descendant(&target.join(&item.relative), &target.join(root))
        })
    });

    let mut ancestors: Vec<PathBuf> = Vec::new();
    let mut ancestor_seen = BTreeSet::new();
    for relative in &roots {
        let mut cur = Path::new(relative).parent();
        while let Some(parent) = cur {
            if parent.as_os_str().is_empty() {
                break;
            }
            if ancestor_seen.insert(parent.to_path_buf()) {
                ancestors.push(parent.to_path_buf());
            }
            cur = parent.parent();
        }
    }
    let ignored_ancestors = ignored_directories(target, &ancestors, core_excludes)?;
    if !ignored_ancestors.is_empty() {
        let mut names: Vec<String> = ignored_ancestors
            .into_iter()
            .map(|b| py_repr(&String::from_utf8_lossy(&b)))
            .collect();
        names.sort();
        bail!(
            "ignored proper ancestor of [[clean]] directory: {}",
            names.join(", ")
        );
    }

    let file_rels: Vec<String> = files.iter().map(|f| f.relative.clone()).collect();
    let ignored = ignored_clean_files(git, target, core_excludes, &file_rels)?;
    files.retain(|f| ignored.contains(&f.relative));
    Ok((files, roots))
}

fn revalidate_clean_file(
    git: &str,
    target: &Path,
    core_excludes: Option<&Path>,
    item: &ExactFile,
) -> Result<()> {
    let (maybe_meta, parents) = inspect_clean_path(target, &item.relative)?;
    let Some((meta, id)) = maybe_meta else {
        bail!(
            "selected file changed or disappeared: {}",
            py_repr(&item.relative)
        );
    };
    if is_reparse_or_symlink(&meta) || !meta.file_type().is_file() {
        bail!(
            "selected file changed or disappeared: {}",
            py_repr(&item.relative)
        );
    }
    let parents_ok = parents.len() == item.parents.len()
        && parents.iter().zip(&item.parents).all(
            |((p, dev, ino, mode), (op, odev, oino, omode))| {
                p == op && dev == odev && ino == oino && mode == omode
            },
        );
    if id.dev != item.dev
        || id.ino != item.ino
        || id.mode != item.mode
        || id.size != item.size
        || id.mtime_sec != item.mtime
        || id.mtime_nsec != item.mtime_nsec
        || !parents_ok
    {
        bail!(
            "selected file or parent changed: {}",
            py_repr(&item.relative)
        );
    }
    let single = vec![item.relative.clone()];
    if !ignored_clean_files(git, target, core_excludes, &single)?.contains(&item.relative) {
        bail!(
            "selected file is no longer ignored and untracked: {}",
            py_repr(&item.relative)
        );
    }
    let file_path = target.join(&item.relative);
    for tracked_path in current_tracked_paths(git, target, core_excludes)? {
        if paths_are_same_entry(&file_path, &tracked_path)? {
            bail!("selected file is now tracked: {}", py_repr(&item.relative));
        }
    }
    Ok(())
}

/// Execute `press clean --target <PATH> [--show]`.
pub(crate) fn run_clean(
    cwd: &Path,
    target_arg: &Path,
    show: bool,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Exit {
    let target = resolve_target(cwd, target_arg);
    if !target.is_dir() {
        let _ = writeln!(
            stderr,
            "error: target {} is not a directory",
            target.display()
        );
        return Exit::Usage;
    }
    let marker = target.join(".git");
    if let Ok(meta) = fs::symlink_metadata(&marker)
        && is_reparse_or_symlink(&meta)
    {
        let _ = writeln!(
            stderr,
            "error: target {}: .git is a symlink",
            target.display()
        );
        return Exit::Usage;
    }
    if !(marker.is_dir() || marker.is_file()) {
        let _ = writeln!(
            stderr,
            "error: target {} is not a git repository",
            target.display()
        );
        return Exit::Usage;
    }

    let paths = match (|| -> Result<Vec<String>> {
        if let Some(problem) = self_removed_problem(&target)? {
            bail!("{problem}");
        }
        let rules = load_selected_rules(&target, None)?.rules;
        if rules.clean.is_empty() {
            bail!("no [[clean]] rules declared in {RULES_REL}");
        }
        let Some(source) = load_source_config(&target, None)? else {
            bail!("{SOURCE_CONFIG_REL} is required to render [[clean]] paths");
        };
        let rules = rules.render_package_paths(&source)?;
        Ok(render_clean_paths(&rules.clean, &source)?)
    })() {
        Ok(p) => p,
        Err(err) => {
            let _ = writeln!(stderr, "error: {err}");
            return Exit::Usage;
        }
    };

    let Some(git_path) = resolve_executable(&target, "git", &command_env(&[], None)) else {
        let _ = writeln!(stderr, "error: git \u{2014} missing (press clean needs it)");
        return Exit::Usage;
    };
    let git = git_path.to_string_lossy().into_owned();

    let planned = match (|| -> Result<PlannedClean> {
        validate_git_metadata(&git, &target)?;
        let excludes = clean_excludes_path(&git, &target)?;
        validate_clean_excludes_disjoint(&target, &paths, excludes.as_deref())?;
        let snapshot = validate_clean_preserves_active_inputs(&target, &paths)?;
        let (files, directories) =
            plan_clean(&git, &target, &paths, excludes.as_deref(), &snapshot)?;
        let cmd = if directories.is_empty() {
            None
        } else {
            Some(clean_argv(
                &git_path,
                &target,
                &directories,
                show,
                excludes.as_deref(),
            ))
        };
        Ok(PlannedClean {
            core_excludes: excludes,
            files,
            command: cmd,
        })
    })() {
        Ok(planned) => planned,
        Err(err) => {
            let _ = writeln!(stderr, "error: {err}");
            return Exit::Usage;
        }
    };
    let PlannedClean {
        core_excludes,
        files,
        command,
    } = planned;

    let mut started = false;
    let run_res: Result<()> = (|| {
        for item in &files {
            if show {
                let _ = writeln!(stdout, "would remove file: {}", py_repr(&item.relative));
                continue;
            }
            revalidate_clean_file(&git, &target, core_excludes.as_deref(), item)?;
            started = true;
            fs::remove_file(target.join(&item.relative))?;
            let _ = writeln!(stdout, "removed file: {}", py_repr(&item.relative));
        }
        if let Some(ref cmd) = command {
            let label = if show { "preview" } else { "run" };
            let _ = writeln!(stdout, "{label}: {}", shell_join(cmd));
            let result = execute_clean(cmd, &target, None)?;
            started = true;
            // Preserve Git's diagnostic even if the stdout consumer closed its pipe.
            let stdout_result = write_clean_output(stdout, &result.stdout, true);
            write_clean_output(stderr, &result.stderr, false)?;
            stdout_result?;
            if result.status_code != 0 {
                bail!("git clean exited {}", result.status_code);
            }
        }
        Ok(())
    })();

    if let Err(err) = run_res {
        let suffix = if started {
            "; earlier cleanup may have completed"
        } else {
            ""
        };
        let _ = writeln!(stderr, "error: {err}{suffix}");
        return if started { Exit::Runtime } else { Exit::Usage };
    }
    Exit::Success
}

fn write_clean_output(writer: &mut dyn Write, raw: &[u8], flush: bool) -> std::io::Result<()> {
    let text = String::from_utf8_lossy(raw);
    if !text.is_empty() {
        writer.write_all(text.as_bytes())?;
        if !text.ends_with('\n') {
            writer.write_all(b"\n")?;
        }
        if flush {
            writer.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    use tempfile::TempDir;
    use template_press::{git_hardening_args, resolve_target_path, scrubbed_git_env};

    use super::{
        ExactFile, clean_excludes_path, inspect_clean_path, normalize_lexical,
        path_is_same_or_descendant, paths_are_same, paths_are_same_entry, remove_git_line_ending,
        revalidate_clean_file, validate_clean_excludes_disjoint, validate_git_metadata,
    };

    fn git(repo: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(repo)
            .env_clear()
            .envs(scrubbed_git_env(None, None))
            .args(git_hardening_args())
            .args(args)
            .output()
            .expect("spawn git");
        assert!(out.status.success(), "git {args:?} failed");
    }

    #[test]
    fn lexical_and_git_line_ending_helpers() {
        assert_eq!(remove_git_line_ending(b"abc\r\n"), b"abc");
        assert_eq!(remove_git_line_ending(b"abc\n"), b"abc");
        assert_eq!(remove_git_line_ending(b"abc"), b"abc");

        assert_eq!(
            normalize_lexical(Path::new("/a/./b/../c")),
            Path::new("/a/c")
        );
        assert!(paths_are_same(Path::new("/a/./b"), Path::new("/a/b")));

        let td = TempDir::new().expect("td");
        let root = resolve_target_path(Path::new("."), td.path());
        let sub = root.join("sub");
        fs::create_dir(&sub).expect("mkdir sub");
        let file_a = sub.join("a.txt");
        let file_b = sub.join("b.txt");
        let hard_a = sub.join("a_hard.txt");
        fs::write(&file_a, "a").expect("write a");
        fs::write(&file_b, "b").expect("write b");
        fs::hard_link(&file_a, &hard_a).expect("hard_link");

        assert!(paths_are_same(&file_a, &hard_a));
        assert!(!paths_are_same(&file_a, &file_b));
        assert!(!paths_are_same(&file_a, &sub.join("missing.txt")));

        assert!(paths_are_same_entry(&file_a, &file_a).expect("same path"));
        assert!(!paths_are_same_entry(&file_a, &file_b).expect("distinct files"));
        // Two distinct directory entries hardlinked to the same inode are NOT the same entry.
        assert!(!paths_are_same_entry(&file_a, &hard_a).expect("distinct hardlink entries"));
        assert!(!paths_are_same_entry(&file_a, &sub.join("missing.txt")).expect("missing"));

        assert!(path_is_same_or_descendant(&file_a, &root));
        assert!(path_is_same_or_descendant(&root, &root));
        assert!(!path_is_same_or_descendant(&root, &sub));

        #[cfg(unix)]
        {
            let alias = root.join("alias_sub");
            std::os::unix::fs::symlink(&sub, &alias).expect("symlink sub");
            assert!(paths_are_same(&alias, &sub));
            assert!(path_is_same_or_descendant(&alias.join("a.txt"), &sub));
            assert!(
                paths_are_same_entry(&alias.join("a.txt"), &file_a)
                    .expect("same entry via alias parent")
            );
        }
    }

    #[test]
    fn revalidate_clean_file_catches_disappeared_modified_unignored_and_tracked() {
        let td = TempDir::new().expect("td");
        let repo = resolve_target_path(Path::new("."), td.path());
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.name", "Test"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        fs::write(repo.join(".gitignore"), "temp.out\n").expect("gi");
        fs::write(repo.join("temp.out"), "hello").expect("f");
        git(&repo, &["add", ".gitignore"]);
        git(&repo, &["commit", "-q", "-m", "init"]);

        let (meta, parents) = inspect_clean_path(&repo, "temp.out").expect("inspect");
        let (_meta, id) = meta.expect("exists");
        let item = ExactFile {
            relative: "temp.out".to_owned(),
            dev: id.dev,
            ino: id.ino,
            mode: id.mode,
            size: id.size,
            mtime: id.mtime_sec,
            mtime_nsec: id.mtime_nsec,
            parents,
        };
        assert!(revalidate_clean_file("git", &repo, None, &item).is_ok());

        // Tracked file is refused even if listed in .gitignore.
        git(&repo, &["add", "-f", "temp.out"]);
        let tracked_err = revalidate_clean_file("git", &repo, None, &item).unwrap_err();
        assert!(tracked_err.to_string().contains("no longer ignored"));
        git(&repo, &["rm", "--cached", "-q", "temp.out"]);

        // No longer ignored is refused.
        fs::write(repo.join(".gitignore"), "").expect("clear gi");
        let unignored_err = revalidate_clean_file("git", &repo, None, &item).unwrap_err();
        assert!(unignored_err.to_string().contains("no longer ignored"));
        fs::write(repo.join(".gitignore"), "temp.out\n").expect("restore gi");

        // Modified content/size is refused.
        fs::write(repo.join("temp.out"), "hello world changed").expect("mod");
        let mod_err = revalidate_clean_file("git", &repo, None, &item).unwrap_err();
        assert!(mod_err.to_string().contains("file or parent changed"));

        // Replaced by directory -> refused.
        fs::remove_file(repo.join("temp.out")).expect("rm");
        fs::create_dir(repo.join("temp.out")).expect("dir");
        let dir_err = revalidate_clean_file("git", &repo, None, &item).unwrap_err();
        assert!(dir_err.to_string().contains("changed or disappeared"));

        // Missing file -> refused.
        fs::remove_dir(repo.join("temp.out")).expect("rmdir");
        let miss_err = revalidate_clean_file("git", &repo, None, &item).unwrap_err();
        assert!(miss_err.to_string().contains("changed or disappeared"));
    }

    #[test]
    fn clean_linked_worktree_and_excludes_validation() {
        let td = TempDir::new().expect("td");
        let root = resolve_target_path(Path::new("."), td.path());
        let main_repo = root.join("main-repo");
        let wt_repo = root.join("linked-wt");
        fs::create_dir(&main_repo).expect("mkdir main");

        git(&main_repo, &["init", "-q", "-b", "main"]);
        git(&main_repo, &["config", "user.name", "Test"]);
        git(&main_repo, &["config", "user.email", "test@example.com"]);
        fs::write(main_repo.join("README.md"), "hi\n").expect("readme");
        git(&main_repo, &["add", "README.md"]);
        git(&main_repo, &["commit", "-q", "-m", "init"]);

        // Standard repo metadata validates cleanly.
        assert!(validate_git_metadata("git", &main_repo).is_ok());
        assert!(
            clean_excludes_path("git", &main_repo)
                .expect("no excludes")
                .is_none()
        );

        // Configured core.excludesFile is resolved and overlap is refused.
        let excludes = main_repo.join("build/custom-ignore");
        fs::create_dir_all(excludes.parent().expect("parent")).expect("mkdir build");
        fs::write(&excludes, "*.tmp\n").expect("write excludes");
        git(
            &main_repo,
            &["config", "core.excludesFile", "build/custom-ignore"],
        );
        let found = clean_excludes_path("git", &main_repo)
            .expect("resolve excludes")
            .expect("some excludes");
        assert!(paths_are_same(&found, &excludes));
        let overlap_err =
            validate_clean_excludes_disjoint(&main_repo, &["build".to_owned()], Some(&found))
                .unwrap_err();
        assert!(overlap_err.to_string().contains("overlaps [[clean]] path"));
        assert!(
            validate_clean_excludes_disjoint(&main_repo, &["dist".to_owned()], Some(&found))
                .is_ok()
        );

        // Linked worktree (.git gitfile + gitdir + commondir) validates cleanly.
        git(
            &main_repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "wt-branch",
                &wt_repo.to_string_lossy(),
            ],
        );
        assert!(validate_git_metadata("git", &wt_repo).is_ok());
    }
}
