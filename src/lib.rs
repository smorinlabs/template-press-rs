//! Standalone Rust library facade for `template-press-rs` (`OV-18`, `R04`).
//!
//! This crate is a pure `[lib]` package with zero CLI (`clap`, `inquire`, `arboard`, `anyhow`)
//! and zero web (`axum`, `tokio`, `opentelemetry`) dependencies. Add it to any Rust project with
//! `cargo add template-press-rs` (or `--no-default-features` for the minimal domain-only core).
//!
//! All implementation modules are private and the curated public surface is re-exported from this
//! crate root (`R04`).
//!
//! # Feature flags
//!
//! - `http` (default): blocking HTTP [`ProjectsPort`] adapter ([`HttpProjectsPort`]) backed by
//!   `ureq` plus [`production_service`].
//! - `config` (default): XDG path discovery ([`Paths`]), layered TOML configuration loading and
//!   editing, and file-backed [`FileCredentialStore`].
//! - `keychain`: optional native OS keychain [`CredentialStore`] ([`KeychainCredentialStore`]).
//! - `mock`: enables `mockall`-generated [`MockProjectsPort`].
//!
//! # Examples
//!
//! ```
//! use template_press_rs::{Project, ProjectQuery, in_memory_service, workspace_info};
//!
//! let info = workspace_info();
//! assert_eq!(info.version, template_press_rs::VERSION);
//! assert_eq!(info.package, "template-press-rs");
//!
//! let service = in_memory_service([Project {
//!     id: "1".to_owned(),
//!     name: "Demo".to_owned(),
//!     workspace: None,
//! }]);
//! assert_eq!(service.list_projects(&ProjectQuery::default()).unwrap().len(), 1);
//! ```
//!
//! Private modules cannot be deep-imported by external consumers (`R04`):
//!
//! ```compile_fail,E0603
//! use template_press_rs::internal::InternalMarker;
//! let _ = std::mem::size_of::<InternalMarker>();
//! ```
//!
//! ```compile_fail,E0603
//! let _ = template_press_rs::composition::workspace_info();
//! ```

mod composition;
#[cfg(feature = "http")]
mod http_adapter;
mod internal;
#[cfg(feature = "keychain")]
mod keychain;

/// The version of this library package, from `Cargo.toml` (`R22`).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(feature = "config")]
pub use composition::default_credential_store;
#[cfg(feature = "keychain")]
pub use composition::keychain_credential_store;
#[cfg(feature = "http")]
pub use composition::production_service;
pub use composition::{
    DEFAULT_API_BASE_URL, build_projects_service, in_memory_service, workspace_info,
};
#[cfg(feature = "http")]
pub use http_adapter::{DEFAULT_HTTP_TIMEOUT, HeaderInjector, HttpProjectsPort};
#[cfg(feature = "keychain")]
pub use keychain::KeychainCredentialStore;
#[cfg(feature = "mock")]
pub use template_press_rs_core::MockProjectsPort;
pub use template_press_rs_core::{
    AuthError, CARGO_BIN_ENV_TAG, CARGO_BIN_EXE_PREFIX, CARGO_EXACT_PREFIX, CARGO_IDENT_PREFIX,
    CORE_NAME, Check, CheckStatus, ConfigError, CreateProjectInput, CredentialStore,
    CredentialWarning, CredentialWarningKind, DEFAULT_PROJECT_LIMIT, DISPLAY_FORM_NAMES,
    Diagnostics, DiagnosticsContext, DirectoryRemoval, DisplayForms, DomainError,
    ErasedProjectsService, ErrorBody, ErrorCode, ErrorEnvelope, FsyncPolicy, GIT_ENV_UNSET,
    HardlinkPolicy, Identity, InMemoryCredentialStore, InMemoryProjectsPort, MatchMode,
    NPM_NAME_MAX_LENGTH, OPTIONAL_FIELDS, OccurrenceKind, OwnedSandbox, PermissionCheck, PortCall,
    PortError, PressHistoryState, Project, ProjectQuery, ProjectsPort, ProjectsService,
    RENAME_FIELDS, REQUIRED_FIELDS, RecordingPort, RemovalMember, RemovalPlan, ResolvedToken,
    SafeRelPath, SafetyError, TOKEN_ENV_VAR, Token, TokenResolution, TokenResolutionInputs,
    TokenSource, ValidationError, WorkspaceInfo, assert_ancestors_real,
    assert_projects_port_contract, assert_under_root, cargo_bin_env_pairs, cargo_field_values,
    cargo_ident, cargo_identity_problem, cargo_name_pairs, cargo_split_problems, cargo_split_roles,
    classify_occurrence, closure_remedy_argv, display_forms, distinct_hyphen_form,
    draining_diagnostics, exact_name_rank, field_renames_paths, find_occurrences,
    find_token_span_from, find_token_spans, git_hardening_args, identity_pattern_key,
    inspect_file_permissions, is_cargo_field, is_regular_lstat, occurs, pair_renames_paths,
    refuse_unsafe_root, rename_noreplace_best_effort, replace_token,
    require_rename_noreplace_host_support, resolve_token, run_diagnostics, safe_mkdir, safe_rename,
    safe_write, safe_write_with_sync, scrubbed_git_env, token_occurs, validate_app_name,
    validate_author, validate_cargo_name, validate_cargo_role, validate_cli_name,
    validate_display_name, validate_email, validate_npm_name, validate_owner,
    validate_package_name, validate_repo_name, write_control,
};
#[cfg(feature = "config")]
pub use template_press_rs_core::{
    CONFIG_FILE_NAME, CRASH_LOG_FILE_NAME, CREDENTIALS_FILE_NAME, ColorPreference,
    ConfigDiscoveryInputs, ConfigFile, ConfigOverrides, ConfigSource, ConfigTier, ConfigWarning,
    ConfigWarningKind, DetectedLanguage, ExplicitOrigin, FileCredentialStore, FileLogFormat,
    LOG_FILE_NAME, Language, LanguageDecision, LoadedConfig, LogLevel, LoggingConfig,
    MERGE_STRATEGY_DOC, OutputConfig, OutputFormat, PRECEDENCE_CHAIN_DOC, PROJECT_CONFIG_DIR,
    Paths, TOOL_NAME, UnvalidatedConfig, ValidConfig, ValidationIssue, ValidationReport,
    WRITABLE_KEYS, check_target_languages, detect_languages, discover_config_sources,
    discover_project_config_file, discover_system_config_files, get_config_value, load_config,
    merge_tables_recursive, read_config_file_key, render_ignored_languages, set_config_value,
    validate_config_assignment,
};
#[cfg(unix)]
pub use template_press_rs_core::{chmod_nofollow, read_regular_nofollow, readlink_nofollow};
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "ios"))]
pub use template_press_rs_core::{rename_noreplace, require_rename_noreplace_support};
