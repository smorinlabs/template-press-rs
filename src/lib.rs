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
#[cfg(feature = "config")]
pub use template_press_rs_core::{
    ALLOWED_PLACEHOLDERS, CONFIG_FILE_NAME, CRASH_LOG_FILE_NAME, CREDENTIALS_FILE_NAME, CargoFacts,
    CargoSplit, CleanRule, ColorPreference, ConfigDiscoveryInputs, ConfigFile, ConfigOverrides,
    ConfigSource, ConfigTier, ConfigWarning, ConfigWarningKind, DEFAULT_EXCLUDE_DIRS,
    DEFAULT_EXCLUDE_FILES, DeclaredPath, DeclaredPathKind, DetectedLanguage, EditRule,
    ExplicitOrigin, FileCredentialStore, FileLogFormat, HuntConsumer, HuntPolicy, LOG_FILE_NAME,
    Language, LanguageDecision, LoadedConfig, LogLevel, LoggingConfig, MERGE_STRATEGY_DOC,
    NodeManifest, OutputConfig, OutputFormat, PRECEDENCE_CHAIN_DOC, PROJECT_CONFIG_DIR, Paths,
    Platform, PressConfigError, Provenance, ProvenanceKind, RULES_REL, RegenerateRule,
    RegenerateScanMode, RemoveDirRule, RemoveRule, RenamePlan, RenameStep, RenderedSubstitution,
    ReplaceRule, ResetRule, ResetStub, Rules, SOURCE_CONFIG_REL, SPLIT_PATH_ROW_SUFFIX,
    SPLIT_RUST_ROW_SUFFIX, Scope, ScopeCoordinates, SelectedRules, SplitSpelling,
    SubstitutionError, SubstitutionTable, Surface, TOOL_NAME, UnvalidatedConfig, ValidConfig,
    ValidationIssue, ValidationReport, WRITABLE_KEYS, active_cargo_splits, assert_control_real,
    auto_discovered_bins, cargo_manifest_files, cargo_names_lines, check_target_languages,
    compile_substitution_table, declared_cargo_paths, declared_rule_triples, detect_languages,
    discover_config_sources, discover_project_config_file, discover_system_config_files,
    exempt_regenerated_paths, get_config_value, hunt_occurs, identity_row_rewriter,
    inferred_target_paths, load_answers, load_config, load_identity_toml, load_rules,
    load_selected_rules, load_source_config, matching_hunts, merge_tables_recursive,
    named_target_files, read_cargo_facts, read_config_file_key, read_node_manifest,
    regenerate_suggestion, render_ignored_languages, render_replace_pattern, render_source_config,
    revalidate_rename_plan, rewrite_file, rewrite_with_row, row_matches_scope, rule_matches_path,
    rule_scope_hits, set_config_value, split_spelling, toml_string, unscoped,
    validate_config_assignment, validate_reset_visibility,
};
pub use template_press_rs_core::{
    AuthError, CARGO_BIN_ENV_TAG, CARGO_BIN_EXE_PREFIX, CARGO_EXACT_PREFIX, CARGO_IDENT_PREFIX,
    CORE_NAME, Check, CheckStatus, ConfigError, CreateProjectInput, CredentialStore,
    CredentialWarning, CredentialWarningKind, DEFAULT_PROJECT_LIMIT, DISPLAY_FORM_NAMES,
    DestOrigin, Diagnostics, DiagnosticsContext, DirectoryRemoval, DisplayForms, DomainError,
    ErasedProjectsService, ErrorBody, ErrorCode, ErrorEnvelope, FsyncPolicy, GIT_ENV_UNSET,
    GitConfigInput, HardlinkPolicy, Identity, InMemoryCredentialStore, InMemoryProjectsPort,
    IndexKind, InlineModule, KeepCheck, MAX_RENAME_PASSES, MatchMode, MatcherKind, MatcherSpec,
    ModuleDeclaration, NOT_RUST_TAGS, NPM_NAME_MAX_LENGTH, OPTIONAL_FIELDS, OccurrenceKind,
    OwnedSandbox, PathKind, PermissionCheck, PipelineCandidate, PortCall, PortError,
    PressHistoryState, Project, ProjectQuery, ProjectsPort, ProjectsService, REGENERATE_EXEMPTIBLE,
    RENAME_FIELDS, REQUIRED_FIELDS, ROOT_CONTROL, RecordingPort, RemovalMember, RemovalPlan,
    ResolvedToken, RewrittenForms, RowTokenMatcher, RustPathLiteral, RustString, SafeRelPath,
    SafetyError, Segment, Span, StabilitySink, StringRole, SurfaceEntry, SurfaceSnapshot,
    TOKEN_ENV_VAR, Token, TokenResolution, TokenResolutionInputs, TokenSource, UndeclaredName,
    ValidationError, VisibilityInput, VisibilityOrigin, WorkspaceInfo, WorktreeKind,
    assert_ancestors_real, assert_projects_port_contract, assert_under_root, cargo_bin_env_pairs,
    cargo_field_values, cargo_ident, cargo_identity_problem, cargo_name_pairs,
    cargo_split_problems, cargo_split_roles, check_keep_surfaces, classify_occurrence,
    closure_remedy_argv, compiled_markdown_lines, component_kept_spans,
    core_excludes_from_snapshot, cut_module_docs, disjoint_from_kept, disjoint_matches,
    display_forms, distinct_hyphen_form, draining_diagnostics, exact_name_rank,
    field_renames_paths, find_occurrences, find_outside_kept, find_token_span_from,
    find_token_spans, fnmatch_case, git_hardening_args, gitlink_path_strings, identity_pattern_key,
    inspect_file_permissions, is_cargo_field, is_regular_lstat, is_root_press, kept_spans,
    listed_paths, literal_occurs, loses_kept_name, matches_outside_kept, module_declarations,
    occurs, outside_kept, pair_renames_paths, posix_basename, posix_dirname, posix_full_match,
    posix_join, posix_normpath, quoted_spans, quoting_renames, refuse_unsafe_root,
    rename_noreplace_best_effort, render_stale, render_undeclared, replace_token,
    require_rename_noreplace_host_support, resolve_token, reverse_renamed_path, run_diagnostics,
    rust_code_view, rust_path_literals, rust_source_structure, rust_strings, safe_mkdir,
    safe_rename, safe_write, safe_write_with_sync, scrubbed_git_env,
    select_content_rewrite_entries, select_copy_entries, select_inline_doctor_entries,
    select_rename_entries, select_symlink_entries, select_verifier_entries, sibling_guidance,
    span_within, splice_outside_kept, split_rust_replacements, string_at, string_role,
    symlink_target_posix, token_occurs, tracked_path_strings, translate_path, validate_app_name,
    validate_author, validate_cargo_name, validate_cargo_role, validate_cli_name,
    validate_display_name, validate_email, validate_keep_names, validate_npm_name, validate_owner,
    validate_package_name, validate_pipeline, validate_repo_name, write_control,
};
#[cfg(unix)]
pub use template_press_rs_core::{
    capture_surface_snapshot, chmod_nofollow, parse_ls_files, read_regular_nofollow,
    readlink_nofollow, rewrite_surface_texts,
};
#[cfg(all(feature = "config", unix))]
pub use template_press_rs_core::{
    cargo_path_splits, cargo_split_target_problems, check_target_keep_names,
    revalidate_substitution_table, revalidate_visibility_inputs,
};
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "ios"))]
pub use template_press_rs_core::{rename_noreplace, require_rename_noreplace_support};
