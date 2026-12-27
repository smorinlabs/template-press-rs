//! Contract tests for build output: `just build`, `just clean`, `just seed-target`, and the Git hooks.
//!
//! Unix only, because the recipes and their scripts need Bash and file locks.
#![cfg(unix)]

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Result<Self, String> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|err| format!("clock error: {err}"))?
            .as_nanos();
        let path = env::temp_dir().join(format!("{prefix}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&path)
            .map_err(|err| format!("failed to create temp dir {}: {err}", path.display()))?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn repo_root() -> PathBuf {
    // Prefer runtime CARGO_MANIFEST_DIR before compile-time env!("CARGO_MANIFEST_DIR"):
    // Blaze v2 normalizes compile-time manifest paths for cross-worktree cache sharing.
    if let Some(dir) = env::var_os("CARGO_MANIFEST_DIR") {
        let candidate = PathBuf::from(dir);
        if candidate.join("Cargo.toml").is_file() {
            return candidate;
        }
    }
    let compile_time = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if compile_time.join("Cargo.toml").is_file() {
        return compile_time;
    }
    env::current_dir().expect("resolve workspace root from cwd")
}

/// The `just` program itself. `just` on `PATH` can be a version manager's launcher, which stops
/// working when a test changes `HOME` or `PATH`.
fn find_just() -> PathBuf {
    let tmp = TempDir::new("press-find-just").expect("create temp dir");
    let justfile = tmp.path().join("justfile");
    fs::write(&justfile, "@path:\n    echo '{{just_executable()}}'\n").expect("write justfile");
    let path = run_ok(Command::new("just").arg("--justfile").arg(justfile));
    PathBuf::from(path.trim())
}

/// The Python program itself. `python3` on `PATH` can be a version manager's launcher, which stops
/// working when a test changes `HOME`.
fn find_python() -> PathBuf {
    let output = Command::new("python3")
        .args(["-c", "import sys; print(sys.executable)"])
        .output()
        .expect("python3 must be installed");
    assert!(output.status.success(), "python3 must run: {output:?}");
    PathBuf::from(String::from_utf8_lossy(&output.stdout).trim())
}

fn write_executable(path: &Path, body: &str) -> Result<(), String> {
    fs::write(path, body).map_err(|err| format!("write {}: {err}", path.display()))?;
    let mut perms = fs::metadata(path)
        .map_err(|err| format!("metadata {}: {err}", path.display()))?
        .permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms).map_err(|err| format!("chmod {}: {err}", path.display()))
}

/// A command that runs in `dir`, free of the settings that `just ci-local` and Git hooks export.
/// Without this, a test started from a Git hook would act on the real repository.
fn isolated_command(program: impl AsRef<OsStr>, dir: &Path) -> Command {
    let mut command = Command::new(program);
    command.current_dir(dir);
    for name in [
        "CARGO_TARGET_DIR",
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
    ] {
        command.env_remove(name);
    }
    command
}

/// Run a command to its end, require success, and return what it printed.
fn run_ok(command: &mut Command) -> String {
    let output = command.output().expect("command must start");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "{command:?} failed:\n{text}");
    text
}

fn git(dir: &Path, args: &[&str]) -> String {
    let identity = [
        "-c",
        "user.name=test",
        "-c",
        "user.email=test@example.invalid",
        "-c",
        "commit.gpgsign=false",
        "-c",
        "core.hooksPath=/dev/null",
    ];
    run_ok(isolated_command("git", dir).args(identity).args(args))
}

/// This repository's `Justfile`, run in another folder.
fn just_in(dir: &Path) -> Command {
    let just_bin = find_just();
    let mut command = isolated_command(just_bin, dir);
    command
        .arg("--justfile")
        .arg(repo_root().join("Justfile"))
        .arg("--working-directory")
        .arg(dir);
    command
}

