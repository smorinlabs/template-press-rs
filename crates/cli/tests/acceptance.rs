//! Offline end-to-end acceptance matrix ported from `template-press/tests/rebrand/test_matrix.py`
//! and `test_cargo_acceptance.py` (R1a, R1b, R2 Cargo workspace + `[[cargo_split]]`, R3 self-press).
//!
//! Every fixture is hermetic and network-free so the suite runs reliably in CI without
//! crates.io, PyPI, or npm access.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;
use tempfile::TempDir;
use template_press::{git_hardening_args, resolve_target_path, scrubbed_git_env};
use template_press_cli::{CliRuntime, Exit, MapEnv, execute_cli};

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

fn init_repo(dir: &Path, origin_owner: &str, origin_repo: &str) {
    fs::create_dir_all(dir).expect("mkdir");
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "user.name", "Test"]);
    git(dir, &["config", "user.email", "test@example.com"]);
    git(
        dir,
        &[
            "remote",
            "add",
            "origin",
            &format!("https://github.com/{origin_owner}/{origin_repo}.git"),
        ],
    );
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("mkdir parent");
    }
    fs::write(path, content).expect("write file");
}

fn commit_all(repo: &Path, msg: &str) {
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", msg]);
}

/// R1a: undeclared default-excluded files (`uv.lock`, `bun.lock`, `CHANGELOG.md`) are refused
/// loudly at exit 2 with nothing written to the target tree.
#[test]
fn acceptance_r1a_undeclared_excluded_files_refused_with_nothing_written() {
    let (_td, base) = canonical_tempdir();
    let repo = base.join("r1a_repo");
    init_repo(&repo, "demolabs", "demo-widget");

    write_file(
        &repo.join("pyproject.toml"),
        r#"[project]
name = "demo-widget"
authors = [{ name = "Demo Author", email = "demo@example.com" }]

[project.scripts]
dw = "demo_widget.cli:main"
"#,
    );
    write_file(
        &repo.join("src/demo_widget/__init__.py"),
        "\"\"\"Demo Widget.\"\"\"\nAPP = 'dw'\n",
    );
    write_file(&repo.join("uv.lock"), "name = \"demo-widget\"\n");
    write_file(&repo.join("bun.lock"), "{ \"name\": \"demo-widget\" }\n");
    write_file(&repo.join("CHANGELOG.md"), "# Demo Widget 0.1.0\n");
    write_file(
        &repo.join("press/press-source.toml"),
        r#"[identity]
package_name = "demo_widget"
repo_name = "demo-widget"
app_name = "dw"
author = "Demo Author"
email = "demo@example.com"
owner = "demolabs"
display_name = "Demo Widget"
"#,
    );
    commit_all(&repo, "init r1a");

    let answers = base.join("r1a_answers.toml");
    write_file(
        &answers,
        r#"[answers]
package_name = "acme_tool"
repo_name = "acme-tool"
app_name = "at"
author = "Acme Author"
email = "acme@example.com"
owner = "acmelabs"
display_name = "Acme Tool"
"#,
    );

    let out = run_press(
        &base,
        &[
            "rebrand",
            "--target",
            &repo.to_string_lossy(),
            "--config",
            &answers.to_string_lossy(),
        ],
    );
    assert_eq!(out.exit, Exit::Usage, "stderr:\n{}", out.stderr);
    assert!(out.stderr.contains("uv.lock"), "stderr:\n{}", out.stderr);
    assert!(out.stderr.contains("bun.lock"), "stderr:\n{}", out.stderr);
    assert!(
        out.stderr.contains("CHANGELOG.md"),
        "stderr:\n{}",
        out.stderr
    );
    // Target must remain completely untouched.
    assert!(repo.join("src/demo_widget/__init__.py").is_file());
    assert!(!repo.join("src/acme_tool").exists());
    assert!(!repo.join("press/press-receipt.toml").exists());
}

