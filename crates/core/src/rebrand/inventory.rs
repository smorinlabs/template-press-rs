//! One Git-backed, kind-tagged inventory of an external target tree.
//!
//! Ported from `template_press.rebrand.inventory`. Captures raw path facts and active Git
//! visibility/config inputs with double-capture bracketing so concurrent mutations refuse
//! fail-closed.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output, Stdio};

use sha2::{Digest, Sha256};

use super::safety::{
    DEVNULL, SafeRelPath, SafetyError, file_identity_nofollow, git_bytes_to_path,
    git_hardening_args, is_reparse_or_symlink, path_to_git_bytes, read_regular_nofollow,
    readlink_nofollow, resolve_path_non_strict, scrubbed_git_env,
};

/// Git index entry kind from `git ls-files --stage`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IndexKind {
    /// Regular/executable blob (`100644` / `100755`).
    File,
    /// Symbolic link (`120000`).
    Symlink,
    /// Submodule gitlink (`160000`).
    Gitlink,
}

impl IndexKind {
    /// Canonical wire string matching Python `IndexKind`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Symlink => "symlink",
            Self::Gitlink => "gitlink",
        }
    }
}

/// Live worktree node classification obtained via `lstat` without following symlinks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WorktreeKind {
    /// Regular file.
    File,
    /// Symbolic link.
    Symlink,
    /// Real directory.
    Directory,
    /// Absent on disk.
    Missing,
    /// FIFO, socket, device, or node behind a symlinked/non-directory ancestor.
    Other,
}

impl WorktreeKind {
    /// Canonical wire string matching Python `WorktreeKind`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Symlink => "symlink",
            Self::Directory => "directory",
            Self::Missing => "missing",
            Self::Other => "other",
        }
    }
}

/// Origin category of one Git exclusion input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum VisibilityOrigin {
    /// Active `.gitignore` file inside a traversed directory.
    Gitignore,
    /// Repository `info/exclude`.
    InfoExclude,
    /// Repository-configured `core.excludesFile`.
    CoreExcludesFile,
}

impl VisibilityOrigin {
    /// Canonical wire string matching Python `VisibilityOrigin`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Gitignore => "gitignore",
            Self::InfoExclude => "info_exclude",
            Self::CoreExcludesFile => "core_excludes_file",
        }
    }
}

/// One Git-listed relative path with independent index and worktree facts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceEntry {
    /// Relative path under target root.
    pub rel: PathBuf,
    /// Whether the path is tracked in the Git index.
    pub tracked: bool,
    /// Index kind when tracked (`None` when untracked).
    pub index_kind: Option<IndexKind>,
    /// No-follow worktree node kind.
    pub worktree_kind: WorktreeKind,
}

impl SurfaceEntry {
    /// Canonical POSIX string losslessly on UTF-8 paths (lossy fallback only for non-UTF-8 bytes).
    #[must_use]
    pub fn rel_posix(&self) -> String {
        path_to_posix(&self.rel)
    }
}

/// No-follow fingerprint of one input to Git's standard exclusions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisibilityInput {
    /// Input category.
    pub origin: VisibilityOrigin,
    /// Absolute path of the input.
    pub path: PathBuf,
    /// Observed worktree kind.
    pub kind: WorktreeKind,
    /// Lowercase hex SHA-256 of bytes when `kind == WorktreeKind::File`.
    pub sha256: Option<String>,
    /// Symlink target string when `kind == WorktreeKind::Symlink`.
    pub link_text: Option<String>,
}

/// Content fingerprint of one active repository-config source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitConfigInput {
    /// Absolute path of the config source.
    pub path: PathBuf,
    /// Observed worktree kind.
    pub kind: WorktreeKind,
    /// Lowercase hex SHA-256 of bytes when `kind == WorktreeKind::File`.
    pub sha256: Option<String>,
}

