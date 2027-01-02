//! End-to-end integration tests for `press rebrand`, `verify`, `clean`, `check-tools`,
//! `provision`, and `status`.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use assert_cmd::cargo::cargo_bin_cmd;
use serde_json::Value;
use tempfile::TempDir;
use template_press::{git_hardening_args, resolve_target_path, scrubbed_git_env};
use template_press_cli::{CliRuntime, Exit, MapEnv, execute_cli};

fn create_symlink(target: impl AsRef<Path>, link: &Path, is_dir: bool) -> std::io::Result<()> {
    let target = target.as_ref();
    #[cfg(unix)]
    {
        let _ = is_dir;
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        if is_dir {
            std::os::windows::fs::symlink_dir(target, link)
        } else {
            std::os::windows::fs::symlink_file(target, link)
        }
    }
}

fn shell_cmd_toml(unix_cmd: &str, win_cmd: &str) -> String {
    if cfg!(windows) {
        format!(r#"["cmd", "/C", "{}"]"#, win_cmd.replace('\\', "\\\\"))
    } else {
        format!(r#"["sh", "-c", "{}"]"#, unix_cmd.replace('\\', "\\\\"))
    }
}

struct RunOut {
    exit: Exit,
    stdout: String,
    stderr: String,
}

fn run_in_process(cwd: &Path, args: &[&str]) -> RunOut {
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

fn canonical_tempdir() -> (TempDir, PathBuf) {
    let td = TempDir::new().expect("tempdir");
    let p = resolve_target_path(Path::new("."), td.path());
    (td, p)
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
    assert!(
        out.status.success(),
        "git {args:?} failed in {}: {}",
        repo.display(),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn init_repo(dir: &Path) {
    fs::create_dir_all(dir).expect("mkdir");
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "user.name", "Test"]);
    git(dir, &["config", "user.email", "test@example.com"]);
}

fn write_source_toml(repo: &Path, extra_identity: &str) {
    fs::create_dir_all(repo.join("press")).expect("mk press");
    fs::write(
        repo.join("press/press-source.toml"),
        format!(
            r#"[identity]
package_name = "demo_widget"
repo_name = "demo-widget"
app_name = "dw"
author = "Demo Author"
email = "demo@example.com"
owner = "demolabs"
{extra_identity}"#
        ),
    )
    .expect("write source");
}

fn write_answers_toml(path: &Path, extra_answers: &str) {
    fs::write(
        path,
        format!(
            r#"[answers]
package_name = "acme_tool"
repo_name = "acme-tool"
app_name = "at"
author = "Acme Author"
email = "acme@example.com"
owner = "acmelabs"
{extra_answers}"#
        ),
    )
    .expect("write answers");
}

fn make_python_template(base: &Path, name: &str) -> PathBuf {
    let repo = base.join(name);
    init_repo(&repo);
    git(
        &repo,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/demolabs/demo-widget.git",
        ],
    );
    fs::create_dir_all(repo.join("src/demo_widget")).expect("mk src");
    fs::write(
        repo.join("pyproject.toml"),
        r#"[project]
name = "demo-widget"
authors = [{ name = "Demo Author", email = "demo@example.com" }]

[project.scripts]
dw = "demo_widget.cli:main"
"#,
    )
    .expect("write pyproject");
    fs::write(
        repo.join("src/demo_widget/__init__.py"),
        "\"\"\"Demo Widget package.\"\"\"\nAPP = 'dw'\nOWNER = 'demolabs'\n",
    )
    .expect("write init");
    fs::write(
        repo.join("README.md"),
        "# Demo Widget\n\nRepo: https://github.com/demolabs/demo-widget\nCLI: dw\n",
    )
    .expect("write readme");
    write_source_toml(&repo, "display_name = \"Demo Widget\"\n");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    repo
}

/// Remove the display name from the text, for tests that do not declare one.
fn remove_display_name(repo: &Path) {
    for file in ["README.md", "src/demo_widget/__init__.py"] {
        let text = fs::read_to_string(repo.join(file)).expect("read");
        fs::write(repo.join(file), text.replace("Demo Widget", "A")).expect("write");
    }
}

#[test]
fn check_tools_and_reserved_provision_status_commands() {
    let (_td, base) = canonical_tempdir();
    let repo = make_python_template(&base, "tools_repo");

    // Reserved Provision-phase commands exit 2 with M6 pointer.
    let prov = run_in_process(&base, &["provision", "--anything"]);
    assert_eq!(prov.exit, Exit::Usage);
    assert!(prov.stderr.contains("Provision phase"));
    let stat = run_in_process(&base, &["status"]);
    assert_eq!(stat.exit, Exit::Usage);
    assert!(stat.stderr.contains("Provision phase"));

    // No declared commands -> exit 0 (reports Platform + git).
    let ok = run_in_process(&base, &["check-tools", "--target", &repo.to_string_lossy()]);
    assert_eq!(ok.exit, Exit::Success);
    assert!(ok.stdout.contains("Platform:"));
    assert!(ok.stdout.contains("git"));

    // Missing declared executable -> exit 1.
    fs::write(
        repo.join("press/press-rules.toml"),
        r#"
[[regenerate]]
file = "uv.lock"
command = ["definitely_missing_tool_xyz_999", "lock"]
"#,
    )
    .expect("rules");
    let miss = run_in_process(&base, &["check-tools", "--target", &repo.to_string_lossy()]);
    assert_eq!(miss.exit, Exit::Runtime);
    assert!(miss.stdout.contains("missing"));

    // Missing target dir -> exit 2.
    let bad = run_in_process(
        &base,
        &[
            "check-tools",
            "--target",
            &base.join("no_such_dir").to_string_lossy(),
        ],
    );
    assert_eq!(bad.exit, Exit::Usage);
    assert!(bad.stderr.contains("error:"));
}

#[test]
fn verify_clean_json_failures_undeclared_keep_names_and_preflight_errors() {
    let (_td, base) = canonical_tempdir();
    let repo = make_python_template(&base, "ver_repo");

    // Clean verify (human + JSON).
    let ok = run_in_process(&base, &["verify", "--target", &repo.to_string_lossy()]);
    assert_eq!(ok.exit, Exit::Success, "stderr: {}", ok.stderr);
    assert!(ok.stdout.contains("verified: no identity leftovers"));

    let ok_json = run_in_process(
        &base,
        &["verify", "--target", &repo.to_string_lossy(), "--json"],
    );
    assert_eq!(ok_json.exit, Exit::Success, "stderr: {}", ok_json.stderr);
    let parsed: Value = serde_json::from_str(ok_json.stdout.trim()).expect("valid json");
    assert_eq!(parsed["verified"], Value::Bool(true));
    assert_eq!(parsed["surviving"].as_array().expect("arr").len(), 0);

    // Binary file leaking source value + stale ignore + equal_fields=error -> exit 1.
    fs::write(repo.join("blob.bin"), b"\xff\xfedemolabs\x00").expect("bin");
    fs::write(repo.join(".gitignore"), "untracked_hint/\n").expect("gi");
    fs::write(
        repo.join("press/press-rules.toml"),
        r#"
[verify]
equal_fields = "warn"

[[verify.ignore]]
field = "owner"
file = "README.md"
anchor = "never-matches-anything"
reason = "stale test"
"#,
    )
    .expect("rules");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "add leak"]);
    // Untracked binary file matching directory-only `untracked_hint/` -> leaks `demolabs` and gets E8 note!
    fs::write(repo.join("untracked_hint"), b"\xff\xfedemolabs\x00").expect("untracked bin");

    let fail_human = run_in_process(&base, &["verify", "--target", &repo.to_string_lossy()]);
    assert_eq!(fail_human.exit, Exit::Runtime);
    assert!(fail_human.stderr.contains("verify FAILED"));
    assert!(fail_human.stderr.contains("stale ignore"));
    assert!(fail_human.stderr.contains("matches directories only"));

    let fail_json = run_in_process(
        &base,
        &["verify", "--target", &repo.to_string_lossy(), "--json"],
    );
    assert_eq!(fail_json.exit, Exit::Runtime);
    let parsed_fail: Value = serde_json::from_str(fail_json.stdout.trim()).expect("json");
    assert_eq!(parsed_fail["verified"], Value::Bool(false));
    assert!(
        !parsed_fail["surviving"]
            .as_array()
            .expect("surv")
            .is_empty()
    );
    assert_eq!(
        parsed_fail["stale_ignores"]
            .as_array()
            .expect("stale")
            .len(),
        1
    );

    // Preflight exit 2: missing source-config.
    let no_src = base.join("no_src");
    init_repo(&no_src);
    let r_nosrc = run_in_process(&base, &["verify", "--target", &no_src.to_string_lossy()]);
    assert_eq!(r_nosrc.exit, Exit::Usage);
    assert!(r_nosrc.stderr.contains("no source-config"));

    // Preflight exit 2: wholly undiscoverable and absent identity.
    write_source_toml(&no_src, "");
    fs::write(no_src.join("hello.txt"), "nothing here\n").expect("w");
    git(&no_src, &["add", "-A"]);
    git(&no_src, &["commit", "-q", "-m", "init"]);
    let r_unver = run_in_process(&base, &["verify", "--target", &no_src.to_string_lossy()]);
    assert_eq!(r_unver.exit, Exit::Usage);
    assert!(r_unver.stderr.contains("unverifiable"));

    // Undeclared sibling keep_names -> exit 1 in both human and --json mode.
    let node_repo = base.join("node_keep");
    init_repo(&node_repo);
    git(
        &node_repo,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/demolabs/demo-widget.git",
        ],
    );
    fs::write(
        node_repo.join("package.json"),
        r#"{
  "name": "@demolabs/demo-widget",
  "author": "Demo Author <demo@example.com>",
  "bin": { "demo-cli": "bin/cli.js" }
}"#,
    )
    .expect("pkg");
    fs::write(
        node_repo.join("index.js"),
        "// dw\nconst a = '@demolabs/demo-widget'; const b = '@demolabs/demo-widget-extra';\n",
    )
    .expect("js");
    write_source_toml(
        &node_repo,
        "npm_name = \"@demolabs/demo-widget\"\ncli_name = \"demo-cli\"\n",
    );
    git(&node_repo, &["add", "-A"]);
    git(&node_repo, &["commit", "-q", "-m", "init"]);
    let r_keep = run_in_process(
        &base,
        &["verify", "--target", &node_repo.to_string_lossy(), "--json"],
    );
    assert_eq!(r_keep.exit, Exit::Runtime);
    let parsed_keep: Value = serde_json::from_str(r_keep.stdout.trim()).expect("keep json");
    assert!(
        !parsed_keep["undeclared_names"]
            .as_array()
            .expect("und")
            .is_empty()
    );
}