/// R1b: full declared pipeline (`[[reset]]`, `[[remove]]` file + dir, `[[edit]]`, `[[regenerate]]`,
/// `[[clean]]`) presses cleanly, updates `press-source.toml`, writes `press-receipt.toml`,
/// passes `press verify --json`, and previews `press clean --show`.
#[test]
fn acceptance_r1b_full_declared_pipeline_presses_verifies_and_cleans() {
    let (_td, base) = canonical_tempdir();
    let repo = base.join("r1b_repo");
    init_repo(&repo, "demolabs", "demo-widget");

    write_file(
        &repo.join("pyproject.toml"),
        r#"[project]
name = "demo-widget"
authors = [{ name = "Demo Author", email = "demo@example.com" }]

[project.scripts]
dw = "demo_widget.cli:main"
"#,
    );
    write_file(
        &repo.join("src/demo_widget/__init__.py"),
        "\"\"\"Demo Widget.\"\"\"\nAPP = 'dw'\nKEEP = 'demo_widget_keep'\n",
    );
    write_file(
        &repo.join("README.md"),
        "# Demo Widget\n\nhttps://github.com/demolabs/demo-widget\nCLI: dw\nPREFIX_dw\n",
    );
    write_file(&repo.join("CHANGELOG.md"), "# Demo Widget history\n");
    write_file(&repo.join("TEMPLATE_CHECKLIST.md"), "remove me\n");
    write_file(&repo.join("template_docs/guide.md"), "old template doc\n");
    write_file(&repo.join("version.txt"), "0.0.1\n");
    write_file(&repo.join("uv.lock"), "old demolabs lock\n");
    write_file(&repo.join(".gitignore"), "dist_cache/\n");
    write_file(
        &repo.join("press/press-source.toml"),
        r#"[identity]
package_name = "demo_widget"
repo_name = "demo-widget"
app_name = "dw"
author = "Demo Author"
email = "demo@example.com"
owner = "demolabs"
display_name = "Demo Widget"
"#,
    );
    let edit_cmd = if cfg!(windows) {
        r#"["cmd", "/C", "echo 0.1.0>version.txt"]"#
    } else {
        r#"["sh", "-c", "printf '0.1.0\\n' > version.txt"]"#
    };
    let regen_cmd = if cfg!(windows) {
        r#"["cmd", "/C", "echo name = acme-tool>uv.lock"]"#
    } else {
        r#"["sh", "-c", "printf 'name = acme-tool\\n' > uv.lock"]"#
    };
    write_file(
        &repo.join("press/press-rules.toml"),
        &format!(
            r##"[rules]
keep_names = ["demo_widget_keep"]

[[replace]]
pattern = "PREFIX_{{app_name}}"
reason = "rewrite custom prefix"

[[reset]]
file = "CHANGELOG.md"
stub = "# Changelog\n\n## Unreleased\n"

[[remove]]
file = "TEMPLATE_CHECKLIST.md"
reason = "template checklist"

[[remove]]
dir = "template_docs"
reason = "template-only docs"

[[edit]]
file = "version.txt"
command = {edit_cmd}
expect = "0.1.0"

[[regenerate]]
file = "uv.lock"
command = {regen_cmd}
verify_exempt = true
reason = "lockfile rebuilt at press time"

[[clean]]
paths = ["dist_cache"]
"##
        ),
    );
    commit_all(&repo, "init r1b");

    // Pre-press verify must pass on the template itself.
    let pre_ver = run_press(
        &base,
        &["verify", "--target", &repo.to_string_lossy(), "--json"],
    );
    assert_eq!(pre_ver.exit, Exit::Success, "stderr:\n{}", pre_ver.stderr);
    let pre_json: Value = serde_json::from_str(pre_ver.stdout.trim()).expect("pre json");
    assert_eq!(pre_json["verified"], Value::Bool(true));

    // Press toward destination identity (origin already points at destination, like GitHub template).
    git(
        &repo,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/acmelabs/acme-tool.git",
        ],
    );
    let answers = base.join("r1b_answers.toml");
    write_file(
        &answers,
        r#"[answers]
package_name = "acme_tool"
repo_name = "acme-tool"
app_name = "at"
author = "Acme Author"
email = "acme@example.com"
owner = "acmelabs"
display_name = "Acme Tool"
"#,
    );
    let press_out = run_press(
        &base,
        &[
            "rebrand",
            "--target",
            &repo.to_string_lossy(),
            "--config",
            &answers.to_string_lossy(),
            "--keep-press",
        ],
    );
    assert_eq!(
        press_out.exit,
        Exit::Success,
        "stdout:\n{}\nstderr:\n{}",
        press_out.stdout,
        press_out.stderr
    );
    assert!(repo.join("src/acme_tool/__init__.py").is_file());
    assert!(!repo.join("src/demo_widget").exists());
    assert!(!repo.join("TEMPLATE_CHECKLIST.md").exists());
    assert!(!repo.join("template_docs").exists());
    assert_eq!(
        fs::read_to_string(repo.join("CHANGELOG.md")).expect("cl"),
        "# Changelog\n\n## Unreleased\n"
    );
    assert_eq!(
        fs::read_to_string(repo.join("version.txt"))
            .expect("ver")
            .replace("\r\n", "\n"),
        "0.1.0\n"
    );
    assert_eq!(
        fs::read_to_string(repo.join("uv.lock"))
            .expect("lock")
            .replace("\r\n", "\n"),
        "name = acme-tool\n"
    );
    let readme = fs::read_to_string(repo.join("README.md")).expect("readme");
    assert!(readme.contains("# Acme Tool"));
    assert!(readme.contains("PREFIX_at"));
    assert!(repo.join("press/press-receipt.toml").is_file());

    // Post-press commit + `press verify --json` passes cleanly!
    commit_all(&repo, "pressed");
    let post_ver = run_press(
        &base,
        &["verify", "--target", &repo.to_string_lossy(), "--json"],
    );
    assert_eq!(post_ver.exit, Exit::Success, "stderr:\n{}", post_ver.stderr);
    let post_json: Value = serde_json::from_str(post_ver.stdout.trim()).expect("post json");
    assert_eq!(post_json["verified"], Value::Bool(true));

    // `press clean --show` previews the ignored cache dir without deleting it.
    write_file(&repo.join("dist_cache/artifact.bin"), "cached");
    let clean_show = run_press(
        &base,
        &["clean", "--target", &repo.to_string_lossy(), "--show"],
    );
    assert_eq!(
        clean_show.exit,
        Exit::Success,
        "stderr:\n{}",
        clean_show.stderr
    );
    assert!(clean_show.stdout.contains("preview:"));
    assert!(repo.join("dist_cache/artifact.bin").is_file());
}

