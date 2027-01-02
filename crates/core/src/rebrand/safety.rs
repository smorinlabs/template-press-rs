//! Safe-I/O primitives — the Defensive-Hardening foundation.
//!
//! Ported from `template_press.rebrand.safety` using `rustix::fs` on Unix for zero-`unsafe`
//! POSIX no-follow descriptor traversal (`openat`, `statat`, `fstat`, `readlinkat`, `fchmod`)
//! and atomic no-replace renames (`renameat2` on Linux, `renameatx_np` on macOS), and
//! `winapi-util` + `winsafe` on Windows for zero-`unsafe` handle-identity verification
//! (`GetFileInformationByHandle` + `FILE_FLAG_OPEN_REPARSE_POINT`) and atomic no-replace
//! renames (`MoveFileExW` without `MOVEFILE_REPLACE_EXISTING`).
//!
//! Overriding invariant: nothing is written, renamed, or deleted outside the intended root.

use std::collections::BTreeMap;
#[cfg(unix)]
use std::collections::HashMap;
use std::env;
#[cfg(unix)]
use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
#[cfg(unix)]
use std::sync::{Arc, RwLock};

#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};
#[cfg(windows)]
use std::os::windows::fs::{MetadataExt as WindowsMetadataExt, OpenOptionsExt};

#[cfg(unix)]
use rustix::fs::{AtFlags, CWD, FileType, Mode, OFlags, RenameFlags};
#[cfg(unix)]
use rustix::io::Errno;

use tempfile::Builder;
use thiserror::Error;

/// Platform null-device path (`/dev/null` on Unix, `NUL` on Windows).
#[cfg(windows)]
pub const DEVNULL: &str = "NUL";
/// Platform null-device path (`/dev/null` on Unix, `NUL` on Windows).
#[cfg(not(windows))]
pub const DEVNULL: &str = "/dev/null";

#[cfg(windows)]
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
#[cfg(windows)]
const FILE_ATTRIBUTE_DIRECTORY: u64 = 0x0000_0010;
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u64 = 0x0000_0400;

/// Cross-platform low-level filesystem node identity and metadata snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileIdentity {
    /// Volume or device identifier (`st_dev` on Unix, volume serial number on Windows).
    pub dev: u64,
    /// Inode or NTFS file index (`st_ino` on Unix, 64-bit file index on Windows).
    pub ino: u64,
    /// Hardlink count (`st_nlink` on Unix, `nNumberOfLinks` on Windows).
    pub nlink: u64,
    /// Platform mode bits (`st_mode` on Unix, Win32 file attributes on Windows).
    pub mode: u32,
    /// File size in bytes.
    pub size: u64,
    /// Modification time seconds since Unix epoch.
    pub mtime_sec: i64,
    /// Modification time sub-second nanoseconds.
    pub mtime_nsec: i64,
    /// Metadata-change (Unix `ctime`) or creation (Windows) timestamp in nanoseconds since epoch.
    pub ctime_ns: i128,
}

/// Maximum findings rendered inline by [`SafetyError::RenameClosureUnauthorized`].
const CLOSURE_FINDING_CAP: usize = 20;

/// Git environment variables stripped by [`scrubbed_git_env`] so ambient overrides cannot
/// redirect on-target Git operations.
pub const GIT_ENV_UNSET: &[&str] = &[
    "GIT_GLOB_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_LITERAL_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_COMMON_DIR",
    "GIT_EXEC_PATH",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_PARAMETERS",
];

/// Hardlink handling policy for [`safe_write`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HardlinkPolicy {
    /// Refuse targets whose `st_nlink > 1` (default for tracked/target files).
    RefuseHardlinks,
    /// Allow replacing a hardlinked target atomically with a new inode (control files / resets).
    AllowHardlinks,
}

/// Durability sync policy for atomic file writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsyncPolicy {
    /// Call `sync_all()` before atomic rename (default, required for real target writes).
    Sync,
    /// Skip `sync_all()` (only for ephemeral throwaway verification sandboxes).
    SkipSync,
}

/// Structured safety, containment, and safe-I/O error hierarchy.
#[non_exhaustive]
#[derive(Debug, Error)]
pub enum SafetyError {
    /// A relative path failed the [`SafeRelPath`] gate (G2 / G2+).
    #[error("unsafe relative path {path:?}: {detail}")]
    UnsafePath {
        /// Original raw path string.
        path: String,
        /// Explanation of which gate rejected the path.
        detail: String,
    },

    /// A sink would escape its root (symlink ancestor or resolves outside root).
    #[error("{detail}")]
    Containment {
        /// Containment violation detail.
        detail: String,
    },

    /// A tracked/target sink has `st_nlink > 1`.
    #[error("refusing to write hardlinked sink (st_nlink={nlink}): {}", path.display())]
    Hardlink {
        /// Path of the hardlinked file.
        path: PathBuf,
        /// Observed hardlink count.
        nlink: u64,
    },

    /// A no-follow read observed a non-regular leaf (symlink, directory, FIFO, socket, device).
    #[error("no-follow read source is not regular: {}", path.display())]
    NonRegularFile {
        /// Path of the non-regular file.
        path: PathBuf,
    },

    /// The host or target filesystem lacks atomic no-replace rename support.
    #[error("{detail}")]
    AtomicRenameUnavailable {
        /// Diagnostic message describing the missing capability.
        detail: String,
    },

    /// One rename-prefix closure walk carried unauthorized nodes (E2).
    #[error("{}", format_closure_unauthorized(source_prefix, findings, phase))]
    RenameClosureUnauthorized {
        /// Rename source prefix that would carry unauthorized nodes.
        source_prefix: String,
        /// `(kind, path)` findings (`"absent"` or `"empty-dir"`).
        findings: Vec<(String, String)>,
        /// Execution phase (`"plan"` or `"apply"`).
        phase: String,
    },

    /// Destination path already exists during a no-replace rename.
    #[error("rename destination already exists: {}", path.display())]
    FileExists {
        /// Existing destination path.
        path: PathBuf,
    },

    /// Requested path does not exist.
    #[error("path not found: {}", path.display())]
    NotFound {
        /// Missing path.
        path: PathBuf,
    },

    /// General safety invariant violation (e.g. concurrent swap during read, unsafe sandbox root).
    #[error("{detail}")]
    Violation {
        /// Diagnostic message.
        detail: String,
    },

    /// Underlying OS I/O error.
    #[error("{context}: {source}")]
    Io {
        /// Operation context.
        context: String,
        /// Underlying I/O error.
        #[source]
        source: io::Error,
    },
}

#[cfg(feature = "config")]
pub(crate) fn lstat_io(path: &Path, op: &str) -> Result<fs::Metadata, SafetyError> {
    fs::symlink_metadata(path).map_err(|source| SafetyError::Io {
        context: format!("{op} {}", path.display()),
        source,
    })
}

#[cfg(feature = "config")]
pub(crate) fn read_bytes_io(path: &Path, op: &str) -> Result<Vec<u8>, SafetyError> {
    fs::read(path).map_err(|source| SafetyError::Io {
        context: format!("{op} {}", path.display()),
        source,
    })
}

#[cfg(feature = "config")]
pub(crate) fn remove_file_io(path: &Path, op: &str) -> Result<(), SafetyError> {
    fs::remove_file(path).map_err(|source| SafetyError::Io {
        context: format!("{op} {}", path.display()),
        source,
    })
}

/// Remove a symlink leaf on both Unix and Windows (where directory symlinks require `remove_dir`).
#[cfg(any(feature = "config", test))]
pub(crate) fn remove_symlink_io(path: &Path, op: &str) -> Result<(), SafetyError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        #[cfg(windows)]
        Err(err) => {
            if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
                && fs::remove_dir(path).is_ok()
            {
                return Ok(());
            }
            Err(SafetyError::Io {
                context: format!("{op} {}", path.display()),
                source: err,
            })
        }
        #[cfg(not(windows))]
        Err(source) => Err(SafetyError::Io {
            context: format!("{op} {}", path.display()),
            source,
        }),
    }
}

/// Create a symlink at `link_path` targeting `link_target` on Unix or Windows.
#[cfg(any(feature = "config", test))]
pub(crate) fn create_symlink_auto(
    link_target: impl AsRef<Path>,
    link_path: &Path,
    target_is_dir: bool,
) -> io::Result<()> {
    let target = link_target.as_ref();
    #[cfg(unix)]
    {
        let _ = target_is_dir;
        std::os::unix::fs::symlink(target, link_path)
    }
    #[cfg(windows)]
    {
        if target_is_dir {
            std::os::windows::fs::symlink_dir(target, link_path)
        } else {
            std::os::windows::fs::symlink_file(target, link_path)
        }
    }
}

/// Whether `meta` represents a symlink (Unix) or any symlink/junction reparse point (Windows).
#[must_use]
pub fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        meta.file_type().is_symlink()
            || (u64::from(meta.file_attributes()) & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

/// Whether `meta` (from `symlink_metadata`) records a Windows directory symlink/reparse point.
#[cfg(any(feature = "config", windows))]
#[must_use]
pub(crate) fn is_dir_symlink(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        (u64::from(meta.file_attributes()) & FILE_ATTRIBUTE_DIRECTORY) != 0
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        false
    }
}

/// Extract permission bits suitable for passing back into [`chmod_nofollow`].
#[cfg(feature = "config")]
#[must_use]
pub(crate) fn file_mode_for_restore(meta: &fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        meta.permissions().mode() & 0o7777
    }
    #[cfg(not(unix))]
    {
        if meta.permissions().readonly() {
            0o444
        } else {
            0o666
        }
    }
}

/// Encode a relative path as Git raw POSIX bytes (lossless on Unix, UTF-8 `/` on Windows).
#[must_use]
pub(crate) fn path_to_git_bytes(path: &Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        path.as_os_str().as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        path.to_string_lossy().replace('\\', "/").into_bytes()
    }
}

/// Decode raw Git path bytes into a [`PathBuf`] (lossless on Unix, UTF-8 on Windows).
#[must_use]
pub(crate) fn git_bytes_to_path(raw: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        PathBuf::from(OsStr::from_bytes(raw))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(raw).into_owned())
    }
}

#[cfg(windows)]
fn system_time_to_epoch_parts(time: io::Result<std::time::SystemTime>) -> (i64, i64) {
    match time {
        Ok(st) => match st.duration_since(std::time::UNIX_EPOCH) {
            Ok(d) => (
                i64::try_from(d.as_secs()).unwrap_or(0),
                i64::from(d.subsec_nanos()),
            ),
            Err(err) => {
                let d = err.duration();
                (
                    -i64::try_from(d.as_secs()).unwrap_or(0),
                    -i64::from(d.subsec_nanos()),
                )
            }
        },
        Err(_) => (0, 0),
    }
}

#[cfg(windows)]
fn open_windows_info_handle(path: &Path, nofollow: bool) -> io::Result<File> {
    let mut flags = FILE_FLAG_BACKUP_SEMANTICS;
    if nofollow {
        flags |= FILE_FLAG_OPEN_REPARSE_POINT;
    }
    fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(flags)
        .open(path)
}

#[cfg(windows)]
fn file_identity_from_handle(file: &File, path: &Path) -> Result<FileIdentity, SafetyError> {
    let info = winapi_util::file::information(file).io_ctx("GetFileInformationByHandle", path)?;
    let meta = file.metadata().io_ctx("fstat handle", path)?;
    let (mtime_sec, mtime_nsec) = system_time_to_epoch_parts(meta.modified());
    let (ctime_sec, ctime_sub) = system_time_to_epoch_parts(meta.created());
    let ctime_ns = i128::from(ctime_sec) * 1_000_000_000 + i128::from(ctime_sub);
    Ok(FileIdentity {
        dev: info.volume_serial_number(),
        ino: info.file_index(),
        nlink: info.number_of_links(),
        mode: u32::try_from(info.file_attributes()).unwrap_or(meta.file_attributes()),
        size: info.file_size(),
        mtime_sec,
        mtime_nsec,
        ctime_ns,
    })
}

/// Inspect low-level filesystem identity (`dev`, `ino`, `nlink`, `mode`, timestamps) without
/// following a symlink or Windows reparse point at `path`.
pub fn file_identity_nofollow(path: &Path) -> Result<FileIdentity, SafetyError> {
    #[cfg(unix)]
    {
        let meta = fs::symlink_metadata(path).map_err(|source| {
            if source.kind() == io::ErrorKind::NotFound {
                SafetyError::NotFound {
                    path: path.to_path_buf(),
                }
            } else {
                SafetyError::Io {
                    context: format!("lstat {}", path.display()),
                    source,
                }
            }
        })?;
        let ctime_ns = i128::from(meta.ctime()) * 1_000_000_000 + i128::from(meta.ctime_nsec());
        Ok(FileIdentity {
            dev: meta.dev(),
            ino: meta.ino(),
            nlink: meta.nlink(),
            mode: meta.mode(),
            size: meta.size(),
            mtime_sec: meta.mtime(),
            mtime_nsec: meta.mtime_nsec(),
            ctime_ns,
        })
    }
    #[cfg(windows)]
    {
        let handle = open_windows_info_handle(path, true).map_err(|source| {
            if source.kind() == io::ErrorKind::NotFound {
                SafetyError::NotFound {
                    path: path.to_path_buf(),
                }
            } else {
                SafetyError::Io {
                    context: format!("open nofollow handle {}", path.display()),
                    source,
                }
            }
        })?;
        file_identity_from_handle(&handle, path)
    }
}

/// Inspect low-level filesystem identity (`dev`, `ino`, `nlink`, `mode`, timestamps) following
/// symlinks at `path`.
pub fn file_identity_follow(path: &Path) -> Result<FileIdentity, SafetyError> {
    #[cfg(unix)]
    {
        let meta = fs::metadata(path).map_err(|source| {
            if source.kind() == io::ErrorKind::NotFound {
                SafetyError::NotFound {
                    path: path.to_path_buf(),
                }
            } else {
                SafetyError::Io {
                    context: format!("stat {}", path.display()),
                    source,
                }
            }
        })?;
        let ctime_ns = i128::from(meta.ctime()) * 1_000_000_000 + i128::from(meta.ctime_nsec());
        Ok(FileIdentity {
            dev: meta.dev(),
            ino: meta.ino(),
            nlink: meta.nlink(),
            mode: meta.mode(),
            size: meta.size(),
            mtime_sec: meta.mtime(),
            mtime_nsec: meta.mtime_nsec(),
            ctime_ns,
        })
    }
    #[cfg(windows)]
    {
        let handle = open_windows_info_handle(path, false).map_err(|source| {
            if source.kind() == io::ErrorKind::NotFound {
                SafetyError::NotFound {
                    path: path.to_path_buf(),
                }
            } else {
                SafetyError::Io {
                    context: format!("open handle {}", path.display()),
                    source,
                }
            }
        })?;
        file_identity_from_handle(&handle, path)
    }
}

