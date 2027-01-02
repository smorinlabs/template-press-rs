//! `press rebrand` removes `press` from the new project, unless the template or a flag keeps it.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;
use template_press::{git_hardening_args, resolve_target_path, scrubbed_git_env};
use template_press_cli::{CliRuntime, Exit, MapEnv, execute_cli};

const RULES: &str = "press/press-rules.toml";
const RECEIPT: &str = "press/press-receipt.toml";
const SOURCE: &str = "press/press-source.toml";
const STUB: &str = "press/stubs/changelog.md";
const WORKFLOW: &str = ".github/workflows/press-verify.yml";
const REMINDER: &str = "Do not make press-verify a required check: this project has no such \
                        check, so GitHub would wait for it forever.";

struct RunOut {
    exit: Exit,
    stdout: String,
    stderr: String,
}

fn run_press(cwd: &Path, args: &[&str]) -> RunOut {
    let env = MapEnv::default();
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut rt = CliRuntime {
        env: &env,
        cwd: cwd.to_path_buf(),
        stderr_is_tty: false,
        stdout: &mut stdout,
        stderr: &mut stderr,
    };
    let mut argv = vec![OsString::from("press")];
    argv.extend(args.iter().map(OsString::from));
    let exit = execute_cli(&mut rt, &argv).expect("execute_cli should return Exit");
    RunOut {
        exit,
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    }
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(repo)
        .env_clear()
        .envs(scrubbed_git_env(None, None))
        .args(git_hardening_args())
        .args(args)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn shell_cmd_toml(unix_cmd: &str, win_cmd: &str) -> String {
    if cfg!(windows) {
        format!(r#"["cmd", "/C", "{}"]"#, win_cmd.replace('\\', "\\\\"))
    } else {
        format!(r#"["sh", "-c", "{}"]"#, unix_cmd.replace('\\', "\\\\"))
    }
}

/// Lines between template-only markers.
fn block(lines: &str) -> String {
    format!("# press:template-only start\n{lines}# press:template-only end\n")
}

/// A template in a repository of its own.
struct Project {
    _dir: TempDir,
    base: PathBuf,
    repo: PathBuf,
}

impl Project {
    /// A Python template that does not mention `press` and has no rules file.
    fn plain() -> Self {
        let dir = TempDir::new().expect("tempdir");
        let base = resolve_target_path(Path::new("."), dir.path());
        let repo = base.join("repo");
        fs::create_dir_all(&repo).expect("mkdir");
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.name", "Test"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        git(&repo, &["remote", "add", "origin", "unset"]);
        let project = Self {
            _dir: dir,
            base,
            repo,
        };
        project.set_origin("demolabs", "demo-widget");
        project.write("pyproject.toml", &pyproject(""));
        project.write(
            "src/demo_widget/__init__.py",
            "\"\"\"Demo Widget.\"\"\"\nAPP = 'dw'\n",
        );
        project.write("README.md", "# Demo Widget\n");
        project.write(
            SOURCE,
            "[identity]\npackage_name = \"demo_widget\"\nrepo_name = \"demo-widget\"\n\
             app_name = \"dw\"\nauthor = \"Demo Author\"\nemail = \"demo@example.com\"\n\
             owner = \"demolabs\"\ndisplay_name = \"Demo Widget\"\n",
        );
        project
    }

    /// A template that runs `press` in a workflow, a hook, and a recipe, and depends on it.
    fn full() -> Self {
        let project = Self::plain();
        project.write(
            "pyproject.toml",
            &pyproject(&format!(
                "\n[dependency-groups]\ndev = [\n\"pytest\",\n{}]\n",
                block("\"template-press>=8\",\n")
            )),
        );
        project.write(
            "lefthook.yml",
            &format!(
                "pre-push:\n  commands:\n{}    test:\n      run: just test\n",
                block("    press-verify:\n      run: just press-verify\n")
            ),
        );
        project.write(
            "Justfile",
            &format!(
                "test:\n    pytest\n{}",
                block("\npress-verify:\n    press verify\n")
            ),
        );
        project.write(WORKFLOW, "jobs:\n  check:\n    run: press verify\n");
        project.write("CHANGELOG.md", "# Demo Widget history\n");
        project.write(STUB, "# Changelog\n");
        project.write("uv.lock", "old lock\n");
        project.rules(&full_rules(&copy_lock(), ""));
        project
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.repo.join(rel);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, text).expect("write");
    }

    fn rules(&self, text: &str) {
        self.write(RULES, text);
    }

    fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.repo.join(rel)).unwrap_or_else(|err| panic!("{rel}: {err}"))
    }

    fn has(&self, rel: &str) -> bool {
        fs::symlink_metadata(self.repo.join(rel)).is_ok()
    }

    fn set_origin(&self, owner: &str, name: &str) {
        let url = format!("https://github.com/{owner}/{name}.git");
        git(&self.repo, &["remote", "set-url", "origin", &url]);
    }

    fn commit(&self) -> String {
        git(&self.repo, &["add", "-A"]);
        git(&self.repo, &["commit", "-q", "-m", "state"]);
        git(&self.repo, &["rev-parse", "HEAD"]).trim().to_owned()
    }

    fn status(&self) -> String {
        git(&self.repo, &["status", "--porcelain"])
    }

    fn run(&self, command: &str, extra: &[&str]) -> RunOut {
        let target = self.repo.to_string_lossy().into_owned();
        let mut args = vec![command, "--target", &target];
        args.extend(extra);
        run_press(&self.base, &args)
    }

    fn press_as(&self, names: [&str; 5], extra: &[&str]) -> RunOut {
        let [word, second, app, owner, display] = names;
        let (lower, lower2) = (word.to_lowercase(), second.to_lowercase());
        let answers = self.base.join("answers.toml");
        fs::write(
            &answers,
            format!(
                "[answers]\npackage_name = \"{lower}_{lower2}\"\n\
                 repo_name = \"{lower}-{lower2}\"\napp_name = \"{app}\"\n\
                 author = \"{word} Author\"\nemail = \"{lower}@example.com\"\n\
                 owner = \"{owner}\"\ndisplay_name = \"{display}\"\n"
            ),
        )
        .expect("write answers");
        let answers = answers.to_string_lossy().into_owned();
        let mut args = vec!["--config", &answers];
        args.extend(extra);
        self.run("rebrand", &args)
    }

    /// Press the template as `acme_tool`.
    fn press(&self, extra: &[&str]) -> RunOut {
        self.press_as(["Acme", "Tool", "acmectl", "acmelabs", "Acme Tool"], extra)
    }

    /// Press a project made by [`Self::press`] again, as `beta_gear`.
    fn press_again(&self, extra: &[&str]) -> RunOut {
        self.press_as(["Beta", "Gear", "betactl", "betalabs", "Beta Gear"], extra)
    }

    /// Commit the first result as the project it now is.
    fn adopt(&self) -> String {
        self.set_origin("acmelabs", "acme-tool");
        self.commit()
    }

    #[track_caller]
    fn refuses_without_writing(&self, out: &RunOut, exit: Exit, expected: &str) {
        check(out, exit);
        assert!(out.stderr.contains(expected), "stderr:\n{}", out.stderr);
        assert_eq!(self.status(), "", "press refused, but it changed files");
    }
}

#[track_caller]
fn check(out: &RunOut, exit: Exit) {
    assert_eq!(
        out.exit, exit,
        "stdout:\n{}\nstderr:\n{}",
        out.stdout, out.stderr
    );
}

fn pyproject(rest: &str) -> String {
    format!(
        "[project]\nname = \"demo-widget\"\n\
         authors = [{{ name = \"Demo Author\", email = \"demo@example.com\" }}]\n\n\
         [project.scripts]\ndw = \"demo_widget.cli:main\"\n{rest}"
    )
}

fn copy_lock() -> String {
    shell_cmd_toml(
        "cp pyproject.toml uv.lock",
        "copy /y pyproject.toml uv.lock",
    )
}

/// Rules for [`Project::full`], with the command that writes `uv.lock`.
fn full_rules(lock_command: &str, more_files: &str) -> String {
    format!(
        "[rules]\nlanguages = [\"python\"]\n\n\
         [self_remove]\nfiles = [\"{WORKFLOW}\"{more_files}]\n\
         blocks = [\"lefthook.yml\", \"Justfile\", \"pyproject.toml\"]\n\n\
         [[reset]]\nfile = \"CHANGELOG.md\"\nstub_file = \"{STUB}\"\n\n\
         [[regenerate]]\nfile = \"uv.lock\"\ncommand = {lock_command}\n"
    )
}

#[test]
fn removes_press_by_default() {
    let project = Project::full();
    project.commit();
    let out = project.press(&[]);
    check(&out, Exit::Success);
    assert!(
        out.stdout
            .contains("press removed itself from this project"),
        "stdout:\n{}",
        out.stdout
    );
    for gone in [WORKFLOW, RULES, STUB, "press/stubs"] {
        assert!(!project.has(gone), "{gone} should be gone");
    }
    assert_eq!(
        project.read("lefthook.yml"),
        "pre-push:\n  commands:\n    test:\n      run: just test\n"
    );
    assert_eq!(project.read("Justfile"), "test:\n    pytest\n");
    // The command that writes the lockfile ran on the cut file.
    let lock = project.read("uv.lock");
    assert!(
        lock.contains("acme-tool") && !lock.contains("template-press"),
        "{lock}"
    );
    assert!(project.read(SOURCE).contains("acme_tool"));
    let receipt = project.read(RECEIPT);
    for expected in [
        "self_removed = true",
        RULES,
        STUB,
        WORKFLOW,
        "lefthook.yml",
        "Justfile",
    ] {
        assert!(receipt.contains(expected), "{expected}:\n{receipt}");
    }
}

/// Press once without a flag and once with each flag. `removed` lists the expected results.
#[track_caller]
fn check_flags(rules: Option<&str>, removed: [bool; 3]) {
    let flags: [&[&str]; 3] = [&[], &["--keep-press"], &["--remove-press"]];
    for (flag, removed) in flags.into_iter().zip(removed) {
        let project = Project::plain();
        if let Some(rules) = rules {
            project.rules(rules);
        }
        project.commit();
        let out = project.press(flag);
        check(&out, Exit::Success);
        assert_eq!(
            project.has(RULES),
            rules.is_some() && !removed,
            "rules file with {flag:?}"
        );
        assert_eq!(
            project.read(RECEIPT).contains("self_removed"),
            removed,
            "receipt with {flag:?}"
        );
        assert_eq!(
            out.stdout
                .contains("press removed itself from this project"),
            removed,
            "message with {flag:?}"
        );
    }
}

