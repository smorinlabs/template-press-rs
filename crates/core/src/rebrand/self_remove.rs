//! Removal of `press` from a new project.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use super::identity::ValidationError;
use super::inventory::{SurfaceSnapshot, WorktreeKind};
use super::pathing::{REGENERATE_EXEMPTIBLE, posix_basename, translate_path};
use super::press_config::SOURCE_CONFIG_REL;
use super::receipt::RECEIPT_REL;
use super::removal_types::RemovalPlan;
use super::rules::{RULES_REL, Rules};
use super::safety::read_regular_nofollow;
use super::substitutions::SubstitutionError;

const START: &str = "press:template-only start";
const END: &str = "press:template-only end";

/// A text with its template-only blocks cut out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CutText {
    /// The remaining text, byte for byte.
    pub text: String,
    /// The number of blocks cut.
    pub blocks: usize,
}

#[derive(Clone, Copy)]
enum Marker {
    Start,
    End,
}

/// The marker on a line, if it is alone in a `#`, `//`, or `<!-- -->` comment.
fn marker(line: &str) -> Option<Marker> {
    let line = line.trim();
    let comment = line
        .strip_prefix('#')
        .or_else(|| line.strip_prefix("//"))
        .or_else(|| line.strip_prefix("<!--")?.strip_suffix("-->"))?;
    match comment.trim() {
        START => Some(Marker::Start),
        END => Some(Marker::End),
        _ => None,
    }
}

/// Lines with their numbers, counted from 1.
type NumberedLines<'a> = Vec<(usize, &'a str)>;

/// The lines outside template-only blocks, with their line numbers, and the number of blocks.
fn lines_outside_blocks(text: &str) -> Result<(NumberedLines<'_>, usize), ValidationError> {
    let mut kept = Vec::new();
    let mut blocks = 0;
    let mut open = None;
    for (number, line) in numbered_lines(text) {
        match (marker(line), open) {
            (Some(Marker::Start), None) => open = Some(number),
            (Some(Marker::Start), Some(start)) => {
                return Err(ValidationError::new(format!(
                    "line {number}: `{START}` inside the block opened at line {start}"
                )));
            }
            (Some(Marker::End), Some(_)) => {
                open = None;
                blocks += 1;
            }
            (Some(Marker::End), None) => {
                return Err(ValidationError::new(format!(
                    "line {number}: `{END}` has no `{START}`"
                )));
            }
            (None, None) => kept.push((number, line)),
            (None, Some(_)) => {}
        }
    }
    if let Some(start) = open {
        return Err(ValidationError::new(format!(
            "line {start}: `{START}` has no `{END}`"
        )));
    }
    Ok((kept, blocks))
}

/// Each line with its ending and its number, counted from 1.
fn numbered_lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    (1_usize..).zip(text.split_inclusive('\n'))
}

/// Cut each template-only block, with its two marker lines, out of `text`.
///
/// # Errors
///
/// Returns [`ValidationError`] for a nested, unclosed, or unopened marker. The message names the
/// marker's line, counted from 1.
pub fn cut_blocks(text: &str) -> Result<CutText, ValidationError> {
    let (kept, blocks) = lines_outside_blocks(text)?;
    Ok(CutText {
        text: kept.into_iter().map(|(_, line)| line).collect(),
        blocks,
    })
}

/// How a leftover call affects a run that removes `press`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeftoverKind {
    /// The new project would break, so the run must stop.
    Blocking,
    /// Outdated text that breaks nothing.
    Warning,
    /// A match in an `[[edit]]` target. The edit may still remove it.
    MayRemain,
}

/// One line that still refers to `press` or to a file deleted with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftoverCall {
    /// Target-relative POSIX path of the file.
    pub path: String,
    /// Line number, counted from 1.
    pub line: usize,
    /// The line without surrounding whitespace.
    pub text: String,
    /// What the match means for the run.
    pub kind: LeftoverKind,
}

/// What may come before a name: the start of the line, or a character that cannot be part of a name.
const NAME_START: &str = r"(?:^|[^\p{L}\p{N}_-])";