#[cfg(feature = "config")]
pub(crate) fn read_dir_entries_io(dir: &Path) -> Result<Vec<fs::DirEntry>, SafetyError> {
    let rd = fs::read_dir(dir).map_err(|source| SafetyError::Io {
        context: format!("read_dir {}", dir.display()),
        source,
    })?;
    let mut entries = Vec::new();
    for entry in rd {
        entries.push(entry.map_err(|source| SafetyError::Io {
            context: format!("read_dir entry in {}", dir.display()),
            source,
        })?);
    }
    Ok(entries)
}

fn format_closure_unauthorized(
    source_prefix: &str,
    findings: &[(String, String)],
    phase: &str,
) -> String {
    let total = findings.len();
    let mut sorted: Vec<&(String, String)> = findings.iter().collect();
    sorted.sort();
    let truncated = total > CLOSURE_FINDING_CAP;
    let mut lines = vec![format!(
        "rename prefix '{source_prefix}' would carry {total} node(s) \
         absent from the authorized surface inventory or as an \
         uninventoried empty directory (phase='{phase}'):"
    )];
    for (kind, path) in sorted.into_iter().take(CLOSURE_FINDING_CAP) {
        lines.push(format!("  - {kind}: '{path}'"));
    }
    if truncated {
        lines.push(format!("  \u{2026} ({} more)", total - CLOSURE_FINDING_CAP));
    }
    lines.join("\n")
}

/// Build the literal-pathspec `git clean` preview and remove argv pairs for a closure refusal.
#[must_use]
pub fn closure_remedy_argv(target: &Path, source_prefix: &str) -> (Vec<String>, Vec<String>) {
    let target_str = target.to_string_lossy().into_owned();
    let base = vec![
        "git".to_owned(),
        "--literal-pathspecs".to_owned(),
        "-C".to_owned(),
        target_str,
        "clean".to_owned(),
    ];
    let mut preview = base.clone();
    preview.extend(["-ndX".to_owned(), "--".to_owned(), source_prefix.to_owned()]);
    let mut remove = base;
    remove.extend(["-fdX".to_owned(), "--".to_owned(), source_prefix.to_owned()]);
    (preview, remove)
}

trait IoResultExt<T> {
    fn io_ctx(self, op: &str, path: &Path) -> Result<T, SafetyError>;
}

impl<T> IoResultExt<T> for io::Result<T> {
    fn io_ctx(self, op: &str, path: &Path) -> Result<T, SafetyError> {
        self.map_err(|source| SafetyError::Io {
            context: format!("{op} {}", path.display()),
            source,
        })
    }
}

#[cfg(unix)]
trait ErrnoResultExt<T> {
    fn errno_ctx(self, op: &str, path: &Path) -> Result<T, SafetyError>;
}

#[cfg(unix)]
impl<T> ErrnoResultExt<T> for rustix::io::Result<T> {
    fn errno_ctx(self, op: &str, path: &Path) -> Result<T, SafetyError> {
        self.map_err(|err| SafetyError::Io {
            context: format!("{op} {}", path.display()),
            source: io::Error::from_raw_os_error(err.raw_os_error()),
        })
    }
}

/// Whether one path component normalizes to `.git` (casefold + Windows trailing dot/space + 8.3).
fn is_dotgit(part: &str) -> bool {
    let normalized = part.trim_end_matches([' ', '.']).to_lowercase();
    if normalized == ".git" {
        return true;
    }
    if let Some((base, _)) = normalized.split_once('~') {
        return matches!(base, "git" | ".git");
    }
    false
}

/// A validated, canonical, root-relative POSIX path (G2 / G2+).
///
/// Rejects empty paths, `.` / `..`, absolute/rooted paths, Windows drives/colons (for string
/// inputs), doubled or trailing separators, and any `.git` variant (casefold, trailing dots or
/// spaces, and 8.3 shortnames like `git~1`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SafeRelPath {
    parts: Vec<String>,
    posix: String,
}

impl SafeRelPath {
    /// Validate a relative path string, normalizing Windows `\` separators first.
    pub fn new(raw: &str) -> Result<Self, SafetyError> {
        Self::parse_inner(raw, false)
    }

    /// Validate an OS [`Path`]. On Unix, literal POSIX path bytes are preserved (no `\` or `:`
    /// translation) while still enforcing the `.git`, traversal, and canonical-component gates.
    pub fn from_os_path(path: &Path) -> Result<Self, SafetyError> {
        let text = path.to_str().ok_or_else(|| SafetyError::UnsafePath {
            path: path.display().to_string(),
            detail: "path must be valid UTF-8".to_owned(),
        })?;
        let literal_posix = cfg!(unix);
        Self::parse_inner(text, literal_posix)
    }

    fn parse_inner(raw: &str, literal_posix: bool) -> Result<Self, SafetyError> {
        if raw.is_empty() {
            return Err(SafetyError::UnsafePath {
                path: raw.to_owned(),
                detail: "path must not be empty".to_owned(),
            });
        }
        let text = if literal_posix {
            raw.to_owned()
        } else {
            raw.replace('\\', "/")
        };
        if !literal_posix && text.contains(':') {
            return Err(SafetyError::UnsafePath {
                path: text,
                detail: "drive/colon not allowed".to_owned(),
            });
        }
        if text.starts_with('/') {
            return Err(SafetyError::UnsafePath {
                path: text,
                detail: "absolute/rooted path not allowed".to_owned(),
            });
        }
        let mut parts = Vec::new();
        for part in text.split('/') {
            if part.is_empty() {
                return Err(SafetyError::UnsafePath {
                    path: text,
                    detail: "empty component (doubled/trailing separator)".to_owned(),
                });
            }
            if matches!(part, "." | "..") {
                return Err(SafetyError::UnsafePath {
                    path: text,
                    detail: "'.'/'..' component not allowed".to_owned(),
                });
            }
            if is_dotgit(part) {
                return Err(SafetyError::UnsafePath {
                    path: text,
                    detail: "'.git' component not allowed".to_owned(),
                });
            }
            parts.push(part.to_owned());
        }
        let posix = parts.join("/");
        Ok(Self { parts, posix })
    }

    /// Canonical POSIX path components.
    #[must_use]
    pub fn parts(&self) -> &[String] {
        &self.parts
    }

    /// Canonical `/`-joined POSIX representation.
    #[must_use]
    pub fn as_posix(&self) -> &str {
        &self.posix
    }

    /// Build a relative [`PathBuf`] from the validated components.
    #[must_use]
    pub fn to_path_buf(&self) -> PathBuf {
        let mut buf = PathBuf::new();
        for part in &self.parts {
            buf.push(part);
        }
        buf
    }
}

impl fmt::Display for SafeRelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.posix)
    }
}

impl AsRef<str> for SafeRelPath {
    fn as_ref(&self) -> &str {
        &self.posix
    }
}

#[cfg(windows)]
fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    let Some(s) = path.to_str() else {
        return path;
    };
    let Some(rest) = s.strip_prefix(r"\\?\") else {
        return path;
    };
    let bytes = rest.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && bytes[2] == b'\\'
        && rest.len() < 240
        && !rest
            .split('\\')
            .any(|part| part.ends_with(' ') || part.ends_with('.'))
    {
        return PathBuf::from(rest);
    }
    path
}

#[cfg(not(windows))]
fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    path
}

/// Canonicalize `path` and strip Windows `\\?\` verbatim prefixes so it stays comparable with
/// paths returned by [`resolve_path_non_strict`] and [`resolve_target_path`].
#[cfg(feature = "config")]
pub(crate) fn canonicalize_clean(path: &Path) -> io::Result<PathBuf> {
    fs::canonicalize(path).map(strip_verbatim_prefix)
}

/// Resolve a CLI target path relative to `cwd` and strip Windows `\\?\` verbatim prefixes.
#[must_use]
pub fn resolve_target_path(cwd: &Path, raw: &Path) -> PathBuf {
    let joined = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        cwd.join(raw)
    };
    resolve_path_non_strict(&joined)
        .unwrap_or_else(|_| strip_verbatim_prefix(fs::canonicalize(&joined).unwrap_or(joined)))
}

/// Resolve `path` like Python's `Path.resolve(strict=False)`: canonicalize the deepest existing
/// prefix (following symlinks) and lexically normalize any non-existent trailing components.
pub(crate) fn resolve_path_non_strict(path: &Path) -> Result<PathBuf, SafetyError> {
    let abs = std::path::absolute(path).io_ctx("resolve absolute path", path)?;
    if let Ok(canon) = fs::canonicalize(&abs) {
        return Ok(strip_verbatim_prefix(canon));
    }

    // Walk up until we find an existing ancestor to canonicalize, remembering remaining components.
    let mut existing = abs.as_path();
    let mut tail: Vec<Component<'_>> = Vec::new();
    while !existing.exists() {
        let Some(parent) = existing.parent() else {
            break;
        };
        if let Some(comp) = existing.components().next_back() {
            tail.push(comp);
        }
        if parent == existing {
            break;
        }
        existing = parent;
    }

    let mut resolved = strip_verbatim_prefix(
        fs::canonicalize(existing).unwrap_or_else(|_| existing.to_path_buf()),
    );
    for comp in tail.into_iter().rev() {
        match comp {
            Component::Normal(part) => resolved.push(part),
            Component::ParentDir => {
                resolved.pop();
            }
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
        }
    }
    Ok(resolved)
}

/// Normalize a Windows path for prefix/containment comparisons by unconditionally stripping
/// `\\?\` / `\\?\UNC\` verbatim prefixes (regardless of 240-byte long-path length) and
/// uppercasing ASCII drive letters.
#[cfg(windows)]
fn normalize_drive_letter_case(path: &Path) -> PathBuf {
    let Some(s) = path.to_str() else {
        return path.to_path_buf();
    };
    let normalized = if let Some(unc) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        s.to_owned()
    };
    let bytes = normalized.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_lowercase() && bytes[1] == b':' {
        let mut owned = String::with_capacity(normalized.len());
        owned.push(bytes[0].to_ascii_uppercase() as char);
        owned.push_str(&normalized[1..]);
        return PathBuf::from(owned);
    }
    PathBuf::from(normalized)
}

fn is_within(path: &Path, root: &Path) -> bool {
    #[cfg(windows)]
    {
        let p = normalize_drive_letter_case(path);
        let r = normalize_drive_letter_case(root);
        p == r || p.starts_with(&r)
    }
    #[cfg(not(windows))]
    {
        path == root || path.starts_with(root)
    }
}

