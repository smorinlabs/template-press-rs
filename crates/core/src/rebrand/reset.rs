//! The `[[reset]]` mechanism: stub loading, stub/path identity scans, preflight, and apply.
//!
//! Ported from `template_press.rebrand.reset` (P05). Reset reads target content and stubs
//! as UTF-8 fail-closed and writes stubs at position zero (SOURCE coordinates) before apply.

use std::fs;
use std::path::{Path, PathBuf};

use super::clean::py_repr;
use super::engine::rendered_replace_rules;
use super::identity::ValidationError;
use super::inventory::{SurfaceSnapshot, tracked_path_strings};
use super::keep_names::{find_outside_kept, kept_spans, literal_occurs};
use super::matcher::MatchMode;
use super::pathing::translate_path;
use super::regen::{ScanContext, changed_identity_pairs, is_clean_tracked_file, tracked_paths};
use super::rules::{ReplaceRule, ResetRule, ResetStub, rule_matches_path};
use super::safety::{
    HardlinkPolicy, SafeRelPath, SafetyError, assert_ancestors_real, assert_under_root,
    chmod_nofollow, file_mode_for_restore, is_regular_lstat, lstat_io, safe_write,
};
use super::substitutions::{
    HuntConsumer, ProvenanceKind, SubstitutionError, Surface, matching_hunts,
};

/// Maximum head lines rendered for `--verbose` reset previews (D2).
pub const VERBOSE_PREVIEW_LINES: usize = 20;

/// Plan-time preview of one declared `[[reset]]` target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResetPreview {
    /// Declared reset rule.
    pub rule: ResetRule,
    /// Number of lines currently in the target file.
    pub line_count: usize,
    /// First `VERBOSE_PREVIEW_LINES` lines of current file content.
    pub current_head: Vec<String>,
    /// First `VERBOSE_PREVIEW_LINES` lines of replacement stub content.
    pub stub_head: Vec<String>,
    /// Full replacement stub content that [`apply_resets`] will write.
    pub stub_text: String,
}

fn read_utf8(path: &Path, what: &str) -> Result<String, ValidationError> {
    let data = fs::read(path)
        .map_err(|err| ValidationError::new(format!("{what}: cannot read: {err}")))?;
    String::from_utf8(data).map_err(|err| {
        ValidationError::new(format!(
            "{what} is not valid UTF-8 \u{2014} reset reads bytes as text, fail closed ({err})"
        ))
    })
}

fn contained_regular(target: &Path, rel: &str, what: &str) -> Result<PathBuf, ValidationError> {
    let path = target.join(rel);
    assert_under_root(&path, target)
        .map_err(|err| ValidationError::new(format!("{what}: {err}")))?;
    if !is_regular_lstat(&path) {
        return Err(ValidationError::new(format!(
            "{what} is not a regular file (missing, symlink, or special \u{2014} no-follow check)"
        )));
    }
    Ok(path)
}

/// Load the stub text that will replace `rule.file` — UTF-8 fail-closed.
pub fn load_stub_content(target: &Path, rule: &ResetRule) -> Result<String, ValidationError> {
    match &rule.stub_source {
        ResetStub::Inline(text) => Ok(text.clone()),
        ResetStub::File(stub_file) => {
            let what = format!("[[reset]] {}: stub_file {stub_file}", rule.file);
            let path = contained_regular(target, stub_file, &what)?;
            read_utf8(&path, &what)
        }
    }
}

/// Read the reset target's current UTF-8 text (plan-time fail-closed read).
pub fn read_reset_target_text(target: &Path, rule: &ResetRule) -> Result<String, ValidationError> {
    let what = format!("[[reset]] target {}", rule.file);
    let path = contained_regular(target, &rule.file, &what)?;
    read_utf8(&path, &what)
}

