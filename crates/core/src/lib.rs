//! Rename engine behind the `press` command.
//!
//! All internal modules are private and re-exported through the curated root surface (`R04`).
//! This crate has no CLI or runtime dependencies, such as `clap`, `anyhow`, or
//! `tracing-subscriber` (`R01`, `R02`, `R05`, `OV-18`). Use it through the `template-press` crate.
//!
//! # Feature flags
//!
//! - `config` (default): TOML and JSON configuration, and the rename engine that reads it. Without
//!   it, only the identity, matching, and filesystem safety code is built.
//!
//! # Examples
//!
//! ```
//! use template_press_core::replace_token;
//!
//! let renamed = replace_token("import demo_widget", "package_name", "demo_widget", "acme")?;
//! assert_eq!(renamed, "import acme");
//!
//! // Only whole names are replaced.
//! let kept = replace_token("demo_widgets", "package_name", "demo_widget", "acme")?;
//! assert_eq!(kept, "demo_widgets");
//! # Ok::<(), template_press_core::ValidationError>(())
//! ```
//!
//! Internal modules cannot be imported directly by external consumers (`R04`):
//!
//! ```compile_fail,E0603
//! use template_press_core::rebrand::engine::apply;
//! ```

mod metadata;
mod rebrand;

pub use metadata::VERSION;
#[cfg(feature = "config")]
pub use rebrand::cargo_manifest::{
    CargoFacts, DeclaredPath, DeclaredPathKind, auto_discovered_bins, cargo_manifest_files,
    declared_cargo_paths, inferred_target_paths, named_target_files, read_cargo_facts,
};
#[cfg(feature = "config")]
pub use rebrand::cargo_removal::{
    RemovedCrateProblems, crates_still_needed, remove_empty_crate_folders, removed_crate_problems,
};
#[cfg(feature = "config")]
pub use rebrand::check_tools::{CheckToolsReport, check_tools_report};
#[cfg(feature = "config")]
pub use rebrand::clean::{
    CleanOutput, clean_argv, execute_clean, py_repr, render_clean_paths, shell_join,
};
#[cfg(feature = "config")]
pub use rebrand::discovery::{
    Discovered, cargo_problems, cargo_problems_with_snapshot, cargo_proposal, cargo_role_table,
    cargo_table_hint, cargo_warnings, discover, manifest_warnings, mismatches, node_proposal,
};
#[cfg(feature = "config")]
pub use rebrand::doctor::{
    FindLeaksOptions, Leak, find_leaks, find_leaks_with_snapshot, render_leak_report,
};
#[cfg(feature = "config")]
pub use rebrand::engine::{
    ApplyOptions, ApplyReport, CONTROL_MARKERS, PathEntry, PathEntryKind, Plan, PlanItem,
    PlanItemKind, PrefixCounts, RenamePreflight, apply, apply_with_options, build_plan,
    build_plan_with_snapshot, copy_paths, iter_target_files, prefix_only_warnings,
    preflight_rename_noreplace, preflight_rename_noreplace_map, removal_coverage_warnings,
    rendered_replace_rules, replacement_pairs, rewrite_paths, scan_paths, stray_press_dirs,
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
    WorktreeKind, capture_surface_snapshot, core_excludes_from_snapshot, gitlink_path_strings,
    ignored_directories, listed_paths, parse_ls_files, rewrite_surface_texts,
    select_content_rewrite_entries, select_copy_entries, select_inline_doctor_entries,
    select_rename_entries, select_symlink_entries, select_verifier_entries, tracked_path_strings,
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
#[cfg(feature = "config")]
pub use rebrand::listed_commands::{CommandWarning, listed_command_warnings};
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
#[cfg(feature = "config")]
pub use rebrand::receipt::{
    OriginDecision, RECEIPT_REL, REMOVE_HISTORY_MAX_BYTES, REMOVE_HISTORY_MAX_DIRS,
    REMOVE_HISTORY_MAX_MEMBERS, REMOVE_HISTORY_MAX_TEXT_BYTES, ReceiptData, SelfRemoveRecord,
    accepted_origin_from_receipt, directory_history_from_receipt, invalidate_receipt,
    preflight_receipt, read_receipt, receipt_binding_problem, receipt_present,
    removed_files_from_receipt, selected_directory_history, self_remove_from_receipt,
    self_removed_problem, validate_directory_history, write_receipt,
};
#[cfg(feature = "config")]
pub use rebrand::regen::{
    COMMAND_ENV_BASE, EditPlan, GitVisibilityState, RegenerationPlan, ScanContext,
    changed_identity_pairs, command_env, execute_edits, execute_regenerations,
    final_validation_pass, git_visibility_state_from_snapshot, has_uncommitted_changes, plan_edits,
    plan_regenerate_commands, preflight_edit_targets, preflight_edit_targets_with_snapshot,
    preflight_excluded_files, preflight_excluded_files_with_snapshot, preflight_regenerate_outputs,
    preflight_regenerate_outputs_with_snapshot, render_edit_plan, render_regenerate_plan,
    resolve_executable, restore_control_files, scan_regenerated_output, snapshot_control_files,
    snapshot_visibility_state, stale_argv_elements, tracked_paths, validate_control_files,
    validate_visibility_state, validate_visibility_state_with_snapshot,
};
pub use rebrand::removal_types::{DirectoryRemoval, RemovalMember, RemovalPlan};
#[cfg(feature = "config")]
pub use rebrand::remove::{
    RemovalReceiptMetadata, RemoveMode, RemovePreview, apply_removal_plan, apply_removals,
    check_remove_targets, frozen_remove_command_conflicts, plan_removals,
    plan_removals_with_snapshot, preflight_remove_targets, preflight_remove_targets_with_snapshot,
    removal_receipt_metadata, removal_receipt_text, removal_rules_view, remove_command_conflicts,
    render_frozen_remove_plan, render_remove_plan, translate_removal_plan,
    validate_removal_conflicts, validate_removal_plan,
};
#[cfg(feature = "config")]
pub use rebrand::reset::{
    ResetPreview, VERBOSE_PREVIEW_LINES, apply_resets, load_stub_content, preflight_reset_targets,
    preflight_reset_targets_with_snapshot, read_reset_target_text, render_reset_plan,
    scan_reset_path, scan_stub_text,
};
#[cfg(feature = "config")]
pub use rebrand::rule_checks::{RuleCheckMode, RuleChecks, check_rules};
#[cfg(feature = "config")]
pub use rebrand::rules::{
    ALLOWED_PLACEHOLDERS, CargoSplit, CleanRule, DEFAULT_EXCLUDE_DIRS, DEFAULT_EXCLUDE_FILES,
    EditRule, Platform, RULES_REL, RegenerateRule, RegenerateScanMode, RemoveDirRule, RemoveRule,
    ReplaceRule, ResetRule, ResetStub, Rules, SELF_REMOVE_REASON, SelectedRules, SelfRemove,
    load_rules, load_selected_rules, regenerate_suggestion, render_replace_pattern,
    rule_matches_path,
};
pub use rebrand::rust_text::{
    InlineModule, ModuleDeclaration, NOT_RUST_TAGS, PathKind, RustPathLiteral, RustString, Segment,
    StringRole, compiled_markdown_lines, cut_module_docs, module_declarations, quoted_spans,
    quoting_renames, rust_code_view, rust_path_literals, rust_source_structure, rust_strings,
    span_within, split_rust_replacements, string_at, string_role,
};
pub use rebrand::safety::{
    DEVNULL, FileIdentity, FsyncPolicy, GIT_ENV_UNSET, HardlinkPolicy, OwnedSandbox, SafeRelPath,
    SafetyError, assert_ancestors_real, assert_under_root, chmod_nofollow, closure_remedy_argv,
    file_identity_follow, file_identity_nofollow, git_hardening_args, is_regular_lstat,
    is_reparse_or_symlink, read_regular_nofollow, readlink_nofollow, refuse_unsafe_root,
    rename_noreplace_best_effort, require_rename_noreplace_host_support, resolve_target_path,
    safe_mkdir, safe_rename, safe_write, safe_write_with_sync, scrubbed_git_env, write_control,
};
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "ios",
    target_os = "windows"
))]
pub use rebrand::safety::{rename_noreplace, require_rename_noreplace_support};
#[cfg(feature = "config")]
pub use rebrand::sandbox::{
    Sandbox, make_sandbox, make_sandbox_with_options, make_sandbox_with_sync,
};
#[cfg(feature = "config")]
pub use rebrand::self_remove::{
    ControlRemoval, CutText, LeftoverCall, LeftoverKind, apply_block_cuts, changed_press_files,
    cut_blocks, delete_press_files, find_planned_leftovers, find_written_leftovers,
    preflight_self_removal, read_press_files, render_leftover_counts, render_leftovers,
};
#[cfg(feature = "config")]
pub use rebrand::substitutions::{
    HuntConsumer, HuntPolicy, Provenance, ProvenanceKind, RenamePlan, RenameStep,
    RenderedSubstitution, SPLIT_PATH_ROW_SUFFIX, SPLIT_RUST_ROW_SUFFIX, Scope, ScopeCoordinates,
    SplitSpelling, SubstitutionError, SubstitutionTable, Surface, active_cargo_splits,
    cargo_path_splits, cargo_split_target_problems, cargo_split_target_problems_with_snapshot,
    check_target_keep_names, check_target_keep_names_with_snapshot, compile_substitution_table,
    declared_rule_triples, hunt_occurs, identity_row_rewriter, matching_hunts,
    revalidate_rename_plan, revalidate_substitution_table, revalidate_visibility_inputs,
    rewrite_file, rewrite_with_row, row_matches_scope, split_spelling, validate_reset_visibility,
};
#[cfg(feature = "config")]
pub use rebrand::synthesize::{synthesize_dest, synthesize_shapes};
#[cfg(feature = "config")]
pub use rebrand::verifier::{
    Finding, ScanOptions, attach_ignore_hints, decode_text, find_absent_values,
    find_absent_values_with_snapshot, ignore_near_miss, scan, scan_pressed,
};
#[cfg(feature = "config")]
pub use rebrand::verify_config::{
    DEFAULT_FIELDS, EqualFieldsPolicy, KNOWN_FIELDS, VerifyConfig, load_verify_config,
    parse_verify_config,
};