/// Sorted surface entries, active Git visibility/config fingerprints, and declared includes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SurfaceSnapshot {
    /// Sorted raw surface entries.
    pub entries: Vec<SurfaceEntry>,
    /// Fingerprinted exclusion inputs (`.gitignore`, `info/exclude`, `core.excludesFile`).
    pub visibility_inputs: Vec<VisibilityInput>,
    /// Fingerprinted active Git config sources.
    pub git_config_inputs: Vec<GitConfigInput>,
    /// SHA-256 of effective `git config --includes --show-origin --null --list` stdout.
    pub git_config_effective_sha256: String,
    /// All declared `include.path` and `includeIf.*.path` targets (including inactive/missing).
    pub git_config_include_paths: Vec<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct NodeStamp {
    path: PathBuf,
    kind: WorktreeKind,
    device: Option<u64>,
    inode: Option<u64>,
    size: Option<u64>,
    mtime_ns: Option<i128>,
    ctime_ns: Option<i128>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct VisibilityState {
    inputs: Vec<VisibilityInput>,
    stamps: Vec<NodeStamp>,
    embedded_repositories: Vec<PathBuf>,
    repository_markers: Vec<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ConfigSourceStamp {
    path: PathBuf,
    kind: WorktreeKind,
    sha256: Option<String>,
    device: Option<u64>,
    inode: Option<u64>,
    size: Option<u64>,
    mtime_ns: Option<i128>,
    ctime_ns: Option<i128>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SharedIndexStamp {
    path: PathBuf,
    sha256: String,
    device: u64,
    inode: u64,
    size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ConfigSourceState {
    sources: Vec<ConfigSourceStamp>,
    effective_sha256: String,
    include_parents: Vec<NodeStamp>,
    condition_inputs: Vec<NodeStamp>,
    head: Option<Vec<u8>>,
    index_kind: WorktreeKind,
    shared_indexes: Vec<SharedIndexStamp>,
    include_paths: Vec<PathBuf>,
    info_exclude: PathBuf,
    has_core_excludes: bool,
}

struct RepositoryPaths {
    git_dir: PathBuf,
    common_dir: PathBuf,
    head: PathBuf,
    index: PathBuf,
    info_exclude: PathBuf,
    shared_index: Option<PathBuf>,
}

fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn path_to_posix(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn os_bytes_to_path(bytes: &[u8]) -> PathBuf {
    git_bytes_to_path(bytes)
}

#[cfg(all(test, unix))]
fn path_to_os_bytes(path: &Path) -> Vec<u8> {
    path_to_git_bytes(path)
}

trait IoCtx<T> {
    fn io_ctx(self, action: &str, path: &Path) -> Result<T, SafetyError>;
    fn viol_ctx(self, msg: &str, path: &Path) -> Result<T, SafetyError>;
}

impl<T> IoCtx<T> for std::io::Result<T> {
    fn io_ctx(self, action: &str, path: &Path) -> Result<T, SafetyError> {
        self.map_err(|source| SafetyError::Io {
            context: format!("{action} {}", path.display()),
            source,
        })
    }

    fn viol_ctx(self, msg: &str, path: &Path) -> Result<T, SafetyError> {
        self.map_err(|err| SafetyError::Violation {
            detail: format!("{msg} {}: {err}", path.display()),
        })
    }
}

fn resolve_abs(path: &Path, action: &str) -> Result<PathBuf, SafetyError> {
    std::path::absolute(path).io_ctx(action, path)
}

pub(crate) fn run_git(
    target: &Path,
    args: &[&str],
    stdin_bytes: Option<&[u8]>,
    pin_core_excludes: bool,
    core_excludes: Option<&Path>,
    check: bool,
) -> Result<Output, SafetyError> {
    let abs_target = resolve_abs(target, "resolve target")?;
    let mut cmd = Command::new("git");
    cmd.env_clear()
        .envs(scrubbed_git_env(None, None))
        .arg("-C")
        .arg(target)
        .arg(format!("--work-tree={}", abs_target.display()))
        .args(git_hardening_args());
    if pin_core_excludes {
        let excludes =
            core_excludes.map_or_else(|| OsString::from(DEVNULL), |p| p.as_os_str().to_os_string());
        let mut opt = OsString::from("core.excludesFile=");
        opt.push(excludes);
        cmd.arg("-c").arg(opt);
    }
    cmd.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    tracing::trace!(?args, "running git");

    let output = if let Some(input) = stdin_bytes {
        cmd.stdin(Stdio::piped());
        let mut child = cmd.spawn().io_ctx("spawn git", target)?;
        if let Some(mut child_in) = child.stdin.take() {
            child_in
                .write_all(input)
                .io_ctx("write git stdin", target)?;
        }
        child.wait_with_output().io_ctx("wait git", target)?
    } else {
        cmd.stdin(Stdio::null());
        cmd.output().io_ctx("run git", target)?
    };

    if check && !output.status.success() {
        return Err(SafetyError::Violation {
            detail: format!(
                "git {:?} failed (exit {:?}): {}",
                args,
                output.status.code(),
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        });
    }
    Ok(output)
}

fn parse_index_kind(mode: &str) -> Result<IndexKind, SafetyError> {
    if mode.starts_with("100") {
        Ok(IndexKind::File)
    } else if mode == "120000" {
        Ok(IndexKind::Symlink)
    } else if mode == "160000" {
        Ok(IndexKind::Gitlink)
    } else {
        Err(SafetyError::Violation {
            detail: format!("unsupported Git index mode {mode:?} in surface inventory"),
        })
    }
}

fn validate_git_rel_bytes(raw: &[u8], directory_record: bool) -> Result<PathBuf, SafetyError> {
    let trimmed = if directory_record && raw.ends_with(b"/") {
        &raw[..raw.len() - 1]
    } else {
        raw
    };
    #[cfg(windows)]
    {
        if trimmed.contains(&b'\\') {
            return Err(SafetyError::UnsafePath {
                path: String::from_utf8_lossy(trimmed).into_owned(),
                detail: "Git path contains literal backslash on Windows".to_owned(),
            });
        }
        let text = std::str::from_utf8(trimmed).map_err(|_| SafetyError::UnsafePath {
            path: String::from_utf8_lossy(trimmed).into_owned(),
            detail: "Git path is not valid UTF-8".to_owned(),
        })?;
        Ok(SafeRelPath::new(text)?.to_path_buf())
    }
    #[cfg(not(windows))]
    {
        let _ = SafeRelPath::new;
        if trimmed.is_empty() || trimmed.starts_with(b"/") {
            return Err(SafetyError::UnsafePath {
                path: String::from_utf8_lossy(trimmed).into_owned(),
                detail: "unsafe Git relative path".to_owned(),
            });
        }
        let mut rel = PathBuf::new();
        for part in trimmed.split(|&b| b == b'/') {
            if part.is_empty() || part == b"." || part == b".." {
                return Err(SafetyError::UnsafePath {
                    path: String::from_utf8_lossy(trimmed).into_owned(),
                    detail: "unsafe Git path component".to_owned(),
                });
            }
            if part.eq_ignore_ascii_case(b".git") {
                return Err(SafetyError::UnsafePath {
                    path: String::from_utf8_lossy(trimmed).into_owned(),
                    detail: "'.git' component not allowed".to_owned(),
                });
            }
            rel.push(OsStr::from_bytes(part));
        }
        if rel.as_os_str().as_bytes() != trimmed {
            return Err(SafetyError::UnsafePath {
                path: String::from_utf8_lossy(trimmed).into_owned(),
                detail: "Git path did not round trip exactly".to_owned(),
            });
        }
        Ok(rel)
    }
}

/// Parse tagged, staged `git ls-files -z -t --stage --cached --others --exclude-standard` output.
///
/// Preserves arbitrary Unix filename bytes losslessly while rejecting malformed records,
/// unmerged index stages (`stage != 0`), unsafe paths, and duplicate paths.
pub fn parse_ls_files(raw: &[u8]) -> Result<Vec<(PathBuf, bool, Option<IndexKind>)>, SafetyError> {
    let mut parsed: BTreeMap<Vec<u8>, (PathBuf, bool, Option<IndexKind>)> = BTreeMap::new();
    for record in raw.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        if record.len() < 3 || record[1] != b' ' {
            return Err(SafetyError::Violation {
                detail: format!("malformed git ls-files record: {record:?}"),
            });
        }
        let tag = record[0];
        let body = &record[2..];
        let (path_raw, tracked, kind) = if tag == b'?' {
            (body, false, None)
        } else {
            let Some(tab_pos) = body.iter().position(|&b| b == b'\t') else {
                return Err(SafetyError::Violation {
                    detail: format!("malformed staged git record: {record:?}"),
                });
            };
            let meta = &body[..tab_pos];
            let path_bytes = &body[tab_pos + 1..];
            let fields: Vec<&[u8]> = meta.split(|&b| b == b' ').collect();
            if fields.len() != 3 {
                return Err(SafetyError::Violation {
                    detail: format!("malformed staged git record: {record:?}"),
                });
            }
            let mode = std::str::from_utf8(fields[0]).map_err(|_| SafetyError::Violation {
                detail: format!("malformed staged git metadata: {record:?}"),
            })?;
            let stage_str = std::str::from_utf8(fields[2]).map_err(|_| SafetyError::Violation {
                detail: format!("malformed staged git metadata: {record:?}"),
            })?;
            let stage: u8 = stage_str.parse().map_err(|_| SafetyError::Violation {
                detail: format!("malformed staged git metadata: {record:?}"),
            })?;
            if stage != 0 {
                return Err(SafetyError::Violation {
                    detail: format!(
                        "unmerged Git index stage {stage} cannot be inventoried safely"
                    ),
                });
            }
            (path_bytes, true, Some(parse_index_kind(mode)?))
        };
        let rel = validate_git_rel_bytes(path_raw, !tracked)?;
        let key = path_to_git_bytes(&rel);
        if parsed.contains_key(&key) {
            return Err(SafetyError::Violation {
                detail: format!("duplicate Git inventory path {:?}", rel.display()),
            });
        }
        parsed.insert(key, (rel, tracked, kind));
    }
    Ok(parsed.into_values().collect())
}

pub(super) fn worktree_kind(target: &Path, rel: &Path) -> WorktreeKind {
    let mut current = target.to_path_buf();
    let comps: Vec<_> = rel.components().collect();
    if let Some((_leaf, parents)) = comps.split_last() {
        for part in parents {
            current.push(part.as_os_str());
            let Ok(meta) = fs::symlink_metadata(&current) else {
                return WorktreeKind::Missing;
            };
            let ft = meta.file_type();
            if is_reparse_or_symlink(&meta) || !ft.is_dir() {
                return WorktreeKind::Other;
            }
        }
    }
    let full = target.join(rel);
    let Ok(meta) = fs::symlink_metadata(&full) else {
        return WorktreeKind::Missing;
    };
    let ft = meta.file_type();
    if ft.is_symlink() {
        WorktreeKind::Symlink
    } else if is_reparse_or_symlink(&meta) {
        WorktreeKind::Other
    } else if ft.is_file() {
        WorktreeKind::File
    } else if ft.is_dir() {
        WorktreeKind::Directory
    } else {
        WorktreeKind::Other
    }
}

fn node_stamp(path: &Path) -> NodeStamp {
    let abs = if path.is_absolute()
        && !path
            .components()
            .any(|c| matches!(c, Component::CurDir | Component::ParentDir))
    {
        path.to_path_buf()
    } else {
        std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
    };
    let Ok(meta) = fs::symlink_metadata(&abs) else {
        return NodeStamp {
            path: abs,
            kind: WorktreeKind::Missing,
            device: None,
            inode: None,
            size: None,
            mtime_ns: None,
            ctime_ns: None,
        };
    };
    let ft = meta.file_type();
    let kind = if ft.is_symlink() {
        WorktreeKind::Symlink
    } else if is_reparse_or_symlink(&meta) {
        WorktreeKind::Other
    } else if ft.is_file() {
        WorktreeKind::File
    } else if ft.is_dir() {
        WorktreeKind::Directory
    } else {
        WorktreeKind::Other
    };
    let Ok(id) = file_identity_nofollow(&abs) else {
        return NodeStamp {
            path: abs,
            kind,
            device: None,
            inode: None,
            size: Some(meta.len()),
            mtime_ns: None,
            ctime_ns: None,
        };
    };
    let mtime_ns = i128::from(id.mtime_sec) * 1_000_000_000 + i128::from(id.mtime_nsec);
    NodeStamp {
        path: abs,
        kind,
        device: Some(id.dev),
        inode: Some(id.ino),
        size: Some(id.size),
        mtime_ns: Some(mtime_ns),
        ctime_ns: Some(id.ctime_ns),
    }
}

/// The state of a Git path. For a folder, this is only which folder it is, without its size and times.
///
/// Any file that another program creates in `.git`, such as `index.lock`, changes the times of the folder.
fn git_path_stamp(path: &Path) -> NodeStamp {
    let mut stamp = node_stamp(path);
    if stamp.kind == WorktreeKind::Directory {
        stamp.size = None;
        stamp.mtime_ns = None;
        stamp.ctime_ns = None;
    }
    stamp
}

fn real_directory_chain(target: &Path, rel_dir: &Path) -> Result<Vec<NodeStamp>, SafetyError> {
    let mut paths = vec![target.to_path_buf()];
    let mut cur = target.to_path_buf();
    if rel_dir != Path::new(".") {
        for part in rel_dir.components() {
            cur.push(part.as_os_str());
            paths.push(cur.clone());
        }
    }
    let mut stamps = Vec::with_capacity(paths.len());
    for p in paths {
        let meta =
            fs::symlink_metadata(&p).viol_ctx("cannot inventory Git ignore directory", &p)?;
        if is_reparse_or_symlink(&meta) || !meta.file_type().is_dir() {
            return Err(SafetyError::Violation {
                detail: format!(
                    "cannot inventory Git ignore directory {}: node is no longer a real directory",
                    p.display()
                ),
            });
        }
        stamps.push(node_stamp(&p));
    }
    Ok(stamps)
}

/// Return the raw POSIX byte paths among `rels` that Git considers ignored as directories.
pub fn ignored_directories(
    target: &Path,
    rels: &[PathBuf],
    core_excludes: Option<&Path>,
) -> Result<BTreeSet<Vec<u8>>, SafetyError> {
    if rels.is_empty() {
        return Ok(BTreeSet::new());
    }
    let mut payload = Vec::new();
    for rel in rels {
        payload.extend_from_slice(&path_to_git_bytes(rel));
        payload.extend_from_slice(b"/\0");
    }
    let out = run_git(
        target,
        &["check-ignore", "--no-index", "-z", "--stdin"],
        Some(&payload),
        true,
        core_excludes,
        false,
    )?;
    if !matches!(out.status.code(), Some(0 | 1)) {
        return Err(SafetyError::Violation {
            detail: format!(
                "git check-ignore failed (exit {:?}): {}",
                out.status.code(),
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        });
    }
    let mut ignored = BTreeSet::new();
    for item in out.stdout.split(|&b| b == 0) {
        if item.is_empty() {
            continue;
        }
        let trimmed = item.strip_suffix(b"/").unwrap_or(item);
        ignored.insert(trimmed.to_vec());
    }
    Ok(ignored)
}

struct ActiveGitignoreScan {
    gitignore_paths: BTreeSet<PathBuf>,
    active_dirs: BTreeSet<PathBuf>,
    embedded_repos: BTreeSet<PathBuf>,
    repo_markers: BTreeSet<PathBuf>,
}

fn active_gitignore_paths(
    target: &Path,
    entries: &[SurfaceEntry],
    core_excludes: Option<&Path>,
    info_exclude_has_rules: bool,
) -> Result<ActiveGitignoreScan, SafetyError> {
    let mut found = BTreeSet::new();
    let mut embedded_repos = BTreeSet::new();
    let mut repo_markers = BTreeSet::new();
    let mut active_dirs = BTreeSet::from([PathBuf::from(".")]);
    let mut opaque_nodes: BTreeSet<(u64, u64)> = BTreeSet::new();

    for entry in entries {
        if entry.worktree_kind != WorktreeKind::Directory {
            continue;
        }
        let is_gitlink = entry.index_kind == Some(IndexKind::Gitlink);
        let is_embedded = !entry.tracked;
        if !is_gitlink && !is_embedded {
            continue;
        }
        if is_embedded {
            embedded_repos.insert(entry.rel.clone());
        }
        let full = target.join(&entry.rel);
        let id = file_identity_nofollow(&full).map_err(|err| SafetyError::Violation {
            detail: format!(
                "cannot identify Git link boundary {}: {err}",
                full.display()
            ),
        })?;
        opaque_nodes.insert((id.dev, id.ino));
    }

    let mut pending = vec![PathBuf::from(".")];
    while !pending.is_empty() {
        let mut children: Vec<PathBuf> = Vec::new();
        for rel_dir in &pending {
            let directory = if rel_dir == Path::new(".") {
                target.to_path_buf()
            } else {
                target.join(rel_dir)
            };
            let chain_before = real_directory_chain(target, rel_dir)?;
            let ignore_path = directory.join(".gitignore");
            let discovered_ignore = fs::symlink_metadata(&ignore_path).is_ok();
            let marker_path = directory.join(".git");
            let discovered_marker = fs::symlink_metadata(&marker_path).is_ok();
            let marker_node = if discovered_marker {
                let m = fs::symlink_metadata(&marker_path)
                    .viol_ctx("cannot inventory Git marker", &marker_path)?;
                if !is_reparse_or_symlink(&m) && m.file_type().is_dir() {
                    let id = file_identity_nofollow(&marker_path).map_err(|err| {
                        SafetyError::Violation {
                            detail: format!(
                                "cannot inventory Git marker {}: {err}",
                                marker_path.display()
                            ),
                        }
                    })?;
                    Some((id.dev, id.ino))
                } else {
                    None
                }
            } else {
                None
            };

            let rd = fs::read_dir(&directory)
                .viol_ctx("cannot inventory Git ignore directory", &directory)?;
            for entry_res in rd {
                let child =
                    entry_res.viol_ctx("cannot inventory Git ignore directory", &directory)?;
                let child_path = child.path();
                // DirEntry::file_type uses dirent d_type without following symlinks, avoiding
                // per-file lstat syscalls on regular files in large repositories.
                let ft = child
                    .file_type()
                    .viol_ctx("cannot inventory Git ignore directory", &child_path)?;
                if !ft.is_dir() {
                    continue;
                }
                let meta = fs::symlink_metadata(&child_path)
                    .viol_ctx("cannot inventory Git ignore directory", &child_path)?;
                if is_reparse_or_symlink(&meta) || !meta.file_type().is_dir() {
                    continue;
                }
                let child_name = child.file_name();
                let is_dotgit_name = child_name == ".git"
                    || (cfg!(windows) && child_name.to_string_lossy().eq_ignore_ascii_case(".git"));
                if is_dotgit_name {
                    continue;
                }
                let child_id =
                    file_identity_nofollow(&child_path).map_err(|err| SafetyError::Violation {
                        detail: format!(
                            "cannot inventory Git ignore directory {}: {err}",
                            child_path.display()
                        ),
                    })?;
                let child_node = (child_id.dev, child_id.ino);
                if marker_node == Some(child_node) {
                    continue;
                }
                if opaque_nodes.contains(&child_node) {
                    continue;
                }
                let child_rel = if rel_dir == Path::new(".") {
                    PathBuf::from(&child_name)
                } else {
                    rel_dir.join(&child_name)
                };
                children.push(child_rel);
            }
            let chain_after = real_directory_chain(target, rel_dir)?;
            if chain_before != chain_after {
                return Err(SafetyError::Violation {
                    detail: format!(
                        "Git ignore directory changed during inventory: {}",
                        directory.display()
                    ),
                });
            }
            if discovered_ignore {
                found.insert(ignore_path);
            }
            if discovered_marker {
                repo_markers.insert(marker_path);
            }
        }
        let ignored = if found.is_empty() && core_excludes.is_none() && !info_exclude_has_rules {
            BTreeSet::new()
        } else {
            ignored_directories(target, &children, core_excludes)?
        };
        children.sort();
        pending.clear();
        for child in children {
            if ignored.contains(&path_to_git_bytes(&child)) {
                continue;
            }
            active_dirs.insert(child.clone());
            pending.push(child);
        }
    }

    for entry in entries {
        if entry.rel.file_name() == Some(OsStr::new(".gitignore"))
            && entry.worktree_kind == WorktreeKind::Missing
        {
            let parent = entry
                .rel
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            if active_dirs.contains(parent) {
                found.insert(target.join(&entry.rel));
            }
        }
    }
    let directories: BTreeSet<PathBuf> = active_dirs
        .into_iter()
        .map(|rel| {
            if rel == Path::new(".") {
                target.to_path_buf()
            } else {
                target.join(rel)
            }
        })
        .collect();
    for rel in &embedded_repos {
        repo_markers.insert(target.join(rel).join(".git"));
    }
    Ok(ActiveGitignoreScan {
        gitignore_paths: found,
        active_dirs: directories,
        embedded_repos,
        repo_markers,
    })
}

fn core_excludes_path(target: &Path) -> Result<Option<PathBuf>, SafetyError> {
    let out = run_git(
        target,
        &[
            "config",
            "--includes",
            "--path",
            "--null",
            "--get",
            "core.excludesFile",
        ],
        None,
        false,
        None,
        false,
    )?;
    if out.status.code() == Some(1) {
        return Ok(None);
    }
    if !out.status.success() {
        return Err(SafetyError::Violation {
            detail: format!(
                "git config core.excludesFile failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        });
    }
    if !out.stdout.ends_with(b"\0") || out.stdout.iter().filter(|&&b| b == 0).count() != 1 {
        return Err(SafetyError::Violation {
            detail: "malformed NUL-delimited core.excludesFile value".to_owned(),
        });
    }
    let bytes = &out.stdout[..out.stdout.len() - 1];
    if bytes.is_empty() {
        return Ok(None);
    }
    let path = os_bytes_to_path(bytes);
    if path == Path::new(DEVNULL) || path == Path::new("/dev/null") {
        return Ok(None);
    }
    Ok(Some(if path.is_absolute() {
        path
    } else {
        target.join(path)
    }))
}

fn git_exec_prefix(target: &Path) -> Result<PathBuf, SafetyError> {
    let out = run_git(
        target,
        &[
            "-c",
            "templatepress.prefix=%(prefix)/",
            "config",
            "--path",
            "--null",
            "--get",
            "templatepress.prefix",
        ],
        None,
        false,
        None,
        true,
    )?;
    if !out.stdout.ends_with(b"\0") || out.stdout.iter().filter(|&&b| b == 0).count() != 1 {
        return Err(SafetyError::Violation {
            detail: "malformed NUL-delimited Git installation prefix".to_owned(),
        });
    }
    let prefix = os_bytes_to_path(&out.stdout[..out.stdout.len() - 1]);
    if !prefix.is_absolute() {
        return Err(SafetyError::Violation {
            detail: format!(
                "Git installation prefix is not absolute: {}",
                prefix.display()
            ),
        });
    }
    Ok(prefix)
}

fn home_env_dir() -> Option<OsString> {
    #[cfg(windows)]
    {
        if let Some(home) = env::var_os("HOME").filter(|v| !v.is_empty()) {
            return Some(home);
        }
        if let (Some(drive), Some(path)) = (
            env::var_os("HOMEDRIVE").filter(|v| !v.is_empty()),
            env::var_os("HOMEPATH").filter(|v| !v.is_empty()),
        ) {
            let mut combined = drive;
            combined.push(path);
            return Some(combined);
        }
        env::var_os("USERPROFILE").filter(|v| !v.is_empty())
    }
    #[cfg(not(windows))]
    {
        env::var_os("HOME").filter(|v| !v.is_empty())
    }
}

fn expand_tilde(value: &str) -> PathBuf {
    if let Some(rest) = value.strip_prefix("~/")
        && let Some(home) = home_env_dir()
    {
        return PathBuf::from(home).join(rest);
    }
    if value == "~"
        && let Some(home) = home_env_dir()
    {
        return PathBuf::from(home);
    }
    PathBuf::from(value)
}

fn resolve_config_include_path(
    value: &str,
    origin: &Path,
    target: &Path,
) -> Result<PathBuf, SafetyError> {
    if let Some(suffix) = value.strip_prefix("%(prefix)/") {
        let resolved_prefix = resolve_path_non_strict(&git_exec_prefix(target)?)?;
        return resolve_abs(&resolved_prefix.join(suffix), "resolve include");
    }
    if value == "%(prefix)" {
        let base = origin.parent().unwrap_or(origin);
        return resolve_abs(&base.join(value), "resolve include");
    }
    if value.starts_with("%(") {
        return Err(SafetyError::Violation {
            detail: format!("unsupported interpolated Git include path: {value:?}"),
        });
    }
    let expanded = expand_tilde(value);
    let joined = if expanded.is_absolute() {
        expanded
    } else {
        origin.parent().unwrap_or(origin).join(expanded)
    };
    resolve_abs(&joined, "resolve include")
}

fn config_source_paths(
    target: &Path,
) -> Result<(Vec<PathBuf>, Vec<PathBuf>, String, bool), SafetyError> {
    let out = run_git(
        target,
        &["config", "--includes", "--show-origin", "--null", "--list"],
        None,
        false,
        None,
        true,
    )?;
    if !out.stdout.ends_with(b"\0") {
        return Err(SafetyError::Violation {
            detail: "malformed NUL-delimited Git config origins".to_owned(),
        });
    }
    let records: Vec<&[u8]> = out.stdout[..out.stdout.len() - 1]
        .split(|&b| b == 0)
        .collect();
    if !records.len().is_multiple_of(2) {
        return Err(SafetyError::Violation {
            detail: "malformed Git config origin/value pairs".to_owned(),
        });
    }

    let mut origins = BTreeSet::new();
    let mut includes = BTreeSet::new();
    let mut unconditional = BTreeSet::new();
    let mut origin_aliases: BTreeMap<PathBuf, PathBuf> = BTreeMap::new();
    let mut has_core_excludes = false;

    for pair in records.as_chunks::<2>().0 {
        let raw_key = match pair[1].iter().position(|&b| b == b'\n') {
            Some(pos) => &pair[1][..pos],
            None => pair[1],
        };
        if raw_key.eq_ignore_ascii_case(b"core.excludesfile") {
            has_core_excludes = true;
        }
        let Some(file_bytes) = pair[0].strip_prefix(b"file:") else {
            continue;
        };
        let raw_origin = os_bytes_to_path(file_bytes);
        let joined_origin = if raw_origin.is_absolute() {
            raw_origin
        } else {
            target.join(raw_origin)
        };
        let origin = resolve_abs(&joined_origin, "resolve config origin")?;
        let Some(nl_pos) = pair[1].iter().position(|&b| b == b'\n') else {
            return Err(SafetyError::Violation {
                detail: "malformed Git config key/value record".to_owned(),
            });
        };
        let key = String::from_utf8_lossy(&pair[1][..nl_pos]).to_lowercase();
        let value = String::from_utf8_lossy(&pair[1][nl_pos + 1..]).into_owned();

        let physical_origin = origin_aliases
            .get(&origin)
            .cloned()
            .unwrap_or_else(|| origin.clone());
        origins.insert(physical_origin.clone());

        let is_include =
            key == "include.path" || (key.starts_with("includeif.") && key.ends_with(".path"));
        if is_include {
            let include = resolve_config_include_path(&value, &physical_origin, target)?;
            includes.insert(include.clone());
            let reported = if let Some(suffix) = value.strip_prefix("%(prefix)/") {
                resolve_abs(
                    &git_exec_prefix(target)?.join(suffix),
                    "resolve reported include",
                )?
            } else {
                let expanded = expand_tilde(&value);
                let j = if expanded.is_absolute() {
                    expanded
                } else {
                    origin.parent().unwrap_or(&origin).join(expanded)
                };
                resolve_abs(&j, "resolve reported include")?
            };
            origin_aliases.insert(reported, include.clone());
            if key == "include.path" {
                unconditional.insert(include);
            }
        }
    }

    let all_sources: Vec<PathBuf> = origins.union(&unconditional).cloned().collect();
    let all_includes: Vec<PathBuf> = includes.into_iter().collect();
    Ok((
        all_sources,
        all_includes,
        sha256_hex(&out.stdout),
        has_core_excludes,
    ))
}

fn config_source_stamp(path: &Path) -> Result<ConfigSourceStamp, SafetyError> {
    let Ok(before_meta) = fs::symlink_metadata(path) else {
        return Ok(ConfigSourceStamp {
            path: path.to_path_buf(),
            kind: WorktreeKind::Missing,
            sha256: None,
            device: None,
            inode: None,
            size: None,
            mtime_ns: None,
            ctime_ns: None,
        });
    };
    if is_reparse_or_symlink(&before_meta) || !before_meta.file_type().is_file() {
        return Err(SafetyError::Violation {
            detail: format!(
                "Git config source is not a regular file: {}",
                path.display()
            ),
        });
    }
    let before = file_identity_nofollow(path)?;
    let data = read_regular_nofollow(path)?;
    let after_meta =
        fs::symlink_metadata(path).viol_ctx("cannot fingerprint Git config source", path)?;
    let after = file_identity_nofollow(path).map_err(|err| SafetyError::Violation {
        detail: format!(
            "cannot fingerprint Git config source {}: {err}",
            path.display()
        ),
    })?;
    if is_reparse_or_symlink(&after_meta)
        || !after_meta.file_type().is_file()
        || before.dev != after.dev
        || before.ino != after.ino
    {
        return Err(SafetyError::Violation {
            detail: format!(
                "Git config source changed while reading: {}",
                path.display()
            ),
        });
    }
    let mtime_ns = i128::from(after.mtime_sec) * 1_000_000_000 + i128::from(after.mtime_nsec);
    Ok(ConfigSourceStamp {
        path: path.to_path_buf(),
        kind: WorktreeKind::File,
        sha256: Some(sha256_hex(&data)),
        device: Some(after.dev),
        inode: Some(after.ino),
        size: Some(after.size),
        mtime_ns: Some(mtime_ns),
        ctime_ns: Some(after.ctime_ns),
    })
}

fn shared_index_stamp(path: &Path) -> Result<SharedIndexStamp, SafetyError> {
    let data = read_regular_nofollow(path)?;
    let meta = fs::symlink_metadata(path).viol_ctx("cannot fingerprint shared Git index", path)?;
    if is_reparse_or_symlink(&meta) || !meta.file_type().is_file() {
        return Err(SafetyError::Violation {
            detail: format!("shared Git index is not a regular file: {}", path.display()),
        });
    }
    let id = file_identity_nofollow(path).map_err(|err| SafetyError::Violation {
        detail: format!(
            "cannot fingerprint shared Git index {}: {err}",
            path.display()
        ),
    })?;
    Ok(SharedIndexStamp {
        path: path.to_path_buf(),
        sha256: sha256_hex(&data),
        device: id.dev,
        inode: id.ino,
        size: id.size,
    })
}

fn nearest_real_parent(path: &Path) -> Result<PathBuf, SafetyError> {
    let abs = resolve_abs(path, "resolve include parent")?;
    let parent = abs.parent().unwrap_or(&abs);
    let mut current = PathBuf::new();
    let mut nearest = PathBuf::new();
    for comp in parent.components() {
        match comp {
            Component::Prefix(p) => {
                current.push(p.as_os_str());
            }
            Component::RootDir => {
                current.push(comp.as_os_str());
                nearest = current.clone();
            }
            Component::CurDir => {}
            Component::ParentDir | Component::Normal(_) => {
                current.push(comp.as_os_str());
                let Ok(meta) = fs::symlink_metadata(&current) else {
                    break;
                };
                if is_reparse_or_symlink(&meta) || !meta.file_type().is_dir() {
                    return Err(SafetyError::Violation {
                        detail: format!(
                            "non-real ancestor in Git config include: {}",
                            current.display()
                        ),
                    });
                }
                nearest = current.clone();
            }
        }
    }
    Ok(nearest)
}

fn repository_paths(target: &Path) -> Result<RepositoryPaths, SafetyError> {
    let batched = run_git(
        target,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--git-dir",
            "--git-common-dir",
            "--git-path",
            "HEAD",
            "--git-path",
            "index",
            "--git-path",
            "info/exclude",
            "--shared-index-path",
        ],
        None,
        false,
        None,
        true,
    )?;
    if !batched.stdout.ends_with(b"\n") {
        return Err(SafetyError::Violation {
            detail: "malformed newline-terminated Git repository paths".to_owned(),
        });
    }
    let lines: Vec<&[u8]> = batched.stdout[..batched.stdout.len() - 1]
        .split(|&b| b == b'\n')
        .map(|l| l.strip_suffix(b"\r").unwrap_or(l))
        .collect();
    if !matches!(lines.len(), 5 | 6) {
        return Err(SafetyError::Violation {
            detail: format!(
                "unexpected git rev-parse output line count: {}",
                lines.len()
            ),
        });
    }
    let resolve = |raw: &[u8]| {
        let p = os_bytes_to_path(raw);
        let full = if p.is_absolute() { p } else { target.join(p) };
        resolve_abs(&full, "resolve git path").unwrap_or(full)
    };
    let shared_index = lines
        .get(5)
        .filter(|raw| !raw.is_empty())
        .map(|raw| resolve(raw));
    Ok(RepositoryPaths {
        git_dir: resolve(lines[0]),
        common_dir: resolve(lines[1]),
        head: resolve(lines[2]),
        index: resolve(lines[3]),
        info_exclude: resolve(lines[4]),
        shared_index,
    })
}

fn config_source_state(target: &Path) -> Result<ConfigSourceState, SafetyError> {
    let (sources, includes, effective_sha256, has_core_excludes) = config_source_paths(target)?;
    let mut parents = BTreeSet::new();
    for inc in &includes {
        parents.insert(nearest_real_parent(inc)?);
    }
    let repo = repository_paths(target)?;
    let mut condition_paths = BTreeSet::from([
        target.to_path_buf(),
        target.join(".git"),
        repo.git_dir.clone(),
        repo.common_dir.clone(),
    ]);
    for p in [&repo.git_dir, &repo.common_dir, &repo.head] {
        if let Some(parent) = p.parent() {
            condition_paths.insert(parent.to_path_buf());
        }
    }
    if let Some(parent) = repo.index.parent() {
        condition_paths.insert(parent.to_path_buf());
    }
    let mut shared_paths = BTreeSet::new();
    if let Some(ref shared) = repo.shared_index {
        shared_paths.insert(shared.clone());
        if let Some(parent) = shared.parent() {
            condition_paths.insert(parent.to_path_buf());
        }
    }

    let source_stamps = sources
        .iter()
        .map(|p| config_source_stamp(p))
        .collect::<Result<Vec<_>, _>>()?;
    let shared_stamps = shared_paths
        .iter()
        .map(|p| shared_index_stamp(p))
        .collect::<Result<Vec<_>, _>>()?;

    Ok(ConfigSourceState {
        sources: source_stamps,
        effective_sha256,
        include_parents: parents.iter().map(|p| git_path_stamp(p)).collect(),
        condition_inputs: condition_paths.iter().map(|p| git_path_stamp(p)).collect(),
        head: fs::read(&repo.head).ok(),
        // Git replaces the index even if only its cached file times change. The caller compares what it lists.
        index_kind: node_stamp(&repo.index).kind,
        shared_indexes: shared_stamps,
        include_paths: includes,
        info_exclude: repo.info_exclude,
        has_core_excludes,
    })
}

fn assert_real_ancestors(path: &Path) -> Result<bool, SafetyError> {
    let abs = resolve_abs(path, "resolve visibility path")?;
    let Some(parent) = abs.parent() else {
        return Ok(true);
    };
    let mut cur = PathBuf::new();
    for comp in parent.components() {
        match comp {
            Component::Prefix(p) => {
                cur.push(p.as_os_str());
            }
            Component::RootDir => {
                cur.push(comp.as_os_str());
            }
            Component::CurDir => {}
            Component::ParentDir | Component::Normal(_) => {
                cur.push(comp.as_os_str());
                let Ok(meta) = fs::symlink_metadata(&cur) else {
                    return Ok(false);
                };
                if is_reparse_or_symlink(&meta) {
                    return Err(SafetyError::Violation {
                        detail: format!(
                            "symlink ancestor in Git visibility input: {}",
                            cur.display()
                        ),
                    });
                }
                if !meta.file_type().is_dir() {
                    return Err(SafetyError::Violation {
                        detail: format!(
                            "non-directory ancestor in Git visibility input: {}",
                            cur.display()
                        ),
                    });
                }
            }
        }
    }
    Ok(true)
}

fn ignore_bytes_have_rules(data: &[u8]) -> bool {
    data.split(|&b| b == b'\n').any(|raw| {
        let line = raw.strip_suffix(b"\r").unwrap_or(raw);
        !line.is_empty() && !line.starts_with(b"#")
    })
}

fn fingerprint_visibility_with_rules(
    origin: VisibilityOrigin,
    path: &Path,
) -> Result<(VisibilityInput, bool), SafetyError> {
    let abs = resolve_abs(path, "resolve visibility path")?;
    if !assert_real_ancestors(&abs)? {
        return Ok((
            VisibilityInput {
                origin,
                path: abs,
                kind: WorktreeKind::Missing,
                sha256: None,
                link_text: None,
            },
            false,
        ));
    }
    let Ok(meta) = fs::symlink_metadata(&abs) else {
        return Ok((
            VisibilityInput {
                origin,
                path: abs,
                kind: WorktreeKind::Missing,
                sha256: None,
                link_text: None,
            },
            false,
        ));
    };
    let ft = meta.file_type();
    if ft.is_symlink() {
        if origin != VisibilityOrigin::Gitignore {
            return Err(SafetyError::Violation {
                detail: format!(
                    "Git {origin:?} visibility input is a symbolic link: {}",
                    abs.display()
                ),
            });
        }
        return Ok((
            VisibilityInput {
                origin,
                link_text: Some(readlink_nofollow(&abs)?),
                path: abs,
                kind: WorktreeKind::Symlink,
                sha256: None,
            },
            true,
        ));
    }
    if is_reparse_or_symlink(&meta) {
        return Ok((
            VisibilityInput {
                origin,
                path: abs,
                kind: WorktreeKind::Other,
                sha256: None,
                link_text: None,
            },
            true,
        ));
    }
    if ft.is_dir() {
        return Ok((
            VisibilityInput {
                origin,
                path: abs,
                kind: WorktreeKind::Directory,
                sha256: None,
                link_text: None,
            },
            true,
        ));
    }
    if !ft.is_file() {
        return Ok((
            VisibilityInput {
                origin,
                path: abs,
                kind: WorktreeKind::Other,
                sha256: None,
                link_text: None,
            },
            true,
        ));
    }
    let data = read_regular_nofollow(&abs)?;
    let has_rules = ignore_bytes_have_rules(&data);
    Ok((
        VisibilityInput {
            origin,
            path: abs,
            kind: WorktreeKind::File,
            sha256: Some(sha256_hex(&data)),
            link_text: None,
        },
        has_rules,
    ))
}

fn fingerprint_visibility(
    origin: VisibilityOrigin,
    path: &Path,
) -> Result<VisibilityInput, SafetyError> {
    Ok(fingerprint_visibility_with_rules(origin, path)?.0)
}

fn visibility_inputs(
    target: &Path,
    entries: &[SurfaceEntry],
    core_excludes: Option<&Path>,
    info_exclude: &Path,
) -> Result<VisibilityState, SafetyError> {
    let (info_item, info_exclude_has_rules) =
        fingerprint_visibility_with_rules(VisibilityOrigin::InfoExclude, info_exclude)?;
    let ActiveGitignoreScan {
        gitignore_paths,
        active_dirs,
        embedded_repos,
        repo_markers,
    } = active_gitignore_paths(target, entries, core_excludes, info_exclude_has_rules)?;
    let mut items = Vec::with_capacity(gitignore_paths.len() + 2);
    for p in &gitignore_paths {
        items.push(fingerprint_visibility(VisibilityOrigin::Gitignore, p)?);
    }
    items.push(info_item);
    if let Some(ce) = core_excludes {
        items.push(fingerprint_visibility(
            VisibilityOrigin::CoreExcludesFile,
            ce,
        )?);
    }
    items.sort_by(|a, b| a.origin.cmp(&b.origin).then_with(|| a.path.cmp(&b.path)));

    let mut stamp_paths: BTreeSet<PathBuf> = active_dirs;
    for item in &items {
        stamp_paths.insert(item.path.clone());
    }
    let stamps = stamp_paths
        .iter()
        .map(|p| node_stamp(p))
        .chain(repo_markers.iter().map(|p| git_path_stamp(p)))
        .collect();
    Ok(VisibilityState {
        inputs: items,
        stamps,
        embedded_repositories: embedded_repos.into_iter().collect(),
        repository_markers: repo_markers.into_iter().collect(),
    })
}

fn valid_git_directory_marker(target: &Path, marker: &Path) -> bool {
    let Some(marker_str) = marker.to_str() else {
        return false;
    };
    run_git(
        target,
        &["rev-parse", "--resolve-git-dir", marker_str],
        None,
        false,
        None,
        false,
    )
    .is_ok_and(|out| out.status.success())
}

fn validate_embedded_repository_entries(
    target: &Path,
    entries: &[SurfaceEntry],
    repository_markers: &[PathBuf],
) -> Result<(), SafetyError> {
    let by_rel: BTreeMap<&Path, &SurfaceEntry> =
        entries.iter().map(|e| (e.rel.as_path(), e)).collect();
    let root_marker = target.join(".git");
    let mut boundaries = BTreeSet::new();
    for marker in repository_markers {
        if *marker != root_marker
            && valid_git_directory_marker(target, marker)
            && let Some(parent) = marker.parent()
            && let Ok(rel) = parent.strip_prefix(target)
        {
            boundaries.insert(rel.to_path_buf());
        }
    }
    for boundary in &boundaries {
        let Some(entry) = by_rel.get(boundary.as_path()) else {
            return Err(SafetyError::Violation {
                detail: format!(
                    "embedded repository record changed during capture: {}",
                    boundary.display()
                ),
            });
        };
        if entry.worktree_kind != WorktreeKind::Directory {
            return Err(SafetyError::Violation {
                detail: format!(
                    "embedded repository record changed during capture: {}",
                    boundary.display()
                ),
            });
        }
        if entry.tracked && entry.index_kind != Some(IndexKind::Gitlink) {
            return Err(SafetyError::Violation {
                detail: format!(
                    "tracked non-gitlink contains repository marker: {}",
                    boundary.display()
                ),
            });
        }
        if by_rel
            .keys()
            .any(|other| *other != boundary.as_path() && other.starts_with(boundary))
        {
            return Err(SafetyError::Violation {
                detail: format!(
                    "Git enumerated descendants of embedded repository {}",
                    boundary.display()
                ),
            });
        }
    }
    for entry in entries {
        if !entry.tracked
            && entry.worktree_kind == WorktreeKind::Directory
            && !boundaries.contains(&entry.rel)
        {
            return Err(SafetyError::Violation {
                detail: format!(
                    "untracked directory record is not an embedded repository: {}",
                    entry.rel.display()
                ),
            });
        }
    }
    Ok(())
}

/// The files that Git lists, and its raw listing, which also has each staged mode and blob ID.
fn enumerate_entries(
    target: &Path,
    core_excludes: Option<&Path>,
) -> Result<(Vec<SurfaceEntry>, Vec<u8>), SafetyError> {
    let out = run_git(
        target,
        &[
            "ls-files",
            "-z",
            "-t",
            "--stage",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
        None,
        true,
        core_excludes,
        true,
    )?;
    let parsed = parse_ls_files(&out.stdout)?;
    let entries = parsed
        .into_iter()
        .map(|(rel, tracked, index_kind)| {
            let wk = worktree_kind(target, &rel);
            SurfaceEntry {
                rel,
                tracked,
                index_kind,
                worktree_kind: wk,
            }
        })
        .collect();
    Ok((entries, out.stdout))
}

/// Read the repository twice. The inner `Err` names what changed between the two reads.
fn capture_candidate(
    target: &Path,
    between_reads: &mut dyn FnMut(),
) -> Result<Result<SurfaceSnapshot, &'static str>, SafetyError> {
    let config_before = config_source_state(target)?;
    let core_excludes_before = if config_before.has_core_excludes {
        core_excludes_path(target)?
    } else {
        None
    };
    let (entries_before, listing_before) =
        enumerate_entries(target, core_excludes_before.as_deref())?;
    let visibility_before = visibility_inputs(
        target,
        &entries_before,
        core_excludes_before.as_deref(),
        &config_before.info_exclude,
    )?;
    between_reads();
    let (entries, listing) = enumerate_entries(target, core_excludes_before.as_deref())?;
    let core_excludes_after = if config_before.has_core_excludes {
        core_excludes_path(target)?
    } else {
        None
    };
    let visibility_after = visibility_inputs(
        target,
        &entries,
        core_excludes_after.as_deref(),
        &config_before.info_exclude,
    )?;
    validate_embedded_repository_entries(target, &entries, &visibility_after.repository_markers)?;
    let config_after = config_source_state(target)?;

    if config_before != config_after || core_excludes_before != core_excludes_after {
        return Ok(Err("the Git settings or HEAD"));
    }
    if entries_before != entries || listing_before != listing {
        return Ok(Err("the list of files or their staged content"));
    }
    if visibility_before != visibility_after {
        return Ok(Err("the ignore rules or the folders they apply to"));
    }

    let config_inputs = config_after
        .sources
        .into_iter()
        .map(|s| GitConfigInput {
            path: s.path,
            kind: s.kind,
            sha256: s.sha256,
        })
        .collect();
    Ok(Ok(SurfaceSnapshot {
        entries,
        visibility_inputs: visibility_after.inputs,
        git_config_inputs: config_inputs,
        git_config_effective_sha256: config_after.effective_sha256,
        git_config_include_paths: config_after.include_paths,
    }))
}

/// Capture two equal surface snapshots back-to-back or refuse a target that keeps changing.
pub fn capture_surface_snapshot(target: &Path) -> Result<SurfaceSnapshot, SafetyError> {
    capture_with(target, &mut || {})
}

/// Never read again after a real change: the caller checked for uncommitted work only once, before
/// this, so a second try could accept a file that appeared since then.
fn capture_with(
    target: &Path,
    between_reads: &mut dyn FnMut(),
) -> Result<SurfaceSnapshot, SafetyError> {
    let abs = resolve_path_non_strict(target)?;
    let snapshot =
        capture_candidate(&abs, between_reads)?.map_err(|changed| SafetyError::Violation {
            detail: format!(
                "{changed} changed while press read the repository. Another program may be using \
                 it, such as a Git hook; try again when it has finished"
            ),
        })?;
    tracing::debug!(
        target_dir = %abs.display(),
        entries = snapshot.entries.len(),
        "listed the files Git can see"
    );
    Ok(snapshot)
}

/// Every Git-listed relative path, including tracked missing entries.
#[must_use]
pub fn listed_paths(snapshot: &SurfaceSnapshot) -> Vec<PathBuf> {
    snapshot.entries.iter().map(|e| e.rel.clone()).collect()
}

/// Every tracked index path in canonical POSIX form.
#[must_use]
pub fn tracked_path_strings(snapshot: &SurfaceSnapshot) -> BTreeSet<String> {
    snapshot
        .entries
        .iter()
        .filter(|e| e.tracked)
        .map(SurfaceEntry::rel_posix)
        .collect()
}

/// Files that a declared rule may write. They must be tracked if `committed`; otherwise it is enough
/// that Git does not ignore them.
#[cfg(feature = "config")]
pub(super) fn rule_file_paths(
    target: &Path,
    snapshot: Option<&SurfaceSnapshot>,
    committed: bool,
) -> Result<BTreeSet<String>, SafetyError> {
    let owned;
    let snapshot = match snapshot {
        Some(existing) => existing,
        None => {
            owned = capture_surface_snapshot(target)?;
            &owned
        }
    };
    Ok(snapshot
        .entries
        .iter()
        .filter(|e| e.tracked || !committed)
        .map(SurfaceEntry::rel_posix)
        .collect())
}

/// Every gitlink index path, regardless of checkout state.
#[must_use]
pub fn gitlink_path_strings(snapshot: &SurfaceSnapshot) -> BTreeSet<String> {
    snapshot
        .entries
        .iter()
        .filter(|e| e.index_kind == Some(IndexKind::Gitlink))
        .map(SurfaceEntry::rel_posix)
        .collect()
}

/// Recover the pinned `core.excludesFile` path from a snapshot's visibility inputs.
#[must_use]
pub fn core_excludes_from_snapshot(snapshot: &SurfaceSnapshot) -> Option<&Path> {
    snapshot
        .visibility_inputs
        .iter()
        .find(|v| v.origin == VisibilityOrigin::CoreExcludesFile)
        .map(|v| v.path.as_path())
}

/// The ignore rules that the repository keeps outside its worktree, in the order Git applies them.
///
/// They come from the configured `core.excludesFile` and from `info/exclude`, which a linked worktree
/// shares with its main checkout.
#[cfg(feature = "config")]
pub(super) fn repository_ignore_rules(snapshot: &SurfaceSnapshot) -> Result<Vec<u8>, SafetyError> {
    let info_exclude = snapshot
        .visibility_inputs
        .iter()
        .find(|v| v.origin == VisibilityOrigin::InfoExclude)
        .map(|v| v.path.as_path());
    let files = [core_excludes_from_snapshot(snapshot), info_exclude];
    let mut rules = Vec::new();
    for path in files.into_iter().flatten().filter(|path| path.is_file()) {
        rules.extend(read_regular_nofollow(path)?);
        rules.push(b'\n');
    }
    Ok(rules)
}

// Directory exclusions carry a trailing slash so siblings with a shared prefix remain visible.
fn covers_path(paths: &BTreeSet<String>, posix: &str) -> bool {
    paths.contains(posix)
        || posix
            .match_indices('/')
            .any(|(i, _)| paths.contains(&posix[..=i]))
}

fn is_entry_excluded(
    entry: &SurfaceEntry,
    exclude_files: &BTreeSet<String>,
    exclude_dirs: &BTreeSet<String>,
    root_control: &BTreeSet<String>,
) -> bool {
    let posix = entry.rel_posix();
    if root_control.contains(&posix) || covers_path(exclude_files, &posix) {
        return true;
    }
    entry.rel.components().any(|c| {
        c.as_os_str()
            .to_str()
            .is_some_and(|s| exclude_dirs.contains(s))
    })
}

/// Every present worktree entry plus every gitlink placeholder.
#[must_use]
pub fn select_copy_entries(snapshot: &SurfaceSnapshot) -> Vec<SurfaceEntry> {
    snapshot
        .entries
        .iter()
        .filter(|e| {
            e.index_kind == Some(IndexKind::Gitlink) || e.worktree_kind != WorktreeKind::Missing
        })
        .cloned()
        .collect()
}

/// Regular files eligible for conservative content rewriting.
#[must_use]
pub fn select_content_rewrite_entries(
    snapshot: &SurfaceSnapshot,
    exclude_files: &BTreeSet<String>,
    exclude_dirs: &BTreeSet<String>,
    root_control: &BTreeSet<String>,
) -> Vec<SurfaceEntry> {
    snapshot
        .entries
        .iter()
        .filter(|e| {
            e.worktree_kind == WorktreeKind::File
                && !is_entry_excluded(e, exclude_files, exclude_dirs, root_control)
        })
        .cloned()
        .collect()
}

/// Rewrite-eligible regular files and symlink leaves, never gitlinks.
#[must_use]
pub fn select_rename_entries(
    snapshot: &SurfaceSnapshot,
    exclude_files: &BTreeSet<String>,
    exclude_dirs: &BTreeSet<String>,
    root_control: &BTreeSet<String>,
) -> Vec<SurfaceEntry> {
    snapshot
        .entries
        .iter()
        .filter(|e| {
            e.index_kind != Some(IndexKind::Gitlink)
                && matches!(e.worktree_kind, WorktreeKind::File | WorktreeKind::Symlink)
                && !is_entry_excluded(e, exclude_files, exclude_dirs, root_control)
        })
        .cloned()
        .collect()
}

/// Doctor coverage: built-in exclusions plus committed `verify_ignore` components.
#[must_use]
pub fn select_inline_doctor_entries(
    snapshot: &SurfaceSnapshot,
    built_in_exclude_files: &BTreeSet<String>,
    built_in_exclude_dirs: &BTreeSet<String>,
    verify_ignore: &BTreeSet<String>,
    root_control: &BTreeSet<String>,
) -> Vec<SurfaceEntry> {
    let excluded_dirs: BTreeSet<String> = built_in_exclude_dirs
        .union(verify_ignore)
        .cloned()
        .collect();
    snapshot
        .entries
        .iter()
        .filter(|e| !is_entry_excluded(e, built_in_exclude_files, &excluded_dirs, root_control))
        .cloned()
        .collect()
}

/// Standalone verifier coverage over all kinds not exempted by control/exempt/`verify_ignore`.
#[must_use]
pub fn select_verifier_entries(
    snapshot: &SurfaceSnapshot,
    verify_ignore: &BTreeSet<String>,
    root_control: &BTreeSet<String>,
    exempt_paths: &BTreeSet<String>,
) -> Vec<SurfaceEntry> {
    snapshot
        .entries
        .iter()
        .filter(|e| {
            let posix = e.rel_posix();
            !root_control.contains(&posix)
                && !covers_path(exempt_paths, &posix)
                && !e.rel.components().any(|c| {
                    c.as_os_str()
                        .to_str()
                        .is_some_and(|s| verify_ignore.contains(s))
                })
        })
        .cloned()
        .collect()
}

/// Every Git-listed symlink leaf, without following its target.
#[must_use]
pub fn select_symlink_entries(snapshot: &SurfaceSnapshot) -> Vec<SurfaceEntry> {
    snapshot
        .entries
        .iter()
        .filter(|e| e.worktree_kind == WorktreeKind::Symlink)
        .cloned()
        .collect()
}

/// Collect `(path, where, text)` rows across the path, symlink, and UTF-8 content rewrite surface.
pub fn rewrite_surface_texts(
    target: &Path,
    exclude_files: &BTreeSet<String>,
    exclude_dirs: &BTreeSet<String>,
    root_control: &BTreeSet<String>,
    skip_paths: &BTreeSet<String>,
) -> Result<Vec<(String, String, String)>, SafetyError> {
    rewrite_surface_texts_with_snapshot(
        target,
        exclude_files,
        exclude_dirs,
        root_control,
        skip_paths,
        None,
    )
}

/// Snapshot-reusing, parallelized variant of [`rewrite_surface_texts`].
pub(crate) fn rewrite_surface_texts_with_snapshot(
    target: &Path,
    exclude_files: &BTreeSet<String>,
    exclude_dirs: &BTreeSet<String>,
    root_control: &BTreeSet<String>,
    skip_paths: &BTreeSet<String>,
    snapshot: Option<&SurfaceSnapshot>,
) -> Result<Vec<(String, String, String)>, SafetyError> {
    let owned_snapshot;
    let snapshot = match snapshot {
        Some(existing) => existing,
        None => {
            owned_snapshot = capture_surface_snapshot(target)?;
            &owned_snapshot
        }
    };
    let cache = super::safety::DirFdCache::open(target)?;
    let mut rows = Vec::new();
    for entry in select_rename_entries(snapshot, exclude_files, exclude_dirs, root_control) {
        let posix = entry.rel_posix();
        if skip_paths.contains(&posix) {
            continue;
        }
        rows.push((posix.clone(), "path".to_owned(), posix.clone()));
        if entry.worktree_kind == WorktreeKind::Symlink {
            rows.push((
                posix,
                "symlink".to_owned(),
                cache.readlink_nofollow(&entry.rel)?,
            ));
        }
    }
    let content_entries: Vec<(String, PathBuf)> =
        select_content_rewrite_entries(snapshot, exclude_files, exclude_dirs, root_control)
            .into_iter()
            .filter_map(|entry| {
                let posix = entry.rel_posix();
                (!skip_paths.contains(&posix)).then_some((posix, entry.rel))
            })
            .collect();

    let read_chunk =
        |chunk: &[(String, PathBuf)]| -> Result<Vec<(String, String, String)>, SafetyError> {
            let mut local = Vec::with_capacity(chunk.len());
            for (posix, rel) in chunk {
                let bytes = cache.read_regular_nofollow(rel)?;
                if let Ok(text) = String::from_utf8(bytes) {
                    local.push((posix.clone(), "content".to_owned(), text));
                }
            }
            Ok(local)
        };
    let workers = super::safety::parallel_worker_count(content_entries.len());
    if workers <= 1 {
        rows.extend(read_chunk(&content_entries)?);
    } else {
        type RewriteChunkResult = Result<Vec<(String, String, String)>, SafetyError>;
        let chunk_size = content_entries.len().div_ceil(workers);
        let results: Vec<RewriteChunkResult> = std::thread::scope(|scope| {
            let handles: Vec<_> = content_entries
                .chunks(chunk_size)
                .map(|chunk| scope.spawn(move || read_chunk(chunk)))
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join().unwrap_or_else(|_| {
                        Err(SafetyError::Violation {
                            detail: "rewrite_surface_texts worker panicked".to_owned(),
                        })
                    })
                })
                .collect()
        });
        for res in results {
            rows.extend(res?);
        }
    }
    Ok(rows)
}

// Keep `path_to_os_bytes` referenced cleanly on Unix.
#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    #[cfg(unix)]
    use std::ffi::OsStr;
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use tempfile::TempDir;

    #[cfg(unix)]
    use super::path_to_os_bytes;
    use super::{
        IndexKind, SurfaceEntry, VisibilityOrigin, WorktreeKind, capture_surface_snapshot,
        core_excludes_from_snapshot, gitlink_path_strings, listed_paths, parse_ls_files,
        rewrite_surface_texts, select_content_rewrite_entries, select_copy_entries,
        select_inline_doctor_entries, select_rename_entries, select_symlink_entries,
        select_verifier_entries, tracked_path_strings,
    };
    use crate::rebrand::safety::{
        create_symlink_auto, git_hardening_args, resolve_target_path, scrubbed_git_env,
    };

    fn canonical_tempdir() -> (TempDir, PathBuf) {
        let td = TempDir::new().expect("create tempdir");
        let path = resolve_target_path(Path::new("."), td.path());
        (td, path)
    }

    fn git(repo: &Path, args: &[&str]) -> String {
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
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn init_repo(dir: &Path) {
        fs::create_dir_all(dir).expect("mkdir repo");
        git(dir, &["init", "-q", "-b", "main"]);
        git(dir, &["config", "user.name", "Test"]);
        git(dir, &["config", "user.email", "test@example.com"]);
        fs::write(dir.join(".gitignore"), "ignored.txt\n").expect("write .gitignore");
        fs::write(dir.join("README.md"), "# Demo\n").expect("write README");
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", "init"]);
    }

    #[test]
    fn parse_ls_files_handles_combined_non_utf8_embedded_and_refusals() {
        let mut raw = Vec::new();
        #[cfg(unix)]
        raw.extend_from_slice(b"? visible\xff.txt\0");
        #[cfg(not(unix))]
        raw.extend_from_slice(b"? visible.txt\0");
        raw.extend_from_slice(b"? nested/\0");
        raw.extend_from_slice(b"H 100644 ");
        raw.extend_from_slice(&[b'0'; 40]);
        raw.extend_from_slice(b" 0\ttracked.txt\0");
        raw.extend_from_slice(b"H 120000 ");
        raw.extend_from_slice(&[b'1'; 40]);
        raw.extend_from_slice(b" 0\tlinked\0");
        raw.extend_from_slice(b"H 160000 ");
        raw.extend_from_slice(&[b'2'; 40]);
        raw.extend_from_slice(b" 0\tsub\0");

        let parsed = parse_ls_files(&raw).expect("parse ls-files");
        assert_eq!(parsed.len(), 5);
        #[cfg(unix)]
        assert!(
            parsed.iter().any(|(p, t, k)| {
                path_to_os_bytes(p) == b"visible\xff.txt" && !*t && k.is_none()
            })
        );
        #[cfg(not(unix))]
        {
            assert!(
                parsed
                    .iter()
                    .any(|(p, t, k)| p == Path::new("visible.txt") && !*t && k.is_none())
            );
            assert!(parse_ls_files(b"? visible\xff.txt\0").is_err());
        }
        assert!(
            parsed
                .iter()
                .any(|(p, t, k)| p == Path::new("nested") && !*t && k.is_none())
        );
        assert!(
            parsed
                .iter()
                .any(|(p, t, k)| p == Path::new("linked") && *t && *k == Some(IndexKind::Symlink))
        );
        assert!(
            parsed
                .iter()
                .any(|(p, t, k)| p == Path::new("sub") && *t && *k == Some(IndexKind::Gitlink))
        );

        // Unmerged stage, unsafe paths, duplicate paths, malformed records refused.
        let unmerged = format!("M 100644 {} 2\tconflicted.txt\0", "0".repeat(40));
        assert!(
            parse_ls_files(unmerged.as_bytes()).is_err(),
            "unmerged refused"
        );
        assert!(
            parse_ls_files(b"? ../outside\0").is_err(),
            "traversal refused"
        );
        assert!(parse_ls_files(b"? .GIT/config\0").is_err(), ".git refused");
        assert!(
            parse_ls_files(b"? dup.txt\0? dup.txt\0").is_err(),
            "duplicate refused"
        );
        assert!(parse_ls_files(b"bad\0").is_err(), "malformed refused");
    }

    #[test]
    fn snapshot_classifies_tracked_untracked_symlinks_gitlinks_excludes_and_selectors() {
        let (_td, base) = canonical_tempdir();
        let repo = base.join("repo");
        init_repo(&repo);

        // Visible untracked, ignored untracked, tracked missing, symlink, gitlink, embedded repo.
        fs::write(repo.join("visible.txt"), "visible\n").expect("write visible");
        fs::write(repo.join("ignored.txt"), "ignored\n").expect("write ignored");
        fs::write(repo.join("deleted.txt"), "gone\n").expect("write deleted");
        create_symlink_auto("README.md", &repo.join("linked"), false).expect("symlink");
        git(&repo, &["add", "deleted.txt", "linked"]);
        git(&repo, &["commit", "-q", "-m", "add tracked"]);
        fs::remove_file(repo.join("deleted.txt")).expect("unlink deleted");

        // Add an uninitialized gitlink to the index.
        let inner = base.join("inner");
        init_repo(&inner);
        let head = git(&inner, &["rev-parse", "HEAD"]);
        let cacheinfo = format!("160000,{},sub", head.trim());
        git(&repo, &["update-index", "--add", "--cacheinfo", &cacheinfo]);

        // Add an untracked embedded repo.
        let embedded = repo.join("embedded");
        init_repo(&embedded);

        // Configure local core.excludesFile and info/exclude and include.path.
        fs::write(repo.join(".git/info/exclude"), "info-secret.txt\n").expect("info exclude");
        fs::create_dir_all(repo.join("config")).expect("mkdir config");
        let excludes = repo.join("config/ignore");
        fs::write(&excludes, "core-hidden.txt\n").expect("write excludes");
        fs::write(repo.join("core-hidden.txt"), "hidden\n").expect("write core-hidden");
        git(
            &repo,
            &["config", "--local", "core.excludesFile", "config/ignore"],
        );
        let extra_cfg = base.join("extra.gitconfig");
        fs::write(&extra_cfg, "[probe]\n\tkey = value\n").expect("write extra cfg");
        git(
            &repo,
            &[
                "config",
                "--local",
                "include.path",
                &extra_cfg.to_string_lossy(),
            ],
        );

        let snap = capture_surface_snapshot(&repo).expect("capture snapshot");
        let by_rel: BTreeMap<String, &SurfaceEntry> =
            snap.entries.iter().map(|e| (e.rel_posix(), e)).collect();

        assert_eq!(by_rel["README.md"].worktree_kind, WorktreeKind::File);
        assert!(by_rel["README.md"].tracked);
        assert!(!by_rel["visible.txt"].tracked);
        assert!(!by_rel.contains_key("ignored.txt"));
        assert!(!by_rel.contains_key("core-hidden.txt"));
        assert_eq!(by_rel["deleted.txt"].worktree_kind, WorktreeKind::Missing);
        assert_eq!(by_rel["linked"].index_kind, Some(IndexKind::Symlink));
        assert_eq!(by_rel["linked"].worktree_kind, WorktreeKind::Symlink);
        assert_eq!(by_rel["sub"].index_kind, Some(IndexKind::Gitlink));
        assert_eq!(by_rel["sub"].worktree_kind, WorktreeKind::Missing);
        assert_eq!(by_rel["embedded"].worktree_kind, WorktreeKind::Directory);
        assert!(!by_rel["embedded"].tracked);

        assert_eq!(core_excludes_from_snapshot(&snap), Some(excludes.as_path()));
        assert!(
            snap.visibility_inputs
                .iter()
                .any(|v| v.origin == VisibilityOrigin::Gitignore)
        );
        assert!(
            snap.visibility_inputs
                .iter()
                .any(|v| v.origin == VisibilityOrigin::InfoExclude)
        );
        assert!(snap.git_config_include_paths.contains(&extra_cfg));
        assert!(snap.git_config_inputs.iter().any(|c| c.path == extra_cfg));
        assert!(!snap.git_config_effective_sha256.is_empty());

        assert!(listed_paths(&snap).contains(&PathBuf::from("deleted.txt")));
        assert!(tracked_path_strings(&snap).contains("README.md"));
        assert!(gitlink_path_strings(&snap).contains("sub"));
        assert_eq!(select_symlink_entries(&snap).len(), 1);
        assert!(
            select_copy_entries(&snap)
                .iter()
                .any(|e| e.rel == Path::new("sub"))
        );
        assert!(
            !select_copy_entries(&snap)
                .iter()
                .any(|e| e.rel == Path::new("deleted.txt"))
        );

        let empty = BTreeSet::new();
        let excl_files = BTreeSet::from(["README.md".to_owned()]);
        let verify_ign = BTreeSet::from(["config".to_owned()]);
        let content = select_content_rewrite_entries(&snap, &excl_files, &empty, &empty);
        assert!(!content.iter().any(|e| e.rel == Path::new("README.md")));
        assert!(content.iter().any(|e| e.rel == Path::new("visible.txt")));
        let renames = select_rename_entries(&snap, &excl_files, &empty, &empty);
        assert!(renames.iter().any(|e| e.rel == Path::new("linked")));
        assert!(!renames.iter().any(|e| e.rel == Path::new("sub")));
        let doctor = select_inline_doctor_entries(&snap, &excl_files, &empty, &verify_ign, &empty);
        assert!(!doctor.iter().any(|e| e.rel_posix().starts_with("config/")));
        let verifier = select_verifier_entries(&snap, &verify_ign, &empty, &excl_files);
        assert!(!verifier.iter().any(|e| e.rel == Path::new("README.md")));

        let rows = rewrite_surface_texts(&repo, &excl_files, &empty, &empty, &empty)
            .expect("rewrite surface texts");
        assert!(
            rows.iter()
                .any(|(p, w, t)| p == "linked" && w == "symlink" && t == "README.md")
        );
        assert!(
            rows.iter()
                .any(|(p, w, t)| p == "visible.txt" && w == "content" && t == "visible\n")
        );
        assert!(!rows.is_empty());

        // Non-UTF-8 filename preservation check via OsStrExt.
        #[cfg(unix)]
        assert_eq!(OsStr::from_bytes(b"a\\b").as_bytes(), b"a\\b");
    }

    #[test]
    fn edge_cases_worktree_visibility_includes_split_index_and_errors() {
        let (_td, base) = canonical_tempdir();
        let repo = base.join("edge");
        init_repo(&repo);

        // Additional parse_ls_files refusals.
        let bad_mode = format!("H 040000 {} 0\tdir\0", "0".repeat(40));
        assert!(parse_ls_files(bad_mode.as_bytes()).is_err());
        assert!(parse_ls_files(b"H 100644 no_tab\0").is_err());
        assert!(parse_ls_files(b"H 100644\ttoo_few\0").is_err());
        assert!(parse_ls_files(b"H \xff 0 0\tbad_mode\0").is_err());
        assert!(parse_ls_files(b"H 100644 0 \xff\tbad_stage\0").is_err());
        assert!(parse_ls_files(b"H 100644 0 x\tnon_num_stage\0").is_err());
        assert!(parse_ls_files(b"? /abs\0").is_err());
        assert!(parse_ls_files(b"? \0").is_err());

        // Exercise unset core.excludesFile -> None, /dev/null -> None, and split index!
        let snap_no_excludes = capture_surface_snapshot(&repo).expect("no excludes");
        assert_eq!(core_excludes_from_snapshot(&snap_no_excludes), None);

        git(
            &repo,
            &["config", "--local", "core.excludesFile", "/dev/null"],
        );
        let snap_devnull = capture_surface_snapshot(&repo).expect("devnull excludes");
        assert_eq!(core_excludes_from_snapshot(&snap_devnull), None);
        git(
            &repo,
            &["config", "--local", "--unset", "core.excludesFile"],
        );

        // Ignored nested dir, symlinked .gitignore, missing tracked .gitignore, bogus nested .git file,
        // binary non-UTF-8 file, and split-index (`--split-index`) for shared_index_stamp!
        fs::write(repo.join(".gitignore"), "ignored_dir/\n").expect("write .gitignore");
        fs::create_dir_all(repo.join("ignored_dir/deep")).expect("mkdir ignored_dir");
        fs::write(repo.join("ignored_dir/deep/.gitignore"), "*\n")
            .expect("write ignored .gitignore");
        fs::create_dir_all(repo.join("sub_link")).expect("mkdir sub_link");
        create_symlink_auto("target_ignore", &repo.join("sub_link/.gitignore"), false)
            .expect("symlink .gitignore");
        fs::create_dir_all(repo.join("sub_missing")).expect("mkdir sub_missing");
        fs::write(repo.join("sub_missing/.gitignore"), "*.tmp\n")
            .expect("write sub_missing .gitignore");
        fs::create_dir_all(repo.join("fake_repo")).expect("mkdir fake_repo");
        fs::write(repo.join("fake_repo/.git"), "not a valid gitdir pointer\n").expect("fake .git");
        fs::write(repo.join("fake_repo/keep.txt"), "ok\n").expect("keep");
        fs::write(repo.join("bin.dat"), b"\xff\xfe\x00\x01").expect("binary");
        git(
            &repo,
            &[
                "add",
                "sub_missing/.gitignore",
                "fake_repo/keep.txt",
                "bin.dat",
            ],
        );
        git(&repo, &["commit", "-q", "-m", "edge fixtures"]);
        fs::remove_file(repo.join("sub_missing/.gitignore")).expect("remove tracked .gitignore");
        git(&repo, &["update-index", "--split-index"]);

        // Relative include.path, inactive includeIf, and %(prefix)/... include.
        let rel_inc = repo.join(".git/rel-inc.cfg");
        fs::write(&rel_inc, "[demo]\n\ta = 1\n").expect("write rel inc");
        let absent_inc = base.join("missing/inactive.cfg");
        git(
            &repo,
            &["config", "--local", "--add", "include.path", "rel-inc.cfg"],
        );
        git(
            &repo,
            &[
                "config",
                "--local",
                "--add",
                "includeIf.onbranch:other-branch.path",
                &absent_inc.to_string_lossy(),
            ],
        );
        git(
            &repo,
            &[
                "config",
                "--local",
                "--add",
                "include.path",
                "%(prefix)/etc/nonexistent-press-test",
            ],
        );

        let snap = capture_surface_snapshot(&repo).expect("edge snapshot");
        assert!(snap.visibility_inputs.iter().any(|v| {
            v.origin == VisibilityOrigin::Gitignore
                && v.kind == WorktreeKind::Symlink
                && v.link_text.as_deref() == Some("target_ignore")
        }));
        assert!(snap.visibility_inputs.iter().any(|v| {
            v.origin == VisibilityOrigin::Gitignore && v.kind == WorktreeKind::Missing
        }));
        assert!(snap.git_config_include_paths.contains(&rel_inc));
        assert!(snap.git_config_include_paths.contains(&absent_inc));

        // rewrite_surface_texts skips binary non-UTF-8 files and respects skip_paths.
        let empty = BTreeSet::new();
        let skip = BTreeSet::from(["README.md".to_owned()]);
        let rows =
            rewrite_surface_texts(&repo, &empty, &empty, &empty, &skip).expect("surface rows");
        assert!(!rows.iter().any(|(p, _, _)| p == "README.md"));
        assert!(
            !rows
                .iter()
                .any(|(p, w, _)| p == "bin.dat" && w == "content")
        );

        // Direct checks of worktree_kind, resolve_config_include_path, fingerprint_visibility,
        // config_source_stamp, real_directory_chain, and validate_embedded_repository_entries.
        let real_dir = base.join("real_dir");
        fs::create_dir_all(&real_dir).expect("mkdir real_dir");
        create_symlink_auto(&real_dir, &repo.join("sym_dir"), true).expect("symlink sym_dir");
        assert_eq!(
            super::worktree_kind(&repo, Path::new("sym_dir/child")),
            WorktreeKind::Other
        );
        assert_eq!(
            super::worktree_kind(&repo, Path::new("no_such_dir/child")),
            WorktreeKind::Missing
        );
        #[cfg(unix)]
        {
            let fifo = repo.join("pipe_node");
            let fifo_status = Command::new("mkfifo").arg(&fifo).status().expect("mkfifo");
            assert!(fifo_status.success());
            assert_eq!(
                super::worktree_kind(&repo, Path::new("pipe_node")),
                WorktreeKind::Other
            );
            assert_eq!(super::node_stamp(&fifo).kind, WorktreeKind::Other);
            assert_eq!(
                super::fingerprint_visibility(VisibilityOrigin::Gitignore, &fifo)
                    .expect("fifo")
                    .kind,
                WorktreeKind::Other
            );
        }
        assert_eq!(
            super::node_stamp(&repo.join("sub_link/.gitignore")).kind,
            WorktreeKind::Symlink
        );
        assert_eq!(
            super::node_stamp(&repo.join("missing-node")).kind,
            WorktreeKind::Missing
        );

        // resolve_config_include_path branches (`%(prefix)`, `%(unknown)`, `~`, `~/sub`).
        let cfg_origin = repo.join(".git/config");
        assert!(super::resolve_config_include_path("%(prefix)", &cfg_origin, &repo).is_ok());
        assert!(super::resolve_config_include_path("%(unknown)/x", &cfg_origin, &repo).is_err());
        assert!(super::resolve_config_include_path("~/x", &cfg_origin, &repo).is_ok());
        assert!(super::resolve_config_include_path("~", &cfg_origin, &repo).is_ok());

        // fingerprint_visibility branches: dir, missing parent, symlink ancestor, symlink info/exclude.
        let dir_ignore = base.join("dir_ignore");
        fs::create_dir_all(&dir_ignore).expect("mkdir");
        assert_eq!(
            super::fingerprint_visibility(VisibilityOrigin::Gitignore, &dir_ignore)
                .expect("dir")
                .kind,
            WorktreeKind::Directory
        );
        assert_eq!(
            super::fingerprint_visibility(VisibilityOrigin::Gitignore, &base.join("no_parent/x"))
                .expect("missing parent")
                .kind,
            WorktreeKind::Missing
        );
        assert!(
            super::fingerprint_visibility(
                VisibilityOrigin::InfoExclude,
                &repo.join("sub_link/.gitignore")
            )
            .is_err()
        );
        assert!(
            super::fingerprint_visibility(VisibilityOrigin::Gitignore, &repo.join("sym_dir/child"))
                .is_err()
        );
        assert!(
            super::fingerprint_visibility(
                VisibilityOrigin::Gitignore,
                &repo.join("README.md/child")
            )
            .is_err()
        );

        // config_source_stamp & nearest_real_parent & real_directory_chain error branches.
        assert_eq!(
            super::config_source_stamp(&base.join("absent.cfg"))
                .expect("missing cfg")
                .kind,
            WorktreeKind::Missing
        );
        assert!(super::config_source_stamp(&dir_ignore).is_err());
        assert!(super::nearest_real_parent(&repo.join("sym_dir/sub/cfg")).is_err());
        assert!(super::real_directory_chain(&repo, Path::new("README.md")).is_err());
        assert!(super::real_directory_chain(&repo, Path::new("does_not_exist")).is_err());

        // validate_embedded_repository_entries error branches.
        let emb = repo.join("emb");
        init_repo(&emb);
        let marker = emb.join(".git");
        assert!(
            super::validate_embedded_repository_entries(&repo, &[], std::slice::from_ref(&marker))
                .is_err()
        );
        let bad_kind = vec![SurfaceEntry {
            rel: PathBuf::from("emb"),
            tracked: false,
            index_kind: None,
            worktree_kind: WorktreeKind::File,
        }];
        assert!(
            super::validate_embedded_repository_entries(
                &repo,
                &bad_kind,
                std::slice::from_ref(&marker)
            )
            .is_err()
        );
        let tracked_non_gitlink = vec![SurfaceEntry {
            rel: PathBuf::from("emb"),
            tracked: true,
            index_kind: Some(IndexKind::File),
            worktree_kind: WorktreeKind::Directory,
        }];
        assert!(
            super::validate_embedded_repository_entries(
                &repo,
                &tracked_non_gitlink,
                std::slice::from_ref(&marker)
            )
            .is_err()
        );
        let with_descendant = vec![
            SurfaceEntry {
                rel: PathBuf::from("emb"),
                tracked: false,
                index_kind: None,
                worktree_kind: WorktreeKind::Directory,
            },
            SurfaceEntry {
                rel: PathBuf::from("emb/a.txt"),
                tracked: false,
                index_kind: None,
                worktree_kind: WorktreeKind::File,
            },
        ];
        assert!(
            super::validate_embedded_repository_entries(
                &repo,
                &with_descendant,
                std::slice::from_ref(&marker)
            )
            .is_err()
        );
        let bogus_untracked_dir = vec![SurfaceEntry {
            rel: PathBuf::from("not_a_repo"),
            tracked: false,
            index_kind: None,
            worktree_kind: WorktreeKind::Directory,
        }];
        assert!(
            super::validate_embedded_repository_entries(&repo, &bogus_untracked_dir, &[]).is_err()
        );
        // run_git non-zero failure with check=true.
        assert!(
            super::run_git(
                &repo,
                &["rev-parse", "--verify", "no-such-ref"],
                None,
                false,
                None,
                true
            )
            .is_err()
        );
    }

    /// Capture `repo` while `change` runs between the two reads.
    fn capture_during(
        repo: &Path,
        mut change: impl FnMut(),
    ) -> Result<super::SurfaceSnapshot, String> {
        super::capture_with(repo, &mut change).map_err(|err| err.to_string())
    }

    fn assert_refused(result: Result<super::SurfaceSnapshot, String>, changed: &str) {
        let message = result.expect_err(changed);
        assert!(message.contains(changed), "{message}");
        assert!(message.contains("try again"), "{message}");
    }

    /// A Git command in another hook does all of this without changing what Git lists (#68).
    #[test]
    fn capture_ignores_git_activity_that_changes_nothing() {
        let (_td, base) = canonical_tempdir();
        let repo = base.join("repo");
        init_repo(&repo);
        fs::write(repo.join(".git/extra.cfg"), "[demo]\n\ta = 1\n").expect("write include");
        git(&repo, &["config", "include.path", "extra.cfg"]);
        let linked = base.join("linked");
        let linked_arg = linked.to_string_lossy().into_owned();
        git(&repo, &["worktree", "add", "-q", &linked_arg]);

        for target in [&repo, &linked] {
            let result = capture_during(target, || {
                fs::write(repo.join(".git/probe.tmp"), "x").expect("write probe");
            });
            assert!(result.is_ok(), "new file in .git: {result:?}");

            let result = capture_during(target, || {
                let index = git(target, &["rev-parse", "--git-path", "index"]);
                let index = target.join(index.trim());
                let bytes = fs::read(&index).expect("read index");
                let copy = index.with_file_name("index.lock");
                fs::write(&copy, bytes).expect("write index.lock");
                fs::rename(&copy, &index).expect("replace index");
            });
            assert!(result.is_ok(), "index written again: {result:?}");
        }
    }

    /// The caller checked for uncommitted work before this, so a later file must not be accepted.
    #[test]
    fn capture_refuses_a_file_that_appears() {
        let (_td, base) = canonical_tempdir();
        let repo = base.join("repo");
        init_repo(&repo);
        let result = capture_during(&repo, || {
            fs::write(repo.join("notes.txt"), "mine\n").expect("write notes");
        });
        assert_refused(result, "list of files");
    }

    #[test]
    fn capture_refuses_a_change_to_only_the_staged_content_or_mode() {
        let (_td, base) = canonical_tempdir();
        let repo = base.join("repo");
        init_repo(&repo);
        fs::write(repo.join("staged.txt"), "one\n").expect("write staged");
        git(&repo, &["add", "staged.txt"]);
        let other = base.join("other.txt");
        fs::write(&other, "two\n").expect("write other");
        let blob = git(&repo, &["hash-object", "-w", &other.to_string_lossy()]);
        let entry = format!("100644,{},staged.txt", blob.trim());

        let result = capture_during(&repo, || {
            git(&repo, &["update-index", "--cacheinfo", &entry]);
        });
        assert_refused(result, "list of files");

        let result = capture_during(&repo, || {
            git(&repo, &["update-index", "--chmod=+x", "staged.txt"]);
        });
        assert_refused(result, "list of files");
    }

    #[test]
    fn capture_refuses_changed_settings_or_head() {
        let (_td, base) = canonical_tempdir();
        let repo = base.join("repo");
        init_repo(&repo);
        git(&repo, &["branch", "other"]);

        let result = capture_during(&repo, || {
            git(&repo, &["symbolic-ref", "HEAD", "refs/heads/other"]);
        });
        assert_refused(result, "Git settings or HEAD");

        let result = capture_during(&repo, || {
            git(&repo, &["config", "demo.value", "1"]);
        });
        assert_refused(result, "Git settings or HEAD");
    }

    /// Old Git versions could write `HEAD` as a symlink to the branch.
    #[cfg(unix)]
    #[test]
    fn capture_refuses_a_head_that_becomes_a_symlink() {
        let (_td, base) = canonical_tempdir();
        let repo = base.join("repo");
        init_repo(&repo);
        git(&repo, &["checkout", "-q", "--detach"]);
        let result = capture_during(&repo, || {
            fs::remove_file(repo.join(".git/HEAD")).expect("remove HEAD");
            create_symlink_auto("refs/heads/main", &repo.join(".git/HEAD"), false)
                .expect("symlink HEAD");
        });
        assert_refused(result, "Git settings or HEAD");
    }

    #[test]
    fn capture_refuses_a_replaced_git_folder() {
        let (_td, base) = canonical_tempdir();
        let repo = base.join("repo");
        init_repo(&repo);
        let spare = base.join("spare");
        git(&base, &["clone", "-q", "--no-hardlinks", "repo", "spare"]);
        fs::copy(repo.join(".git/config"), spare.join(".git/config")).expect("same config");
        let result = capture_during(&repo, || {
            fs::rename(repo.join(".git"), base.join("old-git")).expect("move .git away");
            fs::rename(spare.join(".git"), repo.join(".git")).expect("move other .git in");
        });
        assert!(result.is_err(), "{result:?}");
    }
}