/// A pattern for `press` or `template-press` running one of `commands`. The global options are the
/// ones in `GlobalArgs`, in `crates/cli/src/args.rs`.
fn run_pattern(commands: &str) -> String {
    const VERSION: &str = r"(?:@\S+)?";
    const FLAG: &str = r"-[Vqv]+|--(?:version|quiet|verbose|debug|no-color)|--log-file(?:=\S*)?";
    const OPTION: &str = r"--(?:log-level|log-format|color)(?:=|\s+)\S+";
    const NAME_END: &str = r"(?:$|[^\p{L}\p{N}_-])";
    format!(
        r"{NAME_START}(?:press|template-press){VERSION}(?:\s+(?:--|{FLAG}|{OPTION}))*\s+(?:{commands}){NAME_END}"
    )
}

static BROKEN_CALL_RE: LazyLock<Regex> = LazyLock::new(|| {
    let run = run_pattern("verify|clean|check-tools");
    let names = r"press-verify|press-rules\.toml|press/stubs";
    Regex::new(&format!("{run}|{NAME_START}(?:{names})")).expect("valid broken call regex")
});
static SETUP_CALL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(&run_pattern("rebrand")).expect("valid setup call regex"));

fn is_dependency_file(path: &str) -> bool {
    const FLOX: &str = ".flox/env/manifest.toml";
    let name = posix_basename(path);
    matches!(
        name,
        "pyproject.toml" | "package.json" | "Cargo.toml" | "mise.toml"
    ) || REGENERATE_EXEMPTIBLE.contains(&name)
        || path
            .strip_suffix(FLOX)
            .is_some_and(|parent| parent.is_empty() || parent.ends_with('/'))
        || (name.starts_with("requirements") && has_extension(name, &["txt", "in"]))
}

fn has_extension(path: &str, extensions: &[&str]) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|found| extensions.iter().any(|e| found.eq_ignore_ascii_case(e)))
}

/// Find the lines of one file that call `press` or name a path in `deleted`.
fn leftover_lines<'a>(
    path: &str,
    lines: impl IntoIterator<Item = (usize, &'a str)>,
    deleted: &[String],
) -> Vec<LeftoverCall> {
    let dependencies = is_dependency_file(path);
    let markdown = has_extension(path, &["md", "markdown", "mdx"]);
    let mut calls = Vec::new();
    for (number, line) in lines {
        let text = line.trim();
        let broken = BROKEN_CALL_RE.is_match(text)
            || deleted.iter().any(|file| text.contains(file.as_str()))
            || (dependencies && !text.starts_with('#') && text.contains("template-press"));
        let kind = if broken && !markdown {
            LeftoverKind::Blocking
        } else if broken || SETUP_CALL_RE.is_match(text) {
            LeftoverKind::Warning
        } else {
            continue;
        };
        calls.push(LeftoverCall {
            path: path.to_owned(),
            line: number,
            text: text.to_owned(),
            kind,
        });
    }
    calls
}

/// The text of a regular file, or `None` if it is not UTF-8.
fn read_text(target: &Path, rel: &str) -> Result<Option<String>, SubstitutionError> {
    let bytes = read_regular_nofollow(&target.join(rel))?;
    Ok(String::from_utf8(bytes).ok())
}