#[test]
fn clean_command_previews_removes_files_and_dirs_and_enforces_guards() {
    let (_td, base) = canonical_tempdir();
    let repo = make_python_template(&base, "clean_repo");

    // No [[clean]] rules -> exit 2.
    let no_rules = run_in_process(&base, &["clean", "--target", &repo.to_string_lossy()]);
    assert_eq!(no_rules.exit, Exit::Usage);
    assert!(no_rules.stderr.contains("no [[clean]] rules"));

    fs::write(repo.join(".gitignore"), "build_out/\nscratch.tmp\n").expect("gi");
    fs::write(
        repo.join("press/press-rules.toml"),
        r#"
[[clean]]
paths = ["scratch.tmp", "build_out"]
"#,
    )
    .expect("rules");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "clean rules"]);

    fs::create_dir_all(repo.join("build_out")).expect("mk build");
    fs::write(repo.join("build_out/a.o"), "obj").expect("obj");
    fs::write(repo.join("scratch.tmp"), "tmp").expect("tmp");

    // --show previews without removing.
    let preview = run_in_process(
        &base,
        &["clean", "--target", &repo.to_string_lossy(), "--show"],
    );
    assert_eq!(preview.exit, Exit::Success, "stderr: {}", preview.stderr);
    assert!(preview.stdout.contains("would remove file: 'scratch.tmp'"));
    assert!(preview.stdout.contains("preview:"));
    assert!(repo.join("scratch.tmp").is_file());
    assert!(repo.join("build_out/a.o").is_file());

    // Real clean removes both ignored file and ignored directory content.
    let cleaned = run_in_process(&base, &["clean", "--target", &repo.to_string_lossy()]);
    assert_eq!(cleaned.exit, Exit::Success, "stderr: {}", cleaned.stderr);
    assert!(cleaned.stdout.contains("removed file: 'scratch.tmp'"));
    assert!(cleaned.stdout.contains("run:"));
    assert!(!repo.join("scratch.tmp").exists());
    assert!(!repo.join("build_out/a.o").exists());

    // Symlinked .git refusal -> exit 2.
    let sym_repo = base.join("sym_git");
    fs::create_dir_all(&sym_repo).expect("mk");
    create_symlink(repo.join(".git"), &sym_repo.join(".git"), true).expect("sym git");
    let sym_out = run_in_process(&base, &["clean", "--target", &sym_repo.to_string_lossy()]);
    assert_eq!(sym_out.exit, Exit::Usage);
    assert!(sym_out.stderr.contains(".git is a symlink"));

    // Non-git dir refusal -> exit 2.
    let plain_dir = base.join("plain_dir");
    fs::create_dir_all(&plain_dir).expect("mk");
    let plain_out = run_in_process(&base, &["clean", "--target", &plain_dir.to_string_lossy()]);
    assert_eq!(plain_out.exit, Exit::Usage);
    assert!(plain_out.stderr.contains("not a git repository"));
}