/// Scan stub text for surviving source identity or rendered `[[replace]]` FROM literals.
pub fn scan_stub_text(
    text: &str,
    rel: &str,
    ctx: &ScanContext<'_>,
) -> Result<Vec<String>, ValidationError> {
    let mut problems = Vec::new();
    if let Some(table) = ctx.table {
        let kept = kept_spans(text, &table.keep_names);
        for (row, policy) in matching_hunts(
            table,
            HuntConsumer::ResetStub,
            Surface::Content,
            text,
            rel,
            false,
        )? {
            if row.provenance[0].kind == ProvenanceKind::ReplaceRule {
                problems.push(format!(
                    "stub for {rel} contains rendered [[replace]] literal {} ({})",
                    py_repr(&row.from_value),
                    row.provenance[0].reason.as_deref().unwrap_or("")
                ));
                continue;
            }
            let field = policy
                .matcher
                .identity_field
                .as_deref()
                .unwrap_or(row.provenance[0].name.as_str());
            let mode = if policy.matcher.substring {
                MatchMode::Substring
            } else {
                MatchMode::Boundary
            };
            let spans = find_outside_kept(text, field, &row.from_value, mode, &kept);
            problems.push(format!(
                "stub for {rel} contains source {field} {} ({} occurrence(s)) \u{2014} \
                 a stub may not restore the identity its reset removes",
                py_repr(&row.from_value),
                spans.len()
            ));
        }
        return Ok(problems);
    }

    let kept = kept_spans(text, &ctx.rules.keep_names);
    for (field, value) in changed_identity_pairs(ctx.source, ctx.dest) {
        let mode = if ctx.rules.substring_rewrite_fields.contains(&field) {
            MatchMode::Substring
        } else {
            MatchMode::Boundary
        };
        let spans = find_outside_kept(text, &field, &value, mode, &kept);
        if !spans.is_empty() {
            problems.push(format!(
                "stub for {rel} contains source {field} {} ({} occurrence(s)) \u{2014} \
                 a stub may not restore the identity its reset removes",
                py_repr(&value),
                spans.len()
            ));
        }
    }
    let owned_rules;
    let effective_rules: &[(ReplaceRule, String, String)] = match ctx.rendered_rules {
        Some(r) => r,
        None => {
            owned_rules = rendered_replace_rules(ctx.rules, ctx.source, ctx.dest)?;
            &owned_rules
        }
    };
    for (replace_rule, frm, _to) in effective_rules {
        if replace_rule.content
            && rule_matches_path(replace_rule, rel)
            && literal_occurs(text, frm, &kept)
        {
            problems.push(format!(
                "stub for {rel} contains rendered [[replace]] literal {} ({})",
                py_repr(frm),
                replace_rule.reason
            ));
        }
    }
    Ok(problems)
}

/// Scan the translated (post-rename) path of a reset target for surviving source identity.
pub fn scan_reset_path(
    translated: &str,
    rel: &str,
    ctx: &ScanContext<'_>,
) -> Result<Vec<String>, ValidationError> {
    let mut problems = Vec::new();
    if let Some(table) = ctx.table {
        for (row, policy) in matching_hunts(
            table,
            HuntConsumer::ResetPath,
            Surface::Path,
            translated,
            rel,
            false,
        )? {
            if row.provenance[0].kind == ProvenanceKind::ReplaceRule {
                problems.push(format!(
                    "reset {rel}: its path after this press ({translated}) carries rendered \
                     [[replace]] literal {} ({})",
                    py_repr(&row.from_value),
                    row.provenance[0].reason.as_deref().unwrap_or("")
                ));
                continue;
            }
            let field = policy
                .matcher
                .identity_field
                .as_deref()
                .unwrap_or(row.provenance[0].name.as_str());
            problems.push(format!(
                "reset {rel}: its path after this press ({translated}) still carries source \
                 {field} {} \u{2014} an excluded filename is invisible to every downstream \
                 inventory; rename the file or route it through verify_ignore",
                py_repr(&row.from_value)
            ));
        }
        return Ok(problems);
    }

    let kept = kept_spans(translated, &ctx.rules.keep_names);
    for (field, value) in changed_identity_pairs(ctx.source, ctx.dest) {
        let mode = if ctx.rules.substring_rewrite_fields.contains(&field) {
            MatchMode::Substring
        } else {
            MatchMode::Boundary
        };
        if !find_outside_kept(translated, &field, &value, mode, &kept).is_empty() {
            problems.push(format!(
                "reset {rel}: its path after this press ({translated}) still carries source \
                 {field} {} \u{2014} an excluded filename is invisible to every downstream \
                 inventory; rename the file or route it through verify_ignore",
                py_repr(&value)
            ));
        }
    }
    let owned_rules;
    let effective_rules: &[(ReplaceRule, String, String)] = match ctx.rendered_rules {
        Some(r) => r,
        None => {
            owned_rules = rendered_replace_rules(ctx.rules, ctx.source, ctx.dest)?;
            &owned_rules
        }
    };
    for (replace_rule, frm, _to) in effective_rules {
        if replace_rule.paths
            && rule_matches_path(replace_rule, rel)
            && literal_occurs(translated, frm, &kept)
        {
            problems.push(format!(
                "reset {rel}: its path after this press ({translated}) carries rendered \
                 [[replace]] literal {} ({})",
                py_repr(frm),
                replace_rule.reason
            ));
        }
    }
    Ok(problems)
}