/// R2: Offline multi-crate Cargo workspace with `[identity.cargo_names]` and `[[cargo_split]]`
/// (hyphen-free source crate -> hyphenated destination crate) presses cleanly, passes
/// `press verify`, and passes offline `cargo test --offline`!
#[test]
fn acceptance_r2_cargo_workspace_with_cargo_split_builds_tests_and_verifies_offline() {
    let (_td, base) = canonical_tempdir();
    let repo = base.join("r2_cargo");
    init_repo(&repo, "demolabs", "demowidget");

    write_file(
        &repo.join("Cargo.toml"),
        r#"[workspace]
members = [".", "crates/core"]
resolver = "2"

[package]
name = "demowidget"
version = "0.1.0"
edition = "2021"
authors = ["Demo Author <demo@example.com>"]
repository = "https://github.com/demolabs/demowidget"

[dependencies]
demowidget-core = { path = "crates/core" }
"#,
    );
    write_file(
        &repo.join("crates/core/Cargo.toml"),
        r#"[package]
name = "demowidget-core"
version = "0.1.0"
edition = "2021"
"#,
    );
    write_file(
        &repo.join("crates/core/src/lib.rs"),
        r#"pub const BANNER: &str = "Demo Widget";
pub fn greet() -> &'static str {
    "dw"
}
"#,
    );
    write_file(
        &repo.join("src/lib.rs"),
        r#"pub use demowidget_core::{BANNER, greet};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crate_links_cleanly() {
        assert!(!BANNER.is_empty());
        assert!(!greet().is_empty());
    }
}
"#,
    );
    write_file(
        &repo.join("docs/usage.md"),
        "# Demo Widget\n\nInstall `demowidget` from https://github.com/demolabs/demowidget.\nCLI: `dw`\n",
    );
    write_file(
        &repo.join("press/press-source.toml"),
        r#"[identity]
package_name = "demowidget"
repo_name = "demowidget"
app_name = "dw"
author = "Demo Author"
email = "demo@example.com"
owner = "demolabs"
display_name = "Demo Widget"

[identity.cargo_names]
root = "demowidget"
core = "demowidget-core"
"#,
    );
    write_file(
        &repo.join("press/press-rules.toml"),
        r#"[[cargo_split]]
role = "root"
package_files = ["docs/usage.md"]
"#,
    );
    commit_all(&repo, "init r2 cargo");

    // Pre-press verify passes.
    let pre = run_press(&base, &["verify", "--target", &repo.to_string_lossy()]);
    assert_eq!(pre.exit, Exit::Success, "stderr:\n{}", pre.stderr);

    // Rebrand hyphen-free `demowidget` -> hyphenated `acme-tool` (`acme_tool` ident).
    let answers = base.join("r2_answers.toml");
    write_file(
        &answers,
        r#"[answers]
package_name = "acme_tool"
repo_name = "acme-tool"
app_name = "at"
author = "Acme Author"
email = "acme@example.com"
owner = "acmelabs"
display_name = "Acme Tool"

[answers.cargo_names]
root = "acme-tool"
core = "acme-tool-core"
"#,
    );
    git(
        &repo,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/acmelabs/acme-tool.git",
        ],
    );
    let pressed = run_press(
        &base,
        &[
            "rebrand",
            "--target",
            &repo.to_string_lossy(),
            "--config",
            &answers.to_string_lossy(),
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

    let root_toml = fs::read_to_string(repo.join("Cargo.toml")).expect("root toml");
    assert!(root_toml.contains("name = \"acme-tool\""));
    assert!(root_toml.contains("acme-tool-core = { path = \"crates/core\" }"));
    let lib_rs = fs::read_to_string(repo.join("src/lib.rs")).expect("lib.rs");
    assert!(lib_rs.contains("pub use acme_tool_core::{BANNER, greet};"));
    let usage = fs::read_to_string(repo.join("docs/usage.md")).expect("usage");
    assert!(usage.contains("Install `acme-tool`"));

    // Verify pressed workspace compiles and passes `cargo test --offline` with zero network!
    let cargo_out = Command::new("cargo")
        .current_dir(&repo)
        .args(["test", "--workspace", "--offline"])
        .output()
        .expect("spawn cargo test");
    assert!(
        cargo_out.status.success(),
        "cargo test --offline failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&cargo_out.stdout),
        String::from_utf8_lossy(&cargo_out.stderr)
    );

    // Clean out target/ (untracked) or gitignore it before post-press verify.
    write_file(&repo.join(".gitignore"), "/target\nCargo.lock\n");
    commit_all(&repo, "pressed cargo workspace");
    let post = run_press(&base, &["verify", "--target", &repo.to_string_lossy()]);
    assert_eq!(post.exit, Exit::Success, "stderr:\n{}", post.stderr);
}

/// R3: Self-press of a repo carrying `press-source.toml`, `press-rules.toml` with platform
/// selection, `[[remove]]` dir, `[[clean]]`, and `press-receipt.toml` re-press with `--force`.
#[test]
fn acceptance_r3_self_press_with_platform_rules_and_force_repress() {
    let (_td, base) = canonical_tempdir();
    let repo = base.join("r3_self");
    init_repo(&repo, "demolabs", "demo-press");

    write_file(
        &repo.join("package.json"),
        r#"{
  "name": "@demolabs/demo-press",
  "author": "Demo Author <demo@example.com>",
  "bin": { "dp": "bin/dp.js" },
  "repository": "https://github.com/demolabs/demo-press.git"
}
"#,
    );
    write_file(
        &repo.join("bin/dp.js"),
        "console.log('@demolabs/demo-press', 'dp', 'Demo Press');\n",
    );
    write_file(&repo.join("docs/internal/notes.md"), "internal template\n");
    write_file(
        &repo.join("press/press-source.toml"),
        r#"[identity]
package_name = "demo_press"
repo_name = "demo-press"
app_name = "dp"
author = "Demo Author"
email = "demo@example.com"
owner = "demolabs"
display_name = "Demo Press"
npm_name = "@demolabs/demo-press"
cli_name = "dp"
"#,
    );
    write_file(
        &repo.join("press/press-rules.toml"),
        r#"[[remove]]
dir = "docs/internal"
reason = "template internals"
platforms = ["linux", "darwin", "win32"]

[[clean]]
paths = [".cache_out"]
"#,
    );
    commit_all(&repo, "init r3");

    // 1st press: demo-press -> beta-press.
    let ans1 = base.join("ans1.toml");
    write_file(
        &ans1,
        r#"[answers]
package_name = "beta_press"
repo_name = "beta-press"
app_name = "bp"
author = "Beta Author"
email = "beta@example.com"
owner = "betalabs"
display_name = "Beta Press"
npm_name = "@betalabs/beta-press"
cli_name = "bp"
"#,
    );
    git(
        &repo,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/betalabs/beta-press.git",
        ],
    );
    let p1 = run_press(
        &base,
        &[
            "rebrand",
            "--target",
            &repo.to_string_lossy(),
            "--config",
            &ans1.to_string_lossy(),
            "--keep-press",
        ],
    );
    assert_eq!(p1.exit, Exit::Success, "stderr:\n{}", p1.stderr);
    assert!(repo.join("bin/bp.js").is_file());
    assert!(!repo.join("docs/internal").exists());
    commit_all(&repo, "first press");

    let v1 = run_press(&base, &["verify", "--target", &repo.to_string_lossy()]);
    assert_eq!(v1.exit, Exit::Success, "stderr:\n{}", v1.stderr);

    // 2nd press (--force): beta-press -> gamma-press (retains prior removal history cleanly!).
    let ans2 = base.join("ans2.toml");
    write_file(
        &ans2,
        r#"[answers]
package_name = "gamma_press"
repo_name = "gamma-press"
app_name = "gp"
author = "Gamma Author"
email = "gamma@example.com"
owner = "gammalabs"
display_name = "Gamma Press"
npm_name = "@gammalabs/gamma-press"
cli_name = "gp"
"#,
    );
    git(
        &repo,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/gammalabs/gamma-press.git",
        ],
    );
    let p2 = run_press(
        &base,
        &[
            "rebrand",
            "--target",
            &repo.to_string_lossy(),
            "--config",
            &ans2.to_string_lossy(),
            "--force",
            "--keep-press",
        ],
    );
    assert_eq!(
        p2.exit,
        Exit::Success,
        "stdout:\n{}\nstderr:\n{}",
        p2.stdout,
        p2.stderr
    );
    assert!(repo.join("bin/gp.js").is_file());
    commit_all(&repo, "second press");

    let v2 = run_press(&base, &["verify", "--target", &repo.to_string_lossy()]);
    assert_eq!(v2.exit, Exit::Success, "stderr:\n{}", v2.stderr);
}