#[test]
fn rebrand_end_to_end_dry_run_apply_phases_force_origin_discovery_and_diagnostics() {
    let (_td, base) = canonical_tempdir();
    let repo = make_python_template(&base, "press_repo");
    fs::write(repo.join("CHANGELOG.md"), "# Old Demo Widget History\n").expect("changelog");
    fs::write(repo.join("TEMPLATE_ONLY.md"), "delete me\n").expect("rm file");
    fs::create_dir_all(repo.join("template_notes")).expect("rm dir");
    fs::write(repo.join("template_notes/a.txt"), "note\n").expect("note");
    fs::write(repo.join("version.txt"), "0.1.0\n").expect("ver");
    fs::write(repo.join("gen.lock"), "old demolabs\n").expect("lock");
    fs::write(repo.join("gen2.lock"), "old demolabs\n").expect("lock2");
    fs::write(repo.join("icon.bin"), b"\x89PNG\r\n\x1a\n\x00\xff").expect("bin");
    let edit_cmd = shell_cmd_toml("printf '1.0.0\\n' > version.txt", "echo 1.0.0>version.txt");
    let gen_cmd = shell_cmd_toml(
        "printf 'locked acmelabs\\n' > gen.lock",
        "echo locked acmelabs>gen.lock",
    );
    let gen2_cmd = shell_cmd_toml(
        "printf 'locked2 clean\\n' > gen2.lock",
        "echo locked2 clean>gen2.lock",
    );
    fs::write(
        repo.join("press/press-rules.toml"),
        format!(
            r##"
[rules]
keep_names = []
extra_exclude_files = ["gen.lock", "gen2.lock"]

[[reset]]
file = "CHANGELOG.md"
stub = "# Changelog\n"

[[remove]]
file = "TEMPLATE_ONLY.md"
reason = "template only"

[[remove]]
dir = "template_notes"
reason = "template notes"

[[edit]]
file = "version.txt"
command = {edit_cmd}
expect = "1.0.0"

[[regenerate]]
file = "gen.lock"
command = {gen_cmd}
verify_exempt = true
reason = "rebuild lock"

[[regenerate]]
file = "gen2.lock"
command = {gen2_cmd}
"##
        ),
    )
    .expect("rules");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "add phases"]);

    let answers = base.join("answers.toml");
    write_answers_toml(&answers, "display_name = \"Acme Tool\"\n");

    // 1. --dry-run prints plan and mutates nothing.
    let dry = run_in_process(
        &base,
        &[
            "rebrand",
            "--target",
            &repo.to_string_lossy(),
            "--config",
            &answers.to_string_lossy(),
            "--dry-run",
            "--verbose",
        ],
    );
    assert_eq!(dry.exit, Exit::Success, "stderr: {}", dry.stderr);
    assert!(dry.stdout.contains("Plan:"));
    assert!(dry.stdout.contains("(dry run"));
    assert!(repo.join("src/demo_widget").is_dir());
    assert!(!repo.join("press/press-receipt.toml").exists());

    // 2. Rename-closure refusal with --diagnostics-json (ignored file inside renamed dir).
    fs::write(repo.join(".gitignore"), "*.tmp\n").expect("gi");
    git(&repo, &["add", ".gitignore"]);
    git(&repo, &["commit", "-q", "-m", "gi"]);
    fs::write(repo.join("src/demo_widget/ignored.tmp"), "junk").expect("junk");
    let diag = run_in_process(
        &base,
        &[
            "rebrand",
            "--target",
            &repo.to_string_lossy(),
            "--config",
            &answers.to_string_lossy(),
            "--diagnostics-json",
        ],
    );
    assert_eq!(diag.exit, Exit::Usage, "stderr: {}", diag.stderr);
    let diag_json: Value = serde_json::from_str(diag.stdout.trim()).expect("diag json");
    assert_eq!(diag_json["schema"], Value::from(1));
    assert_eq!(
        diag_json["code"],
        Value::from("rename_closure_unauthorized")
    );

    // Prose closure refusal without --diagnostics-json.
    let prose = run_in_process(
        &base,
        &[
            "rebrand",
            "--target",
            &repo.to_string_lossy(),
            "--config",
            &answers.to_string_lossy(),
        ],
    );
    assert_eq!(prose.exit, Exit::Usage);
    assert!(prose.stdout.contains("preview:"));
    fs::remove_file(repo.join("src/demo_widget/ignored.tmp")).expect("rm junk");

    // 3. Real rebrand with --accept-origin-mismatch (origin repointed to third repo).
    git(
        &repo,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/thirdorg/third-repo.git",
        ],
    );
    // Without flag -> exit 2.
    let no_acc = run_in_process(
        &base,
        &[
            "rebrand",
            "--target",
            &repo.to_string_lossy(),
            "--config",
            &answers.to_string_lossy(),
        ],
    );
    assert_eq!(no_acc.exit, Exit::Usage);
    assert!(no_acc.stdout.contains("does not match the target"));

    // With --accept-origin-mismatch -> succeeds, writes receipt + source-config!
    let pressed = run_in_process(
        &base,
        &[
            "rebrand",
            "--target",
            &repo.to_string_lossy(),
            "--config",
            &answers.to_string_lossy(),
            "--accept-origin-mismatch",
            "--keep-press",
        ],
    );
    assert_eq!(
        pressed.exit,
        Exit::Success,
        "stdout:\n{}\nstderr:\n{}",
        pressed.stdout,
        pressed.stderr
    );
    assert!(pressed.stdout.contains("verified: no identity leftovers"));
    assert!(repo.join("src/acme_tool/__init__.py").is_file());
    assert!(!repo.join("TEMPLATE_ONLY.md").exists());
    assert!(!repo.join("template_notes").exists());
    assert_eq!(
        fs::read_to_string(repo.join("CHANGELOG.md")).expect("cl"),
        "# Changelog\n"
    );
    assert_eq!(
        fs::read_to_string(repo.join("version.txt"))
            .expect("ver")
            .replace("\r\n", "\n"),
        "1.0.0\n"
    );
    assert_eq!(
        fs::read_to_string(repo.join("gen.lock"))
            .expect("lock")
            .replace("\r\n", "\n"),
        "locked acmelabs\n"
    );
    assert!(repo.join("press/press-receipt.toml").is_file());

    // 4. Subsequent `press verify` honors the bound receipt's accepted origin!
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "pressed"]);
    let post_ver = run_in_process(&base, &["verify", "--target", &repo.to_string_lossy()]);
    assert_eq!(
        post_ver.exit,
        Exit::Success,
        "stdout:\n{}\nstderr:\n{}",
        post_ver.stdout,
        post_ver.stderr
    );
    assert!(post_ver.stdout.contains("accepted by the press receipt"));

    // 5. Re-press without --force refuses exit 2; identical answers with --force refuses exit 2.
    let blocked = run_in_process(
        &base,
        &[
            "rebrand",
            "--target",
            &repo.to_string_lossy(),
            "--config",
            &answers.to_string_lossy(),
        ],
    );
    assert_eq!(blocked.exit, Exit::Usage);
    assert!(blocked.stderr.contains("re-press with --force"));

    let ident = run_in_process(
        &base,
        &[
            "rebrand",
            "--target",
            &repo.to_string_lossy(),
            "--config",
            &answers.to_string_lossy(),
            "--force",
            "--accept-origin-mismatch",
        ],
    );
    assert_eq!(ident.exit, Exit::Usage);
    assert!(ident.stderr.contains("identical"));

    // 6. Discovery flow (--accept-discovery) when no source-config exists.
    let disc_repo = make_python_template(&base, "disc_repo");
    fs::remove_file(disc_repo.join("press/press-source.toml")).expect("rm src");
    remove_display_name(&disc_repo);
    git(&disc_repo, &["add", "-A"]);
    git(&disc_repo, &["commit", "-q", "-m", "drop source-config"]);
    let answers_nodisp = base.join("answers_nodisp.toml");
    write_answers_toml(&answers_nodisp, "");
    let propose = run_in_process(
        &base,
        &[
            "rebrand",
            "--target",
            &disc_repo.to_string_lossy(),
            "--config",
            &answers_nodisp.to_string_lossy(),
        ],
    );
    assert_eq!(propose.exit, Exit::Usage);
    assert!(propose.stdout.contains("Discovery proposes:"));
    assert!(!disc_repo.join("press/press-source.toml").exists());

    let accept = run_in_process(
        &base,
        &[
            "rebrand",
            "--target",
            &disc_repo.to_string_lossy(),
            "--config",
            &answers_nodisp.to_string_lossy(),
            "--accept-discovery",
            "--dry-run",
        ],
    );
    assert_eq!(accept.exit, Exit::Success, "stderr: {}", accept.stderr);
    assert!(
        accept
            .stdout
            .contains("would write press/press-source.toml")
    );

    // 7. Binary smoke test via assert_cmd (`press provision` -> exit 2).
    cargo_bin_cmd!("press").args(["provision"]).assert().code(2);
}