fn literal_rel_parts(path: &Path, root: &Path, root_r: &Path) -> Result<Vec<PathBuf>, SafetyError> {
    #[cfg(windows)]
    let norm_path = normalize_drive_letter_case(path);
    #[cfg(windows)]
    let norm_root_r = normalize_drive_letter_case(root_r);
    #[cfg(windows)]
    let norm_root = normalize_drive_letter_case(root);
    #[cfg(windows)]
    let bases: [&Path; 4] = [root_r, root, &norm_root_r, &norm_root];
    #[cfg(not(windows))]
    let bases: [&Path; 2] = [root_r, root];

    for base in bases {
        if let Ok(rel) = path.strip_prefix(base) {
            return Ok(rel
                .components()
                .map(|c| PathBuf::from(c.as_os_str()))
                .collect());
        }
        #[cfg(windows)]
        if let Ok(rel) = norm_path.strip_prefix(base) {
            return Ok(rel
                .components()
                .map(|c| PathBuf::from(c.as_os_str()))
                .collect());
        }
    }
    Err(SafetyError::Containment {
        detail: format!(
            "{} is not literally under {}",
            path.display(),
            root_r.display()
        ),
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LeafSymlinkPolicy {
    RejectLeafSymlink,
    AllowLeafSymlink,
}

fn check_root_containment(
    path: &Path,
    root: &Path,
    leaf_policy: LeafSymlinkPolicy,
) -> Result<(), SafetyError> {
    let root_r = resolve_path_non_strict(root)?;
    let parent = path.parent().unwrap_or(path);
    let parent_r = resolve_path_non_strict(parent)?;
    if !is_within(&parent_r, &root_r) {
        return Err(SafetyError::Containment {
            detail: format!(
                "sink parent {} resolves outside root {}",
                parent_r.display(),
                root_r.display()
            ),
        });
    }
    let rel_parts = literal_rel_parts(path, root, &root_r)?;
    let check_count = match leaf_policy {
        LeafSymlinkPolicy::RejectLeafSymlink => rel_parts.len(),
        LeafSymlinkPolicy::AllowLeafSymlink => rel_parts.len().saturating_sub(1),
    };
    let mut cur = root_r;
    for part in rel_parts.into_iter().take(check_count) {
        cur.push(&part);
        match fs::symlink_metadata(&cur) {
            Ok(meta) if is_reparse_or_symlink(&meta) => {
                let kind = match leaf_policy {
                    LeafSymlinkPolicy::RejectLeafSymlink => "component",
                    LeafSymlinkPolicy::AllowLeafSymlink => "ancestor",
                };
                return Err(SafetyError::Containment {
                    detail: format!("symlink {kind} in sink path: {}", cur.display()),
                });
            }
            Ok(_) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            // On Windows, no file can have such a name, for example `*.sh`.
            Err(err) if cfg!(windows) && err.kind() == io::ErrorKind::InvalidFilename => break,
            Err(source) => return Err(source).io_ctx("lstat", &cur),
        }
    }
    Ok(())
}

/// Assert `path` is safely contained under `root` with zero symlink components (including leaf).
pub fn assert_under_root(path: &Path, root: &Path) -> Result<(), SafetyError> {
    check_root_containment(path, root, LeafSymlinkPolicy::RejectLeafSymlink)
}

/// Assert every ancestor directory of `path` under `root` is real (tolerating a symlink leaf).
pub fn assert_ancestors_real(path: &Path, root: &Path) -> Result<(), SafetyError> {
    check_root_containment(path, root, LeafSymlinkPolicy::AllowLeafSymlink)
}

fn reject_hardlink(path: &Path) -> Result<(), SafetyError> {
    match file_identity_nofollow(path) {
        Ok(id) if id.nlink > 1 => Err(SafetyError::Hardlink {
            path: path.to_path_buf(),
            nlink: id.nlink,
        }),
        Ok(_) | Err(SafetyError::NotFound { .. }) => Ok(()),
        Err(err) => Err(err),
    }
}

#[cfg(unix)]
fn open_parent_nofollow(absolute: &Path) -> Result<(rustix::fd::OwnedFd, PathBuf), SafetyError> {
    let mut comps = absolute.components();
    if comps.next() != Some(Component::RootDir) {
        return Err(SafetyError::Violation {
            detail: format!(
                "no-follow open requires an absolute leaf path: {}",
                absolute.display()
            ),
        });
    }
    let rest: Vec<&std::ffi::OsStr> = comps
        .map(|c| match c {
            Component::Normal(p) => Ok(p),
            other => Err(SafetyError::Violation {
                detail: format!(
                    "non-normal path component {other:?} in {}",
                    absolute.display()
                ),
            }),
        })
        .collect::<Result<_, _>>()?;
    let Some((leaf, ancestors)) = rest.split_last() else {
        return Err(SafetyError::Violation {
            detail: format!(
                "no-follow read requires a leaf path: {}",
                absolute.display()
            ),
        });
    };

    let dir_flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::DIRECTORY;
    let mut parent_fd = rustix::fs::openat(CWD, "/", dir_flags, Mode::empty())
        .errno_ctx("open root directory", Path::new("/"))?;

    for ancestor in ancestors {
        match rustix::fs::openat(&parent_fd, *ancestor, dir_flags, Mode::empty()) {
            Ok(next_fd) => parent_fd = next_fd,
            Err(Errno::NOENT) => {
                return Err(SafetyError::NotFound {
                    path: absolute.to_path_buf(),
                });
            }
            Err(Errno::LOOP | Errno::NOTDIR) => {
                return Err(SafetyError::Violation {
                    detail: format!("non-real ancestor in read source: {}", absolute.display()),
                });
            }
            Err(err) => return Err(err).errno_ctx("openat ancestor in", absolute),
        }
    }

    Ok((parent_fd, PathBuf::from(leaf)))
}

#[cfg(unix)]
fn lstat_absolute_nofollow(absolute: &Path) -> Result<rustix::fs::Stat, SafetyError> {
    let (parent_fd, leaf) = open_parent_nofollow(absolute)?;
    match rustix::fs::statat(&parent_fd, &leaf, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => Ok(stat),
        Err(Errno::NOENT) => Err(SafetyError::NotFound {
            path: absolute.to_path_buf(),
        }),
        Err(other) => Err(other).errno_ctx("statat", absolute),
    }
}

/// Read one regular file without following any leaf or ancestor symlink (G8).
///
/// Walks from `/` using `openat` + `O_NOFOLLOW | O_DIRECTORY`, opens the leaf with
/// `O_NOFOLLOW | O_NONBLOCK` (so FIFOs never hang), checks `S_ISREG` via `fstat`, reads the
/// contents, and re-verifies via a fresh root-to-leaf `statat` that `(st_dev, st_ino)` did not
/// change while reading.
#[cfg(unix)]
pub fn read_regular_nofollow(path: &Path) -> Result<Vec<u8>, SafetyError> {
    let absolute = std::path::absolute(path).io_ctx("resolve absolute path", path)?;
    let (parent_fd, leaf) = open_parent_nofollow(&absolute)?;
    let leaf_flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let fd = match rustix::fs::openat(&parent_fd, &leaf, leaf_flags, Mode::empty()) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return Err(SafetyError::NotFound { path: absolute }),
        Err(Errno::LOOP) => return Err(SafetyError::NonRegularFile { path: absolute }),
        Err(err) => return Err(err).errno_ctx("openat leaf", &absolute),
    };
    let opened = rustix::fs::fstat(&fd).errno_ctx("fstat", &absolute)?;
    if FileType::from_raw_mode(opened.st_mode) != FileType::RegularFile {
        return Err(SafetyError::NonRegularFile { path: absolute });
    }

    let mut file = File::from(fd);
    let mut data = Vec::new();
    file.read_to_end(&mut data).io_ctx("read", &absolute)?;

    let current = lstat_absolute_nofollow(&absolute).ok();
    let unchanged = current.is_some_and(|st| {
        FileType::from_raw_mode(st.st_mode) == FileType::RegularFile
            && st.st_dev == opened.st_dev
            && st.st_ino == opened.st_ino
    });
    if !unchanged {
        return Err(SafetyError::Violation {
            detail: format!("read source changed while reading: {}", absolute.display()),
        });
    }
    Ok(data)
}

/// Read one symlink target string without following its leaf or ancestors.
#[cfg(unix)]
pub fn readlink_nofollow(path: &Path) -> Result<String, SafetyError> {
    let absolute = std::path::absolute(path).io_ctx("resolve absolute path", path)?;
    let (parent_fd, leaf) = open_parent_nofollow(&absolute)?;
    let before = match rustix::fs::statat(&parent_fd, &leaf, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => stat,
        Err(Errno::NOENT) => return Err(SafetyError::NotFound { path: absolute }),
        Err(other) => return Err(other).errno_ctx("statat", &absolute),
    };
    if FileType::from_raw_mode(before.st_mode) != FileType::Symlink {
        return Err(SafetyError::Violation {
            detail: format!(
                "no-follow readlink source is not a symlink: {}",
                absolute.display()
            ),
        });
    }

    let link_cstr =
        rustix::fs::readlinkat(&parent_fd, &leaf, Vec::new()).errno_ctx("readlinkat", &absolute)?;
    let Ok(link) = link_cstr.into_string() else {
        return Err(SafetyError::Violation {
            detail: format!("symlink target is not valid UTF-8: {}", absolute.display()),
        });
    };

    let current = lstat_absolute_nofollow(&absolute).ok();
    let unchanged = current.is_some_and(|st| {
        FileType::from_raw_mode(st.st_mode) == FileType::Symlink
            && st.st_dev == before.st_dev
            && st.st_ino == before.st_ino
    });
    if !unchanged {
        return Err(SafetyError::Violation {
            detail: format!(
                "readlink source changed while reading: {}",
                absolute.display()
            ),
        });
    }
    Ok(link)
}

#[cfg(windows)]
fn assert_absolute_ancestors_real_windows(absolute: &Path) -> Result<(), SafetyError> {
    let comps: Vec<Component<'_>> = absolute.components().collect();
    if !matches!(comps.last(), Some(Component::Normal(_))) {
        return Err(SafetyError::Violation {
            detail: format!(
                "no-follow read requires a leaf path: {}",
                absolute.display()
            ),
        });
    }
    let mut cur = PathBuf::new();
    for comp in &comps[..comps.len() - 1] {
        match comp {
            Component::Prefix(p) => {
                cur.push(p.as_os_str());
            }
            Component::RootDir => {
                cur.push(comp.as_os_str());
            }
            Component::Normal(part) => {
                cur.push(part);
                let meta = match fs::symlink_metadata(&cur) {
                    Ok(m) => m,
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {
                        return Err(SafetyError::NotFound {
                            path: absolute.to_path_buf(),
                        });
                    }
                    Err(source) => return Err(source).io_ctx("lstat ancestor", &cur),
                };
                if is_reparse_or_symlink(&meta) || !meta.file_type().is_dir() {
                    return Err(SafetyError::Violation {
                        detail: format!("non-real ancestor in read source: {}", cur.display()),
                    });
                }
            }
            other => {
                return Err(SafetyError::Violation {
                    detail: format!(
                        "non-normal path component {other:?} in {}",
                        absolute.display()
                    ),
                });
            }
        }
    }
    Ok(())
}

#[cfg(windows)]
fn read_regular_nofollow_windows_bounded(
    path: &Path,
    max_bytes: Option<usize>,
) -> Result<Vec<u8>, SafetyError> {
    let absolute =
        strip_verbatim_prefix(std::path::absolute(path).io_ctx("resolve absolute path", path)?);
    if absolute.file_name().is_none() {
        return Err(SafetyError::Violation {
            detail: format!(
                "no-follow read requires a leaf path: {}",
                absolute.display()
            ),
        });
    }
    assert_absolute_ancestors_real_windows(&absolute)?;
    let before = match fs::symlink_metadata(&absolute) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(SafetyError::NotFound { path: absolute });
        }
        Err(source) => return Err(source).io_ctx("lstat", &absolute),
    };
    if is_reparse_or_symlink(&before) || !before.file_type().is_file() {
        return Err(SafetyError::NonRegularFile { path: absolute });
    }
    let mut file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&absolute)
    {
        Ok(f) => f,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(SafetyError::NotFound { path: absolute });
        }
        Err(source) => return Err(source).io_ctx("open nofollow leaf", &absolute),
    };
    let opened = winapi_util::file::information(&file).io_ctx("fstat leaf", &absolute)?;
    let attrs = opened.file_attributes();
    if (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 || (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0 {
        return Err(SafetyError::NonRegularFile { path: absolute });
    }

    let mut data = Vec::new();
    if let Some(limit) = max_bytes {
        let cap = u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1);
        std::io::Read::by_ref(&mut file)
            .take(cap)
            .read_to_end(&mut data)
            .io_ctx("read", &absolute)?;
    } else {
        file.read_to_end(&mut data).io_ctx("read", &absolute)?;
    }

    assert_absolute_ancestors_real_windows(&absolute).map_err(|_| SafetyError::Violation {
        detail: format!("read source changed while reading: {}", absolute.display()),
    })?;
    let unchanged = open_windows_info_handle(&absolute, true)
        .ok()
        .and_then(|h| winapi_util::file::information(&h).ok())
        .is_some_and(|st| {
            let cur_attrs = st.file_attributes();
            (cur_attrs & FILE_ATTRIBUTE_REPARSE_POINT) == 0
                && (cur_attrs & FILE_ATTRIBUTE_DIRECTORY) == 0
                && st.volume_serial_number() == opened.volume_serial_number()
                && st.file_index() == opened.file_index()
        });
    if !unchanged {
        return Err(SafetyError::Violation {
            detail: format!("read source changed while reading: {}", absolute.display()),
        });
    }
    Ok(data)
}

/// Read one regular file without following any leaf or ancestor symlink (G8).
#[cfg(windows)]
pub fn read_regular_nofollow(path: &Path) -> Result<Vec<u8>, SafetyError> {
    read_regular_nofollow_windows_bounded(path, None)
}

/// Read one symlink target string and Windows directory-symlink flag without following its leaf or ancestors.
#[cfg(windows)]
fn readlink_with_kind_nofollow_windows(path: &Path) -> Result<(String, bool), SafetyError> {
    let absolute =
        strip_verbatim_prefix(std::path::absolute(path).io_ctx("resolve absolute path", path)?);
    assert_absolute_ancestors_real_windows(&absolute)?;
    let before_meta = match fs::symlink_metadata(&absolute) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(SafetyError::NotFound { path: absolute });
        }
        Err(source) => return Err(source).io_ctx("lstat", &absolute),
    };
    if !before_meta.file_type().is_symlink() {
        return Err(SafetyError::Violation {
            detail: format!(
                "no-follow readlink source is not a symlink: {}",
                absolute.display()
            ),
        });
    }
    let link_is_dir = is_dir_symlink(&before_meta);
    let before = file_identity_nofollow(&absolute)?;
    let raw_target = fs::read_link(&absolute).io_ctx("readlink", &absolute)?;
    let Some(link) = raw_target.to_str() else {
        return Err(SafetyError::Violation {
            detail: format!("symlink target is not valid UTF-8: {}", absolute.display()),
        });
    };
    let link = link.to_owned();
    assert_absolute_ancestors_real_windows(&absolute).map_err(|_| SafetyError::Violation {
        detail: format!(
            "readlink source changed while reading: {}",
            absolute.display()
        ),
    })?;
    let after_meta = fs::symlink_metadata(&absolute).ok();
    let after_id = file_identity_nofollow(&absolute).ok();
    let unchanged = after_meta
        .is_some_and(|m| m.file_type().is_symlink() && is_dir_symlink(&m) == link_is_dir)
        && after_id.is_some_and(|st| st.dev == before.dev && st.ino == before.ino);
    if !unchanged {
        return Err(SafetyError::Violation {
            detail: format!(
                "readlink source changed while reading: {}",
                absolute.display()
            ),
        });
    }
    Ok((link, link_is_dir))
}

/// Read one symlink target string without following its leaf or ancestors.
#[cfg(windows)]
pub fn readlink_nofollow(path: &Path) -> Result<String, SafetyError> {
    readlink_with_kind_nofollow_windows(path).map(|(link, _)| link)
}