/// Multi-file (>64 files) rebrand + verify exercising parallel `std::thread::scope` fan-out
/// across `sandbox`, `engine`, `inventory`, and `verifier` with deterministic results.
#[test]
fn acceptance_parallel_multi_file_rebrand_and_verify_deterministic() {
    let (_td, base) = canonical_tempdir();
    let repo = base.join("parallel_repo");
    init_repo(&repo, "demolabs", "demo-widget");

    write_file(
        &repo.join("pyproject.toml"),
        r#"[project]
name = "demo-widget"
authors = [{ name = "Demo Author", email = "demo@example.com" }]

[project.scripts]
dw = "demo_widget.cli:main"
"#,
    );
    write_file(
        &repo.join("src/demo_widget/__init__.py"),
        "\"\"\"Demo Widget.\"\"\"\nAPP = 'dw'\n",
    );
    for i in 0..72 {
        let body = if i % 2 == 0 {
            format!("# Demo Widget module {i}\nVALUE = 'demo_widget:{i}'\n")
        } else {
            format!("# Neutral helper {i}\nX = {i}\n")
        };
        write_file(
            &repo.join(format!("src/demo_widget/g{}/m{i:02}.py", i / 12)),
            &body,
        );
    }
    write_file(
        &repo.join("press/press-source.toml"),
        r#"[identity]
package_name = "demo_widget"
repo_name = "demo-widget"
app_name = "dw"
author = "Demo Author"
email = "demo@example.com"
owner = "demolabs"
display_name = "Demo Widget"
"#,
    );
    commit_all(&repo, "init parallel repo");

    // Pre-press verify exercises parallel sandbox copy, build_plan, apply, and verifier::scan!
    let pre = run_press(
        &base,
        &["verify", "--target", &repo.to_string_lossy(), "--json"],
    );
    assert_eq!(pre.exit, Exit::Success, "stderr:\n{}", pre.stderr);
    let pre_json: Value = serde_json::from_str(pre.stdout.trim()).expect("pre json");
    assert_eq!(pre_json["verified"], Value::Bool(true));

    // Real rebrand + post-press verify.
    let answers = base.join("parallel_answers.toml");
    write_file(
        &answers,
        r#"[answers]
package_name = "acme_tool"
repo_name = "acme-tool"
app_name = "at"
author = "Acme Author"
email = "acme@example.com"
owner = "acmelabs"
display_name = "Acme Tool"
"#,
    );
    git(
        &repo,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/acmelabs/acme-tool.git",
        ],
    );
    let press_out = run_press(
        &base,
        &[
            "rebrand",
            "--target",
            &repo.to_string_lossy(),
            "--config",
            &answers.to_string_lossy(),
        ],
    );
    assert_eq!(
        press_out.exit,
        Exit::Success,
        "stdout:\n{}\nstderr:\n{}",
        press_out.stdout,
        press_out.stderr
    );
    assert!(repo.join("src/acme_tool/g5/m71.py").is_file());
    let m0 = fs::read_to_string(repo.join("src/acme_tool/g0/m00.py")).expect("m00");
    assert!(m0.contains("Acme Tool"));
    assert!(m0.contains("acme_tool:0"));

    commit_all(&repo, "pressed parallel");
    let post = run_press(
        &base,
        &["verify", "--target", &repo.to_string_lossy(), "--json"],
    );
    assert_eq!(post.exit, Exit::Success, "stderr:\n{}", post.stderr);
    let post_json: Value = serde_json::from_str(post.stdout.trim()).expect("post json");
    assert_eq!(post_json["verified"], Value::Bool(true));
}