#[test]
fn verify_covers_cargo_ignores_equal_fields_resets_removals_and_unbound_receipts() {
    let (_td, base) = canonical_tempdir();

    // 1. Cargo workspace verify with [[reset]], [[remove]], [verify] equal_fields=error,
    //    matching [[verify.ignore]], and an unavailable gitlink submodule.
    let sub = base.join("sub_repo");
    init_repo(&sub);
    fs::write(sub.join("s.txt"), "sub\n").expect("s");
    git(&sub, &["add", "-A"]);
    git(&sub, &["commit", "-q", "-m", "sub"]);
    let sub_sha = String::from_utf8(
        Command::new("git")
            .args(["-C", &sub.to_string_lossy(), "rev-parse", "HEAD"])
            .output()
            .expect("sha")
            .stdout,
    )
    .expect("utf8")
    .trim()
    .to_owned();

    let rs = base.join("rs_ver");
    init_repo(&rs);
    git(
        &rs,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/demolabs/demo-widget.git",
        ],
    );
    fs::create_dir_all(rs.join("src")).expect("mk");
    fs::write(
        rs.join("Cargo.toml"),
        r#"[package]
name = "demo-widget"
version = "0.1.0"
edition = "2021"
"#,
    )
    .expect("cargo");
    fs::write(rs.join("src/lib.rs"), "pub fn demo_widget() {}\n").expect("lib");
    fs::write(rs.join("CHANGELOG.md"), "Old Demo Widget log\n").expect("cl");
    fs::write(rs.join("DROP.md"), "demolabs\n").expect("drop");
    fs::write(rs.join("NOTE.md"), "first\r\nkeep dw line\rthird").expect("note");
    fs::create_dir_all(rs.join("press")).expect("press");
    fs::write(
        rs.join("press/press-source.toml"),
        r#"[identity]
package_name = "demo_widget"
repo_name = "demo-widget"
app_name = "demo_widget"
author = "Demo Author"
email = "demo@example.com"
owner = "demolabs"
display_name = "Demo Widget"

[identity.cargo_names]
root = "demo-widget"
"#,
    )
    .expect("src");
    fs::write(
        rs.join("press/press-rules.toml"),
        r##"
[rules]
substring_rewrite_fields = ["app_name_upper"]

[[reset]]
file = "CHANGELOG.md"
stub = "# Changelog\n"

[[remove]]
file = "DROP.md"
reason = "template only"

[verify]
equal_fields = "error"

[[verify.ignore]]
field = "app_name"
file = "NOTE.md"
anchor = "keep dw"
reason = "test ignore"
"##,
    )
    .expect("rules");
    git(&rs, &["add", "-A"]);
    git(
        &rs,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{sub_sha},vendor/sub"),
        ],
    );
    git(&rs, &["commit", "-q", "-m", "init"]);

    let out = run_in_process(&base, &["verify", "--target", &rs.to_string_lossy()]);
    assert_eq!(out.exit, Exit::Runtime);
    assert!(out.stderr.contains("equal_fields=error"));
    assert!(out.stdout.contains("not verified (submodule): vendor/sub"));

    // Stale [[remove]] declaration without receipt -> exit 2.
    fs::remove_file(rs.join("DROP.md")).expect("rm drop");
    git(&rs, &["add", "-A"]);
    git(&rs, &["commit", "-q", "-m", "drop file"]);
    let stale_rm = run_in_process(&base, &["verify", "--target", &rs.to_string_lossy()]);
    assert_eq!(stale_rm.exit, Exit::Usage);
    assert!(
        stale_rm
            .stderr
            .contains("a stale [[remove]] is config drift")
    );

    // 2. Missing display_name in target + partially absent field + unbound receipt warning.
    let p = make_python_template(&base, "ver_edge");
    write_source_toml(&p, "display_name = \"Zebra Display\"\n");
    fs::write(p.join("README.md"), "clean text only\n").expect("rm disp");
    fs::write(p.join("src/demo_widget/__init__.py"), "APP = 'dw'\n").expect("init");
    git(
        &p,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/otherorg/demo-widget.git",
        ],
    );
    fs::write(
        p.join("press/press-receipt.toml"),
        r#"[press]
verified = false
completed_at = "2026-01-01T00:00:00+00:00"

[press.origin_mismatch_accepted]
owner = "otherorg"
"#,
    )
    .expect("unbound receipt");
    git(&p, &["add", "-A"]);
    git(&p, &["commit", "-q", "-m", "unbound"]);
    let r_unb = run_in_process(&base, &["verify", "--target", &p.to_string_lossy()]);
    assert_eq!(r_unb.exit, Exit::Usage);
    assert!(r_unb.stderr.contains("press receipt not honored"));
    assert!(r_unb.stderr.contains("declared display_name"));
}

#[test]
fn clean_covers_linked_worktree_excludes_file_boundaries_and_error_paths() {
    let (_td, base) = canonical_tempdir();
    let repo = make_python_template(&base, "clean_wt_main");
    let wt = base.join("clean_wt_linked");
    fs::write(repo.join(".gitignore"), "out/\n*.tmp\n").expect("gi");
    fs::write(
        repo.join("press/press-rules.toml"),
        r#"
[[clean]]
paths = ["out/sub.tmp", "out"]
"#,
    )
    .expect("rules");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "clean setup"]);

    // Linked worktree validates .git gitfile + gitdir backlink + commondir/worktrees.
    git(&repo, &["worktree", "add", "-q", &wt.to_string_lossy()]);
    fs::create_dir_all(wt.join("out")).expect("mk out");
    fs::write(wt.join("out/sub.tmp"), "x").expect("tmp");
    let wt_res = run_in_process(
        &base,
        &["clean", "--target", &wt.to_string_lossy(), "--show"],
    );
    assert_eq!(wt_res.exit, Exit::Success, "stderr: {}", wt_res.stderr);

    // Configured core.excludesFile overlapping [[clean]] path -> exit 2.
    let excl = wt.join("out/my_excludes");
    fs::write(&excl, "*.log\n").expect("excl");
    git(
        &wt,
        &["config", "core.excludesFile", &excl.to_string_lossy()],
    );
    let excl_overlap = run_in_process(&base, &["clean", "--target", &wt.to_string_lossy()]);
    assert_eq!(excl_overlap.exit, Exit::Usage);
    assert!(excl_overlap.stderr.contains("overlaps [[clean]] path"));

    // Non-overlapping external core.excludesFile succeeds.
    let ext_excl = base.join("ext_excludes");
    fs::write(&ext_excl, "*.ext\n").expect("ext");
    git(
        &wt,
        &["config", "core.excludesFile", &ext_excl.to_string_lossy()],
    );
    let ok_ext = run_in_process(
        &base,
        &["clean", "--target", &wt.to_string_lossy(), "--show"],
    );
    assert_eq!(ok_ext.exit, Exit::Success, "stderr: {}", ok_ext.stderr);
    git(&wt, &["config", "--unset", "core.excludesFile"]);

    // Nested repository boundary inside [[clean]] path -> exit 2.
    fs::create_dir_all(wt.join("out/.git")).expect("nested git");
    let nested = run_in_process(&base, &["clean", "--target", &wt.to_string_lossy()]);
    assert_eq!(nested.exit, Exit::Usage);
    assert!(nested.stderr.contains("nested repository boundary"));
    fs::remove_dir_all(wt.join("out/.git")).expect("rm nested");

    // Metadata-shaped boundary (HEAD + objects + refs) -> exit 2.
    fs::write(wt.join("out/HEAD"), "ref: refs/heads/main\n").expect("head");
    fs::create_dir_all(wt.join("out/objects")).expect("obj");
    fs::create_dir_all(wt.join("out/refs")).expect("refs");
    let meta_bound = run_in_process(&base, &["clean", "--target", &wt.to_string_lossy()]);
    assert_eq!(meta_bound.exit, Exit::Usage);
    assert!(meta_bound.stderr.contains("metadata-shaped boundary"));
    fs::remove_dir_all(wt.join("out")).expect("rm out");

    // Unsupported non-regular file (untracked symlink) in [[clean]] -> exit 2.
    fs::write(
        wt.join("press/press-rules.toml"),
        "[[clean]]\npaths = [\"bad_link\"]\n",
    )
    .expect("rules2");
    create_symlink("README.md", &wt.join("bad_link"), false).expect("sym");
    let non_reg = run_in_process(&base, &["clean", "--target", &wt.to_string_lossy()]);
    assert_eq!(non_reg.exit, Exit::Usage);
    assert!(non_reg.stderr.contains("unsupported non-regular"));

    // Symlink ancestor in [[clean]] -> exit 2.
    fs::write(
        wt.join("press/press-rules.toml"),
        "[[clean]]\npaths = [\"bad_link/inside\"]\n",
    )
    .expect("rules3");
    let sym_ancestor = run_in_process(&base, &["clean", "--target", &wt.to_string_lossy()]);
    assert_eq!(sym_ancestor.exit, Exit::Usage);
    assert!(sym_ancestor.stderr.contains("symlink ancestor"));

    // Non-existent target -> exit 2.
    let bad_dir = run_in_process(
        &base,
        &["clean", "--target", &base.join("no_dir").to_string_lossy()],
    );
    assert_eq!(bad_dir.exit, Exit::Usage);
}