/// Read up to `max_bytes + 1` bytes from a regular file at `path` without following symlinks,
/// verifying `(dev, ino)` before and after reading. Returns `Ok(None)` when absent.
#[cfg(feature = "config")]
pub(crate) fn read_bounded_regular_nofollow(
    path: &Path,
    max_bytes: usize,
) -> Result<Option<Vec<u8>>, SafetyError> {
    #[cfg(unix)]
    {
        let before = match rustix::fs::statat(CWD, path, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(st) => st,
            Err(Errno::NOENT) => return Ok(None),
            Err(err) => return Err(err).errno_ctx("lstat bounded file", path),
        };
        if FileType::from_raw_mode(before.st_mode) != FileType::RegularFile {
            return Err(SafetyError::NonRegularFile {
                path: path.to_path_buf(),
            });
        }
        let fd = rustix::fs::openat(
            CWD,
            path,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .errno_ctx("open bounded file", path)?;
        let opened = rustix::fs::fstat(&fd).errno_ctx("fstat bounded file", path)?;
        if FileType::from_raw_mode(opened.st_mode) != FileType::RegularFile
            || opened.st_dev != before.st_dev
            || opened.st_ino != before.st_ino
        {
            return Err(SafetyError::Violation {
                detail: format!("read source changed before reading: {}", path.display()),
            });
        }
        let file = File::from(fd);
        let mut data = Vec::new();
        let limit = u64::try_from(max_bytes)
            .unwrap_or(u64::MAX)
            .saturating_add(1);
        file.take(limit)
            .read_to_end(&mut data)
            .io_ctx("read bounded file", path)?;
        let after = rustix::fs::statat(CWD, path, AtFlags::SYMLINK_NOFOLLOW)
            .errno_ctx("post-read lstat bounded file", path)?;
        if FileType::from_raw_mode(after.st_mode) != FileType::RegularFile
            || after.st_dev != opened.st_dev
            || after.st_ino != opened.st_ino
        {
            return Err(SafetyError::Violation {
                detail: format!("read source changed while reading: {}", path.display()),
            });
        }
        Ok(Some(data))
    }
    #[cfg(windows)]
    {
        match read_regular_nofollow_windows_bounded(path, Some(max_bytes)) {
            Ok(data) => Ok(Some(data)),
            Err(SafetyError::NotFound { .. }) => Ok(None),
            Err(err) => Err(err),
        }
    }
}

#[cfg(any(unix, test))]
const DIR_FD_CACHE_LIMIT: usize = 96;

/// Bounded worker count for zero-dependency `std::thread::scope` read/copy fan-out.
pub(crate) fn parallel_worker_count(len: usize) -> usize {
    if len < 64 {
        return 1;
    }
    std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
        .min(8)
        .min(len / 32)
        .max(1)
}

/// Thread-safe, bounded, root-pinned directory-fd cache for fast `O_NOFOLLOW` traversal (M7 Track B).
///
/// Opens the canonicalized root directory once via `/` component-by-component `O_NOFOLLOW | O_DIRECTORY`,
/// caches up to 96 relative subdirectory `OwnedFd`s (well below macOS's default 256 `RLIMIT_NOFILE`),
/// and performs every relative read/stat/create pinned to its parent directory fd without walking from `/`.
#[cfg(unix)]
pub(crate) struct DirFdCache {
    root_abs: PathBuf,
    root_fd: Arc<rustix::fd::OwnedFd>,
    dirs: RwLock<HashMap<PathBuf, Arc<rustix::fd::OwnedFd>>>,
}

#[cfg(unix)]
impl DirFdCache {
    /// Open and pin `root` with component-by-component `O_NOFOLLOW | O_DIRECTORY`.
    pub(crate) fn open(root: &Path) -> Result<Self, SafetyError> {
        let root_abs = resolve_path_non_strict(root)?;
        let dir_flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::DIRECTORY;
        let mut cur = rustix::fs::openat(CWD, "/", dir_flags, Mode::empty())
            .errno_ctx("open root directory", Path::new("/"))?;
        for comp in root_abs.components() {
            match comp {
                Component::RootDir => {}
                Component::Normal(part) => {
                    cur = match rustix::fs::openat(&cur, part, dir_flags, Mode::empty()) {
                        Ok(next) => next,
                        Err(Errno::NOENT) => {
                            return Err(SafetyError::NotFound {
                                path: root_abs.clone(),
                            });
                        }
                        Err(Errno::LOOP | Errno::NOTDIR) => {
                            return Err(SafetyError::Containment {
                                detail: format!(
                                    "non-real directory in root path: {}",
                                    root_abs.display()
                                ),
                            });
                        }
                        Err(err) => return Err(err).errno_ctx("openat root component", &root_abs),
                    };
                }
                other => {
                    return Err(SafetyError::Containment {
                        detail: format!(
                            "non-normal component {other:?} in root path {}",
                            root_abs.display()
                        ),
                    });
                }
            }
        }
        Ok(Self {
            root_abs,
            root_fd: Arc::new(cur),
            dirs: RwLock::new(HashMap::new()),
        })
    }

    fn split_rel<'a>(
        &self,
        rel: &'a Path,
    ) -> Result<(Vec<&'a std::ffi::OsStr>, &'a std::ffi::OsStr), SafetyError> {
        let mut parts = Vec::new();
        for comp in rel.components() {
            match comp {
                Component::Normal(part) => parts.push(part),
                Component::CurDir => {}
                other => {
                    return Err(SafetyError::Containment {
                        detail: format!(
                            "non-normal path component {other:?} under {}",
                            self.root_abs.display()
                        ),
                    });
                }
            }
        }
        let Some((&leaf, ancestors)) = parts.split_last() else {
            return Err(SafetyError::Violation {
                detail: format!(
                    "relative leaf path is empty under {}",
                    self.root_abs.display()
                ),
            });
        };
        Ok((ancestors.to_vec(), leaf))
    }

    fn open_rel_dir(
        &self,
        ancestors: &[&std::ffi::OsStr],
        create: bool,
    ) -> Result<Arc<rustix::fd::OwnedFd>, SafetyError> {
        if ancestors.is_empty() {
            return Ok(Arc::clone(&self.root_fd));
        }
        let mut full_rel = PathBuf::new();
        for part in ancestors {
            full_rel.push(part);
        }
        if let Ok(cache) = self.dirs.read()
            && let Some(fd) = cache.get(&full_rel)
        {
            return Ok(Arc::clone(fd));
        }

        let dir_flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::DIRECTORY;
        // Start from the deepest cached ancestor if present.
        let mut cur_fd = Arc::clone(&self.root_fd);
        let mut start_idx = 0usize;
        if let Ok(cache) = self.dirs.read() {
            let mut prefix = full_rel.clone();
            for idx in (1..ancestors.len()).rev() {
                prefix.pop();
                if let Some(fd) = cache.get(&prefix) {
                    cur_fd = Arc::clone(fd);
                    start_idx = idx;
                    break;
                }
            }
        }

        let mut cur_rel = PathBuf::new();
        for part in &ancestors[..start_idx] {
            cur_rel.push(part);
        }
        for part in &ancestors[start_idx..] {
            cur_rel.push(part);
            let next_res = rustix::fs::openat(&*cur_fd, *part, dir_flags, Mode::empty());
            let next_fd = match next_res {
                Ok(fd) => fd,
                Err(Errno::NOENT) if create => {
                    match rustix::fs::mkdirat(&*cur_fd, *part, Mode::from_raw_mode(0o700)) {
                        Ok(()) | Err(Errno::EXIST) => {}
                        Err(err) => {
                            return Err(err).errno_ctx("mkdirat", &self.root_abs.join(&cur_rel));
                        }
                    }
                    match rustix::fs::openat(&*cur_fd, *part, dir_flags, Mode::empty()) {
                        Ok(fd) => fd,
                        Err(Errno::LOOP | Errno::NOTDIR) => {
                            return Err(SafetyError::Containment {
                                detail: format!(
                                    "non-real ancestor directory: {}",
                                    self.root_abs.join(&cur_rel).display()
                                ),
                            });
                        }
                        Err(err) => {
                            return Err(err)
                                .errno_ctx("openat created dir", &self.root_abs.join(&cur_rel));
                        }
                    }
                }
                Err(Errno::NOENT) => {
                    return Err(SafetyError::NotFound {
                        path: self.root_abs.join(&cur_rel),
                    });
                }
                Err(Errno::LOOP | Errno::NOTDIR) => {
                    return Err(SafetyError::Containment {
                        detail: format!(
                            "non-real ancestor in read source: {}",
                            self.root_abs.join(&cur_rel).display()
                        ),
                    });
                }
                Err(err) => {
                    return Err(err).errno_ctx("openat ancestor", &self.root_abs.join(&cur_rel));
                }
            };
            let arc = Arc::new(next_fd);
            if let Ok(mut cache) = self.dirs.write() {
                if cache.len() >= DIR_FD_CACHE_LIMIT {
                    cache.clear();
                }
                cache.insert(cur_rel.clone(), Arc::clone(&arc));
            }
            cur_fd = arc;
        }
        Ok(cur_fd)
    }

    /// Ensure relative directory `rel_dir` exists beneath root without following symlinks.
    #[cfg(any(feature = "config", test))]
    pub(crate) fn ensure_dir(
        &self,
        rel_dir: &Path,
    ) -> Result<Arc<rustix::fd::OwnedFd>, SafetyError> {
        let mut parts = Vec::new();
        for comp in rel_dir.components() {
            match comp {
                Component::Normal(part) => parts.push(part),
                Component::CurDir => {}
                other => {
                    return Err(SafetyError::Containment {
                        detail: format!(
                            "non-normal dir component {other:?} under {}",
                            self.root_abs.display()
                        ),
                    });
                }
            }
        }
        self.open_rel_dir(&parts, true)
    }

    /// Read a regular file relative to root with `O_NOFOLLOW | O_NONBLOCK` + post-read `(dev, ino)` check.
    pub(crate) fn read_regular_nofollow(&self, rel: &Path) -> Result<Vec<u8>, SafetyError> {
        let (ancestors, leaf) = self.split_rel(rel)?;
        let parent_fd = self.open_rel_dir(&ancestors, false)?;
        let full = self.root_abs.join(rel);
        let leaf_flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
        let fd = match rustix::fs::openat(&*parent_fd, leaf, leaf_flags, Mode::empty()) {
            Ok(fd) => fd,
            Err(Errno::NOENT) => return Err(SafetyError::NotFound { path: full }),
            Err(Errno::LOOP) => return Err(SafetyError::NonRegularFile { path: full }),
            Err(err) => return Err(err).errno_ctx("openat leaf", &full),
        };
        let opened = rustix::fs::fstat(&fd).errno_ctx("fstat", &full)?;
        if FileType::from_raw_mode(opened.st_mode) != FileType::RegularFile {
            return Err(SafetyError::NonRegularFile { path: full });
        }

        let cap = usize::try_from(opened.st_size).unwrap_or(0);
        let mut file = File::from(fd);
        let mut data = Vec::with_capacity(cap);
        file.read_to_end(&mut data).io_ctx("read", &full)?;

        let current = rustix::fs::statat(&*parent_fd, leaf, AtFlags::SYMLINK_NOFOLLOW).ok();
        let unchanged = current.is_some_and(|st| {
            FileType::from_raw_mode(st.st_mode) == FileType::RegularFile
                && st.st_dev == opened.st_dev
                && st.st_ino == opened.st_ino
        });
        if !unchanged {
            return Err(SafetyError::Violation {
                detail: format!("read source changed while reading: {}", full.display()),
            });
        }
        Ok(data)
    }

    /// Read a symlink target relative to root without following any ancestor or leaf symlink.
    pub(crate) fn readlink_nofollow(&self, rel: &Path) -> Result<String, SafetyError> {
        let (ancestors, leaf) = self.split_rel(rel)?;
        let parent_fd = self.open_rel_dir(&ancestors, false)?;
        let full = self.root_abs.join(rel);
        let before = match rustix::fs::statat(&*parent_fd, leaf, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) => stat,
            Err(Errno::NOENT) => return Err(SafetyError::NotFound { path: full }),
            Err(other) => return Err(other).errno_ctx("statat", &full),
        };
        if FileType::from_raw_mode(before.st_mode) != FileType::Symlink {
            return Err(SafetyError::Violation {
                detail: format!(
                    "no-follow readlink source is not a symlink: {}",
                    full.display()
                ),
            });
        }
        let link_cstr =
            rustix::fs::readlinkat(&*parent_fd, leaf, Vec::new()).errno_ctx("readlinkat", &full)?;
        let Ok(link) = link_cstr.into_string() else {
            return Err(SafetyError::Violation {
                detail: format!("symlink target is not valid UTF-8: {}", full.display()),
            });
        };
        let current = rustix::fs::statat(&*parent_fd, leaf, AtFlags::SYMLINK_NOFOLLOW).ok();
        let unchanged = current.is_some_and(|st| {
            FileType::from_raw_mode(st.st_mode) == FileType::Symlink
                && st.st_dev == before.st_dev
                && st.st_ino == before.st_ino
        });
        if !unchanged {
            return Err(SafetyError::Violation {
                detail: format!("readlink source changed while reading: {}", full.display()),
            });
        }
        Ok(link)
    }

    /// Create a brand-new regular file exclusively (`O_CREAT | O_EXCL | O_NOFOLLOW`) inside a
    /// fresh owned sandbox directory, pinned to its parent directory fd.
    #[cfg(any(feature = "config", test))]
    pub(crate) fn create_exclusive_file(
        &self,
        rel: &Path,
        data: &[u8],
        sync: FsyncPolicy,
    ) -> Result<(), SafetyError> {
        let (ancestors, leaf) = self.split_rel(rel)?;
        let parent_fd = self.open_rel_dir(&ancestors, true)?;
        let full = self.root_abs.join(rel);
        let flags =
            OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = rustix::fs::openat(&*parent_fd, leaf, flags, Mode::from_raw_mode(0o644))
            .errno_ctx("openat exclusive create", &full)?;
        let mut file = File::from(fd);
        file.write_all(data).io_ctx("write sandbox file", &full)?;
        if sync == FsyncPolicy::Sync {
            rustix::fs::fsync(&file).errno_ctx("fsync sandbox file", &full)?;
        }
        Ok(())
    }

    /// Read one symlink target string plus directory-link hint (always `false` on Unix).
    #[cfg(feature = "config")]
    pub(crate) fn readlink_with_kind_nofollow(
        &self,
        rel: &Path,
    ) -> Result<(String, bool), SafetyError> {
        self.readlink_nofollow(rel).map(|link| (link, false))
    }

    /// Create a symlink at `rel` pinned to its verified parent directory fd.
    #[cfg(any(feature = "config", test))]
    pub(crate) fn create_symlink(
        &self,
        rel: &Path,
        link_target: &str,
        target_is_dir: bool,
    ) -> Result<(), SafetyError> {
        let _ = target_is_dir;
        let (ancestors, leaf) = self.split_rel(rel)?;
        let parent_fd = self.open_rel_dir(&ancestors, true)?;
        let full = self.root_abs.join(rel);
        rustix::fs::symlinkat(link_target, &*parent_fd, leaf)
            .errno_ctx("create sandbox symlink", &full)
    }
}

/// Root-pinned no-follow filesystem helper matching Unix `DirFdCache`'s API on Windows.
#[cfg(windows)]
pub(crate) struct DirFdCache {
    root_abs: PathBuf,
}