/// Differential fixtures from the Python reference at 96087a2. Success must
/// leave a receipt and a usable Cargo manifest. Rejection must be write-free.
fn reference_fixture(name: &str) -> (TempDir, PathBuf, PathBuf, u64) {
    let cases: Value =
        serde_json::from_str(include_str!("fixtures/python_main.json")).expect("fixtures");
    let case = &cases[name];
    let (td, base) = canonical_tempdir();
    let repo = base.join("fixture");
    let (owner, project) = case["origin"]
        .as_str()
        .expect("origin")
        .trim_start_matches("https://github.com/")
        .trim_end_matches(".git")
        .split_once('/')
        .expect("project");
    init_repo(&repo, owner, project);
    for (path, contents) in case["files"].as_object().expect("files") {
        write_file(&repo.join(path), contents.as_str().expect("text"));
    }
    commit_all(&repo, "seed fixture");
    write_file(
        &base.join("answers.toml"),
        case["answers"].as_str().expect("answers"),
    );
    (td, base, repo, case["expected"].as_u64().expect("status"))
}

fn python_main_case(name: &str) {
    let (_td, base, repo, expected) = reference_fixture(name);
    let out = run_press(
        &base,
        &["rebrand", "--target", "fixture", "--config", "answers.toml"],
    );
    assert_eq!(
        u64::from(out.exit.code()),
        expected,
        "{name}: {} {}",
        out.stdout,
        out.stderr
    );
    assert_eq!(
        repo.join("press/press-receipt.toml").is_file(),
        expected == 0,
        "receipt must match success for {name}"
    );
    if expected != 0 {
        let status = Command::new("git")
            .current_dir(&repo)
            .args(["status", "--porcelain", "-uall"])
            .output()
            .expect("git status");
        assert!(
            status.status.success() && status.stdout.is_empty(),
            "{name}: {status:?}"
        );
    }
    if repo.join("Cargo.toml").exists() {
        let metadata = Command::new("cargo")
            .current_dir(&repo)
            .args([
                "metadata",
                "--format-version",
                "1",
                "--no-deps",
                "--offline",
            ])
            .output()
            .expect("cargo");
        assert!(
            metadata.status.success(),
            "{}",
            String::from_utf8_lossy(&metadata.stderr)
        );
    }
    if name == "declared" {
        assert!(
            fs::read_to_string(repo.join("src/zeta_tool/config.py"))
                .expect("config")
                .contains("class ZetaToolConfig:"),
            "expected the display name inside the class to be rewritten"
        );
    }
}