/// Validate every `[[reset]]` target at plan time and build bounded previews.
pub fn preflight_reset_targets(
    target: &Path,
    ctx: &ScanContext<'_>,
) -> Result<(Vec<ResetPreview>, Vec<String>), SubstitutionError> {
    preflight_reset_targets_with_snapshot(target, ctx, None)
}

/// Snapshot-reusing variant of [`preflight_reset_targets`].
pub fn preflight_reset_targets_with_snapshot(
    target: &Path,
    ctx: &ScanContext<'_>,
    snapshot: Option<&SurfaceSnapshot>,
) -> Result<(Vec<ResetPreview>, Vec<String>), SubstitutionError> {
    check_reset_targets(target, ctx, snapshot, true)
}

pub(super) fn check_reset_targets(
    target: &Path,
    ctx: &ScanContext<'_>,
    snapshot: Option<&SurfaceSnapshot>,
    committed: bool,
) -> Result<(Vec<ResetPreview>, Vec<String>), SubstitutionError> {
    if ctx.rules.reset.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let mut previews = Vec::new();
    let mut problems = Vec::new();
    let tracked = match snapshot {
        Some(existing) => tracked_path_strings(existing),
        None => tracked_paths(target)?,
    };
    for rule in &ctx.rules.reset {
        let prefix = format!("reset {}: ", rule.file);
        let path = target.join(&rule.file);
        if let Err(err) =
            assert_under_root(&path, target).and_then(|()| assert_ancestors_real(&path, target))
        {
            problems.push(format!("{prefix}{err}"));
            continue;
        }
        if !tracked.contains(&rule.file) {
            problems.push(format!(
                "{prefix}not git-tracked (the guard's purpose is an undo path, and git restores \
                 only committed content)"
            ));
            continue;
        }
        if !is_regular_lstat(&path) {
            problems.push(format!("{prefix}not a regular file (no-follow check)"));
            continue;
        }
        if committed && !is_clean_tracked_file(target, &rule.file)? {
            problems.push(format!(
                "{prefix}has uncommitted changes \u{2014} refused even under --allow-dirty \
                 (a tracked file carrying unstaged work has no recoverable copy of that work)"
            ));
            continue;
        }
        let text = match read_reset_target_text(target, rule) {
            Ok(t) => t,
            Err(err) => {
                problems.push(err.to_string());
                continue;
            }
        };
        let stub = match load_stub_content(target, rule) {
            Ok(s) => s,
            Err(err) => {
                problems.push(err.to_string());
                continue;
            }
        };
        problems.extend(scan_stub_text(&stub, &rule.file, ctx)?);
        let translated = match ctx.table {
            Some(t) => t.rename_plan.translate(&rule.file, None),
            None => translate_path(&rule.file, ctx.renames)?,
        };
        problems.extend(scan_reset_path(&translated, &rule.file, ctx)?);

        let lines: Vec<String> = text.lines().map(str::to_owned).collect();
        let current_head: Vec<String> = lines.iter().take(VERBOSE_PREVIEW_LINES).cloned().collect();
        let stub_head: Vec<String> = stub
            .lines()
            .take(VERBOSE_PREVIEW_LINES)
            .map(str::to_owned)
            .collect();
        previews.push(ResetPreview {
            rule: rule.clone(),
            line_count: lines.len(),
            current_head,
            stub_head,
            stub_text: stub,
        });
    }
    Ok((previews, problems))
}

