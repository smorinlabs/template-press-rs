//! List-driven, `ARG_MAX`-safe, submodule-aware verification sandbox.
//!
//! Ported from `template_press.rebrand.sandbox` (Task 11). Builds a faithful, isolated
//! Git worktree copy of the target under an owned sandbox root without following symlinks
//! or touching the real target, cwd, or `$HOME`.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::engine::{PathEntryKind, copy_paths_from_snapshot};
use super::inventory::{SurfaceSnapshot, capture_surface_snapshot, repository_ignore_rules};
use super::press_config::assert_control_real;
use super::safety::{
    DirFdCache, FsyncPolicy, SafeRelPath, SafetyError, git_hardening_args, parallel_worker_count,
    path_to_git_bytes, refuse_unsafe_root, safe_mkdir, scrubbed_git_env,
};

/// Has no letters or digits, so that it never contains a name.
const SUBMODULE_PLACEHOLDER: &str = "_";

/// Result of [`make_sandbox`] / [`make_sandbox_with_sync`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sandbox {
    /// Path to the sandbox worktree (`<dest_root>/self`).
    pub path: PathBuf,
    /// POSIX paths of gitlinks whose inner content could not be copied.
    pub unavailable_submodules: Vec<String>,
}

fn synthetic_git_env() -> BTreeMap<String, String> {
    let extra = BTreeMap::from([
        ("GIT_AUTHOR_NAME".to_owned(), "press-verify".to_owned()),
        ("GIT_AUTHOR_EMAIL".to_owned(), "verify@localhost".to_owned()),
        ("GIT_COMMITTER_NAME".to_owned(), "press-verify".to_owned()),
        (
            "GIT_COMMITTER_EMAIL".to_owned(),
            "verify@localhost".to_owned(),
        ),
    ]);
    scrubbed_git_env(None, Some(&extra))
}

fn spawn_sandbox_git(
    sandbox: &Path,
    env: &BTreeMap<String, String>,
    args: &[&str],
    stdin_bytes: Option<&[u8]>,
) -> std::io::Result<std::process::Output> {
    let mut cmd = Command::new("git");
    cmd.arg("-C")
        .arg(sandbox)
        .args(git_hardening_args())
        .args(args)
        .env_clear()
        .envs(env)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(input) = stdin_bytes {
        cmd.stdin(Stdio::piped());
        let mut child = cmd.spawn()?;
        if let Some(mut handle) = child.stdin.take() {
            handle.write_all(input)?;
        }
        child.wait_with_output()
    } else {
        cmd.stdin(Stdio::null());
        cmd.output()
    }
}