#[test]
fn rebrand_covers_node_cargo_discovery_dirty_failures_leaks_and_stray_press() {
    let (_td, base) = canonical_tempdir();

    // 1. Preconditions: missing target, non-git target, dirty working tree, missing --config.
    let no_dir = run_in_process(
        &base,
        &["rebrand", "--target", &base.join("nope").to_string_lossy()],
    );
    assert_eq!(no_dir.exit, Exit::Usage);
    let plain = base.join("not_git");
    fs::create_dir_all(&plain).expect("mk");
    let not_git = run_in_process(&base, &["rebrand", "--target", &plain.to_string_lossy()]);
    assert_eq!(not_git.exit, Exit::Usage);

    let repo = make_python_template(&base, "dirty_repo");
    fs::write(repo.join("README.md"), "dirty\n").expect("dirty");
    let dirty_out = run_in_process(&base, &["rebrand", "--target", &repo.to_string_lossy()]);
    assert_eq!(dirty_out.exit, Exit::Usage);
    assert!(dirty_out.stderr.contains("working tree is dirty"));

    // Missing --config with --allow-dirty -> exit 2.
    let no_cfg = run_in_process(
        &base,
        &[
            "rebrand",
            "--target",
            &repo.to_string_lossy(),
            "--allow-dirty",
        ],
    );
    assert_eq!(no_cfg.exit, Exit::Usage);
    assert!(no_cfg.stderr.contains("--config ANSWERS.toml is required"));

    // 2. Node discovery (valid + multi-bin refusal + missing-key refusal).
    let node_repo = base.join("node_disc");
    init_repo(&node_repo);
    fs::write(
        node_repo.join("package.json"),
        r#"{
  "name": "@demolabs/demo-widget",
  "author": "Demo Author <demo@example.com>",
  "bin": { "demo-cli": "bin/cli.js" },
  "repository": "https://github.com/demolabs/demo-widget.git"
}"#,
    )
    .expect("pkg");
    fs::write(node_repo.join("README.md"), "Set demo_cli first.\n").expect("readme");
    git(&node_repo, &["add", "-A"]);
    git(&node_repo, &["commit", "-q", "-m", "init"]);
    let node_ans = base.join("node_ans.toml");
    write_answers_toml(
        &node_ans,
        "npm_name = \"@acmelabs/acme-tool\"\ncli_name = \"acme-cli\"\n",
    );
    let n_dry = run_in_process(
        &base,
        &[
            "rebrand",
            "--target",
            &node_repo.to_string_lossy(),
            "--config",
            &node_ans.to_string_lossy(),
            "--accept-discovery",
            "--dry-run",
        ],
    );
    assert_eq!(n_dry.exit, Exit::Success, "stderr: {}", n_dry.stderr);

    // Multi-bin refusal.
    fs::write(
        node_repo.join("package.json"),
        r#"{
  "name": "@demolabs/demo-widget",
  "author": "Demo Author <demo@example.com>",
  "bin": { "a-cli": "a.js", "b-cli": "b.js" },
  "repository": "https://github.com/demolabs/demo-widget.git"
}"#,
    )
    .expect("pkg multi");
    let n_multi = run_in_process(
        &base,
        &[
            "rebrand",
            "--target",
            &node_repo.to_string_lossy(),
            "--allow-dirty",
        ],
    );
    assert_eq!(n_multi.exit, Exit::Usage);
    assert!(n_multi.stderr.contains("several distinct commands"));

    // 3. Cargo discovery: virtual workspace refusal + single-crate discovery dry-run.
    let vws = base.join("cargo_vws");
    init_repo(&vws);
    fs::create_dir_all(vws.join("m/src")).expect("mk");
    fs::write(vws.join("Cargo.toml"), "[workspace]\nmembers = [\"m\"]\n").expect("ws");
    fs::write(
        vws.join("m/Cargo.toml"),
        "[package]\nname = \"demo-m\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("m");
    fs::write(vws.join("m/src/lib.rs"), "").expect("lib");
    git(&vws, &["add", "-A"]);
    git(&vws, &["commit", "-q", "-m", "init"]);
    let vws_out = run_in_process(&base, &["rebrand", "--target", &vws.to_string_lossy()]);
    assert_eq!(vws_out.exit, Exit::Usage);
    assert!(vws_out.stderr.contains("virtual workspace"));

    // 4. Failed [[edit]] and failed [[regenerate]] -> exit 1 + control restoration!
    let fail_repo = make_python_template(&base, "fail_phases");
    fs::create_dir_all(fail_repo.join("sub/press")).expect("stray press");
    fs::write(fail_repo.join("sub/press/note.txt"), "Demo Widget\n").expect("stray");
    fs::write(fail_repo.join("version.txt"), "0.1.0\n").expect("ver");
    let wrong_edit = shell_cmd_toml("printf 'WRONG\\n' > version.txt", "echo WRONG>version.txt");
    fs::write(
        fail_repo.join("press/press-rules.toml"),
        format!(
            r#"
[[edit]]
file = "version.txt"
command = {wrong_edit}
expect = "1.0.0"
"#
        ),
    )
    .expect("bad edit rules");
    git(&fail_repo, &["add", "-A"]);
    git(&fail_repo, &["commit", "-q", "-m", "bad edit"]);
    let ans = base.join("ans_fail.toml");
    write_answers_toml(&ans, "display_name = \"Acme Tool\"\n");
    let edit_fail = run_in_process(
        &base,
        &[
            "rebrand",
            "--target",
            &fail_repo.to_string_lossy(),
            "--config",
            &ans.to_string_lossy(),
        ],
    );
    assert_eq!(edit_fail.exit, Exit::Runtime);
    assert!(edit_fail.stderr.contains("declared edit failed"));
    assert!(edit_fail.stderr.contains("NOT this tool's control dir"));
    assert!(!fail_repo.join("press/press-receipt.toml").exists());

    // 5. Failed [[regenerate]] -> exit 1.
    let regen_fail_repo = make_python_template(&base, "regen_fail");
    fs::write(regen_fail_repo.join("gen.lock"), "old demolabs\n").expect("lock");
    let exit1_cmd = shell_cmd_toml("exit 1", "exit /b 1");
    fs::write(
        regen_fail_repo.join("press/press-rules.toml"),
        format!(
            r#"
[rules]
extra_exclude_files = ["gen.lock"]

[[regenerate]]
file = "gen.lock"
command = {exit1_cmd}
"#
        ),
    )
    .expect("bad regen");
    git(&regen_fail_repo, &["add", "-A"]);
    git(&regen_fail_repo, &["commit", "-q", "-m", "bad regen"]);
    let rf_out = run_in_process(
        &base,
        &[
            "rebrand",
            "--target",
            &regen_fail_repo.to_string_lossy(),
            "--config",
            &ans.to_string_lossy(),
        ],
    );
    assert_eq!(rf_out.exit, Exit::Runtime);
    assert!(rf_out.stderr.contains("regeneration of gen.lock failed"));

    // 6. Post-command control-file tampering caught & restored -> exit 1.
    let tamper_repo = make_python_template(&base, "tamper_repo");
    fs::write(tamper_repo.join("version.txt"), "0.1.0\n").expect("ver");
    let tamper_cmd = shell_cmd_toml(
        "printf '1.0.0\\n' > version.txt; printf '# tampered\\n' >> press/press-rules.toml",
        "echo 1.0.0>version.txt & echo # tampered>>press\\press-rules.toml",
    );
    fs::write(
        tamper_repo.join("press/press-rules.toml"),
        format!(
            r#"
[[edit]]
file = "version.txt"
command = {tamper_cmd}
expect = "1.0.0"
"#
        ),
    )
    .expect("tamper rules");
    let orig_rules = fs::read_to_string(tamper_repo.join("press/press-rules.toml")).expect("read");
    git(&tamper_repo, &["add", "-A"]);
    git(&tamper_repo, &["commit", "-q", "-m", "tamper"]);
    let t_out = run_in_process(
        &base,
        &[
            "rebrand",
            "--target",
            &tamper_repo.to_string_lossy(),
            "--config",
            &ans.to_string_lossy(),
        ],
    );
    assert_eq!(t_out.exit, Exit::Runtime);
    assert!(t_out.stderr.contains("post-regeneration validation failed"));
    assert_eq!(
        fs::read_to_string(tamper_repo.join("press/press-rules.toml")).expect("restored"),
        orig_rules
    );

    // 7. Inline doctor leak (excluded dir with source token left behind) -> exit 1, no receipt.
    let leak_repo = make_python_template(&base, "leak_repo");
    fs::create_dir_all(leak_repo.join("keep_dir")).expect("mk keep_dir");
    fs::write(leak_repo.join("keep_dir/leak.txt"), "demolabs stays here\n").expect("excl");
    fs::write(
        leak_repo.join("press/press-rules.toml"),
        "[rules]\nextra_exclude_dirs = [\"keep_dir\"]\n",
    )
    .expect("rules");
    // Origin already names destination -> hits origin notice path!
    git(
        &leak_repo,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/acmelabs/acme-tool.git",
        ],
    );
    git(&leak_repo, &["add", "-A"]);
    git(&leak_repo, &["commit", "-q", "-m", "leak"]);
    let l_out = run_in_process(
        &base,
        &[
            "rebrand",
            "--target",
            &leak_repo.to_string_lossy(),
            "--config",
            &ans.to_string_lossy(),
        ],
    );
    assert_eq!(l_out.exit, Exit::Runtime);
    assert!(l_out.stderr.contains("keep_dir/leak.txt"));
    assert!(l_out.stderr.contains("nothing written"));
    assert!(!leak_repo.join("press/press-receipt.toml").exists());

    // The same project without the leak can be pressed, and the origin notice is printed.
    fs::write(leak_repo.join("keep_dir/leak.txt"), "plain\n").expect("fix leak");
    git(&leak_repo, &["commit", "-q", "-am", "fix leak"]);
    let fixed = run_in_process(
        &base,
        &[
            "rebrand",
            "--target",
            &leak_repo.to_string_lossy(),
            "--config",
            &ans.to_string_lossy(),
        ],
    );
    assert_eq!(fixed.exit, Exit::Success, "stderr: {}", fixed.stderr);
    assert!(
        fixed
            .stdout
            .contains("origin already names the destination")
    );

    // 8. Identical source == dest WITHOUT receipt -> interrupted-press restore hint.
    let same_repo = make_python_template(&base, "same_repo");
    let same_ans = base.join("same_ans.toml");
    fs::write(
        &same_ans,
        r#"[answers]
package_name = "demo_widget"
repo_name = "demo-widget"
app_name = "dw"
author = "Demo Author"
email = "demo@example.com"
owner = "demolabs"
display_name = "Demo Widget"
"#,
    )
    .expect("same");
    let s_out = run_in_process(
        &base,
        &[
            "rebrand",
            "--target",
            &same_repo.to_string_lossy(),
            "--config",
            &same_ans.to_string_lossy(),
        ],
    );
    assert_eq!(s_out.exit, Exit::Usage);
    assert!(s_out.stderr.contains("interrupted press"));
}