#[test]
fn flags_without_rules_file() {
    check_flags(None, [false, false, false]);
}

#[test]
fn flags_without_table() {
    check_flags(
        Some("[rules]\nlanguages = [\"python\"]\n"),
        [true, false, true],
    );
}

#[test]
fn flags_when_enabled() {
    check_flags(Some("[self_remove]\nenabled = true\n"), [true, false, true]);
}

#[test]
fn flags_when_disabled() {
    check_flags(
        Some("[self_remove]\nenabled = false\n"),
        [false, false, true],
    );
}

#[test]
fn keep_press_leaves_listed_files_and_markers() {
    let project = Project::full();
    project.commit();
    check(&project.press(&["--keep-press"]), Exit::Success);
    for kept in [WORKFLOW, RULES, STUB] {
        assert!(project.has(kept), "{kept} should stay");
    }
    for file in ["lefthook.yml", "Justfile", "pyproject.toml", "uv.lock"] {
        assert!(project.read(file).contains("template-only start"), "{file}");
    }
}

#[test]
fn no_rules_file_is_not_locked() {
    let project = Project::plain();
    project.commit();
    check(&project.press(&[]), Exit::Success);
    assert!(!project.read(RECEIPT).contains("self_remove"));
    project.adopt();
    check(&project.press_again(&["--force"]), Exit::Success);
}

#[test]
fn flags_conflict() {
    let out = Command::new(env!("CARGO_BIN_EXE_press"))
        .args(["rebrand", "--target", ".", "--keep-press", "--remove-press"])
        .output()
        .expect("run press");
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("cannot be used with"), "{stderr}");
}

#[test]
fn clean_after_removal_explains() {
    let project = Project::full();
    project.commit();
    check(&project.press(&[]), Exit::Success);
    project.adopt();
    let out = project.run("clean", &[]);
    project.refuses_without_writing(&out, Exit::Usage, "press removed itself from this project");
}

#[test]
fn reminds_about_required_check() {
    let project = Project::full();
    project.write("docs/SETUP.md", "Require the press-verify check.\n");
    project.commit();
    let out = project.press(&[]);
    check(&out, Exit::Success);
    let (_, after) = out.stdout.split_once(REMINDER).expect("reminder");
    assert!(after.contains("docs/SETUP.md"), "{after}");
}

#[test]
fn names_other_press_files() {
    let project = Project::full();
    let other = "press/press-answers.example.toml";
    project.write(other, "[answers]\n");
    project.commit();
    let out = project.press(&[]);
    check(&out, Exit::Success);
    assert!(project.has(other));
    let (_, after) = out
        .stdout
        .split_once("press removed itself from this project")
        .expect("line");
    assert!(after.contains(other), "{after}");
    assert!(!after.contains(SOURCE), "{after}");
}

#[test]
fn second_press_keeps_history() {
    let project = Project::full();
    let template = project.commit();
    check(&project.press(&[]), Exit::Success);
    project.adopt();
    git(
        &project.repo,
        &["checkout", &template, "--", RULES, "press/stubs"],
    );
    project.commit();
    let out = project.press_again(&["--keep-press"]);
    project.refuses_without_writing(&out, Exit::Usage, "re-press with --force");
    let out = project.press_again(&["--force", "--keep-press"]);
    check(&out, Exit::Success);
    assert!(project.has(RULES) && project.has(STUB));
    let receipt = project.read(RECEIPT);
    for earlier in [
        WORKFLOW,
        RULES,
        STUB,
        "lefthook.yml",
        "Justfile",
        "self_removed = true",
    ] {
        assert!(receipt.contains(earlier), "{earlier}:\n{receipt}");
    }
}

#[test]
fn leftover_call_in_a_hook_writes_nothing() {
    check_leftover_file(".husky/pre-push", "pytest\npress verify\n", 2);
}

#[test]
fn leftover_call_in_a_makefile_writes_nothing() {
    check_leftover_file("Makefile", "check:\n\tpress verify\n", 2);
}

#[test]
fn leftover_call_in_a_workflow_writes_nothing() {
    let text = "run: |\n  just press-verify\n";
    check_leftover_file(".github/workflows/ci.yml", text, 2);
}

#[test]
fn leftover_rules_path_writes_nothing() {
    let text = "RULES = 'press/press-rules.toml'\n";
    check_leftover_file("tests/test_rules.py", text, 1);
}

#[test]
fn leftover_requirement_writes_nothing() {
    let text = "pytest\ntemplate-press==8.0.0\n";
    check_leftover_file("requirements-dev.txt", text, 2);
}

#[test]
fn leftover_word_in_a_list_writes_nothing() {
    let text = "{\n  \"words\": [\"press-verify\"]\n}\n";
    check_leftover_file("cspell.json", text, 2);
}

#[track_caller]
fn check_leftover_file(file: &str, text: &str, line: usize) {
    let project = Project::full();
    project.write(file, text);
    project.commit();
    check_leftover(&project, &format!("{file}:{line}: "));
}

#[test]
fn leftover_call_in_reset_output_writes_nothing() {
    let project = Project::full();
    project.write("notes.txt", "Demo Widget notes\n");
    let reset = "\n[[reset]]\nfile = \"notes.txt\"\nstub = \"Notes\\npress clean\\n\"\n";
    let rules = format!("{}{reset}", full_rules(&copy_lock(), ""));
    project.rules(&rules.replace("[rules]", "[rules]\nextra_exclude_files = [\"notes.txt\"]"));
    project.commit();
    check_leftover(&project, "notes.txt:2: press clean");
}

#[track_caller]
fn check_leftover(project: &Project, place: &str) {
    let out = project.press(&[]);
    project.refuses_without_writing(
        &out,
        Exit::Usage,
        "error: the new project would still call press, which removes itself \u{2014} nothing \
         written:",
    );
    for expected in [place, "[self_remove]", "enabled = false", "--keep-press"] {
        assert!(out.stderr.contains(expected), "{expected}:\n{}", out.stderr);
    }
    check(&project.press(&["--keep-press"]), Exit::Success);
}

#[test]
fn markdown_mention_only_warns() {
    let project = Project::full();
    project.write("docs/SETUP.md", "# Setup\n\nRun press verify first.\n");
    project.commit();
    let out = project.press(&["--dry-run"]);
    check(&out, Exit::Success);
    assert!(
        out.stderr.contains("docs/SETUP.md: 1 lines"),
        "stderr:\n{}",
        out.stderr
    );
    let out = project.press(&["--verbose"]);
    check(&out, Exit::Success);
    assert!(
        out.stderr
            .contains("docs/SETUP.md:3: Run press verify first."),
        "stderr:\n{}",
        out.stderr
    );
}

#[test]
fn leftover_in_regenerated_or_edited_file_fails() {
    let project = Project::full();
    let lock = shell_cmd_toml(
        "echo template-press > uv.lock",
        "echo template-press> uv.lock",
    );
    project.rules(&full_rules(&lock, ""));
    project.commit();
    let out = project.press(&[]);
    check(&out, Exit::Runtime);
    assert!(out.stderr.contains("uv.lock:1: template-press"));
    assert!(!project.has(RECEIPT));

    let project = Project::full();
    project.write("tools.sh", "press verify\n");
    let run = shell_cmd_toml(
        "echo press verify --json > tools.sh",
        "echo press verify --json> tools.sh",
    );
    project.rules(&format!(
        "{}\n[[edit]]\nfile = \"tools.sh\"\ncommand = {run}\nexpect = \"json\"\n",
        full_rules(&copy_lock(), "")
    ));
    project.commit();
    let out = project.press(&[]);
    check(&out, Exit::Runtime);
    assert!(
        out.stderr.contains("may remain after [[edit]]"),
        "{}",
        out.stderr
    );
    assert!(out.stderr.contains("tools.sh:1: press verify --json"));
    assert!(!project.has(RECEIPT));
}

#[test]
fn leftover_in_regenerated_folder_fails() {
    let project = Project::full();
    project.write(".gitignore", "*.tmp\n");
    project.write("gen/old.txt", "old\n");
    // The second file is ignored by Git.
    let run = shell_cmd_toml(
        "mkdir -p gen/sub && echo new > gen/a.txt && echo press verify > gen/sub/b.tmp",
        "(if not exist gen\\sub mkdir gen\\sub) && echo new> gen\\a.txt \
         && echo press verify> gen\\sub\\b.tmp",
    );
    project.rules(&format!(
        "{}\n[[regenerate]]\ndir = \"gen\"\ncommand = {run}\nreason = \"generated\"\n\
         verify_exempt = true\n",
        full_rules(&copy_lock(), "")
    ));
    project.commit();
    let out = project.press(&[]);
    check(&out, Exit::Runtime);
    assert!(
        out.stderr.contains("gen/sub/b.tmp:1: press verify"),
        "stderr:\n{}",
        out.stderr
    );
    assert!(!project.has(RECEIPT));
}

#[test]
fn command_that_restores_a_removed_file_fails() {
    let project = Project::full();
    project.write("gate.txt", "old\n");
    let lock = shell_cmd_toml(
        "cp pyproject.toml uv.lock && f=gate && echo new > $f.txt",
        "copy /y pyproject.toml uv.lock && for %f in (gate) do @echo new> %f.txt",
    );
    project.rules(&full_rules(&lock, ", \"gate.txt\""));
    project.commit();
    let out = project.press(&[]);
    check(&out, Exit::Runtime);
    assert!(
        out.stderr
            .lines()
            .any(|line| line.trim() == "gate.txt: was removed, but exists again"),
        "stderr:\n{}",
        out.stderr
    );
    assert!(!project.has(RECEIPT));
}

#[test]
fn command_that_restores_a_removed_file_at_its_new_path_fails() {
    let project = Project::full();
    project.write("src/demo_widget/hook.py", "HOOK = 1\n");
    let lock = shell_cmd_toml(
        "cp pyproject.toml uv.lock && f=hook && echo new > src/acme_tool/$f.py",
        "copy /y pyproject.toml uv.lock && for %f in (hook) do @echo new> src\\acme_tool\\%f.py",
    );
    project.rules(&full_rules(&lock, ", \"src/demo_widget/hook.py\""));
    project.commit();
    let out = project.press(&[]);
    check(&out, Exit::Runtime);
    assert!(
        out.stderr
            .lines()
            .any(|line| line.trim() == "src/acme_tool/hook.py: was removed, but exists again"),
        "stderr:\n{}",
        out.stderr
    );
    assert!(!project.has(RECEIPT));
}