#[test]
fn python_main_conventional_cargo_root_rename_is_refused() {
    python_main_case("full-main");
}
#[test]
fn python_main_inferred_target_two_candidate_collision_is_refused() {
    python_main_case("full-bin_file_onto_dir");
}
#[test]
fn python_main_explicit_path_presses() {
    python_main_case("full-explicit");
}

#[test]
fn missing_app_name_after_cargo_rename_withholds_receipt() {
    let (_td, base, repo, _) = reference_fixture("full-explicit");
    write_file(&repo.join("README.md"), "# main-repo\n");
    commit_all(&repo, "omit application name");
    let out = run_press(
        &base,
        &["rebrand", "--target", "fixture", "--config", "answers.toml"],
    );
    assert_eq!(out.exit, Exit::Runtime, "{} {}", out.stdout, out.stderr);
    assert!(
        out.stderr.contains("undiscoverable and absent"),
        "{}",
        out.stderr
    );
    assert!(out.stderr.contains("nothing written"), "{}", out.stderr);
    assert!(!repo.join("src/zeta.rs").exists());
    assert!(!repo.join("press/press-receipt.toml").exists());
}

#[test]
fn python_main_tracked_python_baml_client_at_root_refused() {
    python_main_case("baml-python");
}
#[test]
fn python_main_tracked_ts_baml_client_at_root_refused() {
    python_main_case("baml-node");
}
#[test]
fn python_main_glued_display_name_refused_before_writes() {
    python_main_case("glued");
}
#[test]
fn python_main_display_name_pascal_rewrites() {
    python_main_case("declared");
}
#[test]
fn python_main_clean_target() {
    python_main_case("clean");
}

