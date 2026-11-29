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
#[cfg(feature = "config")]
pub use rebrand::cargo_manifest::{
    CargoFacts, DeclaredPath, DeclaredPathKind, auto_discovered_bins, cargo_manifest_files,
    declared_cargo_paths, inferred_target_paths, named_target_files, read_cargo_facts,
};
#[cfg(feature = "config")]
pub use rebrand::check_tools::{CheckToolsReport, check_tools_report};
#[cfg(feature = "config")]
pub use rebrand::clean::{
    CleanOutput, clean_argv, execute_clean, py_repr, render_clean_paths, shell_join,
};
#[cfg(feature = "config")]
pub use rebrand::discovery::{
    Discovered, cargo_proposal, cargo_role_table, cargo_table_hint, manifest_warnings, mismatches,
    node_proposal,
};
#[cfg(all(feature = "config", unix))]
pub use rebrand::discovery::{cargo_problems, cargo_warnings, discover};
#[cfg(all(feature = "config", unix))]
pub use rebrand::doctor::find_leaks;
#[cfg(feature = "config")]
pub use rebrand::doctor::{FindLeaksOptions, Leak, render_leak_report};
#[cfg(feature = "config")]
pub use rebrand::engine::{
    ApplyOptions, ApplyReport, CONTROL_MARKERS, PathEntry, PathEntryKind, Plan, PlanItem,
    PlanItemKind, PrefixCounts, RenamePreflight, prefix_only_warnings, removal_coverage_warnings,
    rendered_replace_rules, replacement_pairs,
};
#[cfg(all(feature = "config", unix))]
pub use rebrand::engine::{
    apply, apply_with_options, build_plan, build_plan_with_snapshot, copy_paths, iter_target_files,
    preflight_rename_noreplace, preflight_rename_noreplace_map, rewrite_paths, scan_paths,
    stray_press_dirs,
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
pub use rebrand::ignores::{Ignore, apply_ignores, build_forward_map};
pub use rebrand::inventory::{
    GitConfigInput, IndexKind, SurfaceEntry, SurfaceSnapshot, VisibilityInput, VisibilityOrigin,
    WorktreeKind, core_excludes_from_snapshot, gitlink_path_strings, listed_paths,
    select_content_rewrite_entries, select_copy_entries, select_inline_doctor_entries,
    select_rename_entries, select_symlink_entries, select_verifier_entries, tracked_path_strings,
};
#[cfg(unix)]
pub use rebrand::inventory::{
    capture_surface_snapshot, ignored_directories, parse_ls_files, rewrite_surface_texts,
};
pub use rebrand::keep_names::{
    DestOrigin, KeepCheck, RewrittenForms, RowTokenMatcher, Span, UndeclaredName,
    check_keep_surfaces, component_kept_spans, disjoint_from_kept, disjoint_matches,
    find_outside_kept, kept_spans, literal_occurs, loses_kept_name, matches_outside_kept,
    outside_kept, render_stale, render_undeclared, sibling_guidance, splice_outside_kept,
    validate_keep_names,
};
#[cfg(feature = "config")]
pub use rebrand::languages::{
    DetectedLanguage, Language, LanguageDecision, check_target_languages, detect_languages,
    render_ignored_languages,
};
pub use rebrand::matcher::{
    MatchMode, OccurrenceKind, classify_occurrence, find_occurrences, identity_pattern_key,
};
#[cfg(feature = "config")]
pub use rebrand::node_manifest::{NodeManifest, read_node_manifest, unscoped};
pub use rebrand::pathing::{
    REGENERATE_EXEMPTIBLE, ROOT_CONTROL, fnmatch_case, is_root_press, posix_basename,
    posix_dirname, posix_full_match, posix_join, posix_normpath, reverse_renamed_path,
    symlink_target_posix, translate_path,
};
#[cfg(feature = "config")]
pub use rebrand::pathing::{exempt_regenerated_paths, rule_scope_hits};
pub use rebrand::pipeline::{
    MAX_RENAME_PASSES, MatcherKind, MatcherSpec, PipelineCandidate, StabilitySink,
    validate_pipeline,
};
#[cfg(feature = "config")]
pub use rebrand::press_config::{
    PressConfigError, SOURCE_CONFIG_REL, assert_control_real, cargo_names_lines, load_answers,
    load_identity_toml, load_source_config, render_source_config, toml_string,
};
#[cfg(all(feature = "config", unix))]
pub use rebrand::receipt::read_receipt;
#[cfg(feature = "config")]
pub use rebrand::receipt::{
    OriginDecision, RECEIPT_REL, REMOVE_HISTORY_MAX_BYTES, REMOVE_HISTORY_MAX_DIRS,
    REMOVE_HISTORY_MAX_MEMBERS, REMOVE_HISTORY_MAX_TEXT_BYTES, ReceiptData,
    accepted_origin_from_receipt, directory_history_from_receipt, invalidate_receipt,
    preflight_receipt, receipt_binding_problem, receipt_present, removed_files_from_receipt,
    selected_directory_history, validate_directory_history, write_receipt,
};
#[cfg(feature = "config")]
pub use rebrand::regen::{
    COMMAND_ENV_BASE, EditPlan, GitVisibilityState, RegenerationPlan, ScanContext,
    changed_identity_pairs, command_env, final_validation_pass, has_uncommitted_changes,
    plan_edits, plan_regenerate_commands, render_edit_plan, render_regenerate_plan,
    resolve_executable, restore_control_files, scan_regenerated_output, snapshot_control_files,
    stale_argv_elements, validate_control_files,
};
#[cfg(all(feature = "config", unix))]
pub use rebrand::regen::{
    execute_edits, execute_regenerations, preflight_edit_targets, preflight_excluded_files,
    preflight_regenerate_outputs, snapshot_visibility_state, tracked_paths,
    validate_visibility_state,
};
pub use rebrand::removal_types::{DirectoryRemoval, RemovalMember, RemovalPlan};
#[cfg(feature = "config")]
pub use rebrand::remove::{
    RemovalReceiptMetadata, RemoveMode, RemovePreview, apply_removal_plan, apply_removals,
    frozen_remove_command_conflicts, removal_receipt_metadata, removal_rules_view,
    remove_command_conflicts, render_frozen_remove_plan, render_remove_plan,
    translate_removal_plan, validate_removal_conflicts, validate_removal_plan,
};
#[cfg(all(feature = "config", unix))]
pub use rebrand::remove::{
    plan_removals, plan_removals_with_snapshot, preflight_remove_targets, removal_receipt_text,
};
#[cfg(feature = "config")]
pub use rebrand::reset::{
    ResetPreview, VERBOSE_PREVIEW_LINES, load_stub_content, read_reset_target_text,
    render_reset_plan, scan_reset_path, scan_stub_text,
};
#[cfg(all(feature = "config", unix))]
pub use rebrand::reset::{apply_resets, preflight_reset_targets};
#[cfg(feature = "config")]
pub use rebrand::rules::{
    ALLOWED_PLACEHOLDERS, CargoSplit, CleanRule, DEFAULT_EXCLUDE_DIRS, DEFAULT_EXCLUDE_FILES,
    EditRule, Platform, RULES_REL, RegenerateRule, RegenerateScanMode, RemoveDirRule, RemoveRule,
    ReplaceRule, ResetRule, ResetStub, Rules, SelectedRules, load_rules, load_selected_rules,
    regenerate_suggestion, render_replace_pattern, rule_matches_path,
};
pub use rebrand::rust_text::{
    InlineModule, ModuleDeclaration, NOT_RUST_TAGS, PathKind, RustPathLiteral, RustString, Segment,
    StringRole, compiled_markdown_lines, cut_module_docs, module_declarations, quoted_spans,
    quoting_renames, rust_code_view, rust_path_literals, rust_source_structure, rust_strings,
    span_within, split_rust_replacements, string_at, string_role,
};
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
pub use rebrand::sandbox::Sandbox;
#[cfg(all(feature = "config", unix))]
pub use rebrand::sandbox::{make_sandbox, make_sandbox_with_options, make_sandbox_with_sync};
#[cfg(feature = "config")]
pub use rebrand::substitutions::{
    HuntConsumer, HuntPolicy, Provenance, ProvenanceKind, RenamePlan, RenameStep,
    RenderedSubstitution, SPLIT_PATH_ROW_SUFFIX, SPLIT_RUST_ROW_SUFFIX, Scope, ScopeCoordinates,
    SplitSpelling, SubstitutionError, SubstitutionTable, Surface, active_cargo_splits,
    compile_substitution_table, declared_rule_triples, hunt_occurs, identity_row_rewriter,
    matching_hunts, revalidate_rename_plan, rewrite_file, rewrite_with_row, row_matches_scope,
    split_spelling, validate_reset_visibility,
};
#[cfg(all(feature = "config", unix))]
pub use rebrand::substitutions::{
    cargo_path_splits, cargo_split_target_problems, check_target_keep_names,
    check_target_keep_names_with_snapshot, revalidate_substitution_table,
    revalidate_visibility_inputs,
};
#[cfg(feature = "config")]
pub use rebrand::synthesize::synthesize_dest;
#[cfg(feature = "config")]
pub use rebrand::verifier::{Finding, ScanOptions};
#[cfg(all(feature = "config", unix))]
pub use rebrand::verifier::{
    attach_ignore_hints, find_absent_values, find_absent_values_with_snapshot, ignore_near_miss,
    scan,
};
#[cfg(feature = "config")]
pub use rebrand::verify_config::{
    DEFAULT_FIELDS, EqualFieldsPolicy, KNOWN_FIELDS, VerifyConfig, load_verify_config,
    parse_verify_config,
};
#[cfg(feature = "config")]
pub use secrets::FileCredentialStore;
pub use secrets::{
    CredentialStore, CredentialWarning, CredentialWarningKind, InMemoryCredentialStore,
    PermissionCheck, ResolvedToken, TOKEN_ENV_VAR, Token, TokenResolution, TokenResolutionInputs,
    TokenSource, inspect_file_permissions, resolve_token,
};
pub use service::{ErasedProjectsService, ProjectsService};
