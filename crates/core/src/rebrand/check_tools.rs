//! Declared-tool availability report (`press check-tools`, P04 D4).
//!
//! Ported from `template_press.rebrand.check_tools`. Resolves `argv[0]` of every
//! declared `[[edit]]` and `[[regenerate]]` command plus `git` using the exact
//! deny-by-default resolution rules execution uses. Reads config, writes nothing,
//! executes nothing.

use std::collections::BTreeMap;
use std::path::Path;

use super::regen::{command_env, resolve_executable};
use super::rules::load_selected_rules;
use super::safety::resolve_path_non_strict;

/// Result of running `check-tools` against a target directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckToolsReport {
    /// Exit status code: `0` all found, `1` any missing, `2` config/target error.
    pub exit_code: i32,
    /// Lines rendered to stdout (non-empty on exit `0` or `1`).
    pub stdout_lines: Vec<String>,
    /// Error line rendered to stderr (non-empty on exit `2`).
    pub stderr_error: Option<String>,
}

/// Inspect `target`'s selected rules and resolve `git` plus every declared command's `argv[0]`.
#[must_use]
pub fn check_tools_report(
    target: &Path,
    ambient_env: Option<&BTreeMap<String, String>>,
) -> CheckToolsReport {
    let resolved_target = resolve_path_non_strict(target).unwrap_or_else(|_| target.to_path_buf());
    if !resolved_target.is_dir() {
        return CheckToolsReport {
            exit_code: 2,
            stdout_lines: Vec::new(),
            stderr_error: Some(format!(
                "error: target {} is not a directory",
                resolved_target.display()
            )),
        };
    }
    let selected = match load_selected_rules(&resolved_target, None) {
        Ok(s) => s,
        Err(err) => {
            return CheckToolsReport {
                exit_code: 2,
                stdout_lines: Vec::new(),
                stderr_error: Some(format!("error: {err}")),
            };
        }
    };
    let mut rules = selected.rules;
    if rules
        .regenerate
        .iter()
        .any(|r| r.file.contains("{package_name}"))
        || rules
            .exclude_files
            .iter()
            .any(|f| f.contains("{package_name}"))
    {
        let rendered = super::press_config::load_source_config(&resolved_target, None)
            .map_err(|e| e.to_string())
            .and_then(|src| {
                src.ok_or_else(|| "press/press-source.toml required for {package_name}".to_owned())
            })
            .and_then(|src| rules.render_package_paths(&src).map_err(|e| e.to_string()));
        match rendered {
            Ok(r) => rules = r,
            Err(err) => {
                return CheckToolsReport {
                    exit_code: 2,
                    stdout_lines: Vec::new(),
                    stderr_error: Some(format!("error: {err}")),
                };
            }
        }
    }
    let rules = &rules;
    let mut missing = 0usize;
    let mut reports = vec![format!("Platform: {}", selected.platform.as_str())];

    let base_env = command_env(&[], ambient_env);
    let git = resolve_executable(&resolved_target, "git", &base_env);
    match &git {
        None => {
            missing += 1;
            reports.push("git \u{2014} missing (press itself needs it)".to_owned());
        }
        Some(git_path) => {
            reports.push(format!("git \u{2014} {}", git_path.display()));
            for clean in &rules.clean {
                reports.push(format!(
                    "git \u{2014} {} (cleans {})",
                    git_path.display(),
                    clean.paths.join(", ")
                ));
            }
        }
    }

    for edit in &rules.edit {
        let argv0 = edit.command.first().map_or("", String::as_str);
        let env = command_env(&edit.env, ambient_env);
        match resolve_executable(&resolved_target, argv0, &env) {
            None => {
                missing += 1;
                reports.push(format!(
                    "{argv0} \u{2014} missing (declared to edit {})",
                    edit.file
                ));
            }
            Some(found) => {
                reports.push(format!(
                    "{argv0} \u{2014} {} (edits {})",
                    found.display(),
                    edit.file
                ));
            }
        }
    }

    for rule in &rules.regenerate {
        let argv0 = rule.command.first().map_or("", String::as_str);
        let env = command_env(&rule.env, ambient_env);
        match resolve_executable(&resolved_target, argv0, &env) {
            None => {
                missing += 1;
                reports.push(format!(
                    "{argv0} \u{2014} missing (declared to regenerate {})",
                    rule.file
                ));
            }
            Some(found) => {
                reports.push(format!(
                    "{argv0} \u{2014} {} (regenerates {})",
                    found.display(),
                    rule.file
                ));
            }
        }
    }

    CheckToolsReport {
        exit_code: i32::from(missing > 0),
        stdout_lines: reports,
        stderr_error: None,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    use tempfile::TempDir;

    use super::check_tools_report;

    #[test]
    fn check_tools_report_covers_ok_missing_clean_edit_regen_and_config_errors() {
        let td = TempDir::new().expect("tempdir");
        let missing_dir = td.path().join("nope");
        let r_nodir = check_tools_report(&missing_dir, None);
        assert_eq!(r_nodir.exit_code, 2);
        assert!(
            r_nodir
                .stderr_error
                .as_deref()
                .is_some_and(|e| e.contains("not a directory"))
        );

        // Malformed rules -> exit 2.
        let bad = td.path().join("bad");
        fs::create_dir_all(bad.join("press")).expect("mkdir");
        fs::write(bad.join("press/press-rules.toml"), "invalid = [toml").expect("write");
        let r_bad = check_tools_report(&bad, None);
        assert_eq!(r_bad.exit_code, 2);
        assert!(r_bad.stderr_error.is_some());

        // Clean + edit + regen all present -> exit 0.
        let ok = td.path().join("ok");
        fs::create_dir_all(ok.join("press")).expect("mkdir");
        fs::create_dir_all(ok.join("scripts")).expect("mkdir");
        let script_rel = if cfg!(windows) {
            "scripts/ed.cmd"
        } else {
            "scripts/ed.sh"
        };
        let script_body = if cfg!(windows) {
            "@echo off\r\n"
        } else {
            "#!/bin/sh\n"
        };
        fs::write(ok.join(script_rel), script_body).expect("write");
        #[cfg(unix)]
        fs::set_permissions(ok.join(script_rel), fs::Permissions::from_mode(0o755)).expect("chmod");
        fs::write(
            ok.join("press/press-rules.toml"),
            format!(
                r#"
[rules]
extra_exclude_files = ["Cargo.lock"]

[[clean]]
paths = ["dist"]

[[edit]]
file = "Cargo.toml"
command = ["{script_rel}"]
expect = "ok"

[[regenerate]]
file = "Cargo.lock"
command = ["git", "--version"]
"#
            ),
        )
        .expect("write rules");
        let r_ok = check_tools_report(&ok, None);
        assert_eq!(r_ok.exit_code, 0, "stderr: {:?}", r_ok.stderr_error);
        let joined = r_ok.stdout_lines.join("\n");
        assert!(joined.contains("Platform:"));
        assert!(joined.contains("(cleans dist)"));
        assert!(joined.contains("(edits Cargo.toml)"));
        assert!(joined.contains("(regenerates Cargo.lock)"));

        // Missing tools -> exit 1 (including missing git via empty PATH).
        let miss = td.path().join("miss");
        fs::create_dir_all(miss.join("press")).expect("mkdir");
        fs::write(
            miss.join("press/press-rules.toml"),
            r#"
[rules]
extra_exclude_files = ["Cargo.lock"]

[[edit]]
file = "Cargo.toml"
command = ["no-such-edit-tool-xyz"]
expect = "ok"

[[regenerate]]
file = "Cargo.lock"
command = ["no-such-regen-tool-xyz"]
"#,
        )
        .expect("write rules");
        let empty_env = BTreeMap::from([("PATH".to_owned(), String::new())]);
        let r_miss = check_tools_report(&miss, Some(&empty_env));
        assert_eq!(r_miss.exit_code, 1);
        let mtxt = r_miss.stdout_lines.join("\n");
        assert!(mtxt.contains("git \u{2014} missing"));
        assert!(mtxt.contains("declared to edit Cargo.toml"));
        assert!(mtxt.contains("declared to regenerate Cargo.lock"));
    }

    #[test]
    fn check_tools_renders_the_source_package_before_reporting_the_client() {
        let td = TempDir::new().expect("tempdir");
        let root = td.path();
        let press = root.join("press");
        fs::create_dir(&press).expect("press");
        fs::write(
            press.join("press-rules.toml"),
            r#"
            [[regenerate]]
            dir = "src/{package_name}/client"
            command = ["git", "--version"]
        "#,
        )
        .expect("rules");
        let missing = check_tools_report(root, None);
        assert_eq!(missing.exit_code, 2);
        assert!(
            missing
                .stderr_error
                .expect("reason")
                .contains("press-source.toml required")
        );
        let source = press.join("press-source.toml");
        fs::write(&source, "[identity").expect("malformed source");
        assert_eq!(check_tools_report(root, None).exit_code, 2);

        fs::write(
            &source,
            r#"
            [identity]
            package_name = "demo_widget"
            repo_name = "demo-widget"
            app_name = "dw"
            author = "Demo Author"
            email = "demo@example.test"
            owner = "demolabs"
        "#,
        )
        .expect("source");
        let report = check_tools_report(root, None);
        assert_eq!(report.exit_code, 0, "{:?}", report.stderr_error);
        assert!(
            report
                .stdout_lines
                .join("\n")
                .contains("regenerates src/demo_widget/client")
        );
    }
}
