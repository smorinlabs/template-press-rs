//! Per-user state directory for logs and crash records (`R57`).

use std::path::{Path, PathBuf};

use etcetera::base_strategy::{BaseStrategy, choose_base_strategy};

/// Files that `press` keeps in the per-user state directory (`$XDG_STATE_HOME/press`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateDir(PathBuf);

impl StateDir {
    /// Use `dir` itself as the state directory.
    #[must_use]
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self(dir.into())
    }

    /// Resolve the state directory, without creating it.
    ///
    /// Returns `None` when the home directory cannot be determined. Platforms without a state
    /// directory, such as Windows, use the data directory.
    #[must_use]
    pub fn from_process_env() -> Option<Self> {
        let strategy = choose_base_strategy().ok()?;
        let root = strategy.state_dir().unwrap_or_else(|| strategy.data_dir());
        Some(Self(root.join("press")))
    }

    /// The state directory path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.0
    }

    /// Default rotating log file (`R59`).
    #[must_use]
    pub fn log_file(&self) -> PathBuf {
        self.0.join("press.log")
    }

    /// Crash record file (`R67`).
    #[must_use]
    pub fn crash_log_file(&self) -> PathBuf {
        self.0.join("press_crash.jsonl")
    }
}