fn run_sandbox_git(
    sandbox: &Path,
    env: &BTreeMap<String, String>,
    args: &[&str],
    stdin_bytes: Option<&[u8]>,
) -> Result<(), SafetyError> {
    let output =
        spawn_sandbox_git(sandbox, env, args, stdin_bytes).map_err(|source| SafetyError::Io {
            context: format!("run git {:?} in {}", args, sandbox.display()),
            source,
        })?;
    if !output.status.success() {
        return Err(SafetyError::Violation {
            detail: format!(
                "sandbox git {:?} failed in {}: {}",
                args,
                sandbox.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        });
    }
    Ok(())
}

/// Rules can name a script of the repository, which must stay executable in the copy.
#[cfg(unix)]
fn copy_executable_bit(from: &Path, to: &Path) -> Result<(), SafetyError> {
    use std::os::unix::fs::PermissionsExt as _;
    let meta = std::fs::symlink_metadata(from).map_err(|source| SafetyError::Io {
        context: format!("lstat {}", from.display()),
        source,
    })?;
    if meta.permissions().mode() & 0o111 != 0 {
        super::safety::chmod_nofollow(to, 0o755)?;
    }
    Ok(())
}

/// Git must ignore the same files in the copy as in the original.
fn copy_ignore_rules(original: &SurfaceSnapshot, sandbox: &Path) -> Result<(), SafetyError> {
    let rules = repository_ignore_rules(original)?;
    let info = sandbox.join(".git/info");
    std::fs::create_dir_all(&info)
        .and_then(|()| std::fs::write(info.join("exclude"), rules))
        .map_err(|source| SafetyError::Io {
            context: format!("write {}", info.join("exclude").display()),
            source,
        })
}

/// Build an isolated git copy of `target` under `dest_root` with durable writes (`FsyncPolicy::Sync`).
pub fn make_sandbox(target: &Path, dest_root: &Path) -> Result<Sandbox, SafetyError> {
    make_sandbox_with_sync(target, dest_root, FsyncPolicy::Sync)
}

/// Build an isolated git copy of `target` under `dest_root` with configurable [`FsyncPolicy`].
///
/// Ephemeral verification sandboxes may pass `FsyncPolicy::SkipSync` (M7 Track B) while
/// preserving every containment, no-follow, and `ARG_MAX`-safe git invariant.
pub fn make_sandbox_with_sync(
    target: &Path,
    dest_root: &Path,
    fsync: FsyncPolicy,
) -> Result<Sandbox, SafetyError> {
    make_sandbox_with_options(target, dest_root, fsync, None)
}

/// Build an isolated git copy of `target` under `dest_root`, optionally reusing an already-verified
/// [`SurfaceSnapshot`] of `target` and fanning out regular file copies across worker threads.
pub fn make_sandbox_with_options(
    target: &Path,
    dest_root: &Path,
    fsync: FsyncPolicy,
    snapshot: Option<&SurfaceSnapshot>,
) -> Result<Sandbox, SafetyError> {
    assert_control_real(target).map_err(|err| SafetyError::Containment {
        detail: err.to_string(),
    })?;
    refuse_unsafe_root(dest_root, Some(target))?;
    let self_rel = SafeRelPath::new("self")?;
    let sandbox = safe_mkdir(dest_root, &self_rel)?;
    let src_cache = DirFdCache::open(target)?;
    let dst_cache = DirFdCache::open(&sandbox)?;

    let owned;
    let snapshot = match snapshot {
        Some(snap) => snap,
        None => {
            owned = capture_surface_snapshot(target)?;
            &owned
        }
    };
    let entries = copy_paths_from_snapshot(snapshot);
    tracing::debug!(entries = entries.len(), sandbox = %sandbox.display(), "copying to a sandbox");

    let mut added_bytes: Vec<Vec<u8>> = Vec::with_capacity(entries.len());
    let mut unavailable = Vec::new();
    let mut file_rels: Vec<&Path> = Vec::new();
    let mut seen_parents: std::collections::BTreeSet<&Path> = std::collections::BTreeSet::new();

    for entry in &entries {
        if let Some(parent) = entry.rel.parent()
            && !parent.as_os_str().is_empty()
            && seen_parents.insert(parent)
        {
            let _ = dst_cache.ensure_dir(parent)?;
        }
        match entry.kind {
            PathEntryKind::File => {
                file_rels.push(entry.rel.as_path());
                added_bytes.push(path_to_git_bytes(&entry.rel));
            }
            PathEntryKind::Symlink => {
                let (link, target_is_dir) = src_cache.readlink_with_kind_nofollow(&entry.rel)?;
                dst_cache.create_symlink(&entry.rel, &link, target_is_dir)?;
                added_bytes.push(path_to_git_bytes(&entry.rel));
            }
            PathEntryKind::Gitlink => {
                let _ = dst_cache.ensure_dir(&entry.rel)?;
                dst_cache.create_exclusive_file(
                    &entry.rel.join(SUBMODULE_PLACEHOLDER),
                    b"",
                    fsync,
                )?;
                added_bytes.push(path_to_git_bytes(&entry.rel));
                unavailable.push(entry.rel_posix());
            }
            PathEntryKind::Unscannable => {
                return Err(SafetyError::Violation {
                    detail: format!("cannot materialize worktree node: {}", entry.rel_posix()),
                });
            }
        }
    }

    let copy_chunk = |chunk: &[&Path]| -> Result<(), SafetyError> {
        for &rel in chunk {
            let data = src_cache.read_regular_nofollow(rel)?;
            dst_cache.create_exclusive_file(rel, &data, fsync)?;
            #[cfg(unix)]
            copy_executable_bit(&target.join(rel), &sandbox.join(rel))?;
        }
        Ok(())
    };
    let workers = parallel_worker_count(file_rels.len());
    if workers <= 1 {
        copy_chunk(&file_rels)?;
    } else {
        let chunk_size = file_rels.len().div_ceil(workers);
        let results: Vec<Result<(), SafetyError>> = std::thread::scope(|scope| {
            let handles: Vec<_> = file_rels
                .chunks(chunk_size)
                .map(|chunk| scope.spawn(move || copy_chunk(chunk)))
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join().unwrap_or_else(|_| {
                        Err(SafetyError::Violation {
                            detail: "sandbox copy worker panicked".to_owned(),
                        })
                    })
                })
                .collect()
        });
        for res in results {
            res?;
        }
    }

    let env = synthetic_git_env();
    run_sandbox_git(&sandbox, &env, &["init", "-q"], None)?;
    copy_ignore_rules(snapshot, &sandbox)?;
    if !added_bytes.is_empty() {
        let mut payload = Vec::new();
        for (idx, item) in added_bytes.iter().enumerate() {
            if idx > 0 {
                payload.push(0);
            }
            payload.extend_from_slice(item);
        }
        run_sandbox_git(
            &sandbox,
            &env,
            &["add", "-f", "--pathspec-from-file=-", "--pathspec-file-nul"],
            Some(&payload),
        )?;
    }
    run_sandbox_git(
        &sandbox,
        &env,
        &[
            "commit",
            "-q",
            "-m",
            "press-verify sandbox",
            "--no-verify",
            "--allow-empty",
        ],
        None,
    )?;

    Ok(Sandbox {
        path: sandbox,
        unavailable_submodules: unavailable,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use tempfile::TempDir;

    use super::{make_sandbox, make_sandbox_with_sync};
    use crate::rebrand::safety::{
        FsyncPolicy, OwnedSandbox, create_symlink_auto, git_hardening_args, resolve_target_path,
        scrubbed_git_env,
    };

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
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn init_repo(dir: &Path) {
        fs::create_dir_all(dir).expect("mkdir");
        git(dir, &["init", "-q", "-b", "main"]);
        git(dir, &["config", "user.name", "Test"]);
        git(dir, &["config", "user.email", "test@example.com"]);
    }

    #[test]
    fn make_sandbox_copies_files_verbatim_symlinks_gitlinks_and_refuses_symlink_control() {
        let (_td, base) = canonical_tempdir();
        let sub = base.join("sub_repo");
        init_repo(&sub);
        fs::write(sub.join("s.txt"), "sub\n").expect("write");
        git(&sub, &["add", "-A"]);
        git(&sub, &["commit", "-q", "-m", "sub"]);
        let sub_sha = String::from_utf8(
            Command::new("git")
                .args(["-C", &sub.to_string_lossy(), "rev-parse", "HEAD"])
                .output()
                .expect("sha")
                .stdout,
        )
        .expect("utf8")
        .trim()
        .to_owned();

        let target = base.join("target");
        init_repo(&target);
        fs::create_dir_all(target.join("src")).expect("mkdir");
        fs::write(target.join("src/a.txt"), "hello\n").expect("write");
        create_symlink_auto("src/a.txt", &target.join("link_a"), false).expect("sym");
        create_symlink_auto("/etc/does-not-matter", &target.join("dangling_ext"), false)
            .expect("dangling");
        git(&target, &["add", "-A"]);
        git(
            &target,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{sub_sha},vendor/submod"),
            ],
        );
        git(&target, &["commit", "-q", "-m", "init"]);

        let owned = OwnedSandbox::new(Some(&target)).expect("owned");
        let sb = make_sandbox(&target, owned.path()).expect("make sandbox");
        assert_eq!(sb.unavailable_submodules, vec!["vendor/submod"]);
        assert_eq!(
            fs::read_to_string(sb.path.join("src/a.txt")).expect("read"),
            "hello\n"
        );
        assert_eq!(
            fs::read_link(sb.path.join("link_a")).expect("readlink"),
            Path::new("src/a.txt")
        );
        assert_eq!(
            fs::read_link(sb.path.join("dangling_ext")).expect("readlink ext"),
            Path::new("/etc/does-not-matter")
        );
        assert!(sb.path.join("vendor/submod/_").is_file());

        // SkipSync fast path also works cleanly.
        let owned2 = OwnedSandbox::new(Some(&target)).expect("owned2");
        let sb2 =
            make_sandbox_with_sync(&target, owned2.path(), FsyncPolicy::SkipSync).expect("fast");
        assert!(sb2.path.join("src/a.txt").is_file());

        // Symlinked press/ control dir is refused before any copy.
        let bad = base.join("bad_ctrl");
        init_repo(&bad);
        fs::create_dir_all(bad.join("real_press")).expect("mk");
        create_symlink_auto("real_press", &bad.join("press"), true).expect("sym press");
        let owned3 = OwnedSandbox::new(Some(&bad)).expect("owned3");
        assert!(make_sandbox(&bad, owned3.path()).is_err());

        // Empty repo exercises the added_bytes.is_empty() commit path.
        let empty = base.join("empty_repo");
        init_repo(&empty);
        let owned4 = OwnedSandbox::new(Some(&empty)).expect("owned4");
        let sb_empty = make_sandbox(&empty, owned4.path()).expect("empty sb");
        assert!(sb_empty.unavailable_submodules.is_empty());

        // Direct failure path for run_sandbox_git.
        let env = super::synthetic_git_env();
        assert!(
            super::run_sandbox_git(
                &sb_empty.path,
                &env,
                &["rev-parse", "--verify", "no-such-ref"],
                None
            )
            .is_err()
        );
    }
}