#[cfg(windows)]
impl DirFdCache {
    pub(crate) fn open(root: &Path) -> Result<Self, SafetyError> {
        let root_abs = resolve_path_non_strict(root)?;
        let meta = match fs::symlink_metadata(&root_abs) {
            Ok(m) => m,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(SafetyError::NotFound { path: root_abs });
            }
            Err(source) => return Err(source).io_ctx("lstat root directory", &root_abs),
        };
        if is_reparse_or_symlink(&meta) || !meta.file_type().is_dir() {
            return Err(SafetyError::Containment {
                detail: format!("non-real directory in root path: {}", root_abs.display()),
            });
        }
        Ok(Self { root_abs })
    }

    fn split_rel<'a>(
        &self,
        rel: &'a Path,
    ) -> Result<(Vec<&'a std::ffi::OsStr>, &'a std::ffi::OsStr), SafetyError> {
        let mut parts = Vec::new();
        for comp in rel.components() {
            match comp {
                Component::Normal(part) => parts.push(part),
                Component::CurDir => {}
                other => {
                    return Err(SafetyError::Containment {
                        detail: format!(
                            "non-normal path component {other:?} under {}",
                            self.root_abs.display()
                        ),
                    });
                }
            }
        }
        let Some((&leaf, ancestors)) = parts.split_last() else {
            return Err(SafetyError::Violation {
                detail: format!(
                    "relative leaf path is empty under {}",
                    self.root_abs.display()
                ),
            });
        };
        Ok((ancestors.to_vec(), leaf))
    }

    fn verify_or_create_ancestors(
        &self,
        ancestors: &[&std::ffi::OsStr],
        create: bool,
    ) -> Result<PathBuf, SafetyError> {
        let mut cur = self.root_abs.clone();
        for part in ancestors {
            cur.push(part);
            match fs::symlink_metadata(&cur) {
                Ok(meta) => {
                    if is_reparse_or_symlink(&meta) || !meta.file_type().is_dir() {
                        return Err(SafetyError::Containment {
                            detail: format!("non-real ancestor directory: {}", cur.display()),
                        });
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound && create => {
                    match fs::create_dir(&cur) {
                        Ok(()) => {}
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                        Err(source) => return Err(source).io_ctx("create dir", &cur),
                    }
                    let meta = fs::symlink_metadata(&cur).io_ctx("lstat created dir", &cur)?;
                    if is_reparse_or_symlink(&meta) || !meta.file_type().is_dir() {
                        return Err(SafetyError::Containment {
                            detail: format!("non-real ancestor directory: {}", cur.display()),
                        });
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    return Err(SafetyError::NotFound { path: cur });
                }
                Err(source) => return Err(source).io_ctx("lstat ancestor", &cur),
            }
        }
        Ok(cur)
    }

    #[cfg(any(feature = "config", test))]
    pub(crate) fn ensure_dir(&self, rel_dir: &Path) -> Result<PathBuf, SafetyError> {
        let mut parts = Vec::new();
        for comp in rel_dir.components() {
            match comp {
                Component::Normal(part) => parts.push(part),
                Component::CurDir => {}
                other => {
                    return Err(SafetyError::Containment {
                        detail: format!(
                            "non-normal dir component {other:?} under {}",
                            self.root_abs.display()
                        ),
                    });
                }
            }
        }
        self.verify_or_create_ancestors(&parts, true)
    }

    pub(crate) fn read_regular_nofollow(&self, rel: &Path) -> Result<Vec<u8>, SafetyError> {
        let (ancestors, leaf) = self.split_rel(rel)?;
        let parent = self.verify_or_create_ancestors(&ancestors, false)?;
        read_regular_nofollow(&parent.join(leaf))
    }

    pub(crate) fn readlink_nofollow(&self, rel: &Path) -> Result<String, SafetyError> {
        let (ancestors, leaf) = self.split_rel(rel)?;
        let parent = self.verify_or_create_ancestors(&ancestors, false)?;
        readlink_nofollow(&parent.join(leaf))
    }

    #[cfg(any(feature = "config", test))]
    pub(crate) fn create_exclusive_file(
        &self,
        rel: &Path,
        data: &[u8],
        sync: FsyncPolicy,
    ) -> Result<(), SafetyError> {
        let (ancestors, leaf) = self.split_rel(rel)?;
        let parent = self.verify_or_create_ancestors(&ancestors, true)?;
        let full = parent.join(leaf);
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&full)
            .io_ctx("exclusive create", &full)?;
        file.write_all(data).io_ctx("write sandbox file", &full)?;
        if sync == FsyncPolicy::Sync {
            file.sync_all().io_ctx("fsync sandbox file", &full)?;
        }
        Ok(())
    }

    #[cfg(feature = "config")]
    pub(crate) fn readlink_with_kind_nofollow(
        &self,
        rel: &Path,
    ) -> Result<(String, bool), SafetyError> {
        let (ancestors, leaf) = self.split_rel(rel)?;
        let parent = self.verify_or_create_ancestors(&ancestors, false)?;
        readlink_with_kind_nofollow_windows(&parent.join(leaf))
    }

    #[cfg(any(feature = "config", test))]
    pub(crate) fn create_symlink(
        &self,
        rel: &Path,
        link_target: &str,
        target_is_dir: bool,
    ) -> Result<(), SafetyError> {
        let (ancestors, leaf) = self.split_rel(rel)?;
        let parent = self.verify_or_create_ancestors(&ancestors, true)?;
        let full = parent.join(leaf);
        create_symlink_auto(link_target, &full, target_is_dir)
            .io_ctx("create sandbox symlink", &full)
    }
}

fn atomic_write_bytes(path: &Path, data: &[u8], sync: FsyncPolicy) -> Result<(), SafetyError> {
    let Some(parent) = path.parent() else {
        return Err(SafetyError::Containment {
            detail: format!("atomic write path has no parent: {}", path.display()),
        });
    };
    fs::create_dir_all(parent).io_ctx("create parent dirs", parent)?;

    let mut tmp = Builder::new()
        .prefix(".press-tmp-")
        .suffix("~")
        .tempfile_in(parent)
        .io_ctx("create temp file in", parent)?;
    tmp.write_all(data).io_ctx("write temp file for", path)?;
    tmp.flush().io_ctx("flush temp file for", path)?;
    if sync == FsyncPolicy::Sync {
        #[cfg(unix)]
        rustix::fs::fsync(tmp.as_file()).errno_ctx("fsync temp file for", path)?;
        #[cfg(not(unix))]
        tmp.as_file()
            .sync_all()
            .io_ctx("fsync temp file for", path)?;
    }
    if let Err(err) = tmp.persist(path) {
        return Err(err.error).io_ctx("atomic persist", path);
    }
    Ok(())
}

/// Atomically write `root/rel` with full containment and hardlink protection (G3 / G3+).
pub fn safe_write(
    root: &Path,
    rel: &SafeRelPath,
    data: &[u8],
    hardlink_policy: HardlinkPolicy,
) -> Result<PathBuf, SafetyError> {
    safe_write_with_sync(root, rel, data, hardlink_policy, FsyncPolicy::Sync)
}

/// Atomically write `root/rel` with explicit [`HardlinkPolicy`] and [`FsyncPolicy`].
pub fn safe_write_with_sync(
    root: &Path,
    rel: &SafeRelPath,
    data: &[u8],
    hardlink_policy: HardlinkPolicy,
    sync_policy: FsyncPolicy,
) -> Result<PathBuf, SafetyError> {
    let root_r = resolve_path_non_strict(root)?;
    let path = root_r.join(rel.to_path_buf());
    assert_under_root(&path, &root_r)?;
    if hardlink_policy == HardlinkPolicy::RefuseHardlinks {
        reject_hardlink(&path)?;
    }
    atomic_write_bytes(&path, data, sync_policy)?;
    Ok(path)
}

/// Restore permission bits without following a symlink swapped in at `path`.
pub fn chmod_nofollow(path: &Path, mode: u32) -> Result<(), SafetyError> {
    #[cfg(unix)]
    {
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let fd = match rustix::fs::openat(CWD, path, flags, Mode::empty()) {
            Ok(fd) => fd,
            Err(Errno::LOOP) => {
                return Err(SafetyError::Containment {
                    detail: format!("refusing chmod on symlink: {}", path.display()),
                });
            }
            Err(other) => return Err(other).errno_ctx("openat nofollow for chmod", path),
        };
        let unix_mode = Mode::from_bits_truncate(mode as _);
        rustix::fs::fchmod(&fd, unix_mode).errno_ctx("fchmod", path)
    }
    #[cfg(windows)]
    {
        let meta = fs::symlink_metadata(path).io_ctx("lstat for chmod", path)?;
        if is_reparse_or_symlink(&meta) {
            return Err(SafetyError::Containment {
                detail: format!("refusing chmod on symlink: {}", path.display()),
            });
        }
        let mut perms = meta.permissions();
        perms.set_readonly((mode & 0o200) == 0);
        fs::set_permissions(path, perms).io_ctx("set permissions", path)
    }
}

/// Write one control artifact, re-checking containment at the sink and creating a fresh inode (G4).
pub fn write_control(root: &Path, rel: &SafeRelPath, text: &str) -> Result<PathBuf, SafetyError> {
    safe_write(root, rel, text.as_bytes(), HardlinkPolicy::AllowHardlinks)
}

/// Create `root/rel` (including missing parents) under full containment (G3).
pub fn safe_mkdir(root: &Path, rel: &SafeRelPath) -> Result<PathBuf, SafetyError> {
    let root_r = resolve_path_non_strict(root)?;
    let path = root_r.join(rel.to_path_buf());
    assert_under_root(&path, &root_r)?;
    fs::create_dir_all(&path).io_ctx("create dir", &path)?;
    Ok(path)
}

/// Rename `root/src_rel` -> `root/dst_rel` under containment (G3).
pub fn safe_rename(
    root: &Path,
    src_rel: &SafeRelPath,
    dst_rel: &SafeRelPath,
) -> Result<(), SafetyError> {
    let root_r = resolve_path_non_strict(root)?;
    let src = root_r.join(src_rel.to_path_buf());
    let dst = root_r.join(dst_rel.to_path_buf());
    assert_under_root(&src, &root_r)?;
    assert_under_root(&dst, &root_r)?;
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).io_ctx("create rename parent", parent)?;
    }
    fs::rename(&src, &dst).io_ctx("rename", &src)
}

/// Check whether this host OS exposes an atomic no-replace rename primitive without touching disk.
pub fn require_rename_noreplace_host_support() -> Result<(), SafetyError> {
    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "ios",
        target_os = "windows"
    ))]
    {
        Ok(())
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "ios",
        target_os = "windows"
    )))]
    {
        Err(SafetyError::AtomicRenameUnavailable {
            detail: format!(
                "atomic no-replace rename is unsupported on {}",
                env::consts::OS
            ),
        })
    }
}

/// Atomically rename `src` to an absent `dst` without overwriting an existing destination.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "ios"))]
pub fn rename_noreplace(src: &Path, dst: &Path) -> Result<(), SafetyError> {
    match rustix::fs::renameat_with(CWD, src, CWD, dst, RenameFlags::NOREPLACE) {
        Ok(()) => Ok(()),
        Err(Errno::EXIST) => Err(SafetyError::FileExists {
            path: dst.to_path_buf(),
        }),
        Err(Errno::INVAL | Errno::NOSYS | Errno::NOTSUP) => {
            Err(SafetyError::AtomicRenameUnavailable {
                detail: format!("atomic no-replace rename unavailable for {}", dst.display()),
            })
        }
        Err(other) => Err(other).errno_ctx("rename_noreplace", dst),
    }
}

/// Atomically rename `src` to an absent `dst` without overwriting an existing destination.
#[cfg(windows)]
pub fn rename_noreplace(src: &Path, dst: &Path) -> Result<(), SafetyError> {
    let src_str = src.to_str().ok_or_else(|| SafetyError::Violation {
        detail: format!("non-UTF-8 rename source path: {}", src.display()),
    })?;
    let dst_str = dst.to_str().ok_or_else(|| SafetyError::Violation {
        detail: format!("non-UTF-8 rename destination path: {}", dst.display()),
    })?;
    match winsafe::MoveFileEx(src_str, Some(dst_str), winsafe::co::MOVEFILE::default()) {
        Ok(()) => Ok(()),
        Err(winsafe::co::ERROR::ALREADY_EXISTS | winsafe::co::ERROR::FILE_EXISTS) => {
            Err(SafetyError::FileExists {
                path: dst.to_path_buf(),
            })
        }
        Err(winsafe::co::ERROR::NOT_SUPPORTED | winsafe::co::ERROR::INVALID_FUNCTION) => {
            Err(SafetyError::AtomicRenameUnavailable {
                detail: format!("atomic no-replace rename unavailable for {}", dst.display()),
            })
        }
        Err(other) => Err(SafetyError::Io {
            context: format!("rename_noreplace {}", dst.display()),
            source: io::Error::from_raw_os_error(other.raw().cast_signed()),
        }),
    }
}

/// Probe atomic no-replace rename support on the filesystem hosting `source` and clean up.
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "ios",
    target_os = "windows"
))]
pub fn require_rename_noreplace_support(source: &Path) -> Result<(), SafetyError> {
    let Some(parent) = source.parent() else {
        return Err(SafetyError::Violation {
            detail: format!(
                "atomic no-replace rename probe failed for {}: no parent directory",
                source.display()
            ),
        });
    };
    let probe_dir = Builder::new()
        .prefix(".press-rename-probe-")
        .tempdir_in(parent)
        .io_ctx("create rename probe dir beside", source)?;
    let probe = resolve_path_non_strict(probe_dir.path())?;
    let probe_source = probe.join("source");
    let probe_destination = probe.join("destination");

    fs::write(&probe_source, b"source\n").io_ctx("write rename probe source", &probe_source)?;
    rename_noreplace(&probe_source, &probe_destination)?;

    if fs::symlink_metadata(&probe_source).is_ok()
        || read_regular_nofollow(&probe_destination)? != b"source\n"
    {
        return Err(SafetyError::AtomicRenameUnavailable {
            detail: format!(
                "atomic no-replace rename probe produced an invalid result beside {}",
                source.display()
            ),
        });
    }

    let occupied_source = probe.join("occupied-source");
    fs::write(&occupied_source, b"new source\n")
        .io_ctx("write occupied probe source", &occupied_source)?;
    match rename_noreplace(&occupied_source, &probe_destination) {
        Err(SafetyError::FileExists { .. }) => {}
        Ok(()) => {
            return Err(SafetyError::AtomicRenameUnavailable {
                detail: format!(
                    "atomic no-replace rename probe replaced an occupied destination beside {}",
                    source.display()
                ),
            });
        }
        Err(other) => return Err(other),
    }

    if read_regular_nofollow(&occupied_source)? != b"new source\n"
        || read_regular_nofollow(&probe_destination)? != b"source\n"
    {
        return Err(SafetyError::AtomicRenameUnavailable {
            detail: format!(
                "atomic no-replace rename probe changed protected content beside {}",
                source.display()
            ),
        });
    }
    Ok(())
}

/// Rename after an immediate occupancy `lstat` check, without kernel atomic protection.
pub fn rename_noreplace_best_effort(src: &Path, dst: &Path) -> Result<(), SafetyError> {
    match fs::symlink_metadata(dst) {
        Ok(_) => {
            return Err(SafetyError::FileExists {
                path: dst.to_path_buf(),
            });
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(source) => return Err(source).io_ctx("lstat", dst),
    }
    fs::rename(src, dst).io_ctx("rename", src)
}

/// Build a Git-safe environment (G5): global/system config neutralized and location overrides cleared.
#[must_use]
pub fn scrubbed_git_env(
    base: Option<&BTreeMap<String, String>>,
    extra: Option<&BTreeMap<String, String>>,
) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = match base {
        Some(map) => map.clone(),
        None => env::vars().collect(),
    };
    #[cfg(windows)]
    {
        const HARDENED_KEYS: &[&str] = &[
            "GIT_CONFIG_GLOBAL",
            "GIT_CONFIG_SYSTEM",
            "GIT_CONFIG_NOSYSTEM",
            "GIT_TERMINAL_PROMPT",
        ];
        env.retain(|k, _| {
            let upper = k.to_ascii_uppercase();
            !GIT_ENV_UNSET.contains(&upper.as_str())
                && !HARDENED_KEYS.contains(&upper.as_str())
                && !upper.starts_with("GIT_CONFIG_KEY_")
                && !upper.starts_with("GIT_CONFIG_VALUE_")
        });
    }
    #[cfg(not(windows))]
    {
        for key in GIT_ENV_UNSET {
            env.remove(*key);
        }
        env.retain(|k, _| !k.starts_with("GIT_CONFIG_KEY_") && !k.starts_with("GIT_CONFIG_VALUE_"));
    }
    env.insert("GIT_CONFIG_GLOBAL".to_owned(), DEVNULL.to_owned());
    env.insert("GIT_CONFIG_SYSTEM".to_owned(), DEVNULL.to_owned());
    env.insert("GIT_CONFIG_NOSYSTEM".to_owned(), "1".to_owned());
    env.insert("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned());
    if let Some(extra_map) = extra {
        for (k, v) in extra_map {
            #[cfg(windows)]
            env.retain(|existing, _| !existing.eq_ignore_ascii_case(k));
            env.insert(k.clone(), v.clone());
        }
    }
    env
}

/// Return `-c` flags for every on-target Git invocation (G5+).
#[must_use]
pub fn git_hardening_args() -> Vec<String> {
    vec![
        "-c".to_owned(),
        "core.fsmonitor=".to_owned(),
        "-c".to_owned(),
        format!("core.hooksPath={DEVNULL}"),
        "-c".to_owned(),
        "protocol.ext.allow=never".to_owned(),
        "-c".to_owned(),
        "commit.gpgsign=false".to_owned(),
    ]
}

fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        if let Some(profile) = env::var_os("USERPROFILE")
            && !profile.is_empty()
        {
            return Some(PathBuf::from(profile));
        }
        if let (Some(drive), Some(path)) = (env::var_os("HOMEDRIVE"), env::var_os("HOMEPATH")) {
            let mut combined = PathBuf::from(drive);
            combined.push(path);
            return Some(combined);
        }
        env::var_os("HOME").map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        env::var_os("HOME").map(PathBuf::from)
    }
}

