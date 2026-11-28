//! Core library crate for `template-press-rs`.
//!
//! All internal modules are private and re-exported through the curated root surface (`R04`).
//! `crates/core` is strictly transport-, CLI-, web-, and runtime-agnostic: it contains zero
//! dependencies on `tokio`, `axum`, `clap`, `anyhow`, `arboard`, `ureq`, `tracing-subscriber`,
//! or OS keyring crates (`R01`, `R02`, `R05`, `OV-18`).
//!
//! # Feature flags
//!
//! - `config` (default): XDG path discovery (`etcetera`) and layered TOML configuration/credential
//!   file persistence (`toml`, `toml_edit`). Disable with `default-features = false` for a
//!   minimal pure-domain dependency graph.
//! - `mock`: enables `mockall`-generated [`MockProjectsPort`].
//!
//! # Examples
//!
//! ```
//! use template_press_rs_core::{
//!     CORE_NAME, InMemoryProjectsPort, Project, ProjectQuery, ProjectsService, WorkspaceInfo,
//! };
//!
//! let info = WorkspaceInfo::new("template-press-rs", "0.1.0");
//! assert_eq!(CORE_NAME, "template-press-rs-core");
//! assert_eq!(info.package, "template-press-rs");
//!
//! let port = InMemoryProjectsPort::with_projects([Project {
//!     id: "1".to_owned(),
//!     name: "Demo".to_owned(),
//!     workspace: None,
//! }]);
//! let service = ProjectsService::new(port);
//! assert_eq!(service.list_projects(&ProjectQuery::default()).unwrap().len(), 1);
//! ```
//!
//! Internal modules cannot be imported directly by external consumers (`R04`):
//!
//! ```compile_fail,E0603
//! use template_press_rs_core::metadata::WorkspaceInfo;
//! let _ = WorkspaceInfo::new("a", "0.1.0");
//! ```
//!
//! ```compile_fail,E0603
//! use template_press_rs_core::ports::ProjectsPort;
//! ```
//!
//! Incomplete implementations of [`ProjectsPort`] fail at compile time (`R01`):
//!
//! ```compile_fail,E0046
//! use template_press_rs_core::{PortError, Project, ProjectQuery, ProjectsPort};
//!
//! struct Incomplete;
//! impl ProjectsPort for Incomplete {
//!     fn list(&self, _query: &ProjectQuery) -> Result<Vec<Project>, PortError> {
//!         Ok(Vec::new())
//!     }
//! }
//! ```

#[cfg(feature = "config")]
mod config;
mod diagnostics;
mod error;
mod metadata;
mod models;
#[cfg(feature = "config")]
mod paths;
mod ports;
mod rebrand;
mod secrets;
mod service;

#[cfg(feature = "config")]
pub use config::{
    ColorPreference, ConfigDiscoveryInputs, ConfigFile, ConfigOverrides, ConfigSource, ConfigTier,
    ConfigWarning, ConfigWarningKind, ExplicitOrigin, FileLogFormat, LoadedConfig, LogLevel,
    LoggingConfig, MERGE_STRATEGY_DOC, OutputConfig, OutputFormat, PRECEDENCE_CHAIN_DOC,
    UnvalidatedConfig, ValidConfig, ValidationIssue, ValidationReport, WRITABLE_KEYS,
    discover_config_sources, discover_project_config_file, discover_system_config_files,
    get_config_value, load_config, merge_tables_recursive, read_config_file_key, set_config_value,
    validate_config_assignment,
};
pub use diagnostics::{
    Check, CheckStatus, Diagnostics, DiagnosticsContext, draining_diagnostics, run_diagnostics,
};
pub use error::{
    AuthError, ConfigError, DomainError, ErrorBody, ErrorCode, ErrorEnvelope, PortError,
};
pub use metadata::{CORE_NAME, VERSION, WorkspaceInfo};
pub use models::{CreateProjectInput, DEFAULT_PROJECT_LIMIT, Project, ProjectQuery};
#[cfg(feature = "config")]
pub use paths::{
    CONFIG_FILE_NAME, CRASH_LOG_FILE_NAME, CREDENTIALS_FILE_NAME, LOG_FILE_NAME,
    PROJECT_CONFIG_DIR, Paths, TOOL_NAME,
};
#[cfg(feature = "mock")]
pub use ports::MockProjectsPort;
pub use ports::{
    InMemoryProjectsPort, PortCall, ProjectsPort, RecordingPort, assert_projects_port_contract,
};
pub use rebrand::identity::{
    CARGO_BIN_ENV_TAG, CARGO_BIN_EXE_PREFIX, CARGO_EXACT_PREFIX, CARGO_IDENT_PREFIX,
    DISPLAY_FORM_NAMES, DisplayForms, Identity, NPM_NAME_MAX_LENGTH, OPTIONAL_FIELDS,
    PressHistoryState, RENAME_FIELDS, REQUIRED_FIELDS, ValidationError, cargo_bin_env_pairs,
    cargo_field_values, cargo_ident, cargo_identity_problem, cargo_name_pairs,
    cargo_split_problems, cargo_split_roles, display_forms, distinct_hyphen_form, exact_name_rank,
    field_renames_paths, find_token_span_from, find_token_spans, is_cargo_field, occurs,
    pair_renames_paths, replace_token, token_occurs, validate_app_name, validate_author,
    validate_cargo_name, validate_cargo_role, validate_cli_name, validate_display_name,
    validate_email, validate_npm_name, validate_owner, validate_package_name, validate_repo_name,
};
#[cfg(feature = "config")]
pub use rebrand::languages::{
    DetectedLanguage, Language, LanguageDecision, check_target_languages, detect_languages,
    render_ignored_languages,
};
pub use rebrand::matcher::{
    MatchMode, OccurrenceKind, classify_occurrence, find_occurrences, identity_pattern_key,
};
pub use rebrand::removal_types::{DirectoryRemoval, RemovalMember, RemovalPlan};
pub use rebrand::safety::{
    FsyncPolicy, GIT_ENV_UNSET, HardlinkPolicy, OwnedSandbox, SafeRelPath, SafetyError,
    assert_ancestors_real, assert_under_root, closure_remedy_argv, git_hardening_args,
    is_regular_lstat, refuse_unsafe_root, rename_noreplace_best_effort,
    require_rename_noreplace_host_support, safe_mkdir, safe_rename, safe_write,
    safe_write_with_sync, scrubbed_git_env, write_control,
};
#[cfg(unix)]
pub use rebrand::safety::{chmod_nofollow, read_regular_nofollow, readlink_nofollow};
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "ios"))]
pub use rebrand::safety::{rename_noreplace, require_rename_noreplace_support};
#[cfg(feature = "config")]
pub use secrets::FileCredentialStore;
pub use secrets::{
    CredentialStore, CredentialWarning, CredentialWarningKind, InMemoryCredentialStore,
    PermissionCheck, ResolvedToken, TOKEN_ENV_VAR, Token, TokenResolution, TokenResolutionInputs,
    TokenSource, inspect_file_permissions, resolve_token,
};
pub use service::{ErasedProjectsService, ProjectsService};