/// Search the project as it will be without `press`, before any write.
///
/// `resets` holds each `[[reset]]` target with the stub text that replaces it. Paths are source
/// paths. Line numbers refer to the original file, or to the stub for a reset file. Files that are
/// not UTF-8, symlinks, and `[[regenerate]]` targets are not searched. A `blocks` file with bad
/// markers is searched as if it had none.
///
/// # Errors
///
/// Returns [`SubstitutionError`] if a file in `snapshot` cannot be read.
pub fn find_planned_leftovers(
    target: &Path,
    rules: &Rules,
    plan: &RemovalPlan,
    resets: &[(String, String)],
    snapshot: &SurfaceSnapshot,
) -> Result<Vec<LeftoverCall>, SubstitutionError> {
    let own = &rules.self_remove;
    let deleted: Vec<String> = own.files.iter().chain(&own.stubs).cloned().collect();
    let mut skipped = BTreeSet::from([SOURCE_CONFIG_REL, RULES_REL, RECEIPT_REL]);
    skipped.extend(own.stubs.iter().map(String::as_str));
    skipped.extend(plan.members().iter().map(|m| m.current_file.as_str()));
    let regenerated = |path: &str| {
        rules.regenerate.iter().any(|rule| {
            path.strip_prefix(rule.file.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
    };

    let mut calls = Vec::new();
    for entry in &snapshot.entries {
        let path = entry.rel_posix();
        if entry.worktree_kind != WorktreeKind::File
            || skipped.contains(path.as_str())
            || regenerated(&path)
        {
            continue;
        }
        let mut found = if let Some((_, stub)) = resets.iter().find(|(file, _)| *file == path) {
            leftover_lines(&path, numbered_lines(stub), &deleted)
        } else {
            let Some(text) = read_text(target, &path)? else {
                continue;
            };
            match lines_outside_blocks(&text) {
                Ok((kept, _)) if own.blocks.contains(&path) => {
                    leftover_lines(&path, kept, &deleted)
                }
                // With bad markers, search every line, so that no call is hidden.
                _ => leftover_lines(&path, numbered_lines(&text), &deleted),
            }
        };
        if rules.edit.iter().any(|rule| rule.file == path) {
            for call in &mut found {
                call.kind = LeftoverKind::MayRemain;
            }
        }
        calls.append(&mut found);
    }
    Ok(calls)
}

/// Search files that commands wrote.
///
/// `paths` are the current paths of regular files. Files that are not UTF-8 are not searched.
///
/// # Errors
///
/// Returns [`SubstitutionError`] if a path in `paths` is not a readable regular file, or if
/// `renamed` has a cycle.
pub fn find_written_leftovers(
    target: &Path,
    rules: &Rules,
    renamed: &BTreeMap<String, String>,
    paths: &[String],
) -> Result<Vec<LeftoverCall>, SubstitutionError> {
    let mut deleted = Vec::new();
    for file in rules
        .self_remove
        .files
        .iter()
        .chain(&rules.self_remove.stubs)
    {
        deleted.push(translate_path(file, renamed)?);
        deleted.push(file.clone());
    }
    let mut calls = Vec::new();
    for path in paths {
        if let Some(text) = read_text(target, path)? {
            calls.extend(leftover_lines(path, numbered_lines(&text), &deleted));
        }
    }
    Ok(calls)
}

/// Render each call as `path:line: text`.
#[must_use]
pub fn render_leftovers(calls: &[LeftoverCall]) -> String {
    let lines: Vec<String> = calls
        .iter()
        .map(|call| format!("  {}:{}: {}", call.path, call.line, call.text))
        .collect();
    lines.join("\n")
}

/// Render the number of matching lines in each file.
#[must_use]
pub fn render_leftover_counts(calls: &[LeftoverCall]) -> String {
    let mut counts = BTreeMap::new();
    for call in calls {
        *counts.entry(call.path.as_str()).or_insert(0_usize) += 1;
    }
    let lines: Vec<String> = counts
        .iter()
        .map(|(path, count)| format!("  {path}: {count} lines"))
        .collect();
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use tempfile::TempDir;

    use super::LeftoverKind::{Blocking, MayRemain, Warning};
    use super::{
        LeftoverCall, LeftoverKind, cut_blocks, find_planned_leftovers, find_written_leftovers,
        leftover_lines, render_leftover_counts, render_leftovers,
    };
    use crate::rebrand::identity::Identity;
    use crate::rebrand::inventory::capture_surface_snapshot;
    use crate::rebrand::remove::{RemoveMode, plan_removals};
    use crate::rebrand::reset::load_stub_content;
    use crate::rebrand::rules::load_rules;
    use crate::rebrand::safety::{
        create_symlink_auto, git_hardening_args, resolve_target_path, scrubbed_git_env,
    };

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

    fn write(repo: &Path, rel: &str, text: &str) {
        let path = repo.join(rel);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, text).expect("write");
    }

    /// A Git repository with one commit of `files` and a rules file.
    fn template(rules: &str, files: &[(&str, &str)]) -> (TempDir, PathBuf) {
        let td = TempDir::new().expect("tempdir");
        let repo = resolve_target_path(Path::new("."), td.path());
        git(&repo, &["init", "-q", "-b", "main"]);
        write(&repo, "press/press-rules.toml", rules);
        for (rel, text) in files {
            write(&repo, rel, text);
        }
        git(&repo, &["add", "-A"]);
        git(&repo, &["config", "user.name", "Test"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        (td, repo)
    }

    fn source() -> Identity {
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

    fn planned(repo: &Path) -> Vec<LeftoverCall> {
        let rules = load_rules(repo).expect("rules").with_self_removal();
        let plan = plan_removals(repo, &rules, &source(), None, RemoveMode::Press, None);
        let resets: Vec<(String, String)> = rules
            .reset
            .iter()
            .map(|r| (r.file.clone(), load_stub_content(repo, r).expect("stub")))
            .collect();
        let snapshot = capture_surface_snapshot(repo).expect("snapshot");
        find_planned_leftovers(repo, &rules, &plan.expect("plan"), &resets, &snapshot)
            .expect("search")
    }

    fn found(calls: &[LeftoverCall]) -> Vec<(&str, usize, LeftoverKind)> {
        calls
            .iter()
            .map(|c| (c.path.as_str(), c.line, c.kind))
            .collect()
    }

    fn kinds(line: &str) -> Vec<LeftoverKind> {
        let calls = leftover_lines("ci.sh", [(1, line)], &[]);
        calls.iter().map(|call| call.kind).collect()
    }

    #[test]
    fn leftovers_found_in_each_kind_of_file() {
        let (_td, repo) = template(
            "",
            &[
                (
                    ".github/workflows/ci.yml",
                    "jobs:\n  a:\n    run: press verify\n",
                ),
                ("Justfile", "check:\n    just press-verify\n"),
                ("README.md", "# Demo\n\nRun `press verify`.\n"),
                (
                    "cspell.json",
                    "{\n  \"ignorePaths\": [\"press/stubs\"]\n}\n",
                ),
                ("lefthook.yml", "pre-push:\n  run: uvx press  verify\n"),
                (
                    "pyproject.toml",
                    "[project]\ndev = [\"template-press==7.1.0\"]\n",
                ),
                (
                    "tests/test_rules.py",
                    "RULES = \"press/press-rules.toml\"\n",
                ),
            ],
        );
        let calls = planned(&repo);
        assert_eq!(
            found(&calls),
            [
                (".github/workflows/ci.yml", 3, Blocking),
                ("Justfile", 2, Blocking),
                ("README.md", 3, Warning),
                ("cspell.json", 2, Blocking),
                ("lefthook.yml", 2, Blocking),
                ("pyproject.toml", 2, Blocking),
                ("tests/test_rules.py", 1, Blocking),
            ]
        );
        assert_eq!(calls[0].text, "run: press verify");
    }

    #[test]
    fn leftovers_cover_each_command() {
        let makefile = "a:\n\tpress verify\n\tpress clean\n\tpress check-tools\n\tpress rebrand\n\
                        \tpress rebrand && press verify\n\tpress --help\n";
        let (_td, repo) = template("", &[("Makefile", makefile)]);
        assert_eq!(
            found(&planned(&repo)),
            [
                ("Makefile", 2, Blocking),
                ("Makefile", 3, Blocking),
                ("Makefile", 4, Blocking),
                ("Makefile", 5, Warning),
                ("Makefile", 6, Blocking),
            ]
        );
    }

    #[test]
    fn leftovers_ignore_dependency_comments() {
        let manifest = "# lint config in template-press\n  # template-press\n\
                        dev = [\"template-press\"] # pinned\n# press verify\n";
        let (_td, repo) = template("", &[("pyproject.toml", manifest)]);
        assert_eq!(
            found(&planned(&repo)),
            [
                ("pyproject.toml", 3, Blocking),
                ("pyproject.toml", 4, Blocking),
            ]
        );
    }

    #[test]
    fn leftovers_find_the_dependency_only_in_dependency_files() {
        let text = "template-press\n";
        let dependency_files = [
            ".flox/env/manifest.toml",
            "Cargo.lock",
            "Cargo.toml",
            "mise.toml",
            "package.json",
            "sub/pyproject.toml",
            "tools/requirements-dev.in",
            "tools/requirements.txt",
        ];
        let others = ["env/manifest.toml", "notes.txt", "requirements.yml"];
        let files: Vec<(&str, &str)> = dependency_files
            .iter()
            .chain(&others)
            .map(|rel| (*rel, text))
            .collect();
        let (_td, repo) = template("", &files);
        let expected = dependency_files.map(|rel| (rel, 1, Blocking));
        assert_eq!(found(&planned(&repo)), expected);
    }

    #[test]
    fn leftovers_ignore_what_will_be_gone() {
        let call = "press verify\n";
        let rules = "[rules]\nextra_exclude_files = [\"NOTES\"]\n\
                     [self_remove]\n\
                     files = [\"tools/gate.sh\"]\n\
                     blocks = [\"Justfile\"]\n\
                     [[remove]]\nfile = \"old.sh\"\nreason = \"old\"\n\
                     [[remove]]\ndir = \"legacy\"\nreason = \"old\"\n\
                     [[reset]]\nfile = \"NOTES\"\nstub_file = \"press/stubs/notes\"\n";
        let (_td, repo) = template(
            rules,
            &[
                (
                    "Justfile",
                    "# press:template-only start\npress verify\n# press:template-only end\n",
                ),
                ("NOTES", "notes\n"),
                ("legacy/gate.sh", call),
                ("old.sh", call),
                ("tools/gate.sh", call),
                ("press/press-receipt.toml", "# press verify\n"),
                ("press/press-source.toml", "# press verify\n"),
                ("press/press-answers.toml", "# press verify\n"),
                ("press/stubs/notes", call),
            ],
        );
        // `NOTES` gets other text here, so that only the stub file has the call.
        let rules = load_rules(&repo).expect("rules").with_self_removal();
        let plan = plan_removals(&repo, &rules, &source(), None, RemoveMode::Press, None);
        let snapshot = capture_surface_snapshot(&repo).expect("snapshot");
        let resets = [("NOTES".to_owned(), "clean\n".to_owned())];
        let calls = find_planned_leftovers(&repo, &rules, &plan.expect("plan"), &resets, &snapshot)
            .expect("search");
        assert_eq!(found(&calls), [("press/press-answers.toml", 1, Blocking)]);
    }

    #[test]
    fn leftovers_find_deleted_paths() {
        let rules = "[rules]\nextra_exclude_files = [\"NOTES\"]\n\
                     [self_remove]\nfiles = [\"tools/gate.sh\", \"shared/notes\"]\n\
                     [[reset]]\nfile = \"NOTES\"\nstub_file = \"shared/notes\"\n";
        let (_td, repo) = template(
            rules,
            &[
                ("NOTES", "notes\n"),
                ("ci.sh", "ls\n./tools/gate.sh\ncat shared/notes\n"),
                ("shared/notes", "clean\n"),
                ("tools/gate.sh", "true\n"),
            ],
        );
        assert_eq!(
            found(&planned(&repo)),
            [("ci.sh", 2, Blocking), ("ci.sh", 3, Blocking)]
        );
    }

    #[test]
    fn leftovers_read_reset_output() {
        let rules = "[rules]\nextra_exclude_files = [\"A\", \"B\", \"C\"]\n\
                     [self_remove]\nblocks = [\"shared.txt\"]\n\
                     [[reset]]\nfile = \"A\"\nstub = \"one\\npress verify\\n\"\n\
                     [[reset]]\nfile = \"B\"\nstub = \"clean\"\n\
                     [[reset]]\nfile = \"C\"\nstub_file = \"shared.txt\"\n";
        let marked = "# press:template-only start\npress verify\n# press:template-only end\n";
        let (_td, repo) = template(
            rules,
            &[
                ("A", "clean\n"),
                ("B", "press verify\n"),
                ("C", "clean\n"),
                ("shared.txt", marked),
            ],
        );
        // A reset writes the uncut stub, so `C` keeps the call that `shared.txt` loses.
        assert_eq!(
            found(&planned(&repo)),
            [("A", 2, Blocking), ("C", 2, Blocking)]
        );
    }

    #[test]
    fn leftovers_mark_edit_targets_as_may_remain() {
        let rules = "[[edit]]\nfile = \"ci.sh\"\ncommand = [\"true\"]\nexpect = \"x\"\n";
        let (_td, repo) = template(
            rules,
            &[
                ("ci.sh", "x\npress verify\n"),
                ("other.sh", "press verify\n"),
            ],
        );
        assert_eq!(
            found(&planned(&repo)),
            [("ci.sh", 2, MayRemain), ("other.sh", 1, Blocking)]
        );
    }

    #[test]
    fn leftovers_mark_warnings_in_edit_targets_as_may_remain() {
        let rules = "[[edit]]\nfile = \"GUIDE.md\"\ncommand = [\"true\"]\nexpect = \"x\"\n\
                     [[edit]]\nfile = \"setup.sh\"\ncommand = [\"true\"]\nexpect = \"x\"\n";
        let (_td, repo) = template(
            rules,
            &[
                ("GUIDE.md", "x\npress verify\n"),
                ("setup.sh", "x\npress rebrand\n"),
            ],
        );
        assert_eq!(
            found(&planned(&repo)),
            [("GUIDE.md", 2, MayRemain), ("setup.sh", 2, MayRemain)]
        );
    }

    #[test]
    fn leftovers_skip_regenerate_targets() {
        let rules = "[rules]\nextra_exclude_files = [\"uv.lock\"]\n\
                     [[regenerate]]\nfile = \"uv.lock\"\ncommand = [\"uv\", \"lock\"]\n\
                     [[regenerate]]\ndir = \"gen\"\ncommand = [\"gen\"]\n";
        let (_td, repo) = template(
            rules,
            &[
                ("gen/a/ci.sh", "press verify\n"),
                ("generic.sh", "press verify\n"),
                ("sub/uv.lock", "name = \"template-press\"\n"),
                ("uv.lock", "name = \"template-press\"\n"),
            ],
        );
        assert_eq!(
            found(&planned(&repo)),
            [("generic.sh", 1, Blocking), ("sub/uv.lock", 1, Blocking)]
        );
    }

    #[test]
    fn leftovers_include_untracked_files() {
        let (_td, repo) = template("", &[("a.sh", "true\n")]);
        write(&repo, "new.sh", "press verify\n");
        assert_eq!(found(&planned(&repo)), [("new.sh", 1, Blocking)]);
    }

    #[test]
    fn leftovers_skip_symlinks_and_binary_files() {
        let (_td, repo) = template("", &[("a.sh", "press verify\n")]);
        create_symlink_auto("a.sh", &repo.join("link.sh"), false).expect("symlink");
        fs::write(repo.join("data.bin"), b"press verify\n\xff").expect("write");
        assert_eq!(found(&planned(&repo)), [("a.sh", 1, Blocking)]);
    }

    #[test]
    fn leftovers_allow_lookalikes() {
        let script = "# https://github.com/smorinlabs/template-press\n\
                      ./bin/compress verify out.zip\n\
                      npx wordpress-verify\n\
                      my_press clean\n\
                      x-press rebrand\n\
                      9press/stubs\n\
                      \u{e9}press verify\n";
        let (_td, repo) = template("", &[("ci.sh", script)]);
        assert_eq!(found(&planned(&repo)), []);
    }

    #[test]
    fn leftovers_match_commands_as_whole_words() {
        let other_words = "the press cleans up\npress verifying\npress clean-up\n\
                           press verify_all\npress check-tools2\npress rebranding\n";
        let calls = "press verify\nrun: \"press verify\"\npress verify;\npress clean.\n\
                     press check-tools)\npress-verify.yml\npress-verify:\npress-verify-job\n";
        let (_td, repo) = template(
            "",
            &[
                ("calls.sh", calls),
                ("other.sh", other_words),
                ("setup.sh", "press rebrand\npress rebrand.\n"),
            ],
        );
        let mut expected: Vec<_> = (1..=8).map(|line| ("calls.sh", line, Blocking)).collect();
        expected.extend([("setup.sh", 1, Warning), ("setup.sh", 2, Warning)]);
        assert_eq!(found(&planned(&repo)), expected);
    }

    #[test]
    fn leftovers_find_every_way_to_run_press() {
        let blocking = [
            "npx template-press verify",
            "npx template-press@7.1.0 clean",
            "uvx press@latest check-tools",
            "cargo run --bin press -- verify",
            "cargo run --bin press -- --quiet verify",
            "press --quiet verify",
            "press -q clean",
            "press -vv --debug --no-color verify",
            "press --log-level debug verify",
            "press --log-format=json verify",
            "press --color never verify",
            "press --log-file=x verify",
            "press --log-file verify",
            "template-press@7.1.0 --color never -q verify;",
        ];
        for line in blocking {
            assert_eq!(kinds(line), [Blocking], "{line}");
        }
        for line in [
            "npx template-press rebrand",
            "npx template-press@7.1.0 rebrand",
            "cargo run --bin press -- rebrand",
            "press --log-level debug rebrand",
        ] {
            assert_eq!(kinds(line), [Warning], "{line}");
        }
        for line in [
            "compress verify",
            "my-template-press verify",
            "wordpress-verify",
            "template-press verifying",
            "template-press rebranding",
            "https://github.com/smorinlabs/template-press-rs",
            "npx template-press",
            "press the verify button",
            "press --quiet the verify button",
            "press --color verify",
            "press --other verify",
        ] {
            assert_eq!(kinds(line), [], "{line}");
        }
    }

    #[test]
    fn leftovers_find_npx_calls_in_a_workflow() {
        let workflow = "steps:\n  - run: npx template-press verify\n\
                        \x20 - run: npx template-press@7.1.0 clean\n\
                        \x20 - run: npx template-press rebrand\n";
        let (_td, repo) = template("", &[(".github/workflows/ci.yml", workflow)]);
        assert_eq!(
            found(&planned(&repo)),
            [
                (".github/workflows/ci.yml", 2, Blocking),
                (".github/workflows/ci.yml", 3, Blocking),
                (".github/workflows/ci.yml", 4, Warning),
            ]
        );
    }

    #[test]
    fn leftover_lines_match_the_original_file() {
        let text = "press verify\n# press:template-only start\npress verify\n\
                    # press:template-only end\nx\npress verify\n";
        let (_td, repo) = template(
            "[self_remove]\nblocks = [\"ci.sh\"]\n",
            &[("ci.sh", text), ("unlisted.sh", text)],
        );
        assert_eq!(
            found(&planned(&repo)),
            [
                ("ci.sh", 1, Blocking),
                ("ci.sh", 6, Blocking),
                ("unlisted.sh", 1, Blocking),
                ("unlisted.sh", 3, Blocking),
                ("unlisted.sh", 6, Blocking)
            ]
        );
    }

    #[test]
    fn leftovers_search_all_of_a_file_with_bad_markers() {
        let text = "# press:template-only start\npress verify\n";
        let (_td, repo) = template("[self_remove]\nblocks = [\"ci.sh\"]\n", &[("ci.sh", text)]);
        assert_eq!(found(&planned(&repo)), [("ci.sh", 2, Blocking)]);
    }

    #[test]
    fn written_leftovers_find_them() {
        let (_td, repo) = template(
            "[self_remove]\nfiles = [\"tools/demo/gate.sh\"]\n",
            &[
                ("README.md", "press-verify\n"),
                (
                    "edited.sh",
                    "tools/demo/gate.sh\ntools/acme/gate.sh\ntrue\n",
                ),
                ("ignored.sh", "press verify\n"),
                ("uv.lock", "version = 1\nname = \"template-press\"\n"),
            ],
        );
        fs::write(repo.join("data.bin"), b"press verify\n\xff").expect("write");
        let rules = load_rules(&repo).expect("rules");
        let renamed = BTreeMap::from([("tools/demo".to_owned(), "tools/acme".to_owned())]);
        let paths = ["README.md", "data.bin", "edited.sh", "uv.lock"].map(str::to_owned);
        let calls = find_written_leftovers(&repo, &rules, &renamed, &paths).expect("search");
        assert_eq!(
            found(&calls),
            [
                ("README.md", 1, Warning),
                ("edited.sh", 1, Blocking),
                ("edited.sh", 2, Blocking),
                ("uv.lock", 2, Blocking),
            ]
        );

        let missing = ["gone.sh".to_owned()];
        find_written_leftovers(&repo, &rules, &renamed, &missing).expect_err("missing file");
        let cycle = BTreeMap::from([
            ("tools".to_owned(), "bin".to_owned()),
            ("bin".to_owned(), "tools".to_owned()),
        ]);
        find_written_leftovers(&repo, &rules, &cycle, &paths).expect_err("rename cycle");
    }

    #[test]
    fn leftovers_render_as_lines_and_counts() {
        let call = |path: &str, line| LeftoverCall {
            path: path.to_owned(),
            line,
            text: "press verify".to_owned(),
            kind: Warning,
        };
        let calls = [call("a.md", 2), call("a.md", 5), call("b/c.md", 1)];
        assert_eq!(
            render_leftovers(&calls),
            "  a.md:2: press verify\n  a.md:5: press verify\n  b/c.md:1: press verify"
        );
        assert_eq!(
            render_leftover_counts(&calls),
            "  a.md: 2 lines\n  b/c.md: 1 lines"
        );
    }

    #[test]
    fn cut_blocks_removes_markers_and_content() {
        let text = "a\n  # press:template-only start\n  x\n  # press:template-only end\nb\n";
        let cut = cut_blocks(text).expect("cut");
        assert_eq!((cut.text.as_str(), cut.blocks), ("a\nb\n", 1));
    }

    #[test]
    fn cut_blocks_keeps_remaining_bytes() {
        let crlf = "a\r\n// press:template-only start\r\nx\r\n// press:template-only end\r\nb";
        assert_eq!(cut_blocks(crlf).expect("crlf").text, "a\r\nb");
        let prose = "Write `press:template-only start` above it. # press:template-only end\n";
        let cut = cut_blocks(prose).expect("prose");
        assert_eq!((cut.text.as_str(), cut.blocks), (prose, 0));
    }

    #[test]
    fn cut_blocks_removes_html_comment_blocks() {
        let text =
            "a\n<!-- press:template-only start -->\nx\n<!-- press:template-only end -->\nb\n";
        let cut = cut_blocks(text).expect("cut");
        assert_eq!((cut.text.as_str(), cut.blocks), ("a\nb\n", 1));
    }

    #[test]
    fn cut_blocks_removes_every_block() {
        let text = "# press:template-only start\nx\n# press:template-only end\nkeep\n\
                    // press:template-only start\ny\n// press:template-only end\n";
        let cut = cut_blocks(text).expect("cut");
        assert_eq!((cut.text.as_str(), cut.blocks), ("keep\n", 2));
    }

    #[test]
    fn cut_blocks_can_empty_a_file() {
        let text = "# press:template-only start\nx\n# press:template-only end";
        let cut = cut_blocks(text).expect("cut");
        assert_eq!((cut.text.as_str(), cut.blocks), ("", 1));
    }

    #[test]
    fn cut_blocks_ignores_text_that_is_not_exactly_a_marker() {
        let text = "press:template-only start\n\
                    ## press:template-only start\n\
                    # press:template-only start here\n\
                    # Press:template-only start\n\
                    <!-- press:template-only start\n\
                    x = 1 # press:template-only start\n";
        let cut = cut_blocks(text).expect("cut");
        assert_eq!((cut.text.as_str(), cut.blocks), (text, 0));
    }

    #[test]
    fn cut_blocks_names_the_line_of_a_bad_marker() {
        for (text, expected) in [
            (
                "a\n# press:template-only start\nx\n# press:template-only start\n",
                "line 4: `press:template-only start` inside the block opened at line 2",
            ),
            (
                "a\n# press:template-only start\nx\n",
                "line 2: `press:template-only start` has no `press:template-only end`",
            ),
            (
                "a\nb\n# press:template-only end\n",
                "line 3: `press:template-only end` has no `press:template-only start`",
            ),
        ] {
            let error = cut_blocks(text).expect_err(expected);
            assert_eq!(error.0, expected);
        }
    }
}