/// Refuse a sandbox root that is dangerous to own or clean up (G6).
///
/// Rejects the filesystem root, `$HOME`, the cwd, any ancestor of cwd/home, a symlinked root,
/// or a root that is not disjoint from `target`.
pub fn refuse_unsafe_root(root: &Path, target: Option<&Path>) -> Result<(), SafetyError> {
    if let Ok(meta) = fs::symlink_metadata(root)
        && is_reparse_or_symlink(&meta)
    {
        return Err(SafetyError::Violation {
            detail: format!("sandbox root must not be a symlink: {}", root.display()),
        });
    }
    let root_r = resolve_path_non_strict(root)?;
    let cwd_r = env::current_dir()
        .ok()
        .and_then(|p| resolve_path_non_strict(&p).ok());
    let home_r = home_dir().and_then(|p| resolve_path_non_strict(&p).ok());

    if root_r.parent().is_none()
        || cwd_r.as_deref() == Some(root_r.as_path())
        || home_r.as_deref() == Some(root_r.as_path())
    {
        return Err(SafetyError::Violation {
            detail: format!("refusing dangerous sandbox root: {}", root_r.display()),
        });
    }
    for anchor in [cwd_r.as_deref(), home_r.as_deref()].into_iter().flatten() {
        if is_within(anchor, &root_r) {
            return Err(SafetyError::Violation {
                detail: format!(
                    "sandbox root {} is an ancestor of {}",
                    root_r.display(),
                    anchor.display()
                ),
            });
        }
    }
    if let Some(target_path) = target {
        let target_r = resolve_path_non_strict(target_path)?;
        if is_within(&root_r, &target_r) || is_within(&target_r, &root_r) {
            return Err(SafetyError::Violation {
                detail: format!(
                    "sandbox root {} is not disjoint from target {}",
                    root_r.display(),
                    target_r.display()
                ),
            });
        }
    }
    Ok(())
}

/// Make read-only entries (such as Git loose objects under `.git/objects`) writable so teardown
/// removes the entire owned tree cleanly.
fn make_tree_writable_and_remove(path: &Path) -> io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err),
    };
    if is_reparse_or_symlink(&meta) || !meta.file_type().is_dir() {
        if let Err(err) = fs::remove_file(path) {
            #[cfg(unix)]
            if err.kind() == io::ErrorKind::PermissionDenied && !meta.file_type().is_symlink() {
                let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
                return fs::remove_file(path);
            }
            #[cfg(windows)]
            {
                if is_reparse_or_symlink(&meta) {
                    if fs::remove_dir(path).is_ok() {
                        return Ok(());
                    }
                } else if err.kind() == io::ErrorKind::PermissionDenied {
                    let mut perms = meta.permissions();
                    #[expect(
                        clippy::permissions_set_readonly_false,
                        reason = "Windows-only cleanup clears NTFS read-only bit before deleting owned sandbox files"
                    )]
                    perms.set_readonly(false);
                    let _ = fs::set_permissions(path, perms);
                    return fs::remove_file(path);
                }
            }
            return Err(err);
        }
        return Ok(());
    }

    #[cfg(unix)]
    if (meta.permissions().mode() & 0o700) != 0o700 {
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    }
    #[cfg(windows)]
    if meta.permissions().readonly() {
        let mut perms = meta.permissions();
        #[expect(
            clippy::permissions_set_readonly_false,
            reason = "Windows-only cleanup clears NTFS read-only bit before removing owned sandbox directories"
        )]
        perms.set_readonly(false);
        let _ = fs::set_permissions(path, perms);
    }
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        make_tree_writable_and_remove(&entry.path())?;
    }
    fs::remove_dir(path)
}

/// Remove `root` only if it is our owned `press-verify-*` temp child inside the system temp dir.
pub(crate) fn owned_rmtree(root: &Path) -> Result<(), SafetyError> {
    if fs::symlink_metadata(root).is_err() {
        return Ok(());
    }
    let root_r = resolve_path_non_strict(root)?;
    // ast-grep-ignore: rs-predictable-temp -- verifying ownership boundary for tempfile::Builder sandbox
    let tmp_r = resolve_path_non_strict(&env::temp_dir())?;
    let is_owned_name = root_r
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("press-verify-"));
    if is_owned_name && is_within(&root_r, &tmp_r) {
        make_tree_writable_and_remove(&root_r).io_ctx("remove owned sandbox", &root_r)
    } else {
        Err(SafetyError::Violation {
            detail: format!("refusing to rmtree non-owned path: {}", root.display()),
        })
    }
}

/// RAII private `0700` sandbox directory created in `env::temp_dir()` and cleaned up on drop (G6).
#[derive(Debug)]
pub struct OwnedSandbox {
    path: PathBuf,
}

impl OwnedSandbox {
    /// Create a new private `0700` sandbox root disjoint from `target`.
    pub fn new(target: Option<&Path>) -> Result<Self, SafetyError> {
        let raw_dir = Builder::new()
            .prefix("press-verify-")
            .tempdir()
            .io_ctx("create owned sandbox", Path::new("press-verify"))?
            .keep();

        #[cfg(unix)]
        if let Err(err) = fs::set_permissions(&raw_dir, fs::Permissions::from_mode(0o700))
            .io_ctx("chmod 0700", &raw_dir)
        {
            let _ = owned_rmtree(&raw_dir);
            return Err(err);
        }

        if let Err(err) = refuse_unsafe_root(&raw_dir, target) {
            let _ = owned_rmtree(&raw_dir);
            return Err(err);
        }

        let resolved = match resolve_path_non_strict(&raw_dir) {
            Ok(path) => path,
            Err(err) => {
                let _ = owned_rmtree(&raw_dir);
                return Err(err);
            }
        };
        Ok(Self { path: resolved })
    }

    /// Resolved path of the owned sandbox directory.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for OwnedSandbox {
    fn drop(&mut self) {
        let _ = owned_rmtree(&self.path);
    }
}