/// A committed workspace with one package, `demo`, which depends on `outside`, a package that
/// isn't part of the workspace. Returns the workspace folder.
fn cleanup_workspace(tmp: &TempDir) -> PathBuf {
    let repo = tmp.path().join("repo");
    for dir in ["repo/src", "repo/scripts", "outside/src"] {
        fs::create_dir_all(tmp.path().join(dir)).expect("create fixture folder");
    }
    let write = |path: &str, text: &str| {
        fs::write(tmp.path().join(path), text).expect("write fixture file");
    };
    write(
        "outside/Cargo.toml",
        "[package]\nname = \"outside\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    );
    write("outside/src/lib.rs", "");
    write(
        "repo/Cargo.toml",
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n\
         [dependencies]\noutside = { path = \"../outside\" }\n\n[workspace]\n",
    );
    write("repo/src/main.rs", "fn main() {}\n");
    write("repo/.gitignore", "/target\n/started\n/go\n");
    for script in ["clean_target.py", "seed_target.py"] {
        fs::copy(
            repo_root().join("scripts").join(script),
            repo.join("scripts").join(script),
        )
        .expect("copy a build output script");
    }
    git(&repo, &["init", "--quiet"]);
    run_ok(&mut cargo_build(&repo));
    commit_all(&repo, "first");
    repo
}

fn cargo_build(repo: &Path) -> Command {
    let mut command = isolated_command(option_env!("CARGO").unwrap_or("cargo"), repo);
    command.args(["build", "--offline"]);
    command
}

/// Commit a build script that holds the build open until the test writes `go`, for 30 s at most.
/// Then start that build, and return once it is running.
fn start_held_build(repo: &Path) -> Child {
    fs::write(
        repo.join("build.rs"),
        "fn main() {\n    std::fs::write(\"started\", \"\").unwrap();\n    \
         for _ in 0..600 {\n        if std::path::Path::new(\"go\").exists() { return; }\n        \
         std::thread::sleep(std::time::Duration::from_millis(50));\n    }\n    \
         panic!(\"never released\");\n}\n",
    )
    .expect("write build script");
    commit_all(repo, "held build");

    let build = cargo_build(repo)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start cargo build");
    for _ in 0..400 {
        if repo.join("started").exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(repo.join("started").exists(), "the build must have started");
    build
}

fn commit_all(repo: &Path, message: &str) {
    git(repo, &["add", "--all"]);
    git(repo, &["commit", "--quiet", "--message", message]);
}

/// What the `post-merge` hook in `lefthook.yml` runs after a pull.
fn clean_after_move(repo: &Path, old: &str, new: &str) -> String {
    run_ok(isolated_command("python3", repo).args(["scripts/clean_target.py", "version", old, new]))
}

fn set_demo_version(repo: &Path, old: &str, new: &str) {
    let manifest = repo.join("Cargo.toml");
    let text = fs::read_to_string(&manifest).expect("read fixture manifest");
    fs::write(
        &manifest,
        text.replace(
            &format!("version = \"{old}\""),
            &format!("version = \"{new}\""),
        ),
    )
    .expect("write fixture manifest");
}

/// P01-TS02: `just build` defaults to the everyday profile and hands every other argument to
/// Cargo unchanged, including one that contains a space.
#[test]
fn justfile_build_passes_its_profile_and_arguments_to_cargo() {
    let just_bin = find_just();
    let tmp = TempDir::new("press-build-contract").expect("create temp dir");
    let log_file = tmp.path().join("arguments.log");
    write_executable(
        &tmp.path().join("cargo"),
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$TEST_LOG\"\n",
    )
    .expect("write stub cargo");

    for (args, expected) in [
        (&[][..], &["dev"][..]),
        (
            &["debugging", "--workspace"][..],
            &["debugging", "--workspace"][..],
        ),
        (
            &["dev", "--target-dir", "/tmp/profile output"][..],
            &["dev", "--target-dir", "/tmp/profile output"][..],
        ),
    ] {
        let output = Command::new(&just_bin)
            .arg("build")
            .args(args)
            .current_dir(repo_root())
            .env("PATH", format!("{}:/usr/bin:/bin", tmp.path().display()))
            .env("TEST_LOG", &log_file)
            .output()
            .expect("run just build");
        assert!(
            output.status.success(),
            "`just build {args:?}` failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let log = fs::read_to_string(&log_file).expect("read recorded arguments");
        let received: Vec<&str> = log.lines().collect();
        assert_eq!(
            received,
            [&["build", "--locked", "--profile"][..], expected].concat()
        );
    }
}

/// P01-TS04: `just clean` and the version-change hook remove this workspace's own output and keep
/// compiled packages from outside it. The hook does nothing while the version stays the same.
#[test]
fn just_clean_and_the_version_hook_keep_outside_packages() {
    let tmp = TempDir::new("press-clean").expect("create temp dir");
    let repo = cleanup_workspace(&tmp);
    let rebuilt = || {
        let text = run_ok(&mut cargo_build(&repo));
        ["demo", "outside"].map(|name| text.contains(&format!("Compiling {name} ")))
    };

    fs::write(repo.join("notes.md"), "").expect("write notes");
    commit_all(&repo, "same version");
    clean_after_move(&repo, "HEAD~1", "HEAD");
    assert_eq!(rebuilt(), [false, false], "same version: nothing to clean");

    set_demo_version(&repo, "0.1.0", "0.2.0");
    run_ok(&mut cargo_build(&repo));
    commit_all(&repo, "new version");
    let text = clean_after_move(&repo, "HEAD~1", "HEAD");
    assert!(text.contains("version changed"), "{text}");
    assert_eq!(rebuilt(), [true, false], "new version: only `demo` goes");

    let check_folders = ["lib-check", "install-check", "llvm-cov-target", "ci-local"];
    for folder in check_folders {
        let folder = repo.join("target").join(folder);
        fs::create_dir_all(&folder).expect("create check folder");
        fs::copy(
            repo.join("target/CACHEDIR.TAG"),
            folder.join("CACHEDIR.TAG"),
        )
        .expect("tag check folder");
    }
    run_ok(just_in(&repo).arg("clean"));
    for folder in check_folders {
        assert!(!repo.join("target").join(folder).exists(), "{folder} stays");
    }
    assert_eq!(rebuilt(), [true, false], "`just clean`: only `demo` goes");
}

/// P01-TS04: the cleanup only touches folders that Cargo made. Pointed at anything else, it
/// changes nothing and fails.
#[test]
fn cleanup_refuses_a_folder_that_cargo_did_not_make() {
    let tmp = TempDir::new("press-clean-guard").expect("create temp dir");
    let repo = cleanup_workspace(&tmp);
    let notes = tmp.path().join("notes");
    fs::create_dir_all(notes.join("debug")).expect("create notes folder");
    fs::write(notes.join("debug/keep.md"), "").expect("write note");

    for recipe in ["clean", "clean-all"] {
        let output = just_in(&repo)
            .arg(recipe)
            .env("CARGO_TARGET_DIR", &notes)
            .output()
            .expect("run just");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "`just {recipe}` must fail");
        assert!(stderr.contains("CACHEDIR.TAG"), "{stderr}");
        assert!(notes.join("debug/keep.md").exists(), "{recipe} kept it");
    }
    assert!(repo.join("target/debug").exists(), "the real one stays too");

    let untagged = repo.join("target/lib-check");
    fs::create_dir_all(&untagged).expect("create untagged folder");
    let printed = run_ok(just_in(&repo).arg("clean"));
    assert!(untagged.exists(), "an untagged check folder stays");
    assert!(
        printed.contains("target/lib-check: it has no CACHEDIR.TAG"),
        "{printed}"
    );

    // Cargo's own configuration can move the folder. The check must follow it.
    fs::create_dir_all(repo.join(".cargo")).expect("create config folder");
    fs::write(
        repo.join(".cargo/config.toml"),
        format!("[build]\ntarget-dir = {:?}\n", notes),
    )
    .expect("write config");
    for recipe in ["clean", "clean-all"] {
        let output = just_in(&repo).arg(recipe).output().expect("run just");
        assert!(!output.status.success(), "`just {recipe}` must fail");
    }
    let left: Vec<_> = fs::read_dir(notes.join("debug"))
        .expect("read notes")
        .map(|entry| entry.expect("read entry").file_name())
        .collect();
    assert_eq!(left, ["keep.md"], "Cargo never touched the other folder");
}

/// P01-TS04: `cargo clean` breaks a build that is running. `just clean-all` waits for it, and the
/// version-change hook leaves everything alone.
#[test]
fn cleanup_does_not_break_a_running_build() {
    let tmp = TempDir::new("press-clean-all").expect("create temp dir");
    let repo = cleanup_workspace(&tmp);
    set_demo_version(&repo, "0.1.0", "0.2.0");
    let build = start_held_build(&repo);

    let text = clean_after_move(&repo, "HEAD~1", "HEAD");
    assert!(text.contains("a build is running"), "{text}");

    let mut clean = just_in(&repo)
        .arg("clean-all")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start just clean-all");
    // Keep this open to the end: a build has several locks, so a second message can follow.
    let mut messages = BufReader::new(clean.stdout.take().expect("piped stdout"));
    let mut line = String::new();
    messages
        .read_line(&mut line)
        .expect("read from just clean-all");
    assert!(line.contains("Waiting for a running build"), "{line}");
    assert!(repo.join("target/debug").exists(), "nothing removed yet");

    fs::write(repo.join("go"), "").expect("release the build");
    let build = build.wait_with_output().expect("wait for cargo build");
    assert!(
        build.status.success(),
        "the build must finish: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    let clean = clean.wait_with_output().expect("wait for just clean-all");
    drop(messages);
    assert!(
        clean.status.success(),
        "`just clean-all` must succeed: {}",
        String::from_utf8_lossy(&clean.stderr)
    );
    assert!(!repo.join("target").exists(), "`just clean-all` removes it");
}

/// Run `just seed-target <source>` in `dir`, expect it to refuse, and return what it said.
fn seed_refusal(dir: &Path, source: &Path) -> String {
    let output = just_in(dir)
        .arg("seed-target")
        .arg(source)
        .output()
        .expect("run just seed-target");
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(!output.status.success(), "it must refuse: {stderr}");
    stderr
}

/// P01-TS05: a new worktree gets the compiled outside packages of another checkout, but none of
/// the workspace's own output, so it always runs its own code.
#[test]
fn seed_target_copies_only_outside_packages() {
    let tmp = TempDir::new("press-seed").expect("create temp dir");
    let repo = cleanup_workspace(&tmp);
    let worktree = tmp.path().join("worktree");
    git(&repo, &["worktree", "add", "--quiet", "../worktree"]);
    fs::write(
        worktree.join("src/main.rs"),
        "fn main() { println!(\"from the worktree\"); }\n",
    )
    .expect("change the worktree");

    run_ok(just_in(&worktree).arg("seed-target").arg("../repo"));
    let mut left: Vec<_> = fs::read_dir(worktree.join("target"))
        .expect("read target")
        .map(|entry| entry.expect("read entry").file_name())
        .collect();
    left.sort();
    assert_eq!(left, [".rustc_info.json", "CACHEDIR.TAG", "debug"]);

    let text = run_ok(&mut cargo_build(&worktree));
    assert!(text.contains("Compiling demo "), "{text}");
    assert!(!text.contains("Compiling outside "), "{text}");
    let printed = run_ok(&mut isolated_command(
        worktree.join("target/debug/demo"),
        &worktree,
    ));
    assert!(printed.contains("from the worktree"), "{printed}");
    let text = run_ok(&mut cargo_build(&repo));
    assert!(!text.contains("Compiling"), "the source is intact: {text}");
}

/// P01-TS05: `just seed-target` refuses when this worktree has a `target`, when the source isn't
/// another checkout of this repository or was never built, and while a build is running there.
/// A refusal changes nothing.
#[test]
fn seed_target_refuses_unsafe_sources() {
    let tmp = TempDir::new("press-seed-guard").expect("create temp dir");
    let repo = cleanup_workspace(&tmp);
    let worktree = tmp.path().join("worktree");
    git(&repo, &["worktree", "add", "--quiet", "../worktree"]);
    let target = worktree.join("target");

    let stderr = seed_refusal(&repo, &worktree);
    assert!(stderr.contains("already has"), "{stderr}");
    let stderr = seed_refusal(&worktree, &worktree);
    assert!(stderr.contains("nothing to copy"), "{stderr}");
    let stderr = seed_refusal(&worktree, &tmp.path().join("outside"));
    assert!(stderr.contains("not a checkout of this"), "{stderr}");

    let build = start_held_build(&repo);
    let stderr = seed_refusal(&worktree, &repo);
    assert!(stderr.contains("a build is running"), "{stderr}");
    assert!(!target.exists(), "a refusal leaves nothing behind");
    fs::write(repo.join("go"), "").expect("release the build");
    let build = build.wait_with_output().expect("wait for cargo build");
    assert!(build.status.success(), "the build must finish");

    // A failure part of the way through must not leave output that Cargo would trust.
    fs::write(worktree.join("Cargo.lock"), "not a lock file").expect("break the lock file");
    seed_refusal(&worktree, &repo);
    assert!(!target.join("debug").exists(), "no half-finished output");
}

/// P01-TS04: every step of `just ci-local` uses GitHub CI's build settings and its own folder,
/// which is removed after a pass and kept after a failure.
#[test]
fn ci_local_builds_in_its_own_folder_and_removes_it_after_a_pass() {
    let tmp = TempDir::new("press-ci-local").expect("create temp dir");
    let repo = cleanup_workspace(&tmp);
    // `just ci-local` looks for its tools here first.
    let bin = tmp.path().join("home/.local/bin");
    fs::create_dir_all(&bin).expect("create stub folder");
    // The last step removes the folder with the real Cargo, which needs `rustc` beside it.
    for tool in ["cargo", "rustc"] {
        let real = Path::new(env!("CARGO")).with_file_name(tool);
        std::os::unix::fs::symlink(real, bin.join(tool)).expect("symlink toolchain program");
    }
    let python_bin = find_python();
    std::os::unix::fs::symlink(python_bin, bin.join("python3")).expect("symlink python3");
    for tool in [
        "cargo-nextest",
        "cargo-deny",
        "cargo-machete",
        "dprint",
        "ast-grep",
        "editorconfig-checker",
        "ryl",
        "typos",
        "actionlint",
        "zizmor",
        "shellcheck",
        "mdbook",
        "lychee",
        "gitleaks",
        "uv",
    ] {
        write_executable(&bin.join(tool), "#!/bin/sh\n").expect("write stub tool");
    }
    write_executable(
        &bin.join("rustup"),
        "#!/bin/sh\necho rustfmt-stub\necho clippy-stub\n",
    )
    .expect("write stub rustup");
    write_executable(
        &bin.join("just"),
        "#!/bin/sh\n\
         echo \"$1|$CARGO_TARGET_DIR|$CARGO_INCREMENTAL|$CARGO_PROFILE_DEV_DEBUG\" >> \"$TEST_LOG\"\n\
         mkdir -p \"$CARGO_TARGET_DIR\"\n\
         cp target/CACHEDIR.TAG \"$CARGO_TARGET_DIR\"\n\
         [ \"$1\" != \"$TEST_FAILING_STEP\" ]\n",
    )
    .expect("write stub just");

    let log_file = tmp.path().join("steps.log");
    // macOS reports its temp folder `/var` as `/private/var`.
    let repo = fs::canonicalize(repo).expect("resolve fixture folder");
    let own_folder = repo.join("target/ci-local");
    let run = |failing_step: &str| {
        let _ = fs::remove_file(&log_file);
        let output = just_in(&repo)
            .arg("ci-local")
            .env("HOME", tmp.path().join("home"))
            .env("CARGO_HOME", tmp.path().join("home/cargo"))
            .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
            // A compiler wrapper from the caller, such as `sccache`, isn't in the stub folder.
            .env("RUSTC_WRAPPER", "")
            .env("LOCAL_CI_OS_OVERRIDE", "macos")
            .env("TEST_LOG", &log_file)
            .env("TEST_FAILING_STEP", failing_step)
            .output()
            .expect("run just ci-local");
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        let steps = fs::read_to_string(&log_file)
            .unwrap_or_else(|err| panic!("just ci-local ran no step ({err}): {stderr}"));
        (output.status.success(), steps, stderr)
    };

    let (passed, steps, _) = run("test");
    assert!(!passed, "a failing step must fail the run");
    assert!(
        own_folder.is_dir(),
        "a failure keeps the folder for a retry"
    );
    assert!(steps.lines().any(|step| step.starts_with("lint|")));

    let (passed, steps, stderr) = run("");
    assert!(passed, "every step passed, so the run must too:\n{stderr}");
    assert!(!own_folder.exists(), "a pass removes the folder");
    assert!(repo.join("target/debug").is_dir(), "everyday builds stay");
    let settings = format!("|{}|0|0", own_folder.display());
    for step in steps.lines() {
        assert!(step.ends_with(&settings), "{step} must end with {settings}");
    }
}

#[test]
fn pre_push_scan_covers_exactly_the_pushed_commits() {
    let tmp = tempfile::tempdir().expect("create a temporary folder");
    let repo = tmp.path().join("repo");
    let bin = tmp.path().join("bin");
    fs::create_dir(&bin).expect("create the stub folder");
    let write_executable = |path: PathBuf, text: String| {
        fs::write(&path, text).expect("write a script");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("make it executable");
    };
    // Stand in for gitleaks: report a leak when a commit in the requested range adds "SECRET".
    write_executable(
        bin.join("gitleaks"),
        r#"#!/usr/bin/env bash
for arg in "$@"; do case "$arg" in --log-opts=*) range="${arg#--log-opts=}" ;; esac; done
patches="$(git log -p $range)" || exit 1
! grep -q '^+SECRET' <<<"$patches"
"#
        .to_owned(),
    );
    let path = format!(
        "{}:{}",
        bin.display(),
        env::var("PATH").expect("PATH is set")
    );
    let git = |args: &[&str]| {
        let mut cmd = Command::new("git");
        cmd.args(["-c", "commit.gpgSign=false", "-c", "tag.gpgSign=false"])
            .args(args)
            .current_dir(if repo.exists() { &repo } else { tmp.path() })
            .env("PATH", &path)
            .env(
                "SCAN_SCRIPT",
                repo_root().join("scripts/scan-pushed-commits.sh"),
            )
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1");
        for role in ["AUTHOR", "COMMITTER"] {
            cmd.env(format!("GIT_{role}_NAME"), "Test User")
                .env(format!("GIT_{role}_EMAIL"), "test@example.com");
        }
        for var in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_PREFIX"] {
            cmd.env_remove(var);
        }
        cmd.output().expect("run git").status.success()
    };
    let commit = |file: &str, text: &str| {
        fs::write(repo.join(file), text).expect("write a file");
        assert!(git(&["add", file]) && git(&["commit", "-qm", "change"]));
    };

    assert!(git(&["init", "-q", "--bare", "-b", "main", "remote.git"]));
    assert!(git(&["init", "-q", "-b", "main", "repo"]));
    assert!(git(&["remote", "add", "origin", "../remote.git"]));
    write_executable(
        repo.join(".git/hooks/pre-push"),
        "#!/bin/sh\nexec bash \"$SCAN_SCRIPT\" \"$1\"\n".to_owned(),
    );
    commit("base", "base\n");
    assert!(git(&["push", "origin", "main"]), "a clean first push");

    assert!(git(&["switch", "-qc", "leaky"]));
    commit("key", "SECRET\n");
    assert!(git(&["tag", "v1"]));
    assert!(git(&["switch", "-qc", "removed-later"]));
    commit("key", "gone\n");
    assert!(git(&["switch", "-qc", "clean", "main"]));
    commit("other", "fine\n");

    assert!(
        git(&["push", "origin", "clean"]),
        "a secret in a branch that is not pushed must not block this push"
    );
    commit("other", "still fine\n");
    for refs in [
        &["leaky"][..],
        &["clean", "leaky"],
        &["leaky", "clean"],
        &["removed-later"],
        &["v1"],
    ] {
        let push = [&["push", "origin"], refs].concat();
        assert!(!git(&push), "pushing {refs:?} must be blocked");
    }
    assert!(
        !git(&["push", "../remote.git", "leaky"]),
        "a push to a URL must be scanned too"
    );
    assert!(git(&["update-ref", "refs/remotes/fork/leaky", "leaky"]));
    assert!(
        !git(&["push", "origin", "leaky"]),
        "a secret that only another remote has must still be blocked"
    );
    assert!(git(&["push", "origin", ":clean"]), "deleting a branch");
}

/// P01-T02: `just debug-info` reports the size of `target/debug` and warns when it is too large.
#[test]
fn debug_info_warns_about_a_large_target_folder() {
    let tmp = TempDir::new("press-size").expect("create temp dir");
    let repo = cleanup_workspace(&tmp);
    fs::write(repo.join("target/debug/program"), vec![1_u8; 3 << 20]).expect("write 3 MiB");
    for (limit, warns) in [("2", true), ("100000", false)] {
        let report =
            run_ok(just_in(&repo).args(["--set", "debug_size_limit_mib", limit, "debug-info"]));
        assert!(report.contains("- target/debug: "), "{report}");
        assert_eq!(report.contains("run `just clean`"), warns, "{report}");
    }
}

/// P01-TS06: a `lefthook` newer than the pin is fine. An older or unreadable one is not, and the
/// message says how to install the right one.
#[test]
fn hook_checks_accept_the_pinned_lefthook_or_newer() {
    let tmp = TempDir::new("press-lefthook").expect("create temp dir");
    // The recipe looks for its tools here first.
    let bin = tmp.path().join(".local/bin");
    fs::create_dir_all(&bin).expect("create bin dir");
    let just_bin = find_just();

    for (version, accepted) in [
        ("2.1.14", true),
        ("2.1.15", true),
        ("2.3.3", true),
        ("10.0.0", true),
        ("2.1.9", false),
        ("1.99.99", false),
        ("unknown", false),
    ] {
        write_executable(
            &bin.join("lefthook"),
            &format!("#!/bin/sh\necho '{version}'\n"),
        )
        .expect("write stub lefthook");
        let output = Command::new(&just_bin)
            .arg("_lefthook-minimum")
            .current_dir(repo_root())
            .env("HOME", tmp.path())
            .output()
            .expect("run just");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.success(), accepted, "{version}: {stderr}");
        assert!(
            accepted || stderr.contains("just install-tool"),
            "{version}: {stderr}"
        );
    }
}