/// Write each declared stub at position zero (SOURCE coordinates) while preserving file mode.
pub fn apply_resets(
    target: &Path,
    resets: &[(ResetRule, String)],
) -> Result<Vec<String>, SafetyError> {
    let mut done = Vec::with_capacity(resets.len());
    for (rule, stub) in resets {
        let path = target.join(&rule.file);
        assert_under_root(&path, target)?;
        assert_ancestors_real(&path, target)?;
        if !is_regular_lstat(&path) {
            return Err(SafetyError::Containment {
                detail: format!(
                    "reset {}: not a regular file at apply time (no-follow check)",
                    rule.file
                ),
            });
        }
        let mode = file_mode_for_restore(&lstat_io(&path, "lstat reset target")?);
        let safe_rel = SafeRelPath::new(&rule.file)?;
        safe_write(
            target,
            &safe_rel,
            stub.as_bytes(),
            HardlinkPolicy::AllowHardlinks,
        )?;
        chmod_nofollow(&path, mode)?;
        done.push(rule.file.clone());
    }
    Ok(done)
}

fn format_with_commas(n: usize) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (idx, &b) in bytes.iter().enumerate() {
        if idx > 0 && (bytes.len() - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

/// Render the plan's `[[reset]]` section with comma-grouped line counts and optional verbose excerpts.
#[must_use]
pub fn render_reset_plan(previews: &[ResetPreview], verbose: bool) -> String {
    let mut lines = vec!["Reset (declared stubs, written before every other pass):".to_owned()];
    for preview in previews {
        let count_str = format_with_commas(preview.line_count);
        lines.push(format!(
            "  [reset  ] {}  \u{2014}  {count_str} lines \u{2192} stub",
            preview.rule.file
        ));
        if verbose {
            lines.push(format!(
                "            current (first {} of {count_str} lines):",
                preview.current_head.len()
            ));
            for ln in &preview.current_head {
                lines.push(format!("              | {ln}"));
            }
            lines.push("            stub:".to_owned());
            for ln in &preview.stub_head {
                lines.push(format!("              | {ln}"));
            }
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use tempfile::TempDir;

    use super::{
        apply_resets, format_with_commas, load_stub_content, preflight_reset_targets,
        read_reset_target_text, render_reset_plan, scan_reset_path, scan_stub_text,
    };
    use crate::rebrand::identity::Identity;
    use crate::rebrand::regen::ScanContext;
    use crate::rebrand::rules::{ResetRule, ResetStub, Rules};
    use crate::rebrand::safety::{
        create_symlink_auto, git_hardening_args, resolve_target_path, scrubbed_git_env,
    };

    fn canonical_tempdir() -> (TempDir, PathBuf) {
        let td = TempDir::new().expect("tempdir");
        let path = resolve_target_path(Path::new("."), td.path());
        (td, path)
    }

    fn git(repo: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(repo)
            .env_clear()
            .envs(scrubbed_git_env(None, None))
            .args(git_hardening_args())
            .args(args)
            .output()
            .expect("spawn git");
        assert!(out.status.success());
    }

    fn init_repo(dir: &Path) {
        fs::create_dir_all(dir).expect("mkdir");
        git(dir, &["init", "-q", "-b", "main"]);
        git(dir, &["config", "user.name", "Test"]);
        git(dir, &["config", "user.email", "test@example.com"]);
    }

    fn write(path: &Path, text: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }
        fs::write(path, text).expect("write");
    }

    fn src_id() -> Identity {
        Identity {
            package_name: "demo_widget".to_owned(),
            repo_name: "demo-widget".to_owned(),
            app_name: "dw".to_owned(),
            author: "Demo Author".to_owned(),
            email: "demo@example.com".to_owned(),
            owner: "demolabs".to_owned(),
            display_name: None,
            npm_name: None,
            cli_name: None,
            cargo_names: BTreeMap::new(),
        }
    }

    fn dst_id() -> Identity {
        Identity {
            package_name: "acme_tool".to_owned(),
            repo_name: "acme-tool".to_owned(),
            app_name: "at".to_owned(),
            author: "Acme Author".to_owned(),
            email: "acme@example.com".to_owned(),
            owner: "acmelabs".to_owned(),
            display_name: None,
            npm_name: None,
            cli_name: None,
            cargo_names: BTreeMap::new(),
        }
    }

    #[test]
    fn reset_preflight_scans_apply_and_rendering() {
        assert_eq!(format_with_commas(0), "0");
        assert_eq!(format_with_commas(1234), "1,234");
        assert_eq!(format_with_commas(1_000_000), "1,000,000");

        let (_td, base) = canonical_tempdir();
        let repo = base.join("reset_repo");
        init_repo(&repo);
        write(&repo.join("CHANGELOG.md"), "# old history\nline2\n");
        #[cfg(unix)]
        fs::set_permissions(repo.join("CHANGELOG.md"), fs::Permissions::from_mode(0o644))
            .expect("chmod");
        write(&repo.join("press/stub.md"), "# fresh\n");
        write(&repo.join("dirty.md"), "a\n");
        fs::write(repo.join("bin.md"), b"\xff\xfe").expect("write bin");
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        write(&repo.join("dirty.md"), "modified\n");

        let src = src_id();
        let dst = dst_id();
        let renames = BTreeMap::new();
        let mut rules = Rules::default();
        rules.reset.push(ResetRule {
            file: "CHANGELOG.md".to_owned(),
            stub_source: ResetStub::File("press/stub.md".to_owned()),
        });
        let ctx = ScanContext {
            source: &src,
            dest: &dst,
            rules: &rules,
            renames: &renames,
            rendered_rules: None,
            table: None,
        };
        assert_eq!(
            load_stub_content(&repo, &rules.reset[0]).expect("stub"),
            "# fresh\n"
        );
        assert!(
            read_reset_target_text(&repo, &rules.reset[0])
                .expect("read")
                .contains("old history")
        );

        let (previews, problems) = preflight_reset_targets(&repo, &ctx).expect("preflight");
        assert!(problems.is_empty());
        assert_eq!(previews.len(), 1);
        let verbose_txt = render_reset_plan(&previews, true);
        assert!(verbose_txt.contains("2 lines"));
        assert!(verbose_txt.contains("| # fresh"));

        // Stub carrying source identity and path carrying source identity are refused.
        assert!(
            !scan_stub_text("hello demo_widget", "CHANGELOG.md", &ctx)
                .expect("scan")
                .is_empty()
        );
        assert!(
            !scan_reset_path("demo_widget.md", "demo_widget.md", &ctx)
                .expect("scan path")
                .is_empty()
        );

        // Dirty + binary + untracked targets produce preflight problems.
        let mut bad_rules = Rules::default();
        bad_rules.reset.push(ResetRule {
            file: "dirty.md".to_owned(),
            stub_source: ResetStub::Inline(String::new()),
        });
        bad_rules.reset.push(ResetRule {
            file: "bin.md".to_owned(),
            stub_source: ResetStub::Inline(String::new()),
        });
        bad_rules.reset.push(ResetRule {
            file: "untracked.md".to_owned(),
            stub_source: ResetStub::Inline(String::new()),
        });
        let bad_ctx = ScanContext {
            rules: &bad_rules,
            ..ctx
        };
        let (_, bad_probs) = preflight_reset_targets(&repo, &bad_ctx).expect("bad pre");
        assert_eq!(bad_probs.len(), 3);

        // Apply reset writes stub and preserves mode.
        let done = apply_resets(
            &repo,
            &[(rules.reset[0].clone(), previews[0].stub_text.clone())],
        )
        .expect("apply");
        assert_eq!(done, vec!["CHANGELOG.md"]);
        assert_eq!(
            fs::read_to_string(repo.join("CHANGELOG.md")).expect("read"),
            "# fresh\n"
        );
    }

    #[test]
    fn reset_table_hunts_replace_rules_substring_and_error_guards() {
        use crate::rebrand::inventory::capture_surface_snapshot;
        use crate::rebrand::rules::ReplaceRule;
        use crate::rebrand::substitutions::compile_substitution_table;

        let (_td, base) = canonical_tempdir();
        let repo = base.join("reset_table");
        init_repo(&repo);
        write(&repo.join("CHANGELOG.md"), "# demo_widget history\n");
        write(&repo.join("docs/demo_widget_notes.md"), "notes\n");
        write(&repo.join("press/stub.md"), "# clean\n");
        create_symlink_auto("CHANGELOG.md", &repo.join("link.md"), false).expect("symlink");
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "init"]);

        let src = src_id();
        let dst = dst_id();
        let mut rules = Rules::default();
        rules.substring_rewrite_fields.insert("app_name".to_owned());
        rules.replace.push(ReplaceRule {
            pattern: "LIT_{app_name}".to_owned(),
            reason: "literal".to_owned(),
            files: Vec::new(),
            paths: true,
            content: true,
        });
        rules.reset.push(ResetRule {
            file: "CHANGELOG.md".to_owned(),
            stub_source: ResetStub::File("press/stub.md".to_owned()),
        });
        let snap = capture_surface_snapshot(&repo).expect("snap");
        let table = compile_substitution_table(&src, &dst, &rules, &snap, Some(&repo))
            .expect("compile table");
        let empty_renames = BTreeMap::new();

        let table_ctx = ScanContext {
            source: &src,
            dest: &dst,
            rules: &rules,
            renames: &empty_renames,
            rendered_rules: None,
            table: Some(&table),
        };
        let stub_hits =
            scan_stub_text("xdwy demo_widget LIT_dw", "CHANGELOG.md", &table_ctx).expect("stub");
        assert!(stub_hits.iter().any(|h| h.contains("[[replace]]")));
        assert!(stub_hits.iter().any(|h| h.contains("source app_name")));
        let path_hits = scan_reset_path(
            "LIT_dw/demo_widget.md",
            "docs/demo_widget_notes.md",
            &table_ctx,
        )
        .expect("path");
        assert!(path_hits.iter().any(|h| h.contains("[[replace]]")));
        assert!(path_hits.iter().any(|h| h.contains("source package_name")));

        // Legacy (no table) path with replace rule + substring mode.
        let legacy_ctx = ScanContext {
            table: None,
            ..table_ctx
        };
        let leg_stub = scan_stub_text("xdwy LIT_dw", "CHANGELOG.md", &legacy_ctx).expect("leg");
        assert!(leg_stub.iter().any(|h| h.contains("[[replace]]")));
        assert!(leg_stub.iter().any(|h| h.contains("source app_name")));
        let leg_path = scan_reset_path("xdwy/LIT_dw.md", "CHANGELOG.md", &legacy_ctx).expect("lp");
        assert!(leg_path.iter().any(|h| h.contains("[[replace]]")));
        assert!(leg_path.iter().any(|h| h.contains("source app_name")));

        // Empty reset list short-circuits; table-backed preflight succeeds.
        let empty_rules = Rules::default();
        let empty_ctx = ScanContext {
            rules: &empty_rules,
            ..table_ctx
        };
        let (ep, eprob) = preflight_reset_targets(&repo, &empty_ctx).expect("empty");
        assert!(ep.is_empty() && eprob.is_empty());
        let (tp, tprob) = preflight_reset_targets(&repo, &table_ctx).expect("table preflight");
        assert_eq!(tp.len(), 1);
        assert!(tprob.is_empty());
        assert!(render_reset_plan(&tp, false).contains("1 lines"));

        // Non-regular target, escape path, missing stub_file, and apply-time symlink refusal.
        let mut err_rules = Rules::default();
        err_rules.reset.push(ResetRule {
            file: "../escape.md".to_owned(),
            stub_source: ResetStub::Inline(String::new()),
        });
        err_rules.reset.push(ResetRule {
            file: "link.md".to_owned(),
            stub_source: ResetStub::Inline(String::new()),
        });
        err_rules.reset.push(ResetRule {
            file: "CHANGELOG.md".to_owned(),
            stub_source: ResetStub::File("press/missing.md".to_owned()),
        });
        let err_ctx = ScanContext {
            rules: &err_rules,
            ..legacy_ctx
        };
        let (_, probs) = preflight_reset_targets(&repo, &err_ctx).expect("err preflight");
        assert_eq!(probs.len(), 3);
        assert!(
            apply_resets(
                &repo,
                &[(
                    ResetRule {
                        file: "link.md".to_owned(),
                        stub_source: ResetStub::Inline(String::new()),
                    },
                    String::new(),
                )],
            )
            .is_err()
        );
    }
}
