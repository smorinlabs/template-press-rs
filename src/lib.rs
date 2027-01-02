//! Library behind the `press` command, which turns any working repository into a template.
//!
//! This crate has no CLI dependencies (`OV-18`). All implementation modules are private, and the
//! curated public surface is re-exported from this crate root (`R04`).
//!
//! # Feature flags
//!
//! - `config` (default): TOML and JSON configuration, and the rename engine that reads it. Without
//!   it, only the identity, matching, and filesystem safety code is built.
//!
//! # Examples
//!
//! ```
//! use template_press::replace_token;
//!
//! let renamed = replace_token("import demo_widget", "package_name", "demo_widget", "acme")?;
//! assert_eq!(renamed, "import acme");
//!
//! // Only whole names are replaced.
//! let kept = replace_token("demo_widgets", "package_name", "demo_widget", "acme")?;
//! assert_eq!(kept, "demo_widgets");
//! # Ok::<(), template_press::ValidationError>(())
//! ```
//!
//! Private modules cannot be deep-imported by external consumers (`R04`):
//!
//! ```compile_fail,E0603
//! use template_press::internal::InternalMarker;
//! let _ = std::mem::size_of::<InternalMarker>();
//! ```

mod internal;

/// The version of this library package, from `Cargo.toml` (`R22`).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(feature = "config")]
pub use template_press_core::{
    ALLOWED_PLACEHOLDERS, ApplyOptions, ApplyReport, COMMAND_ENV_BASE, CONTROL_MARKERS, CargoFacts,
    CargoSplit, CheckToolsReport, CleanOutput, CleanRule, CommandWarning, ControlRemoval, CutText,
    DEFAULT_EXCLUDE_DIRS, DEFAULT_EXCLUDE_FILES, DEFAULT_FIELDS, DeclaredPath, DeclaredPathKind,
    DetectedLanguage, Discovered, EditPlan, EditRule, EqualFieldsPolicy, FindLeaksOptions, Finding,
    GitVisibilityState, HuntConsumer, HuntPolicy, Ignore, KNOWN_FIELDS, Language, LanguageDecision,
    Leak, LeftoverCall, LeftoverKind, NodeManifest, OriginDecision, PathEntry, PathEntryKind, Plan,
    PlanItem, PlanItemKind, Platform, PrefixCounts, PressConfigError, Provenance, ProvenanceKind,
    RECEIPT_REL, REMOVE_HISTORY_MAX_BYTES, REMOVE_HISTORY_MAX_DIRS, REMOVE_HISTORY_MAX_MEMBERS,
    REMOVE_HISTORY_MAX_TEXT_BYTES, RULES_REL, ReceiptData, RegenerateRule, RegenerateScanMode,
    RegenerationPlan, RemovalReceiptMetadata, RemoveDirRule, RemoveMode, RemovePreview, RemoveRule,
    RemovedCrateProblems, RenamePlan, RenamePreflight, RenameStep, RenderedSubstitution,
    ReplaceRule, ResetPreview, ResetRule, ResetStub, RuleCheckMode, RuleChecks, Rules,
    SELF_REMOVE_REASON, SOURCE_CONFIG_REL, SPLIT_PATH_ROW_SUFFIX, SPLIT_RUST_ROW_SUFFIX, Sandbox,
    ScanContext, ScanOptions, Scope, ScopeCoordinates, SelectedRules, SelfRemove, SelfRemoveRecord,
    SplitSpelling, SubstitutionError, SubstitutionTable, Surface, VERBOSE_PREVIEW_LINES,
    VerifyConfig, accepted_origin_from_receipt, active_cargo_splits, apply_block_cuts,
    apply_ignores, apply_removal_plan, apply_removals, assert_control_real, auto_discovered_bins,
    build_forward_map, cargo_manifest_files, cargo_names_lines, cargo_proposal, cargo_role_table,
    cargo_table_hint, changed_identity_pairs, changed_press_files, check_remove_targets,
    check_target_languages, check_tools_report, clean_argv, command_env,
    compile_substitution_table, crates_still_needed, declared_cargo_paths, declared_rule_triples,
    delete_press_files, detect_languages, directory_history_from_receipt, execute_clean,
    exempt_regenerated_paths, final_validation_pass, frozen_remove_command_conflicts,
    has_uncommitted_changes, hunt_occurs, identity_row_rewriter, inferred_target_paths,
    invalidate_receipt, listed_command_warnings, load_answers, load_identity_toml, load_rules,
    load_selected_rules, load_source_config, load_stub_content, load_verify_config,
    manifest_warnings, matching_hunts, mismatches, named_target_files, node_proposal,
    parse_verify_config, plan_edits, plan_regenerate_commands, prefix_only_warnings,
    preflight_receipt, preflight_self_removal, py_repr, read_cargo_facts, read_node_manifest,
    read_press_files, read_reset_target_text, receipt_binding_problem, receipt_present,
    regenerate_suggestion, removal_coverage_warnings, removal_receipt_metadata, removal_rules_view,
    remove_command_conflicts, remove_empty_crate_folders, removed_crate_problems,
    removed_files_from_receipt, render_clean_paths, render_edit_plan, render_frozen_remove_plan,
    render_ignored_languages, render_leak_report, render_leftover_counts, render_leftovers,
    render_regenerate_plan, render_remove_plan, render_replace_pattern, render_reset_plan,
    render_source_config, rendered_replace_rules, replacement_pairs, resolve_executable,
    restore_control_files, revalidate_rename_plan, rewrite_file, rewrite_with_row,
    row_matches_scope, rule_matches_path, rule_scope_hits, scan_regenerated_output,
    scan_reset_path, scan_stub_text, selected_directory_history, self_remove_from_receipt,
    self_removed_problem, shell_join, snapshot_control_files, split_spelling, stale_argv_elements,
    synthesize_dest, synthesize_shapes, toml_string, translate_removal_plan, unscoped,
    validate_control_files, validate_directory_history, validate_removal_conflicts,
    validate_removal_plan, validate_reset_visibility, write_receipt,
};
pub use template_press_core::{
    CARGO_BIN_ENV_TAG, CARGO_BIN_EXE_PREFIX, CARGO_EXACT_PREFIX, CARGO_IDENT_PREFIX,
    DISPLAY_FORM_NAMES, DestOrigin, DirectoryRemoval, DisplayForms, FsyncPolicy, GIT_ENV_UNSET,
    GitConfigInput, HardlinkPolicy, Identity, IndexKind, InlineModule, KeepCheck,
    MAX_RENAME_PASSES, MatchMode, MatcherKind, MatcherSpec, ModuleDeclaration, NOT_RUST_TAGS,
    NPM_NAME_MAX_LENGTH, OPTIONAL_FIELDS, OccurrenceKind, OwnedSandbox, PathKind,
    PipelineCandidate, PressHistoryState, REGENERATE_EXEMPTIBLE, RENAME_FIELDS, REQUIRED_FIELDS,
    ROOT_CONTROL, RemovalMember, RemovalPlan, RewrittenForms, RowTokenMatcher, RustPathLiteral,
    RustString, SafeRelPath, SafetyError, Segment, Span, StabilitySink, StringRole, SurfaceEntry,
    SurfaceSnapshot, UndeclaredName, ValidationError, VisibilityInput, VisibilityOrigin,
    WorktreeKind, assert_ancestors_real, assert_under_root, cargo_bin_env_pairs,
    cargo_field_values, cargo_ident, cargo_identity_problem, cargo_name_pairs,
    cargo_split_problems, cargo_split_roles, check_keep_surfaces, classify_occurrence,
    closure_remedy_argv, compiled_markdown_lines, component_kept_spans,
    core_excludes_from_snapshot, cut_module_docs, disjoint_from_kept, disjoint_matches,
    display_forms, distinct_hyphen_form, exact_name_rank, field_renames_paths, find_occurrences,
    find_outside_kept, find_token_span_from, find_token_spans, fnmatch_case, git_hardening_args,
    gitlink_path_strings, identity_pattern_key, is_cargo_field, is_regular_lstat, is_root_press,
    kept_spans, listed_paths, literal_occurs, loses_kept_name, matches_outside_kept,
    module_declarations, occurs, outside_kept, pair_renames_paths, posix_basename, posix_dirname,
    posix_full_match, posix_join, posix_normpath, quoted_spans, quoting_renames,
    refuse_unsafe_root, rename_noreplace_best_effort, render_stale, render_undeclared,
    replace_token, require_rename_noreplace_host_support, reverse_renamed_path, rust_code_view,
    rust_path_literals, rust_source_structure, rust_strings, safe_mkdir, safe_rename, safe_write,
    safe_write_with_sync, scrubbed_git_env, select_content_rewrite_entries, select_copy_entries,
    select_inline_doctor_entries, select_rename_entries, select_symlink_entries,
    select_verifier_entries, sibling_guidance, span_within, splice_outside_kept,
    split_rust_replacements, string_at, string_role, symlink_target_posix, token_occurs,
    tracked_path_strings, translate_path, validate_app_name, validate_author, validate_cargo_name,
    validate_cargo_role, validate_cli_name, validate_display_name, validate_email,
    validate_keep_names, validate_npm_name, validate_owner, validate_package_name,
    validate_pipeline, validate_repo_name, write_control,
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
    check_rules, check_target_keep_names, check_target_keep_names_with_snapshot, copy_paths,
    cut_blocks, decode_text, discover, execute_edits, execute_regenerations, find_absent_values,
    find_absent_values_with_snapshot, find_leaks, find_leaks_with_snapshot, find_planned_leftovers,
    find_written_leftovers, git_visibility_state_from_snapshot, ignore_near_miss,
    iter_target_files, make_sandbox, make_sandbox_with_options, make_sandbox_with_sync,
    plan_removals, plan_removals_with_snapshot, preflight_edit_targets,
    preflight_edit_targets_with_snapshot, preflight_excluded_files,
    preflight_excluded_files_with_snapshot, preflight_regenerate_outputs,
    preflight_regenerate_outputs_with_snapshot, preflight_remove_targets,
    preflight_remove_targets_with_snapshot, preflight_rename_noreplace,
    preflight_rename_noreplace_map, preflight_reset_targets, preflight_reset_targets_with_snapshot,
    read_receipt, removal_receipt_text, revalidate_substitution_table,
    revalidate_visibility_inputs, rewrite_paths, scan, scan_paths, scan_pressed,
    snapshot_visibility_state, stray_press_dirs, tracked_paths, validate_visibility_state,
    validate_visibility_state_with_snapshot,
};
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "ios",
    target_os = "windows"
))]
pub use template_press_core::{rename_noreplace, require_rename_noreplace_support};