#[test]
fn command_that_recreates_an_ordinary_removed_file_passes() {
    let project = Project::plain();
    project.write("extra.txt", "old\n");
    project.write("uv.lock", "old lock\n");
    let lock = shell_cmd_toml(
        "cp pyproject.toml uv.lock && echo new > extra.txt",
        "copy /y pyproject.toml uv.lock && echo new> extra.txt",
    );
    project.rules(&format!(
        "[[remove]]\nfile = \"extra.txt\"\nreason = \"template only\"\n\n\
         [[regenerate]]\nfile = \"uv.lock\"\ncommand = {lock}\n"
    ));
    project.commit();
    check(&project.run("verify", &[]), Exit::Success);
    check(&project.press(&[]), Exit::Success);
    assert!(project.has(RECEIPT) && project.has("extra.txt"));
    assert!(!project.has(RULES));
}

#[test]
fn bad_markers_write_nothing() {
    for (text, problem) in [
        ("test:\n    pytest\n", "has no `press:template-only start`"),
        (
            "# press:template-only start\ntest:\n",
            "has no `press:template-only end`",
        ),
        (
            "test:\n# press:template-only end\n",
            "has no `press:template-only start`",
        ),
    ] {
        let project = Project::full();
        project.write("Justfile", text);
        project.commit();
        project.refuses_without_writing(&project.press(&[]), Exit::Usage, problem);
    }
}

#[test]
fn uncommitted_rules_write_nothing() {
    let project = Project::full();
    project.commit();
    let edited = format!("{}# my edit\n", project.read(RULES));
    project.rules(&edited);
    let out = project.press(&["--allow-dirty"]);
    check(&out, Exit::Usage);
    assert!(
        out.stderr
            .contains("self-removal of press/press-rules.toml: has uncommitted changes"),
        "stderr:\n{}",
        out.stderr
    );
    assert_eq!(project.read(RULES), edited);
    assert_eq!(project.status().trim(), format!("M {RULES}"));
}

#[test]
fn marker_name_collision_writes_nothing() {
    let project = Project::full();
    for file in ["pyproject.toml", "src/demo_widget/__init__.py", SOURCE] {
        let text = project.read(file);
        project.write(
            file,
            &text
                .replace("dw =", "press =")
                .replace("'dw'", "'press'")
                .replace("\"dw\"", "\"press\""),
        );
    }
    let keep = "[rules]\nkeep_names = [\"press-verify\", \"template-press\"]";
    project.rules(&project.read(RULES).replace("[rules]", keep));
    project.commit();
    let out = project.press(&[]);
    project.refuses_without_writing(&out, Exit::Usage, "would change which lines are markers");
}

#[test]
fn listed_file_in_renamed_folder_is_deleted() {
    let project = Project::full();
    project.write("src/demo_widget/hook.py", "HOOK = 1\n");
    project.rules(&full_rules(&copy_lock(), ", \"src/demo_widget/hook.py\""));
    project.commit();
    check(&project.press(&[]), Exit::Success);
    assert!(project.has("src/acme_tool/__init__.py"));
    assert!(!project.has("src/demo_widget/hook.py"));
    assert!(!project.has("src/acme_tool/hook.py"));
}

#[test]
fn second_press_is_refused_until_restored() {
    let project = Project::full();
    // This file is cut, and then renamed with its folder.
    project.write(
        "src/demo_widget/tools.py",
        &format!("A = 1\n{}", block("B = 2\n")),
    );
    let rules = full_rules(&copy_lock(), "");
    project.rules(&rules.replace("blocks = [", "blocks = [\"src/demo_widget/tools.py\", "));
    let template = project.commit();
    check(&project.press(&[]), Exit::Success);
    assert_eq!(project.read("src/acme_tool/tools.py"), "A = 1\n");
    project.adopt();

    for flags in [&[][..], &["--force"]] {
        let out = project.press_again(flags);
        project.refuses_without_writing(
            &out,
            Exit::Usage,
            "press removed itself from this project",
        );
    }

    git(
        &project.repo,
        &["checkout", &template, "--", RULES, "press/stubs"],
    );
    project.commit();
    check(&project.press_again(&["--force"]), Exit::Success);
    assert!(!project.has(RULES) && !project.has(STUB));
    assert!(project.has("src/beta_gear/tools.py"));
    let receipt = project.read(RECEIPT);
    assert_eq!(receipt.matches("tools.py").count(), 1, "{receipt}");
}

#[test]
fn interrupted_after_receipt_is_safe() {
    let project = Project::full();
    project.commit();
    let rules = project.read(RULES);
    let stub = project.read(STUB);
    check(&project.press(&[]), Exit::Success);

    // Stopped before the rules file was deleted.
    project.rules(&rules);
    project.write(STUB, &stub);
    project.adopt();
    let out = project.press_again(&[]);
    project.refuses_without_writing(&out, Exit::Usage, "target already has a press receipt");

    // Stopped after the rules file was deleted.
    fs::remove_file(project.repo.join(RULES)).expect("delete rules");
    project.commit();
    let out = project.press_again(&["--force"]);
    project.refuses_without_writing(&out, Exit::Usage, "press removed itself from this project");
}

#[cfg(unix)]
#[test]
fn failed_last_delete_reports_completion() {
    use std::os::unix::fs::PermissionsExt;

    let project = Project::full();
    project.commit();
    let stubs = project.repo.join("press/stubs");
    let set_mode = |mode| {
        fs::set_permissions(&stubs, fs::Permissions::from_mode(mode)).expect("chmod");
    };
    set_mode(0o555);
    let out = project.press(&[]);
    set_mode(0o755);
    check(&out, Exit::Runtime);
    assert!(project.has(RECEIPT) && project.has(STUB) && !project.has(RULES));
    for expected in [
        "error: the rebrand is complete, but these press files could not be deleted:",
        STUB,
        "Delete them by hand.",
    ] {
        assert!(out.stderr.contains(expected), "{expected}:\n{}", out.stderr);
    }
    assert!(!out.stderr.contains("clean -fd"), "{}", out.stderr);
    assert!(
        !out.stdout
            .contains("press removed itself from this project"),
        "{}",
        out.stdout
    );
}

#[test]
fn keep_press_then_stale_path_is_named() {
    let project = Project::full();
    project.write("src/demo_widget/hook.py", "HOOK = 1\n");
    project.rules(&full_rules(&copy_lock(), ", \"src/demo_widget/hook.py\""));
    project.commit();
    check(&project.press(&["--keep-press"]), Exit::Success);
    assert!(project.has("src/acme_tool/hook.py"));
    project.adopt();
    check(&project.run("verify", &[]), Exit::Success);
    let out = project.press_again(&["--force"]);
    project.refuses_without_writing(&out, Exit::Usage, "src/demo_widget/hook.py");
}

/// Answers whose display name has other words than the package name.
const UNRELATED: [&str; 5] = ["Acme", "Tool", "acmectl", "acmelabs", "Quartz Lantern"];

/// A template whose display name is nowhere yet.
fn without_display_name() -> Project {
    let project = Project::plain();
    // The package name also matches a display name with the same words, so this one has others.
    for file in ["README.md", "src/demo_widget/__init__.py"] {
        let text = project.read(file);
        project.write(file, &text.replace("Demo Widget", "A tool"));
    }
    let source = project.read(SOURCE);
    project.write(SOURCE, &source.replace("Demo Widget", "Copper Board"));
    project
}

/// A template whose display name is only in a template-only block.
fn name_only_in_a_block() -> Project {
    let project = without_display_name();
    project.write("Justfile", &block("# Copper Board\n"));
    project.rules("[self_remove]\nblocks = [\"Justfile\"]\n");
    project.commit();
    project
}

#[test]
fn name_only_in_a_block_writes_nothing() {
    let project = name_only_in_a_block();
    let out = project.press_as(UNRELATED, &[]);
    project.refuses_without_writing(&out, Exit::Runtime, "nothing written");
    assert!(out.stderr.contains("Quartz Lantern"), "{}", out.stderr);
}

#[test]
fn dry_run_lists_everything() {
    let project = Project::full();
    project.commit();
    let out = project.press(&["--dry-run"]);
    check(&out, Exit::Success);
    for listed in [WORKFLOW, "lefthook.yml", RULES, STUB] {
        assert!(out.stdout.contains(listed), "{listed}:\n{}", out.stdout);
    }
    assert_eq!(project.status(), "");
}

#[test]
fn dry_run_shows_the_plan_before_leftover_calls() {
    let project = Project::full();
    project.write("Makefile", "check:\n\tpress verify\n");
    project.commit();
    let out = project.press(&["--dry-run"]);
    project.refuses_without_writing(&out, Exit::Usage, "Makefile:2: press verify");
    assert!(out.stdout.contains(STUB), "stdout:\n{}", out.stdout);
}

/// The last line of `press verify` for a template with a leftover call.
const WILL_REFUSE: &str = "press rebrand will refuse this template until [self_remove] is \
                           complete, or enabled = false is set.";

/// Run `press verify --json`, and parse everything that it prints to stdout.
#[track_caller]
fn verify_json(project: &Project, exit: Exit) -> serde_json::Value {
    let out = project.run("verify", &["--json"]);
    check(&out, exit);
    serde_json::from_str(&out.stdout).unwrap_or_else(|err| panic!("{err}:\n{}", out.stdout))
}

#[test]
fn verify_passes_complete_template() {
    let project = Project::full();
    project.commit();
    let out = project.run("verify", &[]);
    check(&out, Exit::Success);
    assert!(!out.stderr.contains("warning: "), "{}", out.stderr);
    let data = verify_json(&project, Exit::Success);
    assert_eq!(data["verified"], true);
    for field in ["leftover_calls", "after_removal"] {
        assert!(data.get(field).is_none(), "{field}: {data}");
    }
}

#[test]
fn verify_passes_opted_out_template() {
    let project = Project::plain();
    project.write("Makefile", "check:\n\tpress verify\n");
    project.rules("[self_remove]\nenabled = false\n");
    project.commit();
    check(&project.run("verify", &[]), Exit::Success);
}

#[track_caller]
fn check_verify_leftover(project: &Project) {
    project.write("Makefile", "check:\n\tpress verify\n");
    project.commit();
    let out = project.run("verify", &[]);
    project.refuses_without_writing(&out, Exit::Runtime, "Makefile:2: press verify");
    let last = out.stderr.trim_end().lines().last();
    assert_eq!(last, Some(WILL_REFUSE), "{}", out.stderr);
    assert!(
        !out.stderr.contains("source identity survived"),
        "{}",
        out.stderr
    );
    assert!(!out.stdout.contains("verified: "), "{}", out.stdout);

    let data = verify_json(project, Exit::Runtime);
    assert_eq!(data["verified"], false, "{data}");
    assert_eq!(
        data["leftover_calls"],
        serde_json::json!([
            { "path": "Makefile", "line": 2, "text": "press verify", "kind": "blocking" }
        ]),
        "{data}"
    );
}