#[test]
fn rebrand_covers_discovery_variants_cargo_split_gates_keep_names_and_verify_gate() {
    let (_td, base) = canonical_tempdir();

    // 1. Node discovery with missing keys -> exit 2.
    let node_miss = base.join("node_miss");
    init_repo(&node_miss);
    fs::write(node_miss.join("package.json"), r#"{"name": "demo-widget"}"#).expect("pkg");
    git(&node_miss, &["add", "-A"]);
    git(&node_miss, &["commit", "-q", "-m", "init"]);
    let nm_out = run_in_process(
        &base,
        &["rebrand", "--target", &node_miss.to_string_lossy()],
    );
    assert_eq!(nm_out.exit, Exit::Usage);
    assert!(nm_out.stderr.contains("package.json could not resolve"));

    // 2. Cargo single-crate discovery: missing keys refusal, then complete Cargo discovery real apply!
    let cargo_disc = base.join("cargo_disc");
    init_repo(&cargo_disc);
    fs::create_dir_all(cargo_disc.join("src")).expect("mk");
    fs::write(
        cargo_disc.join("Cargo.toml"),
        "[package]\nname = \"demo-widget\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("cargo");
    fs::write(cargo_disc.join("src/lib.rs"), "pub fn demo_widget() {}\n").expect("lib");
    git(&cargo_disc, &["add", "-A"]);
    git(&cargo_disc, &["commit", "-q", "-m", "init"]);
    let cm_out = run_in_process(
        &base,
        &["rebrand", "--target", &cargo_disc.to_string_lossy()],
    );
    assert_eq!(cm_out.exit, Exit::Usage);
    assert!(cm_out.stderr.contains("Cargo.toml could not resolve"));

    // Now supply authors + git origin + bin so Cargo discovery resolves completely!
    git(
        &cargo_disc,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/demolabs/demo-widget.git",
        ],
    );
    fs::write(
        cargo_disc.join("Cargo.toml"),
        r#"[package]
name = "demo-widget"
version = "0.1.0"
edition = "2021"
authors = ["Demo Author <demo@example.com>"]

[[bin]]
name = "dw"
path = "src/main.rs"
"#,
    )
    .expect("cargo full");
    fs::write(cargo_disc.join("src/main.rs"), "fn main() {}\n").expect("main");
    git(&cargo_disc, &["add", "-A"]);
    git(&cargo_disc, &["commit", "-q", "-m", "full cargo"]);

    // Missing cargo_names in answers -> cargo_identity_problem refusal.
    let bad_cargo_ans = base.join("bad_cargo_ans.toml");
    write_answers_toml(&bad_cargo_ans, "");
    let c_id_prob = run_in_process(
        &base,
        &[
            "rebrand",
            "--target",
            &cargo_disc.to_string_lossy(),
            "--config",
            &bad_cargo_ans.to_string_lossy(),
            "--accept-discovery",
        ],
    );
    assert_eq!(c_id_prob.exit, Exit::Usage);
    assert!(c_id_prob.stderr.contains("cargo_names"));

    // Valid Cargo answers with --accept-discovery REAL apply (writes press-source.toml from discovery!).
    let cargo_ans = base.join("cargo_ans.toml");
    write_answers_toml(
        &cargo_ans,
        "\n[answers.cargo_names]\ndemo_widget = \"acme-tool\"\ndw = \"at\"\n",
    );
    let c_apply = run_in_process(
        &base,
        &[
            "rebrand",
            "--target",
            &cargo_disc.to_string_lossy(),
            "--config",
            &cargo_ans.to_string_lossy(),
            "--accept-discovery",
        ],
    );
    assert_eq!(
        c_apply.exit,
        Exit::Success,
        "stdout:\n{}\nstderr:\n{}",
        c_apply.stdout,
        c_apply.stderr
    );
    assert!(
        c_apply
            .stdout
            .contains("wrote press/press-source.toml from discovery")
    );

    // 3. Python discovery missing keys -> exit 2.
    let py_miss = base.join("py_miss");
    init_repo(&py_miss);
    fs::write(
        py_miss.join("pyproject.toml"),
        "[project]\nname = \"demo-widget\"\n",
    )
    .expect("py");
    git(&py_miss, &["add", "-A"]);
    git(&py_miss, &["commit", "-q", "-m", "init"]);
    let pm_out = run_in_process(&base, &["rebrand", "--target", &py_miss.to_string_lossy()]);
    assert_eq!(pm_out.exit, Exit::Usage);
    assert!(pm_out.stderr.contains("discovery could not resolve"));

    // 4. Polyglot Python + Node discovery hits distinct_bins + npm_name (1 bin -> dry-run ok; 2 bins -> refusal).
    let poly = make_python_template(&base, "poly_disc");
    fs::remove_file(poly.join("press/press-source.toml")).expect("rm src");
    remove_display_name(&poly);
    fs::write(
        poly.join("press/press-rules.toml"),
        "[rules]\nlanguages = [\"python\", \"node\"]\n",
    )
    .expect("poly rules");
    fs::write(
        poly.join("package.json"),
        r#"{
  "name": "@demolabs/demo-web",
  "bin": { "demo-web-cli": "bin/cli.js" }
}"#,
    )
    .expect("pkg");
    git(&poly, &["add", "-A"]);
    git(&poly, &["commit", "-q", "-m", "poly"]);
    let poly_ans = base.join("poly_ans.toml");
    write_answers_toml(
        &poly_ans,
        "npm_name = \"@acmelabs/acme-web\"\ncli_name = \"acme-web-cli\"\n",
    );
    let poly_dry = run_in_process(
        &base,
        &[
            "rebrand",
            "--target",
            &poly.to_string_lossy(),
            "--config",
            &poly_ans.to_string_lossy(),
            "--accept-discovery",
            "--dry-run",
        ],
    );
    assert_eq!(poly_dry.exit, Exit::Success, "stderr: {}", poly_dry.stderr);

    // 2 distinct bins in polyglot Node package.json -> several_bins_refusal.
    fs::write(
        poly.join("package.json"),
        r#"{
  "name": "@demolabs/demo-web",
  "bin": { "extra-one": "a.js", "extra-two": "b.js" }
}"#,
    )
    .expect("pkg2");
    let poly_2bin = run_in_process(
        &base,
        &[
            "rebrand",
            "--target",
            &poly.to_string_lossy(),
            "--allow-dirty",
        ],
    );
    assert_eq!(poly_2bin.exit, Exit::Usage);
    assert!(poly_2bin.stderr.contains("several distinct commands"));

    // 5. [[cargo_split]] on Rust+Python target -> refused because non-Rust language checked.
    let split_poly = base.join("split_poly");
    init_repo(&split_poly);
    git(
        &split_poly,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/demolabs/demo-widget.git",
        ],
    );
    fs::create_dir_all(split_poly.join("src/demo_widget")).expect("mk");
    fs::write(
        split_poly.join("Cargo.toml"),
        "[package]\nname = \"demo-widget\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("cargo");
    fs::write(split_poly.join("src/lib.rs"), "pub fn demo_widget() {}\n").expect("lib");
    fs::write(
        split_poly.join("src/demo_widget/__init__.py"),
        "APP = 'dw'\n",
    )
    .expect("pyinit");
    fs::write(
        split_poly.join("pyproject.toml"),
        "[project]\nname = \"demo-widget\"\nauthors = [{ name = \"Demo Author\", email = \"demo@example.com\" }]\n[project.scripts]\ndw = \"demo_widget:main\"\n",
    )
    .expect("py");
    write_source_toml(
        &split_poly,
        "\n[identity.cargo_names]\nroot = \"demo-widget\"\n",
    );
    fs::write(
        split_poly.join("press/press-rules.toml"),
        "[rules]\nlanguages = [\"rust\", \"python\"]\n\n[[cargo_split]]\nrole = \"root\"\n",
    )
    .expect("rules");
    git(&split_poly, &["add", "-A"]);
    git(&split_poly, &["commit", "-q", "-m", "split poly"]);
    let split_ans = base.join("split_ans.toml");
    write_answers_toml(
        &split_ans,
        "\n[answers.cargo_names]\nroot = \"acme-tool\"\n",
    );
    let sp_out = run_in_process(
        &base,
        &[
            "rebrand",
            "--target",
            &split_poly.to_string_lossy(),
            "--config",
            &split_ans.to_string_lossy(),
        ],
    );
    assert_eq!(sp_out.exit, Exit::Usage);
    assert!(
        sp_out.stderr.contains("Rust-only targets"),
        "stdout:\n{}\nstderr:\n{}",
        sp_out.stdout,
        sp_out.stderr
    );

    // 6. Plan-time gate_problems refusal (missing regen executable) + undeclared keep_names exit 1.
    let gate_repo = make_python_template(&base, "gate_repo");
    fs::write(gate_repo.join("gen.lock"), "old\n").expect("lock");
    fs::write(
        gate_repo.join("press/press-rules.toml"),
        r#"
[rules]
extra_exclude_files = ["gen.lock"]

[[regenerate]]
file = "gen.lock"
command = ["definitely_missing_binary_xyz_777"]
"#,
    )
    .expect("rules");
    git(&gate_repo, &["add", "-A"]);
    git(&gate_repo, &["commit", "-q", "-m", "gate"]);
    let ans_disp = base.join("ans_disp.toml");
    write_answers_toml(&ans_disp, "display_name = \"Acme Tool\"\n");
    let gate_out = run_in_process(
        &base,
        &[
            "rebrand",
            "--target",
            &gate_repo.to_string_lossy(),
            "--config",
            &ans_disp.to_string_lossy(),
        ],
    );
    assert_eq!(gate_out.exit, Exit::Usage);
    assert!(gate_out.stderr.contains("nothing written"));

    // Undeclared keep_names during rebrand -> exit 1.
    let keep_node = base.join("keep_node_rebrand");
    init_repo(&keep_node);
    git(
        &keep_node,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/demolabs/demo-widget.git",
        ],
    );
    fs::write(
        keep_node.join("package.json"),
        r#"{
  "name": "@demolabs/demo-widget",
  "author": "Demo Author <demo@example.com>",
  "bin": { "demo-cli": "bin/cli.js" }
}"#,
    )
    .expect("pkg");
    fs::write(
        keep_node.join("index.js"),
        "// dw\nconst b = '@demolabs/demo-widget-extra';\n",
    )
    .expect("js");
    write_source_toml(
        &keep_node,
        "npm_name = \"@demolabs/demo-widget\"\ncli_name = \"demo-cli\"\n",
    );
    git(&keep_node, &["add", "-A"]);
    git(&keep_node, &["commit", "-q", "-m", "sib"]);
    let keep_ans = base.join("keep_ans.toml");
    write_answers_toml(
        &keep_ans,
        "npm_name = \"@acmelabs/acme-tool\"\ncli_name = \"acme-cli\"\n",
    );
    let keep_fail = run_in_process(
        &base,
        &[
            "rebrand",
            "--target",
            &keep_node.to_string_lossy(),
            "--config",
            &keep_ans.to_string_lossy(),
        ],
    );
    assert_eq!(keep_fail.exit, Exit::Runtime);
    assert!(keep_fail.stderr.contains("demo-widget-extra"));

    // 7. Declared keep_names + stale keep_name + ignored language + --force receipt invalidation
    //    + pressed_tree_fails_verify triggered by [verify] equal_fields = "error"!
    let vgate = make_python_template(&base, "vgate_repo");
    fs::write(vgate.join("package.json"), r#"{"name": "unrelated-ui"}"#).expect("pkg");
    fs::write(
        vgate.join("press/press-rules.toml"),
        r#"
[rules]
languages = ["python"]
keep_names = ["demo_widget_kept"]

[verify]
equal_fields = "error"
"#,
    )
    .expect("rules");
    // Pre-existing receipt so --force exercises invalidate_receipt!
    fs::write(
        vgate.join("press/press-receipt.toml"),
        "[press]\nverified = true\ncompleted_at = \"2026-01-01T00:00:00+00:00\"\n",
    )
    .expect("rcpt");
    git(&vgate, &["add", "-A"]);
    git(&vgate, &["commit", "-q", "-m", "vgate"]);

    let eq_ans = base.join("eq_ans.toml");
    fs::write(
        &eq_ans,
        r#"[answers]
package_name = "acme_tool"
repo_name = "acme-tool"
app_name = "acme_tool"
author = "Acme Author"
email = "acme@example.com"
owner = "acmelabs"
display_name = "Acme Tool"
"#,
    )
    .expect("eq ans");
    let vg_out = run_in_process(
        &base,
        &[
            "rebrand",
            "--target",
            &vgate.to_string_lossy(),
            "--config",
            &eq_ans.to_string_lossy(),
            "--force",
        ],
    );
    assert_eq!(
        vg_out.exit,
        Exit::Runtime,
        "stdout:\n{}\nstderr:\n{}",
        vg_out.stdout,
        vg_out.stderr
    );
    assert!(vg_out.stderr.contains("nothing written"));
    assert!(vgate.join("press/press-receipt.toml").exists());

    let other_ans = base.join("other_ans.toml");
    write_answers_toml(&other_ans, "display_name = \"Acme Tool\"\n");
    let forced = run_in_process(
        &base,
        &[
            "rebrand",
            "--target",
            &vgate.to_string_lossy(),
            "--config",
            &other_ans.to_string_lossy(),
            "--force",
        ],
    );
    assert_eq!(forced.exit, Exit::Success, "stderr: {}", forced.stderr);
    assert!(forced.stdout.contains("prior receipt invalidated"));
    assert!(
        forced
            .stdout
            .contains("Kept names (keep_names): demo_widget_kept")
    );
}