#[cfg(unix)]
fn generated_fixture(script: &str) -> (TempDir, PathBuf, PathBuf) {
    let (td, base, repo, _) = reference_fixture("clean");
    let rules = format!(
        r#"[[regenerate]]
dir = "src/{{package_name}}/baml_client"
command = ["sh", "-c", {script:?}]
verify_exempt = true
reason = "rebuilt from BAML"
"#
    );
    write_file(&repo.join("press/press-rules.toml"), &rules);
    write_file(
        &repo.join("src/acme_widget/baml_client/inlinedbaml.py"),
        "class AcmeWidgetConfig: pass\n",
    );
    commit_all(&repo, "declare generated client");
    (td, base, repo)
}

#[cfg(unix)]
#[test]
fn directory_regeneration_replaces_stale_files_and_records_both_paths() {
    let (_td, base, repo) = generated_fixture(
        "mkdir -p src/zeta_tool/baml_client && echo zeta_tool > src/zeta_tool/baml_client/fresh.py",
    );
    let pre = run_press(&base, &["verify", "--target", "fixture", "--json"]);
    assert_eq!(pre.exit, Exit::Success, "{} {}", pre.stdout, pre.stderr);
    let data: Value = serde_json::from_str(&pre.stdout).expect("verification json");
    assert_eq!(
        data["exempt"][0]["dir"], "src/acme_widget/baml_client",
        "source exemption"
    );
    let out = run_press(
        &base,
        &["rebrand", "--target", "fixture", "--config", "answers.toml"],
    );
    assert_eq!(out.exit, Exit::Success, "{} {}", out.stdout, out.stderr);
    let dir = repo.join("src/zeta_tool/baml_client");
    assert!(
        !dir.join("inlinedbaml.py").exists(),
        "stale client must be gone"
    );
    assert_eq!(
        fs::read_to_string(dir.join("fresh.py")).expect("fresh output"),
        "zeta_tool\n",
        "generated body"
    );
    let receipt = fs::read_to_string(repo.join("press/press-receipt.toml")).expect("receipt");
    for expected in [
        "[[press.regenerate_dir]]",
        r#"dir = "src/zeta_tool/baml_client""#,
        r#"source_dir = "src/acme_widget/baml_client""#,
        "rebuilt from BAML",
    ] {
        assert!(receipt.contains(expected), "missing {expected} in receipt");
    }
}

#[cfg(unix)]
#[test]
fn directory_regeneration_protects_hidden_untracked_files() {
    let (_td, base, repo) = generated_fixture("exit 8");
    let file = repo.join("src/acme_widget/baml_client/untracked.py");
    write_file(&file, "local work\n");
    git(&repo, &["config", "status.showUntrackedFiles", "no"]);
    let out = run_press(
        &base,
        &[
            "rebrand",
            "--target",
            "fixture",
            "--config",
            "answers.toml",
            "--allow-dirty",
        ],
    );
    assert_eq!(out.exit, Exit::Usage, "{} {}", out.stdout, out.stderr);
    assert!(out.stderr.contains("untracked"), "{}", out.stderr);
    assert_eq!(
        fs::read_to_string(file).expect("preserved user file"),
        "local work\n",
        "untracked output must survive"
    );
    assert!(
        !repo.join("press/press-receipt.toml").exists(),
        "no receipt on preflight failure"
    );
}

#[cfg(unix)]
#[test]
fn directory_leak_blocks_receipt_even_when_exempt() {
    let (_td, base, repo) = generated_fixture(
        "mkdir -p src/zeta_tool/baml_client && echo acme_widget > src/zeta_tool/baml_client/leak.py",
    );
    let out = run_press(
        &base,
        &["rebrand", "--target", "fixture", "--config", "answers.toml"],
    );
    assert_eq!(out.exit, Exit::Runtime, "{} {}", out.stdout, out.stderr);
    assert!(out.stderr.contains("leak.py"), "{}", out.stderr);
    assert!(
        !repo.join("press/press-receipt.toml").exists(),
        "unverified output cannot earn a receipt"
    );
}

#[test]
fn package_placeholder_must_not_overlap_an_existing_writer() {
    let (_td, base, repo, _) = reference_fixture("clean");
    write_file(
        &repo.join("press/press-rules.toml"),
        r#"[[regenerate]]
dir = "src/{package_name}/generated"
command = ["git", "version"]
[[regenerate]]
dir = "src/acme_widget/generated/subdir"
command = ["git", "version"]
"#,
    );
    commit_all(&repo, "overlapping generated paths");
    let out = run_press(&base, &["check-tools", "--target", "fixture"]);
    assert_eq!(out.exit, Exit::Usage, "{} {}", out.stdout, out.stderr);
    assert!(out.stderr.contains("overlap"), "{}", out.stderr);
}

