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
fn leftover_call_writes_nothing() {
    for (file, text, line) in [
        (".husky/pre-push", "pytest\npress verify\n", 2),
        ("Makefile", "check:\n\tpress verify\n", 2),
        (
            ".github/workflows/ci.yml",
            "run: |\n  just press-verify\n",
            2,
        ),
    ] {
        check_leftover_file(file, text, line);
    }
}

#[test]
fn leftover_reference_writes_nothing() {
    for (file, text, line) in [
        (
            "tests/test_rules.py",
            "RULES = 'press/press-rules.toml'\n",
            1,
        ),
        ("requirements-dev.txt", "pytest\ntemplate-press==8.0.0\n", 2),
        ("cspell.json", "{\n  \"words\": [\"press-verify\"]\n}\n", 2),
    ] {
        check_leftover_file(file, text, line);
    }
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
        "cp pyproject.toml uv.lock && echo new > gate.txt",
        "copy /y pyproject.toml uv.lock && echo new> gate.txt",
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
        "cp pyproject.toml uv.lock && echo new > src/acme_tool/hook.py",
        "copy /y pyproject.toml uv.lock && echo new> src\\acme_tool\\hook.py",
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

#[test]
fn name_only_in_a_block_writes_nothing() {
    let project = Project::plain();
    // The package name also matches a display name with the same words, so this one has others.
    for file in ["README.md", "src/demo_widget/__init__.py"] {
        let text = project.read(file);
        project.write(file, &text.replace("Demo Widget", "A tool"));
    }
    let source = project.read(SOURCE);
    project.write(SOURCE, &source.replace("Demo Widget", "Copper Board"));
    project.write("Justfile", &block("# Copper Board\n"));
    project.rules("[self_remove]\nblocks = [\"Justfile\"]\n");
    project.commit();
    let names = ["Acme", "Tool", "acmectl", "acmelabs", "Quartz Lantern"];
    let out = project.press_as(names, &[]);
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