#[test]
fn verify_fails_on_leftover_with_table() {
    check_verify_leftover(&Project::full());
}

#[test]
fn verify_fails_on_leftover_without_table() {
    let project = Project::plain();
    project.rules("[rules]\nlanguages = [\"python\"]\n");
    check_verify_leftover(&project);
}

#[test]
fn verify_reports_leftover_and_surviving_name() {
    let project = Project::full();
    project.write("vendor/v.txt", "upstream demo-widget\n");
    let rules = full_rules(&copy_lock(), "");
    project.rules(&rules.replace("[rules]", "[rules]\nextra_exclude_dirs = [\"vendor\"]"));
    check_leftover_and_name(&project);
}

#[track_caller]
fn check_leftover_and_name(project: &Project) {
    project.write("Makefile", "check:\n\tpress verify\n");
    project.commit();
    let out = project.run("verify", &[]);
    check(&out, Exit::Runtime);
    for expected in [
        "source identity survived",
        "vendor/v.txt",
        "Makefile:2: press verify",
        WILL_REFUSE,
    ] {
        assert!(out.stderr.contains(expected), "{expected}:\n{}", out.stderr);
    }
}

#[test]
fn verify_only_warns_about_harmless_mentions() {
    let project = Project::full();
    project.write("docs/SETUP.md", "# Setup\n\nRun press verify first.\n");
    project.write("setup.sh", "press rebrand --config answers.toml\n");
    project.commit();
    let out = project.run("verify", &[]);
    check(&out, Exit::Success);
    assert!(
        out.stderr.contains("docs/SETUP.md: 1 lines"),
        "{}",
        out.stderr
    );
    let data = verify_json(&project, Exit::Success);
    assert_eq!(data["verified"], true);
    let kinds: Vec<_> = data["leftover_calls"]
        .as_array()
        .expect("calls")
        .iter()
        .map(|call| &call["kind"])
        .collect();
    assert_eq!(kinds, ["warning", "warning"]);
}

/// Change a template, and check that both commands give the same answer about it.
#[track_caller]
fn check_agreement(change: impl Fn(&Project), accepted: bool) {
    let project = Project::full();
    change(&project);
    project.commit();
    let verify = project.run("verify", &[]);
    assert_eq!(
        verify.exit == Exit::Success,
        accepted,
        "verify:\n{}",
        verify.stderr
    );
    assert_eq!(project.status(), "", "press verify changed files");
    let rebrand = project.press(&[]);
    assert_eq!(
        rebrand.exit == Exit::Success,
        accepted,
        "rebrand:\n{}",
        rebrand.stderr
    );
}

fn leave_a_call(project: &Project) {
    project.write("Makefile", "check:\n\tpress verify\n");
}

#[test]
fn verify_and_rebrand_agree() {
    check_agreement(|_| {}, true);
}

#[test]
fn verify_and_rebrand_agree_about_a_leftover_call() {
    check_agreement(leave_a_call, false);
}

#[test]
fn verify_and_rebrand_agree_about_a_missing_block() {
    check_agreement(|p| p.write("Justfile", "test:\n    pytest\n"), false);
}

#[test]
fn verify_and_rebrand_agree_about_a_missing_listed_file() {
    check_agreement(
        |p| p.rules(&full_rules(&copy_lock(), ", \"missing.txt\"")),
        false,
    );
}

#[test]
fn verify_and_rebrand_agree_about_a_disabled_table() {
    check_agreement(
        |p| {
            leave_a_call(p);
            let rules = p.read(RULES);
            p.rules(&rules.replace("[self_remove]", "[self_remove]\nenabled = false"));
        },
        true,
    );
}

#[test]
fn verify_and_rebrand_agree_about_commands() {
    // The command names a file that is deleted before the command runs.
    check_agreement(
        |p| {
            p.write("gate.txt", "old\n");
            let lock = r#"["git", "hash-object", "gate.txt"]"#;
            p.rules(&full_rules(lock, ", \"gate.txt\""));
        },
        false,
    );
}