#[test]
fn destination_only_writer_overlap_is_rejected_before_rebranding() {
    let (_td, base, repo, _) = reference_fixture("clean");
    write_file(
        &repo.join("press/press-rules.toml"),
        r#"[[regenerate]]
dir = "generated/{package_name}"
command = ["git", "version"]
[[regenerate]]
dir = "generated/zeta_tool/cache"
command = ["git", "version"]
"#,
    );
    commit_all(&repo, "writers collide only for the new package name");
    let out = run_press(
        &base,
        &["rebrand", "--target", "fixture", "--config", "answers.toml"],
    );
    let status = Command::new("git")
        .current_dir(&repo)
        .args(["status", "--porcelain", "-uall"])
        .output()
        .expect("git status");
    assert!(
        status.status.success() && status.stdout.is_empty(),
        "destination conflict mutated the repository: {status:?}"
    );
    assert_eq!(out.exit, Exit::Usage, "{} {}", out.stdout, out.stderr);
    assert!(out.stderr.contains("overlap"), "{}", out.stderr);
    assert!(!repo.join("press/press-receipt.toml").exists());
}

#[test]
fn rust_workspace_with_named_program_and_removals_presses() {
    let (_td, base) = canonical_tempdir();
    let repo = base.join("repo");
    init_repo(&repo, "demo-org", "demo-widget");
    for (path, content) in [
        (
            "Cargo.toml",
            r#"[workspace]
resolver = "3"
members = ["crates/core", "crates/cli"]

[workspace.package]
authors = ["Demo Author <demo@example.com>"]
repository = "https://github.com/demo-org/demo-widget"
"#,
        ),
        (
            "crates/core/Cargo.toml",
            r#"[package]
name = "demo-widget-core"
version = "0.1.0"
authors.workspace = true

[dependencies]
serde = { version = "1" }
"#,
        ),
        (
            "crates/core/src/lib.rs",
            r#"pub fn f() {}
"#,
        ),
        (
            "crates/cli/Cargo.toml",
            r#"[package]
name = "demo-widget"
version = "0.1.0"
authors.workspace = true

[[bin]]
name = "dw"
path = "src/main.rs"

[dependencies]
demo-widget-core = { path = "../core" }
"#,
        ),
        (
            "crates/cli/src/main.rs",
            r#"fn main() { demo_widget_core::f(); }
"#,
        ),
        (
            "docs/internal/a.md",
            r#"demo-widget notes
"#,
        ),
        (
            "TEMPLATE.md",
            r#"old
"#,
        ),
        (
            "press/press-source.toml",
            r#"[identity]
package_name = "demo_widget"
repo_name = "demo-widget"
app_name = "dw"
author = "Demo Author"
email = "demo@example.com"
owner = "demo-org"

[identity.cargo_names]
core = "demo-widget-core"
cli = "demo-widget"
bin = "dw"
"#,
        ),
        (
            "press/press-rules.toml",
            r#"[[remove]]
file = "TEMPLATE.md"
reason = "template only"

[[remove]]
dir = "docs/internal"
reason = "template only"
"#,
        ),
    ] {
        write_file(&repo.join(path), content);
    }
    commit_all(&repo, "init");
    write_file(
        &base.join("answers.toml"),
        r#"[answers]
package_name = "acme_tool"
repo_name = "acme-tool"
app_name = "at"
author = "Acme Author"
email = "acme@example.com"
owner = "acmelabs"

[answers.cargo_names]
core = "acme-tool-core"
cli = "acme-tool"
bin = "at"
"#,
    );

    let args = ["rebrand", "--target", "repo", "--config", "answers.toml"];
    let run = run_press(&base, &args);
    assert_eq!(run.exit, Exit::Success, "{}{}", run.stdout, run.stderr);

    let read = |path: &str| fs::read_to_string(repo.join(path)).expect("read pressed file");
    let cli = read("crates/cli/Cargo.toml");
    assert!(cli.contains("name = \"acme-tool\""), "{cli}");
    assert!(cli.contains("name = \"at\""), "{cli}");
    assert!(cli.contains("acme-tool-core = { path"), "{cli}");
    let main = read("crates/cli/src/main.rs");
    assert!(main.contains("acme_tool_core::f()"), "{main}");
    let workspace = read("Cargo.toml");
    assert!(
        workspace.contains("Acme Author <acme@example.com>"),
        "{workspace}"
    );
    assert!(!repo.join("TEMPLATE.md").exists());
    assert!(!repo.join("docs/internal").exists());
}