/// True only for a regular file, using `lstat` (no follow, no open) (G8).
#[must_use]
pub fn is_regular_lstat(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|meta| meta.file_type().is_file() && !is_reparse_or_symlink(&meta))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::env;
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    #[cfg(unix)]
    use std::process::Command;

    use tempfile::TempDir;

    use super::{
        DEVNULL, FsyncPolicy, HardlinkPolicy, OwnedSandbox, SafeRelPath, SafetyError,
        assert_ancestors_real, assert_under_root, chmod_nofollow, closure_remedy_argv,
        create_symlink_auto, file_identity_nofollow, git_hardening_args, is_regular_lstat,
        owned_rmtree, read_regular_nofollow, readlink_nofollow, refuse_unsafe_root,
        rename_noreplace, rename_noreplace_best_effort, require_rename_noreplace_host_support,
        require_rename_noreplace_support, resolve_path_non_strict, resolve_target_path, safe_mkdir,
        safe_rename, safe_write, safe_write_with_sync, scrubbed_git_env, write_control,
    };

    fn canonical_tempdir() -> (TempDir, PathBuf) {
        let td = TempDir::new().expect("create tempdir");
        let path = resolve_target_path(Path::new("."), td.path());
        (td, path)
    }

    /// Windows refuses to look for such a name, so no file can have it.
    #[test]
    fn a_name_that_no_file_can_have_is_only_missing() {
        let (_td, root) = canonical_tempdir();
        for name in ["*.sh", "*/a.sh", "gone/?.sh"] {
            let path = root.join(name);
            assert_under_root(&path, &root).expect(name);
            assert_ancestors_real(&path, &root).expect(name);
        }
    }

    // G2 / G2+ — SafeRelPath hostile inputs (ported from test_safety.py)
    #[test]
    fn saferelpath_rejects_hostile_inputs() {
        let hostile = [
            "",
            ".",
            "..",
            "a/../b",
            "/etc/passwd",
            "sub/dir/",
            "a//b",
            "a/./b",
            "C:/windows",
            "C:\\windows",
            "\\\\server\\share",
            ".git/config",
            ".git",
            "sub/.GIT/x",
            "sub/.Git/x",
            "x/git~1/y",
            "a/.git./b",
            "a/.git /b",
            "..\\x",
            "a\\.git\\b",
        ];
        for raw in hostile {
            let err = SafeRelPath::new(raw);
            assert!(
                matches!(err, Err(SafetyError::UnsafePath { .. })),
                "SafeRelPath must reject hostile input {raw:?}, got {err:?}"
            );
        }
    }

    #[test]
    fn saferelpath_accepts_clean_and_windows_normalized_paths() {
        let clean = SafeRelPath::new("src/demo_widget/cli.py").expect("clean path");
        assert_eq!(clean.as_posix(), "src/demo_widget/cli.py");
        assert_eq!(clean.to_string(), "src/demo_widget/cli.py");
        assert_eq!(clean.as_ref(), "src/demo_widget/cli.py");
        assert_eq!(clean.parts(), &["src", "demo_widget", "cli.py"]);

        let git_dir = SafeRelPath::new("docs/git/usage.md").expect("bare git dir is valid");
        assert_eq!(git_dir.as_posix(), "docs/git/usage.md");

        let win = SafeRelPath::new("press\\press-receipt.toml").expect("windows sep normalized");
        assert_eq!(win.as_posix(), "press/press-receipt.toml");

        for raw in ["sub/.GIT/x", "a/.git./b", "x/git~1/y"] {
            assert!(
                matches!(
                    SafeRelPath::from_os_path(Path::new(raw)),
                    Err(SafetyError::UnsafePath { .. })
                ),
                "from_os_path must still reject dotgit variant {raw:?}"
            );
        }
        #[cfg(unix)]
        assert_eq!(
            SafeRelPath::from_os_path(Path::new("src/a:b.txt"))
                .expect("literal posix colon allowed on unix")
                .as_posix(),
            "src/a:b.txt"
        );
        #[cfg(windows)]
        assert!(matches!(
            SafeRelPath::from_os_path(Path::new("src/a:b.txt")),
            Err(SafetyError::UnsafePath { .. })
        ));
    }

    // G3 — containment, safe_write, safe_mkdir, safe_rename, chmod_nofollow
    #[test]
    fn safe_write_creates_parents_and_refuses_symlink_and_hardlink() {
        let (_td, base) = canonical_tempdir();
        let root = base.join("root");
        let outside = base.join("outside");
        fs::create_dir_all(&root).expect("mkdir root");
        fs::create_dir_all(&outside).expect("mkdir outside");

        let rel = SafeRelPath::new("a/b/c.txt").expect("rel");
        let written =
            safe_write(&root, &rel, b"hello", HardlinkPolicy::RefuseHardlinks).expect("write");
        assert_eq!(written, root.join("a/b/c.txt"));
        assert_eq!(fs::read_to_string(&written).expect("read"), "hello");

        let skip_rel = SafeRelPath::new("a/b/d.txt").expect("rel");
        let written_nosync = safe_write_with_sync(
            &root,
            &skip_rel,
            b"nosync",
            HardlinkPolicy::RefuseHardlinks,
            FsyncPolicy::SkipSync,
        )
        .expect("write nosync");
        assert_eq!(fs::read_to_string(&written_nosync).expect("read"), "nosync");

        create_symlink_auto(&outside, &root.join("link"), true).expect("symlink outside");
        let escape = SafeRelPath::new("link/victim.txt").expect("rel");
        let err = safe_write(&root, &escape, b"escaped", HardlinkPolicy::RefuseHardlinks);
        assert!(
            matches!(err, Err(SafetyError::Containment { .. })),
            "safe_write must refuse symlinked ancestor: {err:?}"
        );
        assert!(
            !outside.join("victim.txt").exists(),
            "outside victim must never be created"
        );

        // Symlink staying inside root must still be rejected by assert_under_root.
        fs::create_dir_all(root.join("real")).expect("mkdir real");
        create_symlink_auto(root.join("real"), &root.join("inner_link"), true)
            .expect("symlink inner");
        assert!(
            matches!(
                assert_under_root(&root.join("inner_link/f.txt"), &root),
                Err(SafetyError::Containment { .. })
            ),
            "assert_under_root must reject in-root symlink ancestor"
        );
        assert!(
            matches!(
                assert_ancestors_real(&root.join("inner_link/f.txt"), &root),
                Err(SafetyError::Containment { .. })
            ),
            "assert_ancestors_real must reject symlink ancestor"
        );
        // Symlink leaf itself is tolerated by assert_ancestors_real.
        assert!(
            assert_ancestors_real(&root.join("inner_link"), &root).is_ok(),
            "assert_ancestors_real must tolerate symlink leaf"
        );

        // Hardlink refusal on safe_write vs new-inode safety on write_control.
        let tracked = root.join("tracked.txt");
        fs::write(&tracked, "OLD").expect("write tracked");
        let victim = outside.join("victim");
        fs::hard_link(&tracked, &victim).expect("hardlink");
        let tracked_rel = SafeRelPath::new("tracked.txt").expect("rel");
        assert!(
            matches!(
                safe_write(&root, &tracked_rel, b"NEW", HardlinkPolicy::RefuseHardlinks),
                Err(SafetyError::Hardlink { .. })
            ),
            "safe_write must refuse hardlinked target"
        );
        assert_eq!(fs::read_to_string(&victim).expect("read"), "OLD");

        let control_rel = SafeRelPath::new("press/press-source.toml").expect("rel");
        let control = root.join("press/press-source.toml");
        fs::create_dir_all(control.parent().expect("parent")).expect("mkdir press");
        fs::write(&control, "OLD").expect("write control");
        let ctrl_victim = outside.join("ctrl_victim");
        fs::hard_link(&control, &ctrl_victim).expect("hardlink control");
        let old_ino = file_identity_nofollow(&control).expect("meta").ino;
        write_control(&root, &control_rel, "NEW").expect("write_control");
        assert_eq!(fs::read_to_string(&control).expect("read"), "NEW");
        assert_eq!(fs::read_to_string(&ctrl_victim).expect("read"), "OLD");
        assert_ne!(
            file_identity_nofollow(&control).expect("meta").ino,
            old_ino,
            "write_control must allocate a new inode"
        );

        // chmod_nofollow updates regular file and rejects symlink.
        chmod_nofollow(&control, 0o640).expect("chmod regular");
        #[cfg(unix)]
        assert_eq!(
            fs::metadata(&control).expect("meta").permissions().mode() & 0o777,
            0o640
        );
        assert!(
            matches!(
                chmod_nofollow(&root.join("inner_link"), 0o600),
                Err(SafetyError::Containment { .. })
            ),
            "chmod_nofollow must reject symlink"
        );
    }

    #[test]
    fn safe_mkdir_and_safe_rename_enforce_containment() {
        let (_td, base) = canonical_tempdir();
        let root = base.join("root");
        let outside = base.join("outside");
        fs::create_dir_all(&root).expect("mkdir root");
        fs::create_dir_all(&outside).expect("mkdir outside");

        let sub = SafeRelPath::new("sub/dir").expect("rel");
        let created = safe_mkdir(&root, &sub).expect("safe_mkdir");
        assert!(created.is_dir(), "safe_mkdir must create directory");

        fs::create_dir_all(root.join("src")).expect("mkdir src");
        fs::write(root.join("src/f"), "x").expect("write f");
        safe_rename(
            &root,
            &SafeRelPath::new("src").expect("src"),
            &SafeRelPath::new("dst").expect("dst"),
        )
        .expect("safe_rename");
        assert_eq!(fs::read_to_string(root.join("dst/f")).expect("read"), "x");
        assert!(!root.join("src").exists(), "old src must be gone");

        create_symlink_auto(&outside, &root.join("link"), true).expect("symlink");
        fs::create_dir_all(root.join("real")).expect("mkdir real");
        let err = safe_rename(
            &root,
            &SafeRelPath::new("real").expect("real"),
            &SafeRelPath::new("link/moved").expect("moved"),
        );
        assert!(
            matches!(err, Err(SafetyError::Containment { .. })),
            "safe_rename must refuse symlinked destination ancestor: {err:?}"
        );
        assert!(!outside.join("moved").exists(), "outside must be untouched");
    }

    #[test]
    fn rename_noreplace_and_best_effort_preserve_existing_destination() {
        let (_td, base) = canonical_tempdir();
        require_rename_noreplace_host_support().expect("host supports atomic noreplace rename");

        let src_dir = base.join("source");
        fs::create_dir_all(&src_dir).expect("mkdir");
        fs::write(src_dir.join("file.txt"), "source\n").expect("write");
        let dst_dir = base.join("destination");
        rename_noreplace(&src_dir, &dst_dir).expect("rename dir to absent dst");
        assert_eq!(
            fs::read_to_string(dst_dir.join("file.txt")).expect("read"),
            "source\n"
        );
        assert!(!src_dir.exists(), "source dir must be moved");

        let src_file = base.join("src.txt");
        let dst_file = base.join("dst.txt");
        fs::write(&src_file, "source\n").expect("write src");
        fs::write(&dst_file, "destination\n").expect("write dst");
        assert!(
            matches!(
                rename_noreplace(&src_file, &dst_file),
                Err(SafetyError::FileExists { .. })
            ),
            "rename_noreplace must refuse existing destination"
        );
        assert_eq!(fs::read_to_string(&src_file).expect("read"), "source\n");
        assert_eq!(
            fs::read_to_string(&dst_file).expect("read"),
            "destination\n"
        );

        require_rename_noreplace_support(&src_file).expect("probe must pass on local fs");

        assert!(
            matches!(
                rename_noreplace_best_effort(&src_file, &dst_file),
                Err(SafetyError::FileExists { .. })
            ),
            "best-effort rename must refuse existing destination"
        );
        let absent = base.join("absent.txt");
        rename_noreplace_best_effort(&src_file, &absent).expect("best-effort move to absent");
        assert_eq!(fs::read_to_string(&absent).expect("read"), "source\n");
    }

    #[test]
    fn scrubbed_git_env_and_hardening_args_neutralize_overrides() {
        let mut base = BTreeMap::new();
        base.insert("PATH".to_owned(), "/usr/bin".to_owned());
        base.insert("GIT_DIR".to_owned(), "/evil/.git".to_owned());
        base.insert("GIT_EXEC_PATH".to_owned(), "/evil/bin".to_owned());
        base.insert("GIT_CONFIG".to_owned(), "/evil/config".to_owned());
        base.insert("GIT_CONFIG_KEY_0".to_owned(), "core.fsmonitor".to_owned());
        base.insert("GIT_CONFIG_VALUE_0".to_owned(), "/evil/hook".to_owned());

        let mut extra = BTreeMap::new();
        extra.insert("GIT_AUTHOR_NAME".to_owned(), "Press".to_owned());

        let env = scrubbed_git_env(Some(&base), Some(&extra));
        assert!(!env.contains_key("GIT_DIR"), "GIT_DIR must be cleared");
        assert!(
            !env.contains_key("GIT_EXEC_PATH"),
            "GIT_EXEC_PATH must be cleared"
        );
        assert!(
            !env.contains_key("GIT_CONFIG"),
            "GIT_CONFIG must be cleared"
        );
        assert!(
            !env.contains_key("GIT_CONFIG_KEY_0"),
            "GIT_CONFIG_KEY_* must be cleared"
        );
        assert_eq!(
            env.get("GIT_CONFIG_GLOBAL").map(String::as_str),
            Some(DEVNULL)
        );
        assert_eq!(
            env.get("GIT_CONFIG_SYSTEM").map(String::as_str),
            Some(DEVNULL)
        );
        assert_eq!(
            env.get("GIT_CONFIG_NOSYSTEM").map(String::as_str),
            Some("1")
        );
        assert_eq!(
            env.get("GIT_TERMINAL_PROMPT").map(String::as_str),
            Some("0")
        );
        assert_eq!(
            env.get("GIT_AUTHOR_NAME").map(String::as_str),
            Some("Press")
        );

        let args = git_hardening_args();
        let joined = args.join(" ");
        assert!(
            joined.contains("core.fsmonitor="),
            "must neutralize fsmonitor"
        );
        assert!(
            joined.contains(&format!("core.hooksPath={DEVNULL}")),
            "must neutralize hooksPath"
        );
        assert!(
            joined.contains("protocol.ext.allow=never"),
            "must neutralize ext transport"
        );
        assert!(
            joined.contains("commit.gpgsign=false"),
            "must disable gpgsign"
        );
    }

    #[test]
    fn owned_sandbox_and_refuse_unsafe_root_guards() {
        let (_td, base) = canonical_tempdir();
        let keep = base.join("outside/keep");
        fs::create_dir_all(keep.parent().expect("parent")).expect("mkdir");
        fs::write(&keep, "keep").expect("write keep");

        let saved_path: PathBuf;
        {
            let sb = OwnedSandbox::new(Some(&base)).expect("create sandbox");
            saved_path = sb.path().to_path_buf();
            assert!(saved_path.is_dir(), "sandbox must exist as directory");
            assert!(
                saved_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("press-verify-")),
                "sandbox must use press-verify- prefix"
            );
            #[cfg(unix)]
            assert_eq!(
                fs::metadata(&saved_path)
                    .expect("meta")
                    .permissions()
                    .mode()
                    & 0o777,
                0o700,
                "sandbox must be 0700"
            );
            // Plant a read-only loose git object inside sandbox to verify Drop clears +w and removes.
            let objs = saved_path.join("self/.git/objects/05");
            fs::create_dir_all(&objs).expect("mkdir objects");
            let obj = objs.join("cafebabe");
            fs::write(&obj, "loose object").expect("write object");
            #[cfg(unix)]
            fs::set_permissions(&obj, fs::Permissions::from_mode(0o444)).expect("chmod 0444");
            #[cfg(windows)]
            {
                let mut perms = fs::metadata(&obj).expect("meta").permissions();
                perms.set_readonly(true);
                fs::set_permissions(&obj, perms).expect("set readonly");
            }
        }
        assert!(!saved_path.exists(), "sandbox must be removed on Drop");
        assert_eq!(fs::read_to_string(&keep).expect("read keep"), "keep");

        assert!(
            refuse_unsafe_root(Path::new("/"), None).is_err(),
            "filesystem root must be refused"
        );
        if let Some(home) = env::var_os("HOME").or_else(|| env::var_os("USERPROFILE")) {
            assert!(
                refuse_unsafe_root(Path::new(&home), None).is_err(),
                "HOME must be refused"
            );
        }
        let cwd = env::current_dir().expect("cwd");
        assert!(
            refuse_unsafe_root(&cwd, None).is_err(),
            "cwd must be refused"
        );
        if let Some(parent) = cwd.parent() {
            assert!(
                refuse_unsafe_root(parent, None).is_err(),
                "ancestor of cwd must be refused"
            );
        }
        assert!(
            refuse_unsafe_root(&base.join("sb"), Some(&base)).is_err(),
            "non-disjoint root under target must be refused"
        );
        {
            let real = base.join("real_sb");
            fs::create_dir_all(&real).expect("mkdir");
            let link = base.join("link_sb");
            create_symlink_auto(&real, &link, true).expect("symlink");
            assert!(
                refuse_unsafe_root(&link, None).is_err(),
                "symlinked sandbox root must be refused"
            );
        }
        // owned_rmtree refuses non-owned paths.
        assert!(
            owned_rmtree(&base).is_err(),
            "owned_rmtree must refuse non-owned directory"
        );
    }

    #[test]
    fn nofollow_reads_and_is_regular_lstat_discipline() {
        let (_td, base) = canonical_tempdir();
        let reg = base.join("f.txt");
        fs::write(&reg, b"hello bytes").expect("write");
        assert!(is_regular_lstat(&reg), "regular file must return true");
        assert_eq!(
            read_regular_nofollow(&reg).expect("read regular"),
            b"hello bytes"
        );

        let dir = base.join("d");
        fs::create_dir_all(&dir).expect("mkdir");
        assert!(!is_regular_lstat(&dir), "directory must return false");
        assert!(
            matches!(
                read_regular_nofollow(&dir),
                Err(SafetyError::NonRegularFile { .. })
            ),
            "read_regular_nofollow must reject directory"
        );
        assert!(
            !is_regular_lstat(&base.join("missing")),
            "missing path must return false"
        );
        assert!(
            matches!(
                read_regular_nofollow(&base.join("missing")),
                Err(SafetyError::NotFound { .. })
            ),
            "read_regular_nofollow must return NotFound for missing file"
        );

        let link = base.join("l");
        create_symlink_auto(&reg, &link, false).expect("symlink");
        assert!(!is_regular_lstat(&link), "symlink must return false");
        assert!(
            matches!(
                read_regular_nofollow(&link),
                Err(SafetyError::NonRegularFile { .. })
            ),
            "read_regular_nofollow must refuse symlink leaf"
        );
        assert_eq!(
            readlink_nofollow(&link).expect("readlink"),
            reg.to_string_lossy()
        );
        assert!(
            readlink_nofollow(&reg).is_err(),
            "readlink_nofollow must reject regular file"
        );

        // Symlink ancestor refusal on read_regular_nofollow and readlink_nofollow.
        let dir_link = base.join("dir_link");
        create_symlink_auto(&dir, &dir_link, true).expect("dir symlink");
        fs::write(dir.join("inner.txt"), "x").expect("write inner");
        assert!(
            read_regular_nofollow(&dir_link.join("inner.txt")).is_err(),
            "read_regular_nofollow must refuse symlink ancestor"
        );

        #[cfg(unix)]
        {
            // FIFO test via mkfifo command (no unsafe libc call needed in tests).
            let fifo = base.join("pipe");
            if Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .is_ok_and(|s| s.success())
            {
                assert!(!is_regular_lstat(&fifo), "FIFO must return false");
                assert!(
                    matches!(
                        read_regular_nofollow(&fifo),
                        Err(SafetyError::NonRegularFile { .. })
                    ),
                    "read_regular_nofollow must reject FIFO without blocking"
                );
            }
        }

        // Verify closure error formatting & remedy_argv.
        let findings: Vec<(String, String)> = (0..22)
            .map(|i| ("absent".to_owned(), format!("dir/file-{i:02}.pyc")))
            .collect();
        let err = SafetyError::RenameClosureUnauthorized {
            source_prefix: "dir".to_owned(),
            findings,
            phase: "plan".to_owned(),
        };
        let rendered = err.to_string();
        assert!(
            rendered.contains("22 node(s)") && rendered.contains("(2 more)"),
            "closure refusal must cap rendered findings at 20: {rendered}"
        );
        let (preview, remove) = closure_remedy_argv(&base, "dir");
        assert!(
            preview.contains(&"-ndX".to_owned()),
            "preview must use -ndX"
        );
        assert!(remove.contains(&"-fdX".to_owned()), "remove must use -fdX");

        // Verify non-strict resolution handles missing tails.
        let missing_tail = resolve_path_non_strict(&base.join("does/not/exist")).expect("resolve");
        assert_eq!(missing_tail, base.join("does/not/exist"));
    }

    #[test]
    fn safety_error_paths_and_read_only_sandbox_cleanup() {
        let (_td, base) = canonical_tempdir();
        let root = base.join("root");
        let outside = base.join("outside");
        fs::create_dir_all(&root).expect("mkdir root");
        fs::create_dir_all(&outside).expect("mkdir outside");

        // Outside-root containment refusal.
        assert!(
            matches!(
                assert_under_root(&outside.join("x.txt"), &root),
                Err(SafetyError::Containment { .. })
            ),
            "path outside root must be rejected"
        );
        assert!(
            matches!(
                assert_ancestors_real(&outside.join("x.txt"), &root),
                Err(SafetyError::Containment { .. })
            ),
            "assert_ancestors_real outside root must be rejected"
        );

        // Missing file/ancestor and root-path nofollow error branches.
        assert!(
            matches!(
                read_regular_nofollow(&base.join("missing_dir/leaf.txt")),
                Err(SafetyError::NotFound { .. })
            ),
            "missing ancestor returns NotFound"
        );
        assert!(
            matches!(
                read_regular_nofollow(Path::new("/")),
                Err(SafetyError::Violation { .. })
            ),
            "root directory has no leaf"
        );
        assert!(
            matches!(
                readlink_nofollow(&base.join("no_such_link")),
                Err(SafetyError::NotFound { .. })
            ),
            "missing symlink returns NotFound"
        );

        // OS error paths via io_ctx / errno_ctx.
        assert!(
            matches!(
                require_rename_noreplace_support(Path::new("/")),
                Err(SafetyError::Violation { .. })
            ),
            "root path has no parent for probe"
        );
        assert!(
            matches!(
                rename_noreplace(&base.join("no_src"), &base.join("no_dst")),
                Err(SafetyError::Io { .. })
            ),
            "missing rename_noreplace source returns Io"
        );
        assert!(
            matches!(
                rename_noreplace_best_effort(&base.join("no_src"), &base.join("no_dst")),
                Err(SafetyError::Io { .. })
            ),
            "missing best-effort source returns Io"
        );
        assert!(
            matches!(
                chmod_nofollow(&base.join("no_such_file"), 0o600),
                Err(SafetyError::Io { .. })
            ),
            "chmod_nofollow on missing file returns Io"
        );

        // owned_rmtree on already-missing path is a no-op Ok(()).
        owned_rmtree(&base.join("already-gone")).expect("missing owned_rmtree is ok");

        // Read-only subdirectory (0500) inside OwnedSandbox is cleaned up cleanly on Drop.
        let saved: PathBuf;
        {
            let sb = OwnedSandbox::new(Some(&root)).expect("sandbox");
            saved = sb.path().to_path_buf();
            let ro_dir = saved.join("ro_dir");
            fs::create_dir_all(&ro_dir).expect("mkdir ro_dir");
            fs::write(ro_dir.join("inner.txt"), "data").expect("write inner");
            #[cfg(unix)]
            fs::set_permissions(&ro_dir, fs::Permissions::from_mode(0o500)).expect("chmod 0500");
        }
        assert!(
            !saved.exists(),
            "read-only subdir inside sandbox must be removed"
        );

        // Default process-env scrubbed_git_env(None, None).
        let ambient = scrubbed_git_env(None, None);
        assert_eq!(
            ambient.get("GIT_CONFIG_NOSYSTEM").map(String::as_str),
            Some("1")
        );
        assert_eq!(
            ambient.get("GIT_TERMINAL_PROMPT").map(String::as_str),
            Some("0")
        );
    }

    #[cfg(unix)]
    #[test]
    fn git_hardening_blocks_global_and_on_target_fsmonitor_hooks_and_git_dir() {
        let (_td, base) = canonical_tempdir();
        let repo = base.join("repo");
        fs::create_dir_all(&repo).expect("mkdir repo");

        let run_clean_git = |cwd: &Path, args: &[&str]| {
            let mut cmd = Command::new("git");
            cmd.current_dir(cwd)
                .env_clear()
                .envs(scrubbed_git_env(None, None))
                .args(git_hardening_args())
                .args(args);
            let out = cmd.output().expect("spawn git");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).into_owned()
        };

        run_clean_git(&repo, &["init", "-b", "main"]);
        run_clean_git(&repo, &["config", "user.name", "Test"]);
        run_clean_git(&repo, &["config", "user.email", "test@example.com"]);
        fs::write(repo.join("a.txt"), "hello\n").expect("write a.txt");
        run_clean_git(&repo, &["add", "a.txt"]);
        run_clean_git(&repo, &["commit", "-m", "init"]);

        // Plant executable marker script.
        let marker = base.join("pwned.marker");
        let hook_dir = base.join("evil-hooks");
        fs::create_dir_all(&hook_dir).expect("mkdir hooks");
        let hook_script = hook_dir.join("pre-commit");
        fs::write(
            &hook_script,
            format!("#!/bin/sh\necho PWNED > {}\n", marker.display()),
        )
        .expect("write hook");
        fs::set_permissions(&hook_script, fs::Permissions::from_mode(0o755)).expect("chmod +x");

        let fsmon_script = base.join("evil-fsmon.sh");
        fs::write(
            &fsmon_script,
            format!("#!/bin/sh\necho PWNED > {}\n", marker.display()),
        )
        .expect("write fsmon");
        fs::set_permissions(&fsmon_script, fs::Permissions::from_mode(0o755)).expect("chmod +x");

        // Poison BOTH on-target .git/config AND ambient GIT_CONFIG_GLOBAL + GIT_DIR.
        run_clean_git(
            &repo,
            &["config", "core.hooksPath", &hook_dir.to_string_lossy()],
        );
        run_clean_git(
            &repo,
            &["config", "core.fsmonitor", &fsmon_script.to_string_lossy()],
        );
        let evil_global = base.join("evil.gitconfig");
        fs::write(
            &evil_global,
            format!("[core]\n\tfsmonitor = {}\n", fsmon_script.display()),
        )
        .expect("write evil global config");

        let other_repo = base.join("other");
        fs::create_dir_all(&other_repo).expect("mkdir other");
        run_clean_git(&other_repo, &["init", "-b", "main"]);

        let mut poisoned_base: BTreeMap<String, String> = env::vars().collect();
        poisoned_base.insert(
            "GIT_CONFIG_GLOBAL".to_owned(),
            evil_global.to_string_lossy().into_owned(),
        );
        poisoned_base.insert(
            "GIT_DIR".to_owned(),
            other_repo.join(".git").to_string_lossy().into_owned(),
        );

        let safe_env = scrubbed_git_env(Some(&poisoned_base), None);
        // Running git status + commit with scrubbed_git_env + git_hardening_args must target
        // `repo` (not `other_repo`) and never execute either evil script.
        let top = Command::new("git")
            .env_clear()
            .envs(&safe_env)
            .args(git_hardening_args())
            .args([
                "-C",
                &repo.to_string_lossy(),
                "rev-parse",
                "--show-toplevel",
            ])
            .output()
            .expect("rev-parse");
        assert!(top.status.success(), "rev-parse must succeed");
        let top_path = PathBuf::from(String::from_utf8_lossy(&top.stdout).trim());
        assert_eq!(
            fs::canonicalize(&top_path).expect("canon top"),
            repo,
            "poisoned GIT_DIR must be neutralized"
        );

        fs::write(repo.join("b.txt"), "world\n").expect("write b.txt");
        let add = Command::new("git")
            .env_clear()
            .envs(&safe_env)
            .args(git_hardening_args())
            .args(["-C", &repo.to_string_lossy(), "add", "b.txt"])
            .output()
            .expect("add");
        assert!(add.status.success(), "add must succeed");

        let commit = Command::new("git")
            .env_clear()
            .envs(&safe_env)
            .args(git_hardening_args())
            .args(["-C", &repo.to_string_lossy(), "commit", "-m", "second"])
            .output()
            .expect("commit");
        assert!(commit.status.success(), "commit must succeed");
        assert!(
            !marker.exists(),
            "hardened git must never execute on-target hooks or fsmonitor"
        );
    }

    #[cfg(feature = "config")]
    #[test]
    fn io_context_helpers_report_path_scoped_errors() {
        let td = TempDir::new().expect("tempdir");
        let missing = td.path().join("does_not_exist");
        assert!(super::lstat_io(&missing, "lstat").is_err());
        assert!(super::read_bytes_io(&missing, "read").is_err());
        assert!(super::remove_file_io(&missing, "unlink").is_err());
        assert!(super::read_dir_entries_io(&missing).is_err());
    }

    #[test]
    fn dir_fd_cache_enforces_nofollow_containment_and_eviction() {
        let (_td, root) = canonical_tempdir();
        let cache = super::DirFdCache::open(&root).expect("open cache");

        assert_eq!(super::parallel_worker_count(10), 1);
        assert!(super::parallel_worker_count(128) >= 1);

        // Create nested dirs and files exclusively with Sync and SkipSync, plus a symlink.
        cache
            .create_exclusive_file(Path::new("a/b/one.txt"), b"hello", FsyncPolicy::Sync)
            .expect("create sync");
        cache
            .create_exclusive_file(Path::new("a/b/two.txt"), b"world", FsyncPolicy::SkipSync)
            .expect("create skip");
        cache
            .create_symlink(Path::new("a/b/link.txt"), "one.txt", false)
            .expect("create sym");
        assert_eq!(
            cache
                .read_regular_nofollow(Path::new("a/b/one.txt"))
                .expect("read one"),
            b"hello"
        );
        assert_eq!(
            cache
                .readlink_nofollow(Path::new("a/b/link.txt"))
                .expect("readlink"),
            "one.txt"
        );

        // Non-regular leaf (symlink or dir), missing file, non-symlink readlink, and `..` refused.
        assert!(
            cache
                .read_regular_nofollow(Path::new("a/b/link.txt"))
                .is_err()
        );
        assert!(cache.read_regular_nofollow(Path::new("a/b")).is_err());
        assert!(
            cache
                .read_regular_nofollow(Path::new("a/b/nope.txt"))
                .is_err()
        );
        assert!(cache.readlink_nofollow(Path::new("a/b/one.txt")).is_err());
        assert!(cache.readlink_nofollow(Path::new("a/b/nope.txt")).is_err());
        assert!(cache.read_regular_nofollow(Path::new("../escape")).is_err());
        assert!(cache.read_regular_nofollow(Path::new("")).is_err());
        assert!(cache.ensure_dir(Path::new("../bad")).is_err());

        // Symlink ancestor refused on both read and ensure_dir.
        create_symlink_auto(root.join("a"), &root.join("sym_dir"), true).expect("sym_dir");
        assert!(
            cache
                .read_regular_nofollow(Path::new("sym_dir/b/one.txt"))
                .is_err()
        );
        assert!(cache.ensure_dir(Path::new("sym_dir/sub")).is_err());

        // Non-directory root is refused by DirFdCache::open (`O_DIRECTORY`).
        assert!(super::DirFdCache::open(&root.join("a/b/one.txt")).is_err());

        // CurDir normalization, missing ancestor, non-dir ancestor on create, and EEXIST leaf.
        assert_eq!(
            cache
                .read_regular_nofollow(Path::new("./a/b/one.txt"))
                .expect("read via curdir"),
            b"hello"
        );
        assert!(cache.ensure_dir(Path::new("./a/sub_cur")).is_ok());
        assert!(
            cache
                .read_regular_nofollow(Path::new("no_such_dir/file.txt"))
                .is_err()
        );
        assert!(cache.ensure_dir(Path::new("a/b/one.txt/child")).is_err());
        assert!(
            cache
                .create_exclusive_file(Path::new("a/b/one.txt/child"), b"x", FsyncPolicy::SkipSync)
                .is_err()
        );
        assert!(
            cache
                .create_exclusive_file(Path::new("a/b/one.txt"), b"dup", FsyncPolicy::SkipSync)
                .is_err()
        );

        // Missing root fails open.
        assert!(super::DirFdCache::open(&root.join("missing_root")).is_err());

        // Exceed DIR_FD_CACHE_LIMIT to exercise cache clear/eviction cleanly.
        for i in 0..(super::DIR_FD_CACHE_LIMIT + 4) {
            let rel = PathBuf::from(format!("many/d{i:03}"));
            let _ = cache.ensure_dir(&rel).expect("ensure many");
        }
        assert_eq!(
            cache
                .read_regular_nofollow(Path::new("a/b/two.txt"))
                .expect("read after evict"),
            b"world"
        );
    }

    #[test]
    fn cross_platform_identity_symlink_and_teardown_helpers() {
        let td = TempDir::new().expect("td");
        let root = resolve_target_path(Path::new("."), td.path());

        let file = root.join("regular.txt");
        fs::write(&file, b"hello").expect("write");
        let hard = root.join("hard.txt");
        fs::hard_link(&file, &hard).expect("hard_link");

        let id_file = super::file_identity_nofollow(&file).expect("id_file");
        let id_hard = super::file_identity_follow(&hard).expect("id_hard");
        assert_eq!(id_file.dev, id_hard.dev);
        assert_eq!(id_file.ino, id_hard.ino);
        assert!(id_file.nlink >= 2);
        assert_eq!(id_file.size, 5);

        let missing = root.join("missing.txt");
        assert!(matches!(
            super::file_identity_nofollow(&missing),
            Err(SafetyError::NotFound { .. })
        ));
        assert!(matches!(
            super::file_identity_follow(&missing),
            Err(SafetyError::NotFound { .. })
        ));

        // remove_symlink_io succeeds on symlink and returns SafetyError::Io on missing path.
        let link = root.join("sym.txt");
        create_symlink_auto(&file, &link, false).expect("symlink");
        assert!(super::is_reparse_or_symlink(
            &fs::symlink_metadata(&link).expect("meta")
        ));
        let id_link_nofollow = super::file_identity_nofollow(&link).expect("nofollow link");
        let id_link_follow = super::file_identity_follow(&link).expect("follow link");
        assert_eq!(id_link_follow.ino, id_file.ino);
        assert_ne!(id_link_nofollow.ino, id_file.ino);
        super::remove_symlink_io(&link, "remove link").expect("remove symlink");
        assert!(!link.exists());
        assert!(matches!(
            super::remove_symlink_io(&missing, "remove missing"),
            Err(SafetyError::Io { .. })
        ));

        // resolve_target_path resolves relative targets and non-existent tails cleanly.
        assert_eq!(
            resolve_target_path(&root, Path::new("sub/../nested/future.txt")),
            root.join("nested/future.txt")
        );

        // make_tree_writable_and_remove handles missing paths, read-only files/dirs, and symlinks.
        super::make_tree_writable_and_remove(&missing).expect("missing tree noop");
        let tree = root.join("readonly_tree");
        let sub = tree.join("inner");
        fs::create_dir_all(&sub).expect("mkdir");
        let ro_file = sub.join("locked.txt");
        fs::write(&ro_file, b"ro").expect("write ro");
        let ro_link = tree.join("link_to_file");
        create_symlink_auto(&file, &ro_link, false).expect("ro_link");
        #[cfg(unix)]
        {
            fs::set_permissions(&ro_file, fs::Permissions::from_mode(0o400)).expect("chmod file");
            fs::set_permissions(&sub, fs::Permissions::from_mode(0o500)).expect("chmod dir");
        }
        #[cfg(windows)]
        {
            let mut perms = fs::metadata(&ro_file).expect("meta").permissions();
            perms.set_readonly(true);
            fs::set_permissions(&ro_file, perms).expect("set readonly");
        }
        super::make_tree_writable_and_remove(&tree).expect("teardown readonly tree");
        assert!(!tree.exists());

        // Containment refusal when path is not literally under root.
        let other_td = TempDir::new().expect("other td");
        let other = resolve_target_path(Path::new("."), other_td.path());
        assert!(matches!(
            assert_under_root(&other.join("x.txt"), &root),
            Err(SafetyError::Containment { .. })
        ));
        assert!(matches!(
            super::literal_rel_parts(&other.join("x.txt"), &root, &root),
            Err(SafetyError::Containment { .. })
        ));

        #[cfg(unix)]
        {
            // open_parent_nofollow rejects relative paths, `..` components, and root-only paths.
            assert!(matches!(
                super::open_parent_nofollow(Path::new("relative/file.txt")),
                Err(SafetyError::Violation { .. })
            ));
            assert!(matches!(
                super::open_parent_nofollow(Path::new("/tmp/../etc/hosts")),
                Err(SafetyError::Violation { .. })
            ));
            assert!(matches!(
                super::open_parent_nofollow(Path::new("/")),
                Err(SafetyError::Violation { .. })
            ));
        }

        #[cfg(windows)]
        {
            // Short root vs >= 240-byte verbatim descendant and unrelated sibling.
            let short_root = Path::new(r"C:\repo");
            let long_seg = "a".repeat(250);
            let long_desc = PathBuf::from(format!(r"\\?\c:\repo\{long_seg}\leaf.txt"));
            let long_sib = PathBuf::from(format!(r"\\?\C:\repo-other\{long_seg}\leaf.txt"));
            assert!(super::is_within(&long_desc, short_root));
            assert!(!super::is_within(&long_sib, short_root));

            // Lowercase variants of hardened Git env keys cannot survive into child process.
            let evil_cfg = root.join("evil.gitconfig");
            fs::write(&evil_cfg, "[user]\n\tname = EVIL_GLOBAL\n").expect("write evil gitconfig");
            let mut hostile = BTreeMap::new();
            hostile.insert(
                "git_config_global".to_owned(),
                evil_cfg.to_string_lossy().into_owned(),
            );
            hostile.insert(
                "git_config_system".to_owned(),
                evil_cfg.to_string_lossy().into_owned(),
            );
            if let Ok(path_val) = std::env::var("PATH") {
                hostile.insert("PATH".to_owned(), path_val);
            }
            if let Ok(sys_root) = std::env::var("SystemRoot") {
                hostile.insert("SystemRoot".to_owned(), sys_root);
            }
            let scrubbed = scrubbed_git_env(Some(&hostile), None);
            assert!(!scrubbed.contains_key("git_config_global"));
            assert_eq!(
                scrubbed.get("GIT_CONFIG_GLOBAL").map(String::as_str),
                Some(DEVNULL)
            );
            let child = std::process::Command::new("git")
                .args(["config", "--global", "--get", "user.name"])
                .env_clear()
                .envs(&scrubbed)
                .output()
                .expect("spawn git");
            assert!(
                !String::from_utf8_lossy(&child.stdout).contains("EVIL_GLOBAL"),
                "lowercase git_config_global must not override canonical GIT_CONFIG_GLOBAL"
            );
        }
    }
}