#[cfg(unix)]
#[test]
fn verify_and_rebrand_agree_about_a_script() {
    use std::os::unix::fs::PermissionsExt as _;

    check_agreement(
        |p| {
            p.write("tools/lock.sh", "#!/bin/sh\ncp pyproject.toml uv.lock\n");
            let script = p.repo.join("tools/lock.sh");
            fs::set_permissions(script, fs::Permissions::from_mode(0o755)).expect("chmod");
            p.rules(&full_rules(r#"["tools/lock.sh"]"#, ""));
        },
        true,
    );
}

/// The link stays in the new project, but the script behind it is deleted before the command runs.
#[cfg(unix)]
#[test]
fn verify_and_rebrand_agree_about_a_link_to_a_listed_script() {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    let project = Project::full();
    project.write("tools/lock.sh", "#!/bin/sh\ncp pyproject.toml uv.lock\n");
    let script = project.repo.join("tools/lock.sh");
    fs::set_permissions(script, fs::Permissions::from_mode(0o755)).expect("chmod");
    symlink("tools/lock.sh", project.repo.join("relock")).expect("symlink");
    project.rules(&full_rules(r#"["./relock"]"#, ", \"tools/lock.sh\""));
    project.commit();
    let out = project.press(&[]);
    project.refuses_without_writing(&out, Exit::Usage, "'./relock'");
    let out = project.run("verify", &[]);
    project.refuses_without_writing(&out, Exit::Usage, "'./relock'");
}

/// A template whose rule for `out.txt` runs `command`, and which lists `listed`.
fn with_command(kind: &str, command: &str, listed: &str) -> Project {
    let project = Project::plain();
    project.write("out.txt", "old\n");
    project.write(listed, "echo new > out.txt\n");
    let rule = match kind {
        "edit" => "expect = \"new\"\n",
        _ => "[rules]\nextra_exclude_files = [\"out.txt\"]\n",
    };
    project.rules(&format!(
        "[self_remove]\nfiles = [\"{listed}\"]\n\n\
         [[{kind}]]\nfile = \"out.txt\"\ncommand = {command}\n{rule}"
    ));
    project
}

/// Check that `out` refuses the `kind` rule once, and names the argument and the listed file.
#[track_caller]
fn check_refused_command(project: &Project, out: &RunOut, needles: [&str; 3]) {
    let [kind, argument, listed] = needles;
    project.refuses_without_writing(out, Exit::Usage, kind);
    let lines: Vec<&str> = out.stderr.lines().filter(|l| l.contains(listed)).collect();
    let [line] = lines[..] else {
        panic!("{listed} must be in one line:\n{}", out.stderr);
    };
    let argument = format!("'{}'", argument.replace('\\', "\\\\"));
    for needle in [&format!("[[{kind}]]"), &argument] {
        assert!(line.contains(needle), "{needle}: {line}");
    }
}

/// Both commands refuse a rule that reaches `tools/t.sh`, unless `press` stays.
#[track_caller]
fn check_command_reaches_listed_file(
    kind: &str,
    command: &str,
    argument: &str,
    prepare: fn(&Project),
) {
    const LISTED: &str = "tools/t.sh";
    let project = with_command(kind, command, LISTED);
    prepare(&project);
    project.commit();
    let needles = [kind, argument, LISTED];
    for out in [
        project.run("verify", &[]),
        project.press(&["--dry-run"]),
        project.press(&[]),
    ] {
        check_refused_command(&project, &out, needles);
    }
    check(&project.press(&["--keep-press"]), Exit::Success);
}

const RULE_KINDS: [&str; 2] = ["edit", "regenerate"];

#[test]
fn verify_and_rebrand_agree_about_a_listed_path_in_an_argument() {
    let (unix, windows) = ("cp tools/t.sh out.txt", "copy /y tools\\t.sh out.txt");
    let command = &shell_cmd_toml(unix, windows);
    let argument = if cfg!(windows) { windows } else { unix };
    std::thread::scope(|scope| {
        for kind in RULE_KINDS {
            scope.spawn(move || {
                check_command_reaches_listed_file(kind, command, argument, |_| {});
            });
        }
    });
}

#[cfg(unix)]
#[test]
fn verify_and_rebrand_agree_about_spellings_of_a_listed_path() {
    std::thread::scope(|scope| {
        for (command, argument) in [
            // The check of whole arguments finds this one too.
            (r#"["sh", "tools/t.sh"]"#, "tools/t.sh"),
            (r#"["sh", "-c", "sh ./tools/t.sh;"]"#, "sh ./tools/t.sh;"),
            (r#"["sh", "-c", ". $PWD/tools/t.sh"]"#, ". $PWD/tools/t.sh"),
            (
                r#"["sh", "-c", "cd src && cp ../tools/t.sh ../out.txt"]"#,
                "cd src && cp ../tools/t.sh ../out.txt",
            ),
            (
                r#"["sh", "-c", "cd tools && sh t.sh && cp out.txt .."]"#,
                "cd tools && sh t.sh && cp out.txt ..",
            ),
            // A listed file may not come back.
            (
                r#"["sh", "-c", "cd tools && echo new > t.sh"]"#,
                "cd tools && echo new > t.sh",
            ),
        ] {
            scope.spawn(move || {
                check_command_reaches_listed_file("regenerate", command, argument, |_| {});
            });
        }
    });
}

#[cfg(unix)]
fn link(project: &Project, to: &str, rel: &str) {
    let path = project.repo.join(rel);
    fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    std::os::unix::fs::symlink(to, path).expect("symlink");
}

#[cfg(unix)]
#[track_caller]
fn check_links_to_a_listed_file(kind: &'static str, commands: &[(&'static str, &'static str)]) {
    use std::os::unix::fs::PermissionsExt as _;

    fn prepare(project: &Project) {
        project.write("tools/t.sh", "#!/bin/sh\necho new > out.txt\n");
        let script = project.repo.join("tools/t.sh");
        fs::set_permissions(script, fs::Permissions::from_mode(0o755)).expect("chmod");
        project.write(".gitignore", ".venv/\n");
        link(project, "tools/t.sh", "rel");
        link(project, "./rel", "again");
        link(project, "tools", "bin");
        link(project, "../../tools/t.sh", ".venv/bin/t");
        let absolute = project.repo.join("tools/t.sh");
        link(project, &absolute.to_string_lossy(), ".venv/bin/full");
    }

    std::thread::scope(|scope| {
        for &(command, argument) in commands {
            scope.spawn(move || {
                check_command_reaches_listed_file(kind, command, argument, prepare);
            });
        }
    });
}

/// Links in the root folder, as an argument, as the program, and in the text of a shell.
#[cfg(unix)]
const LINKS: [(&str, &str); 4] = [
    (r#"["sh", "rel"]"#, "rel"),
    (r#"["./rel"]"#, "./rel"),
    (r#"["sh", "again"]"#, "again"),
    (r#"["sh", "-c", "sh rel"]"#, "sh rel"),
];

/// A link to the folder of the listed file, and links in an ignored folder.
#[cfg(unix)]
const LINKS_IN_FOLDERS: [(&str, &str); 3] = [
    (r#"["sh", "bin/t.sh"]"#, "bin/t.sh"),
    (r#"[".venv/bin/t"]"#, ".venv/bin/t"),
    (r#"[".venv/bin/full"]"#, ".venv/bin/full"),
];

#[cfg(unix)]
#[test]
fn verify_and_rebrand_agree_about_links_in_an_edit() {
    check_links_to_a_listed_file("edit", &LINKS);
}

#[cfg(unix)]
#[test]
fn verify_and_rebrand_agree_about_links_in_folders_in_an_edit() {
    check_links_to_a_listed_file("edit", &LINKS_IN_FOLDERS);
}

#[cfg(unix)]
#[test]
fn verify_and_rebrand_agree_about_links_in_a_regeneration() {
    check_links_to_a_listed_file("regenerate", &LINKS);
}

#[cfg(unix)]
#[test]
fn verify_and_rebrand_agree_about_links_in_folders_in_a_regeneration() {
    check_links_to_a_listed_file("regenerate", &LINKS_IN_FOLDERS);
}

/// `press verify` cannot know the new name, so only `press rebrand` can refuse a path that has it.
#[test]
fn commands_may_not_name_a_listed_file_in_a_renamed_folder() {
    const LISTED: &str = "src/demo_widget/t.sh";
    for (folder, renamed) in [("demo_widget", false), ("acme_tool", true)] {
        let unix = format!("cp src/{folder}/t.sh out.txt");
        let windows = format!("copy /y src\\{folder}\\t.sh out.txt");
        let argument = if cfg!(windows) { &windows } else { &unix };
        let command = shell_cmd_toml(&unix, &windows);
        let project = with_command("regenerate", &command, LISTED);
        project.commit();
        let needles = ["regenerate", argument, LISTED];
        if !renamed {
            check_refused_command(&project, &project.run("verify", &[]), needles);
        }
        check_refused_command(&project, &project.press(&[]), needles);
        if renamed {
            check(&project.press(&["--keep-press"]), Exit::Success);
        }
    }
}

/// The link is in the renamed folder, and the command uses the new name of that folder.
#[cfg(unix)]
#[test]
fn commands_may_not_use_a_link_in_a_renamed_folder() {
    let project = with_command(
        "regenerate",
        r#"["sh", "-c", "sh src/acme_tool/rel"]"#,
        "tools/t.sh",
    );
    link(&project, "../../tools/t.sh", "src/demo_widget/rel");
    project.commit();
    let needles = ["regenerate", "sh src/acme_tool/rel", "tools/t.sh"];
    check_refused_command(&project, &project.press(&[]), needles);
    check(&project.press(&["--keep-press"]), Exit::Success);
}

#[track_caller]
fn check_accepted_command(project: &Project) {
    project.commit();
    let verify = project.run("verify", &[]);
    check(&verify, Exit::Success);
    assert!(!verify.stderr.contains("refuse"), "{}", verify.stderr);
    check(&project.press(&[]), Exit::Success);
    assert!(!project.has("tools/t.sh"), "the listed file stayed");
}

#[test]
fn verify_and_rebrand_agree_about_paths_like_a_listed_one() {
    let command = &shell_cmd_toml(
        "cat tools/t.sh.bak mytools/t.sh other/tools/t.sh > out.txt",
        "type tools\\t.sh.bak mytools\\t.sh other\\tools\\t.sh > out.txt",
    );
    std::thread::scope(|scope| {
        for kind in RULE_KINDS {
            scope.spawn(move || {
                let project = with_command(kind, command, "tools/t.sh");
                for file in ["tools/t.sh.bak", "mytools/t.sh", "other/tools/t.sh"] {
                    project.write(file, "new\n");
                }
                check_accepted_command(&project);
            });
        }
    });
}

/// None of these links leads to a listed file, and two lead nowhere.
#[cfg(unix)]
#[test]
fn verify_and_rebrand_agree_about_harmless_links() {
    std::thread::scope(|scope| {
        for kind in RULE_KINDS {
            scope.spawn(move || {
                let command =
                    r#"["sh", "make.sh", "same", "broken", "loop", "loop/t.sh", "outside"]"#;
                let project = with_command(kind, command, "tools/t.sh");
                project.write("make.sh", "echo new > out.txt\n");
                link(&project, "make.sh", "same");
                link(&project, "missing/t.sh", "broken");
                link(&project, "pool", "loop");
                link(&project, "loop", "pool");
                link(&project, "../../elsewhere/tools/t.sh", "outside");
                check_accepted_command(&project);
            });
        }
    });
}

// The commands below are not run, so `git` stands for any program: it is installed everywhere.

/// What both commands print about a template without changing it.
fn outputs_before_writing(project: &Project) -> [RunOut; 2] {
    [
        project.run("verify", &[]),
        project.press(&["--dry-run", "--quiet"]),
    ]
}

/// The warnings about commands that may need a listed file.
fn command_warnings(out: &RunOut) -> Vec<&str> {
    let text = "may need";
    out.stderr.lines().filter(|l| l.contains(text)).collect()
}

/// Check that both commands accept the template, and warn once about `argument`.
#[track_caller]
fn check_command_warning(project: &Project, kind: &str, argument: &str, listed: &str) {
    project.commit();
    let expected = format!(
        "warning: [[{kind}]] command for 'out.txt': argument '{argument}' may need {listed}, which \
         [self_remove] files deletes before the command runs. press rebrand may then fail after it \
         has changed files. Keep {listed} out of [self_remove] files, or change the command."
    );
    for out in outputs_before_writing(project) {
        check(&out, Exit::Success);
        assert_eq!(command_warnings(&out), [&expected], "{}", out.stderr);
    }
    let data = verify_json(project, Exit::Success);
    assert_eq!(
        data["command_warnings"],
        serde_json::json!([{
            "rule": kind, "file": "out.txt", "argument": argument, "listed_file": listed
        }]),
        "{data}"
    );
    assert_eq!(project.status(), "", "a check changed files");
}

#[test]
fn warns_about_the_name_of_a_listed_file() {
    let argument = "cd tools && sh t.sh";
    let command = &format!(r#"["git", "-c", "{argument}"]"#);
    std::thread::scope(|scope| {
        for kind in RULE_KINDS {
            scope.spawn(move || {
                let project = with_command(kind, command, "tools/t.sh");
                check_command_warning(&project, kind, argument, "tools/t.sh");
            });
        }
    });
}

/// These work without the listed file, so both commands only warn.
#[cfg(unix)]
#[test]
fn a_script_may_mention_a_listed_file() {
    std::thread::scope(|scope| {
        for script in [
            "if test -f tools/t.sh; then sh tools/t.sh; else echo new > out.txt; fi",
            "ls | grep -v tools/t.sh > out.txt",
            "exec cp LICENSE out.txt; cat tools/t.sh",
        ] {
            scope.spawn(move || {
                let command = &format!(r#"["sh", "-c", "{script}"]"#);
                let project = with_command("regenerate", command, "tools/t.sh");
                project.write("LICENSE", "text\n");
                check_command_warning(&project, "regenerate", script, "tools/t.sh");
                let out = project.press(&[]);
                check(&out, Exit::Success);
                assert_eq!(command_warnings(&out).len(), 1, "{}", out.stderr);
            });
        }
    });
}

/// The real press warns too, and then the command fails.
#[cfg(unix)]
#[test]
fn a_press_that_warned_can_fail_after_writing() {
    for command in [
        r#"["sh", "-c", "F=t; cat tools/$F.sh > out.txt"]"#,
        r#"["sh", "-c", "D=tools; cat \"$D\"/*.sh > out.txt"]"#,
    ] {
        let project = with_command("regenerate", command, "tools/t.sh");
        project.commit();
        let out = project.press(&[]);
        check(&out, Exit::Runtime);
        assert_eq!(command_warnings(&out).len(), 1, "{}", out.stderr);
        assert_ne!(project.status(), "", "the command failed after writing");
    }
}

#[test]
fn warns_about_a_listed_python_module() {
    std::thread::scope(|scope| {
        for (command, argument, listed) in [
            (r#"["git", "-m", "tools.gen"]"#, "tools.gen", "tools/gen.py"),
            (r#"["git", "-m", "tools"]"#, "tools", "tools/__main__.py"),
            (
                r#"["git", "-c", "python3 -m tools.gen --all"]"#,
                "python3 -m tools.gen --all",
                "tools/gen.py",
            ),
            (r#"["git", "-m", "lib.gen"]"#, "lib.gen", "src/lib/gen.py"),
        ] {
            scope.spawn(move || {
                let project = with_command("regenerate", command, listed);
                check_command_warning(&project, "regenerate", argument, listed);
            });
        }
    });
}

/// The command uses the new name of the module, which only `press rebrand` knows.
#[test]
fn rebrand_warns_about_a_renamed_module() {
    const LISTED: &str = "src/demo_widget/gen.py";
    let command = r#"["git", "-m", "acme_tool.gen"]"#;
    let project = with_command("regenerate", command, LISTED);
    project.commit();
    let out = project.press(&["--dry-run"]);
    check(&out, Exit::Success);
    let [warning] = command_warnings(&out)[..] else {
        panic!("{}", out.stderr);
    };
    assert!(warning.contains(LISTED), "{warning}");
}

/// Each argument is near a listed name, but does not need the listed file.
#[track_caller]
fn check_no_command_warning<const N: usize>(commands: [(&'static str, &'static str); N]) {
    std::thread::scope(|scope| {
        for (command, listed) in commands {
            scope.spawn(move || {
                let project = with_command("regenerate", command, listed);
                project.write("scripts/t.sh", "echo new > out.txt\n");
                project.commit();
                for out in outputs_before_writing(&project) {
                    check(&out, Exit::Success);
                    assert!(
                        command_warnings(&out).is_empty(),
                        "{command}: {}",
                        out.stderr
                    );
                }
                let data = verify_json(&project, Exit::Success);
                assert!(data["command_warnings"].is_null(), "{data}");
            });
        }
    });
}

#[test]
fn does_not_warn_about_similar_names() {
    check_no_command_warning([
        (r#"["git", "scripts/t.sh"]"#, "tools/t.sh"),
        (r#"["git", "-c", "cd scripts && sh t.sh"]"#, "tools/t.sh"),
        (r#"["git", "-c", "sh t.sh.bak my-t.sh"]"#, "tools/t.sh"),
        (r#"["git", "/usr/share/t.sh"]"#, "tools/t.sh"),
    ]);
}

#[test]
fn does_not_warn_about_similar_python_modules() {
    check_no_command_warning([
        (
            r#"["git", "-c", "ls tools; echo tools.gen"]"#,
            "tools/gen.py",
        ),
        (r#"["git", "tools"]"#, "tools/__main__.py"),
        (r#"["git", "-m", "tools.general"]"#, "tools/gen.py"),
        (r#"["git", "-m", "pytest", "tools"]"#, "tools/__main__.py"),
    ]);
}

#[test]
fn does_not_warn_if_press_stays_or_refuses() {
    let command = r#"["git", "-c", "cd tools && sh t.sh"]"#;
    let project = with_command("regenerate", command, "tools/t.sh");
    project.commit();
    let out = project.press(&["--keep-press", "--dry-run"]);
    check(&out, Exit::Success);
    assert!(command_warnings(&out).is_empty(), "{}", out.stderr);

    let rules = project.read(RULES);
    project.rules(&rules.replace("[self_remove]", "[self_remove]\nenabled = false"));
    project.commit();
    for out in outputs_before_writing(&project) {
        check(&out, Exit::Success);
        assert!(command_warnings(&out).is_empty(), "{}", out.stderr);
    }

    // The argument is the path, so both commands refuse the rule instead.
    project.rules(&rules.replace("cd tools && sh t.sh", "tools/t.sh"));
    project.commit();
    for out in outputs_before_writing(&project) {
        check(&out, Exit::Usage);
        assert!(command_warnings(&out).is_empty(), "{}", out.stderr);
    }
}

/// The package name can turn a path of another rule into a listed path.
#[test]
fn verify_and_rebrand_agree_about_listed_paths_with_the_package_name() {
    const PATH: &str = "src/demo_widget/notes.txt";
    const TEMPLATE_PATH: &str = "src/{package_name}/notes.txt";
    let edit = format!(
        "[[edit]]\nfile = \"{TEMPLATE_PATH}\"\ncommand = [\"git\", \"--version\"]\n\
         expect = \"notes\"\n"
    );
    let reset = format!(
        "[[reset]]\nfile = \"{TEMPLATE_PATH}\"\nstub = \"new notes\\n\"\n\
         [rules]\nextra_exclude_files = [\"{TEMPLATE_PATH}\"]\n"
    );
    std::thread::scope(|scope| {
        for (list, rule, problem) in [
            ("files", &edit, Some("is also an [[edit]] target")),
            ("files", &reset, Some("is also a [[reset]] target")),
            ("blocks", &reset, Some("is also a [[reset]] target")),
            ("blocks", &edit, None),
        ] {
            scope.spawn(move || {
                let project = Project::plain();
                let gate = block("press verify\n");
                project.write(PATH, &format!("notes\n{gate}"));
                project.rules(&format!("[self_remove]\n{list} = [\"{PATH}\"]\n\n{rule}"));
                project.commit();
                let verify = project.run("verify", &[]);
                if let Some(problem) = problem {
                    project.refuses_without_writing(&verify, Exit::Usage, problem);
                    project.refuses_without_writing(&project.press(&[]), Exit::Usage, problem);
                } else {
                    check(&verify, Exit::Success);
                    check(&project.press(&[]), Exit::Success);
                    assert_eq!(project.read("src/acme_tool/notes.txt"), "notes\n");
                }
            });
        }
    });
}

/// The search for calls looks up the paths of other rules with the package name filled in.
#[test]
fn leftover_search_fills_in_the_package_name() {
    let project = Project::plain();
    project.write("src/demo_widget/run.sh", "press verify\n");
    project.write("src/demo_widget/log.txt", "press verify\n");
    project.rules(&format!(
        "[rules]\nextra_exclude_files = [\"src/{{package_name}}/log.txt\"]\n\
         [[reset]]\nfile = \"src/{{package_name}}/log.txt\"\nstub = \"new\\n\"\n\
         [[edit]]\nfile = \"src/{{package_name}}/run.sh\"\nexpect = \"done\"\ncommand = {}\n",
        shell_cmd_toml(
            "echo done > src/acme_tool/run.sh",
            "echo done> src\\acme_tool\\run.sh"
        )
    ));
    project.commit();
    let data = verify_json(&project, Exit::Success);
    assert_eq!(
        data["leftover_calls"],
        serde_json::json!([{
            "path": "src/demo_widget/run.sh", "line": 1, "text": "press verify",
            "kind": "may_remain"
        }])
    );
    check(&project.press(&[]), Exit::Success);
}

#[test]
fn verify_and_rebrand_agree_about_a_submodule() {
    let project = Project::full();
    project.commit();
    fs::create_dir_all(project.repo.join("vendor/sub")).expect("mkdir");
    let entry = format!("160000,{},vendor/sub", "1".repeat(40));
    git(
        &project.repo,
        &["update-index", "--add", "--cacheinfo", &entry],
    );
    git(&project.repo, &["commit", "-q", "-m", "submodule"]);
    let data = verify_json(&project, Exit::Success);
    assert_eq!(
        data["unavailable_submodules"],
        serde_json::json!(["vendor/sub"])
    );
    check(&project.press(&[]), Exit::Success);
}

#[test]
fn verify_and_rebrand_agree_about_a_call_in_utf16() {
    let project = Project::full();
    let text: Vec<u8> = std::iter::once(0xfeff)
        .chain("first\r\npress verify\r\n".encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect();
    fs::write(project.repo.join("check.ps1"), text).expect("write");
    project.commit();
    let call = "check.ps1:2: press verify";
    let out = project.run("verify", &[]);
    project.refuses_without_writing(&out, Exit::Runtime, call);
    project.refuses_without_writing(&project.press(&[]), Exit::Usage, call);
}

#[test]
fn verify_catches_a_name_only_in_a_block() {
    let project = name_only_in_a_block();
    let out = project.run("verify", &[]);
    project.refuses_without_writing(&out, Exit::Runtime, "after removing press:\n");
    let (_, after) = out
        .stderr
        .split_once("after removing press:\n")
        .expect("heading");
    assert!(after.contains("Copper Board"), "{after}");
    assert!(after.contains("line numbers do not count"), "{after}");
    assert!(!out.stderr.contains(WILL_REFUSE), "{}", out.stderr);

    let table = project.read(RULES);
    project.rules(&format!("{table}enabled = false\n"));
    project.commit();
    check(&project.run("verify", &[]), Exit::Success);
}

#[test]
fn verify_prints_one_json_document() {
    let data = verify_json(&name_only_in_a_block(), Exit::Runtime);
    assert_eq!(data["verified"], false);
    assert_eq!(data["surviving"], serde_json::json!([]));
    assert_eq!(data["name_shapes"], serde_json::json!([]));
    let after = data["after_removal"].as_str().expect("after_removal");
    assert!(after.contains("Copper Board"), "{after}");
}

#[test]
fn verify_reports_bad_markers() {
    let project = Project::full();
    project.write("Justfile", "# press:template-only start\ntest:\n");
    project.commit();
    let problem = "has no `press:template-only end`";
    let out = project.run("verify", &[]);
    project.refuses_without_writing(&out, Exit::Usage, problem);
    let data = verify_json(&project, Exit::Usage);
    let problems = data["rule_problems"].as_array().expect("problems");
    assert_eq!(problems.len(), 1, "{data}");
    assert!(data.to_string().contains(problem), "{data}");
}

#[test]
fn verify_accepts_uncommitted_template_changes() {
    let project = Project::full();
    project.commit();
    for file in [RULES, "Justfile"] {
        project.write(file, &format!("{}# my edit\n", project.read(file)));
    }
    project.write(STUB, "# Changelog\n\nNothing yet.\n");
    let out = project.run("verify", &[]);
    check(&out, Exit::Success);
    assert!(!out.stderr.contains("press rebrand"), "{}", out.stderr);
}

#[test]
fn verify_in_self_removed_project_explains() {
    let project = Project::full();
    let template = project.commit();
    check(&project.press(&[]), Exit::Success);
    project.adopt();
    let out = project.run("verify", &[]);
    project.refuses_without_writing(&out, Exit::Usage, "press removed itself from this project");
    let data = verify_json(&project, Exit::Usage);
    assert_eq!(data["verified"], false, "{data}");
    let message = data["error"]["message"].as_str().expect("message");
    assert!(
        message.starts_with("press removed itself from this project"),
        "{message}"
    );
    git(
        &project.repo,
        &["checkout", &template, "--", RULES, "press/stubs"],
    );
    project.commit();
    check(&project.run("verify", &[]), Exit::Success);
}

#[test]
fn verify_ignore_in_a_block_needs_force() {
    let project = Project::full();
    project.write(
        "vendor/v.txt",
        &format!("first\n{}", block("upstream demo-widget\n")),
    );
    let rules = full_rules(&copy_lock(), "")
        .replace("[rules]", "[rules]\nextra_exclude_dirs = [\"vendor\"]")
        .replace("blocks = [", "blocks = [\"vendor/v.txt\", ");
    let with_ignores = |more: &str| {
        let mut text = rules.clone();
        for field in ["repo_name", "package_name", "display_name"] {
            text.push_str(&format!(
                "\n[[verify.ignore]]\nfield = \"{field}\"\nfile = \"vendor/v.txt\"\n\
                 anchor = \"upstream\"\n{more}"
            ));
        }
        project.rules(&text);
        project.commit();
        project.run("verify", &[])
    };
    let out = with_ignores("");
    check(&out, Exit::Runtime);
    let (_, after) = out
        .stderr
        .split_once("after removing press:\n")
        .unwrap_or_else(|| panic!("no heading:\n{}", out.stderr));
    assert!(after.contains("stale ignore"), "{after}");
    check(&with_ignores("force = true\n"), Exit::Success);
}

#[test]
fn verify_does_not_change_the_target() {
    let project = Project::full();
    let before = project.commit();
    check(&project.run("verify", &[]), Exit::Success);
    assert_eq!(project.status(), "");
    assert_eq!(git(&project.repo, &["rev-parse", "HEAD"]).trim(), before);
}

const CUT: &str = "[self_remove]\nblocks = [\"Justfile\"]\n";
const LISTED: &str = "[self_remove]\nfiles = [\"ci/check.txt\"]\n";
const REMOVE_FILE: &str = "[[remove]]\nfile = \"old/notes.txt\"\nreason = \"template only\"\n";
const REMOVE_DIR: &str = "[[remove]]\ndir = \"old\"\nreason = \"template only\"\n";
const RESET: &str = "[[reset]]\nfile = \"old/notes.txt\"\nstub = \"New notes\\n\"\n\
                     [rules]\nextra_exclude_files = [\"old/notes.txt\"]\n";

/// A template with its display name only in files that a press deletes, cuts, or replaces.
fn name_only_in_lost_text(own: &str, other: &str) -> Project {
    let project = without_display_name();
    project.write("Justfile", &format!("test:\n{}", block("# Copper Board\n")));
    project.write("ci/check.txt", "Copper Board\n");
    if own == CUT {
        fs::remove_file(project.repo.join("ci/check.txt")).expect("remove");
    } else {
        project.write("Justfile", "test:\n");
    }
    project.write("old/notes.txt", "Copper Board\n");
    project.rules(&format!("{own}\n{other}"));
    project
}

#[test]
fn verify_and_rebrand_agree_about_a_name_in_a_block_and_a_removed_file() {
    check_name_in_lost_text(CUT, REMOVE_FILE);
}

#[test]
fn verify_and_rebrand_agree_about_a_name_in_a_listed_and_a_removed_file() {
    check_name_in_lost_text(LISTED, REMOVE_FILE);
}

#[test]
fn verify_and_rebrand_agree_about_a_name_in_a_listed_file_and_a_removed_folder() {
    check_name_in_lost_text(LISTED, REMOVE_DIR);
}

#[test]
fn verify_and_rebrand_agree_about_a_name_in_a_block_and_a_reset_file() {
    check_name_in_lost_text(CUT, RESET);
}

#[track_caller]
fn check_name_in_lost_text(own: &str, other: &str) {
    let project = name_only_in_lost_text(own, other);
    project.commit();
    let out = project.run("verify", &[]);
    project.refuses_without_writing(&out, Exit::Runtime, "after removing press:\n");
    let data = verify_json(&project, Exit::Runtime);
    let after = data["after_removal"].as_str().expect("after_removal");
    assert!(after.contains("'Copper Board' not found"), "{after}");
    assert!(!after.contains("[[remove]]"), "{after}");

    let out = project.press_as(UNRELATED, &[]);
    project.refuses_without_writing(&out, Exit::Runtime, "'Quartz Lantern' not found");
    let out = project.press_as(UNRELATED, &["--keep-press", "--dry-run"]);
    check(&out, Exit::Success);
}

#[test]
fn verify_and_rebrand_agree_about_a_name_that_stays() {
    std::thread::scope(|scope| {
        for (own, other) in [(CUT, RESET), (LISTED, REMOVE_DIR)] {
            scope.spawn(move || {
                let project = name_only_in_lost_text(own, other);
                project.write("docs/intro.txt", "Copper Board\n");
                project.commit();
                check(&project.run("verify", &[]), Exit::Success);
                assert_eq!(project.status(), "", "press verify changed files");
                check(&project.press_as(UNRELATED, &[]), Exit::Success);
            });
        }
    });
}

/// A template that loses its display name with the files of `other`, whether or not it keeps `press`.
fn display_name_lost_by_other_rules(own: &str, other: &str) -> Project {
    let project = name_only_in_lost_text(own, other);
    project.write("Justfile", &format!("test:\n{}", block("# a tool\n")));
    if project.has("ci/check.txt") {
        project.write("ci/check.txt", "a tool\n");
    }
    project
}

fn lost_display_name() -> serde_json::Value {
    serde_json::json!([
        { "field": "display_name", "value": "Copper Board", "files": ["old/notes.txt"] }
    ])
}

#[test]
fn verify_warns_about_a_name_that_a_removed_file_takes_away() {
    check_lost(CUT, REMOVE_FILE, &["--keep-press", "--remove-press"]);
}

#[test]
fn verify_warns_about_a_name_that_a_removed_folder_takes_away() {
    check_lost(LISTED, REMOVE_DIR, &["--keep-press", "--remove-press"]);
}

#[test]
fn verify_warns_about_a_name_that_a_reset_takes_away() {
    check_lost("[self_remove]\nenabled = false\n", RESET, &["--keep-press"]);
}

/// `Acme Tool` is like the repository name `acme-tool`, so the last check finds it. It does not find
/// `Quartz Lantern`. Self-removal is not the reason.
#[track_caller]
fn check_lost(own: &str, other: &str, flags: &[&str]) {
    let make = || {
        let project = display_name_lost_by_other_rules(own, other);
        project.commit();
        project
    };
    let project = make();
    let out = project.run("verify", &[]);
    project.refuses_without_writing(&out, Exit::Success, "'Copper Board' is only in");
    assert!(out.stderr.contains("old/notes.txt"), "{}", out.stderr);
    for wrong in ["after removing press", "will refuse this template"] {
        assert!(!out.stderr.contains(wrong), "{}", out.stderr);
    }
    let data = verify_json(&project, Exit::Success);
    assert_eq!(data["lost_names"], lost_display_name(), "{data}");
    for extra in flags {
        let out = project.press_as(UNRELATED, &[extra]);
        project.refuses_without_writing(&out, Exit::Runtime, "'Quartz Lantern' not found");
    }
    for extra in flags {
        check(&make().press(&[extra]), Exit::Success);
    }
}

/// No other new name is like the author, so `press rebrand` refuses all new names.
#[test]
fn verify_refuses_a_lost_name_if_ordinary_names_are_refused() {
    let project = Project::plain();
    let manifest = project.read("pyproject.toml");
    let authors = "authors = [{ name = \"Demo Author\", email = \"demo@example.com\" }]\n";
    assert!(manifest.contains(authors), "{manifest}");
    project.write("pyproject.toml", &manifest.replace(authors, ""));
    project.write("docs/mail.txt", "demo@example.com\n");
    project.write("old/notes.txt", "Demo Author\n");
    project.rules(&format!(
        "{REMOVE_FILE}[verify]\nextra_fields = [\"author\"]\n"
    ));
    project.commit();
    let out = project.run("verify", &[]);
    project.refuses_without_writing(
        &out,
        Exit::Runtime,
        "'Demo Author' is only in old/notes.txt",
    );
    let data = verify_json(&project, Exit::Runtime);
    assert_eq!(data["verified"], false, "{data}");
    assert_eq!(data["lost_names"][0]["field"], "author", "{data}");
    let out = project.press(&[]);
    project.refuses_without_writing(&out, Exit::Runtime, "author");
}

/// The name is lost, but a command may write it again, so `press verify` only warns.
#[test]
fn verify_warns_about_a_lost_name_that_a_command_can_write() {
    let edit = shell_cmd_toml(
        "echo Quartz Lantern > tool.txt",
        "echo Quartz Lantern> tool.txt",
    );
    let own = format!(
        "[self_remove]\nenabled = false\n\n\
         [[edit]]\nfile = \"tool.txt\"\ncommand = {edit}\nexpect = \"Quartz\"\n"
    );
    let project = name_only_in_lost_text(&own, REMOVE_FILE);
    project.write("ci/check.txt", "a tool\n");
    project.write("tool.txt", "a tool\n");
    project.commit();
    let data = verify_json(&project, Exit::Success);
    assert_eq!(data["lost_names"], lost_display_name(), "{data}");
    let out = project.run("verify", &[]);
    assert!(
        out.stderr.contains("If no command writes"),
        "{}",
        out.stderr
    );
    check(&project.press_as(UNRELATED, &[]), Exit::Success);
}

#[test]
fn verify_reports_a_stale_removal() {
    let project = name_only_in_a_block();
    project.rules(&format!("{CUT}\n{REMOVE_FILE}"));
    project.commit();
    let out = project.run("verify", &[]);
    project.refuses_without_writing(
        &out,
        Exit::Usage,
        "remove target old/notes.txt: does not exist",
    );
}

/// The rule of another platform names the same stub with `{package_name}`.
#[test]
fn a_listed_stub_of_another_platform_is_deleted_once() {
    const STUB: &str = "press/stubs/demo_widget.md";
    let platform = if cfg!(windows) { "linux" } else { "win32" };
    let project = Project::plain();
    project.write(STUB, "# Notes\n");
    project.write("CHANGELOG.md", "template notes\n");
    project.rules(&format!(
        "[rules]\nextra_exclude_files = [\"CHANGELOG.md\"]\n\
         verify_ignore = [\"CHANGELOG.md\"]\n\n\
         [self_remove]\nfiles = [\"{STUB}\"]\n\n\
         [[reset]]\nfile = \"CHANGELOG.md\"\n\
         stub_file = \"press/stubs/{{package_name}}.md\"\nplatforms = [\"{platform}\"]\n"
    ));
    project.commit();
    check(&project.run("verify", &[]), Exit::Success);
    check(&project.press(&[]), Exit::Success);
    assert!(!project.has(STUB) && !project.has(RULES));
}

/// A rule of another platform still names the stub that a `[[remove]]` rule deletes first.
#[test]
fn a_stub_that_a_rule_already_deleted_is_not_a_failure() {
    let (this, other) = if cfg!(windows) {
        ("win32", "linux")
    } else if cfg!(target_os = "macos") {
        ("darwin", "win32")
    } else {
        ("linux", "win32")
    };
    for (stub, rule) in [
        ("log.md", "file = \"press/stubs/log.md\""),
        ("log.md", "dir = \"press/stubs\""),
        ("{package_name}.md", "file = \"press/stubs/demo_widget.md\""),
    ] {
        let project = Project::plain();
        let file = format!(
            "press/stubs/{}",
            stub.replace("{package_name}", "demo_widget")
        );
        project.write(&file, "# Notes\n");
        project.write("CHANGELOG.md", "template notes\n");
        project.rules(&format!(
            "[rules]\nextra_exclude_files = [\"CHANGELOG.md\"]\n\
             verify_ignore = [\"CHANGELOG.md\"]\n\n\
             [[reset]]\nfile = \"CHANGELOG.md\"\nstub_file = \"press/stubs/{stub}\"\n\
             platforms = [\"{other}\"]\n\n[[remove]]\n{rule}\nreason = \"old\"\nplatforms = [\"{this}\"]\n"
        ));
        project.commit();
        check(&project.run("verify", &[]), Exit::Success);
        check(&project.press(&[]), Exit::Success);
        assert!(!project.has(&file) && !project.has(RULES), "{rule}");
    }
}

/// Needs a case-sensitive file system, as on Linux. The rules tests cover the other systems.
#[test]
fn a_file_with_the_spelling_of_a_stub_is_never_deleted_instead() {
    let project = Project::plain();
    project.write("shared/header.txt", "# Notes\n");
    project.write("shared/HEADER.txt", "template only\n");
    if project.read("shared/header.txt") != "# Notes\n" {
        assert_ne!(std::env::consts::OS, "linux", "this must run on Linux");
        return;
    }
    project.write("CHANGELOG.md", "# Demo Widget notes\n");
    let rules = |listed: &str| {
        format!(
            "[self_remove]\nfiles = [\"{listed}\"]\n\n\
             [[reset]]\nfile = \"CHANGELOG.md\"\nstub_file = \"shared/header.txt\"\n"
        )
    };
    project.rules(&rules("shared/HEADER.txt"));
    project.commit();
    for out in [project.run("verify", &[]), project.press(&[])] {
        project.refuses_without_writing(&out, Exit::Usage, "are one file");
    }
    project.rules(&rules("shared/header.txt"));
    project.commit();
    check(&project.press(&[]), Exit::Success);
    assert!(!project.has("shared/header.txt"));
    assert_eq!(project.read("shared/HEADER.txt"), "template only\n");
}

/// The author may edit a stub while the commands run. The last deletion may not lose that text.
#[test]
fn a_press_file_that_changes_during_the_run_is_kept() {
    const SHARED: &str = "docs/shared.md";
    for file in [STUB, SHARED] {
        let project = Project::full();
        project.write(SHARED, "# Changelog\n");
        let lock = shell_cmd_toml(
            "cp pyproject.toml uv.lock && f=md && echo mine > FILE.$f",
            "copy /y pyproject.toml uv.lock && for %f in (md) do @echo mine> FILE.%f",
        );
        let path = file.trim_end_matches(".md");
        let lock = if cfg!(windows) {
            lock.replace("FILE", &path.replace('/', "\\\\"))
        } else {
            lock.replace("FILE", path)
        };
        let listed = if file == STUB {
            ""
        } else {
            ", \"docs/shared.md\""
        };
        let rules = full_rules(&lock, listed).replace(STUB, file);
        project.rules(&rules);
        project.commit();
        let out = project.press(&[]);
        check(&out, Exit::Runtime);
        assert!(!project.has(RECEIPT), "{}", out.stderr);
        assert_eq!(project.read(file).trim(), "mine");
        assert!(project.has(RULES));
        let expected = format!("{file}: changed while press was running");
        assert!(out.stderr.contains(&expected), "{}", out.stderr);
        assert!(out.stderr.contains("Save them first"), "{}", out.stderr);
        let advice = "If a command of the template changes them";
        assert!(out.stderr.contains(advice), "{}", out.stderr);
    }
}

#[cfg(unix)]
#[test]
fn file_names_may_have_a_backslash() {
    let project = Project::plain();
    project.write("docs/a\\b.txt", "a tool\n");
    project.write("docs/c\\d.md", "Require the press-verify check.\n");
    project.rules("");
    project.commit();
    check(&project.run("verify", &[]), Exit::Success);
    let out = project.press(&[]);
    check(&out, Exit::Success);
    assert!(out.stdout.contains(REMINDER), "{}", out.stdout);
}

/// Without a rules file, `press` stays in the new project. The advice must not say otherwise.
#[test]
fn a_call_without_a_rules_file_is_refused_with_useful_advice() {
    let project = Project::plain();
    project.write("Makefile", "check:\n\tpress verify\n");
    project.commit();
    let create = "press/press-rules.toml does not exist. Create it with a [self_remove] table";
    for (out, exit) in [
        (project.press(&[]), Exit::Usage),
        (project.run("verify", &[]), Exit::Runtime),
    ] {
        project.refuses_without_writing(&out, exit, "Makefile:2: press verify");
        assert!(out.stderr.contains(create), "{}", out.stderr);
        assert!(!out.stderr.contains("removes itself"), "{}", out.stderr);
    }
    // The advice works.
    project.rules("[self_remove]\nenabled = false\n");
    project.commit();
    check(&project.run("verify", &[]), Exit::Success);
    check(&project.press(&[]), Exit::Success);
}

#[test]
fn a_failed_regeneration_prints_the_restore_command() {
    for command in [
        shell_cmd_toml("exit 1", "exit /b 1"),
        shell_cmd_toml("echo demolabs > gen.lock", "echo demolabs> gen.lock"),
    ] {
        let project = Project::plain();
        project.write("gen.lock", "old demolabs\n");
        project.rules(&format!(
            "[rules]\nextra_exclude_files = [\"gen.lock\"]\n\n\
             [[regenerate]]\nfile = \"gen.lock\"\ncommand = {command}\n"
        ));
        project.commit();
        let out = project.press(&[]);
        check(&out, Exit::Runtime);
        assert!(out.stderr.contains("restore with `git"), "{}", out.stderr);
        assert!(project.status().contains("pyproject.toml"));
    }
}

/// A problem with a listed file names the table that lists it, and the cause.
#[test]
fn problems_with_listed_files_name_their_table() {
    for (listed, expected) in [
        ("tools", "tools: is a folder"),
        (
            "tools/*.sh",
            "tools/*.sh: does not exist. A pattern does not work here",
        ),
        ("gone.sh", "gone.sh: does not exist"),
        ("sub/gate.sh", "sub/gate.sh: is in another Git repository"),
    ] {
        let project = Project::plain();
        project.write("tools/gate.sh", "true\n");
        project.write("sub/gate.sh", "true\n");
        project.rules(&format!("[self_remove]\nfiles = [\"{listed}\"]\n"));
        if listed.starts_with("sub/") {
            let sub = project.repo.join("sub");
            git(&sub, &["init", "-q"]);
            git(&sub, &["add", "-A"]);
            let name = ["-c", "user.name=Test", "-c", "user.email=test@example.com"];
            git(&sub, &[&name[..], &["commit", "-q", "-m", "sub"]].concat());
        }
        project.commit();
        let status = project.status();
        for out in [
            project.press(&["--allow-dirty"]),
            project.run("verify", &[]),
        ] {
            check(&out, Exit::Usage);
            let expected = format!("[self_remove] files: {expected}");
            assert!(out.stderr.contains(&expected), "{}", out.stderr);
            assert!(!out.stderr.contains("[[remove]]"), "{}", out.stderr);
            assert_eq!(project.status(), status);
        }
    }
}

/// Windows cannot look for a file whose name has `*`, so the advice comes before the file system.
#[cfg(unix)]
#[test]
fn a_pattern_gets_its_advice_before_any_other_check() {
    let project = Project::plain();
    project.write("tools/gate.sh", "true\n");
    std::os::unix::fs::symlink("tools", project.repo.join("link")).expect("link");
    project.rules("[self_remove]\nfiles = [\"link/*.sh\"]\n");
    project.commit();
    let advice = "link/*.sh: does not exist. A pattern does not work here, so list each file";
    for out in [project.run("verify", &[]), project.press(&[])] {
        project.refuses_without_writing(&out, Exit::Usage, advice);
    }
}

/// A listed file may have the characters of a pattern in its name, as in `pages/[id].tsx`.
#[test]
fn a_file_name_with_brackets_is_not_a_pattern() {
    let project = Project::plain();
    project.write("pages/[id].tsx", "template only\n");
    project.rules("[self_remove]\nfiles = [\"pages/[id].tsx\"]\n");
    project.commit();
    check(&project.run("verify", &[]), Exit::Success);
    check(&project.press(&[]), Exit::Success);
    assert!(!project.has("pages/[id].tsx"));
}

/// `press` deletes the file, so only a new project that keeps `press` has it.
#[test]
fn an_excluded_listed_file_is_a_problem_of_a_project_that_keeps_press() {
    let project = Project::plain();
    project.write("vendor.txt", "text\n");
    project.rules(
        "[rules]\nextra_exclude_files = [\"vendor.txt\"]\n\n\
         [self_remove]\nfiles = [\"vendor.txt\"]\n",
    );
    project.commit();
    let out = project.run("verify", &[]);
    project.refuses_without_writing(&out, Exit::Usage, "excluded file vendor.txt");
    assert!(out.stderr.contains("with --keep-press"), "{}", out.stderr);
}

/// The rules reference lists these cases: `press verify` passes, and `press rebrand` writes nothing.
#[test]
fn verify_says_nothing_about_changed_rules_or_the_remove_option() {
    let project = Project::full();
    project.commit();
    let rules = project.read(RULES);
    project.write(RULES, &format!("{rules}# changed\n"));
    check(&project.run("verify", &[]), Exit::Success);
    let before = project.status();
    let out = project.press(&["--allow-dirty"]);
    check(&out, Exit::Usage);
    assert!(
        out.stderr.contains("has uncommitted changes"),
        "{}",
        out.stderr
    );
    assert_eq!(project.status(), before);

    let project = Project::plain();
    project.write("Makefile", "check:\n\tpress verify\n");
    project.rules("[self_remove]\nenabled = false\n");
    project.commit();
    check(&project.run("verify", &[]), Exit::Success);
    let out = project.press(&["--remove-press"]);
    project.refuses_without_writing(&out, Exit::Usage, "Makefile:2: press verify");
}

#[test]
fn a_removed_file_that_is_a_folder_needs_dir() {
    let project = Project::plain();
    project.write("tools/gate.sh", "true\n");
    project.rules("[[remove]]\nfile = \"tools\"\nreason = \"template only\"\n");
    project.commit();
    let out = project.run("verify", &[]);
    let advice = "remove target tools: is a folder. Write dir = \"tools\" instead of file";
    project.refuses_without_writing(&out, Exit::Usage, advice);
}

/// `press` puts its rules file back, so it must say that an edit is lost.
#[test]
fn a_restored_rules_file_is_named() {
    for exit in ["", " && exit 1"] {
        let project = Project::plain();
        project.write("out.txt", "old\n");
        let command = shell_cmd_toml(
            &format!("echo new > out.txt && echo '# mine' >> press/press-rules.toml{exit}"),
            &format!("echo new> out.txt && echo # mine>> press\\press-rules.toml{exit}"),
        );
        let rules =
            format!("[[edit]]\nfile = \"out.txt\"\nexpect = \"new\"\ncommand = {command}\n");
        project.rules(&rules);
        project.commit();
        let out = project.press(&[]);
        check(&out, Exit::Runtime);
        assert_eq!(project.read(RULES), rules);
        let lost = "Changes to them during the run are lost:\n  press/press-rules.toml\n";
        assert!(out.stderr.contains(lost), "{}", out.stderr);
    }
}
