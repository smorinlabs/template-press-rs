//! Standalone Rust library facade for `template-press` (`OV-18`, `R04`).
//!
//! This crate is a pure `[lib]` package with zero CLI (`clap`, `inquire`, `arboard`, `anyhow`)
//! and zero web (`axum`, `tokio`, `opentelemetry`) dependencies. Add it to any Rust project with
//! `cargo add template-press` (or `--no-default-features` for the minimal domain-only core).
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
//! use template_press::{Project, ProjectQuery, in_memory_service, workspace_info};
//!
//! let info = workspace_info();
//! assert_eq!(info.version, template_press::VERSION);
//! assert_eq!(info.package, "template-press");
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
//! use template_press::internal::InternalMarker;
//! let _ = std::mem::size_of::<InternalMarker>();
//! ```
//!
//! ```compile_fail,E0603
//! let _ = template_press::composition::workspace_info();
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
pub use template_press_core::MockProjectsPort;
#[cfg(feature = "config")]
pub use template_press_core::{
    ALLOWED_PLACEHOLDERS, ApplyOptions, ApplyReport, COMMAND_ENV_BASE, CONFIG_FILE_NAME,
    CONTROL_MARKERS, CRASH_LOG_FILE_NAME, CREDENTIALS_FILE_NAME, CargoFacts, CargoSplit,
    CheckToolsReport, CleanOutput, CleanRule, ColorPreference, ConfigDiscoveryInputs, ConfigFile,
    ConfigOverrides, ConfigSource, ConfigTier, ConfigWarning, ConfigWarningKind,
    DEFAULT_EXCLUDE_DIRS, DEFAULT_EXCLUDE_FILES, DEFAULT_FIELDS, DeclaredPath, DeclaredPathKind,
    DetectedLanguage, Discovered, EditPlan, EditRule, EqualFieldsPolicy, ExplicitOrigin,
    FileCredentialStore, FileLogFormat, FindLeaksOptions, Finding, GitVisibilityState,
    HuntConsumer, HuntPolicy, Ignore, KNOWN_FIELDS, LOG_FILE_NAME, Language, LanguageDecision,
    Leak, LoadedConfig, LogLevel, LoggingConfig, MERGE_STRATEGY_DOC, NodeManifest, OriginDecision,
    OutputConfig, OutputFormat, PRECEDENCE_CHAIN_DOC, PROJECT_CONFIG_DIR, PathEntry, PathEntryKind,
    Paths, Plan, PlanItem, PlanItemKind, Platform, PrefixCounts, PressConfigError, Provenance,
    ProvenanceKind, RECEIPT_REL, REMOVE_HISTORY_MAX_BYTES, REMOVE_HISTORY_MAX_DIRS,
    REMOVE_HISTORY_MAX_MEMBERS, REMOVE_HISTORY_MAX_TEXT_BYTES, RULES_REL, ReceiptData,
    RegenerateRule, RegenerateScanMode, RegenerationPlan, RemovalReceiptMetadata, RemoveDirRule,
    RemoveMode, RemovePreview, RemoveRule, RenamePlan, RenamePreflight, RenameStep,
    RenderedSubstitution, ReplaceRule, ResetPreview, ResetRule, ResetStub, Rules,
    SOURCE_CONFIG_REL, SPLIT_PATH_ROW_SUFFIX, SPLIT_RUST_ROW_SUFFIX, Sandbox, ScanContext,
    ScanOptions, Scope, ScopeCoordinates, SelectedRules, SplitSpelling, SubstitutionError,
    SubstitutionTable, Surface, TOOL_NAME, UnvalidatedConfig, VERBOSE_PREVIEW_LINES, ValidConfig,
    ValidationIssue, ValidationReport, VerifyConfig, WRITABLE_KEYS, accepted_origin_from_receipt,
    active_cargo_splits, apply_ignores, apply_removal_plan, apply_removals, assert_control_real,
    auto_discovered_bins, build_forward_map, cargo_manifest_files, cargo_names_lines,
    cargo_proposal, cargo_role_table, cargo_table_hint, changed_identity_pairs,
    check_target_languages, check_tools_report, clean_argv, command_env,
    compile_substitution_table, declared_cargo_paths, declared_rule_triples, detect_languages,
    directory_history_from_receipt, discover_config_sources, discover_project_config_file,
    discover_system_config_files, execute_clean, exempt_regenerated_paths, final_validation_pass,
    frozen_remove_command_conflicts, get_config_value, has_uncommitted_changes, hunt_occurs,
    identity_row_rewriter, inferred_target_paths, invalidate_receipt, load_answers, load_config,
    load_identity_toml, load_rules, load_selected_rules, load_source_config, load_stub_content,
    load_verify_config, manifest_warnings, matching_hunts, merge_tables_recursive, mismatches,
    named_target_files, node_proposal, parse_verify_config, plan_edits, plan_regenerate_commands,
    prefix_only_warnings, preflight_receipt, py_repr, read_cargo_facts, read_config_file_key,
    read_node_manifest, read_reset_target_text, receipt_binding_problem, receipt_present,
    regenerate_suggestion, removal_coverage_warnings, removal_receipt_metadata, removal_rules_view,
    remove_command_conflicts, removed_files_from_receipt, render_clean_paths, render_edit_plan,
    render_frozen_remove_plan, render_ignored_languages, render_leak_report,
    render_regenerate_plan, render_remove_plan, render_replace_pattern, render_reset_plan,
    render_source_config, rendered_replace_rules, replacement_pairs, resolve_executable,
    restore_control_files, revalidate_rename_plan, rewrite_file, rewrite_with_row,
    row_matches_scope, rule_matches_path, rule_scope_hits, scan_regenerated_output,
    scan_reset_path, scan_stub_text, selected_directory_history, set_config_value, shell_join,
    snapshot_control_files, split_spelling, stale_argv_elements, synthesize_dest, toml_string,
    translate_removal_plan, unscoped, validate_config_assignment, validate_control_files,
    validate_directory_history, validate_removal_conflicts, validate_removal_plan,
    validate_reset_visibility, write_receipt,
};
pub use template_press_core::{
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
pub use template_press_core::{
    DEVNULL, FileIdentity, capture_surface_snapshot, chmod_nofollow, file_identity_follow,
    file_identity_nofollow, ignored_directories, is_reparse_or_symlink, parse_ls_files,
    read_regular_nofollow, readlink_nofollow, resolve_target_path, rewrite_surface_texts,
};
#[cfg(feature = "config")]
pub use template_press_core::{
    apply, apply_resets, apply_with_options, attach_ignore_hints, build_plan,
    build_plan_with_snapshot, cargo_path_splits, cargo_problems, cargo_problems_with_snapshot,
    cargo_split_target_problems, cargo_split_target_problems_with_snapshot, cargo_warnings,
    check_target_keep_names, check_target_keep_names_with_snapshot, copy_paths, discover,
    execute_edits, execute_regenerations, find_absent_values, find_absent_values_with_snapshot,
    find_leaks, find_leaks_with_snapshot, git_visibility_state_from_snapshot, ignore_near_miss,
    iter_target_files, make_sandbox, make_sandbox_with_options, make_sandbox_with_sync,
    plan_removals, plan_removals_with_snapshot, preflight_edit_targets,
    preflight_edit_targets_with_snapshot, preflight_excluded_files,
    preflight_excluded_files_with_snapshot, preflight_regenerate_outputs,
    preflight_regenerate_outputs_with_snapshot, preflight_remove_targets,
    preflight_remove_targets_with_snapshot, preflight_rename_noreplace,
    preflight_rename_noreplace_map, preflight_reset_targets, preflight_reset_targets_with_snapshot,
    read_receipt, removal_receipt_text, revalidate_substitution_table,
    revalidate_visibility_inputs, rewrite_paths, scan, scan_paths, snapshot_visibility_state,
    stray_press_dirs, tracked_paths, validate_visibility_state,
    validate_visibility_state_with_snapshot,
};
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "ios",
    target_os = "windows"
))]
pub use template_press_core::{rename_noreplace, require_rename_noreplace_support};