#[test]
fn verify_covers_content_findings_sibling_guidance_ignores_exempt_and_partial_absent() {
    let (_td, base) = canonical_tempdir();

    // 1. Real content finding with sibling_guidance, real matching [[verify.ignore]] hitting
    //    source_line + splitlines_py, verify_exempt human output, ignored language, stale keep_name.
    let repo = make_python_template(&base, "ver_rich");
    fs::write(repo.join("package.json"), r#"{"name": "unrelated"}"#).expect("pkg");
    create_symlink("README.md", &repo.join("README_LINK.md"), false).expect("sym");
    fs::create_dir(repo.join("vendored")).expect("vendored");
    fs::write(
        repo.join("vendored/notes.txt"),
        "header\r\nmy demolabs-sibling token\nmy demolabs ignored line\rtrailing",
    )
    .expect("notes");
    fs::write(repo.join("gen.lock"), "locked\n").expect("lock");
    let noop_cmd = shell_cmd_toml("true", "exit /b 0");
    fs::write(
        repo.join("press/press-rules.toml"),
        format!(
            r#"
[rules]
languages = ["python"]
keep_names = ["demo_widget_stale"]
extra_exclude_files = ["gen.lock"]
extra_exclude_dirs = ["vendored"]

[[regenerate]]
file = "gen.lock"
command = {noop_cmd}
verify_exempt = true
reason = "generated externally"

[[verify.ignore]]
field = "owner"
file = "vendored/notes.txt"
anchor = "ignored line"
reason = "intentional anchor"
"#
        ),
    )
    .expect("rules");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "rich verify"]);

    let out = run_in_process(&base, &["verify", "--target", &repo.to_string_lossy()]);
    assert_eq!(out.exit, Exit::Runtime);
    assert!(out.stdout.contains("not verified (exempt): gen.lock"));
    assert!(out.stderr.contains("verify FAILED"));
    assert!(out.stderr.contains("demolabs"));
    // Line 3 was suppressed by [[verify.ignore]], so NO stale ignore!
    assert!(!out.stderr.contains("stale ignore"));

    // Now ignore line 2 as well -> clean human verify WITH exemptions listed above!
    fs::write(
        repo.join("press/press-rules.toml"),
        format!(
            r#"
[rules]
languages = ["python"]
extra_exclude_files = ["gen.lock"]
extra_exclude_dirs = ["vendored"]

[[regenerate]]
file = "gen.lock"
command = {noop_cmd}
verify_exempt = true
reason = "generated externally"

[[verify.ignore]]
field = "owner"
file = "vendored/notes.txt"
anchor = "ignored line"
reason = "intentional anchor"

[[verify.ignore]]
field = "owner"
file = "vendored/notes.txt"
anchor = "demolabs-sibling"
reason = "intentional sibling"
"#
        ),
    )
    .expect("rules clean");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "clean exempt"]);
    let ok_ex = run_in_process(&base, &["verify", "--target", &repo.to_string_lossy()]);
    assert_eq!(ok_ex.exit, Exit::Success, "stderr: {}", ok_ex.stderr);
    assert!(ok_ex.stdout.contains("not verified (exempt): gen.lock"));
    assert!(ok_ex.stdout.contains("exemptions listed above"));

    // 2. Partially absent undiscoverable field (origin discovers owner/repo_name, app_name absent).
    let partial = base.join("ver_partial");
    init_repo(&partial);
    git(
        &partial,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/demolabs/demo-widget.git",
        ],
    );
    write_source_toml(&partial, "");
    fs::write(partial.join("README.md"), "demo_widget only\n").expect("readme");
    git(&partial, &["add", "-A"]);
    git(&partial, &["commit", "-q", "-m", "partial"]);
    let part_out = run_in_process(&base, &["verify", "--target", &partial.to_string_lossy()]);
    assert_eq!(part_out.exit, Exit::Usage);
    assert!(part_out.stderr.contains("undiscoverable and absent"));

    // 3. Malformed press-source.toml and malformed press-rules.toml -> exit 2.
    fs::write(partial.join("press/press-source.toml"), "not valid = [toml").expect("bad src");
    let bad_src = run_in_process(&base, &["verify", "--target", &partial.to_string_lossy()]);
    assert_eq!(bad_src.exit, Exit::Usage);
    assert!(bad_src.stderr.contains("cannot load source-config"));

    write_source_toml(&partial, "");
    fs::write(partial.join("press/press-rules.toml"), "invalid = [toml").expect("bad rules");
    let bad_rules = run_in_process(&base, &["verify", "--target", &partial.to_string_lossy()]);
    assert_eq!(bad_rules.exit, Exit::Usage);
    assert!(bad_rules.stderr.contains("preflight failed"));
}

#[test]
fn clean_covers_missing_source_non_dir_ancestor_ignored_ancestor_and_control_overlap() {
    let (_td, base) = canonical_tempdir();
    let repo = make_python_template(&base, "clean_edges");

    // 1. Missing press-source.toml -> exit 2.
    fs::write(
        repo.join("press/press-rules.toml"),
        "[[clean]]\npaths = [\"tmp_out\"]\n",
    )
    .expect("rules");
    fs::remove_file(repo.join("press/press-source.toml")).expect("rm src");
    let no_src = run_in_process(&base, &["clean", "--target", &repo.to_string_lossy()]);
    assert_eq!(no_src.exit, Exit::Usage);
    assert!(no_src.stderr.contains("required to render"));
    write_source_toml(&repo, "display_name = \"Demo Widget\"\n");

    // 2. Non-directory ancestor (`README.md/sub`) -> exit 2.
    fs::write(
        repo.join("press/press-rules.toml"),
        "[[clean]]\npaths = [\"README.md/sub\"]\n",
    )
    .expect("rules");
    let nondir = run_in_process(&base, &["clean", "--target", &repo.to_string_lossy()]);
    assert_eq!(nondir.exit, Exit::Usage);
    assert!(nondir.stderr.contains("non-directory [[clean]] ancestor"));

    // 3. Ignored proper ancestor of [[clean]] directory -> exit 2.
    fs::write(repo.join(".gitignore"), "outer_ign/\n").expect("gi");
    fs::create_dir_all(repo.join("outer_ign/inner")).expect("mk");
    fs::write(
        repo.join("press/press-rules.toml"),
        "[[clean]]\npaths = [\"outer_ign/inner\"]\n",
    )
    .expect("rules");
    git(&repo, &["add", ".gitignore", "press/press-rules.toml"]);
    git(&repo, &["commit", "-q", "-m", "ignored ancestor"]);
    let ignored_ancestor = run_in_process(&base, &["clean", "--target", &repo.to_string_lossy()]);
    assert_eq!(ignored_ancestor.exit, Exit::Usage);
    assert!(ignored_ancestor.stderr.contains("ignored proper ancestor"));

    // 4. Press-owned control file ignored & overlapped by [[clean]] path -> exit 2.
    fs::write(repo.join(".gitignore"), "press/press-receipt.toml\n").expect("gi2");
    fs::write(repo.join("press/press-receipt.toml"), "[press]\n").expect("rcpt");
    fs::write(
        repo.join("press/press-rules.toml"),
        "[[clean]]\npaths = [\"press\"]\n",
    )
    .expect("rules");
    let ctrl_ov = run_in_process(&base, &["clean", "--target", &repo.to_string_lossy()]);
    assert_eq!(ctrl_ov.exit, Exit::Usage);
    assert!(ctrl_ov.stderr.contains("press-owned control file"));
}
