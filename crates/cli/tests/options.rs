//! Every remaining `press` option takes effect on the real commands.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;

fn git(repo: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A committed Python template in `<dir>/repo`, with its answers in `<dir>/answers.toml`.
fn template() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let repo = dir.path().join("repo");
    fs::create_dir_all(repo.join("src/demo_widget")).expect("mkdir");
    fs::create_dir_all(repo.join("press")).expect("mkdir");
    fs::write(
        repo.join("pyproject.toml"),
        "[project]\nname = \"demo-widget\"\nversion = \"0.1.0\"\nauthors = [{ name = \"Demo Author\", email = \"demo@example.com\" }]\n\n[project.scripts]\ndw = \"demo_widget:main\"\n",
    )
    .expect("write");
    fs::write(
        repo.join("src/demo_widget/__init__.py"),
        "def main(): ...\n",
    )
    .expect("write");
    fs::write(
        repo.join("press/press-source.toml"),
        "[identity]\npackage_name = \"demo_widget\"\nrepo_name = \"demo-widget\"\napp_name = \"dw\"\nauthor = \"Demo Author\"\nemail = \"demo@example.com\"\nowner = \"demo-org\"\n",
    )
    .expect("write");
    fs::write(
        dir.path().join("answers.toml"),
        "[answers]\npackage_name = \"acme_tool\"\nrepo_name = \"acme-tool\"\napp_name = \"at\"\nauthor = \"Acme Author\"\nemail = \"acme@example.com\"\nowner = \"acmelabs\"\n",
    )
    .expect("write");
    git(&repo, &["init", "-q", "-b", "main"]);
    git(
        &repo,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/demo-org/demo-widget.git",
        ],
    );
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    dir
}

fn press(dir: &Path, args: &[&str]) -> Output {
    press_env(dir, args, &[])
}

fn press_env(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_press"));
    cmd.current_dir(dir).args(args);
    for name in [
        "PRESS_LOG_LEVEL",
        "PRESS_LOG_FORMAT",
        "PRESS_LOG_FILE",
        "NO_COLOR",
        "FORCE_COLOR",
        "CLICOLOR_FORCE",
    ] {
        cmd.env_remove(name);
    }
    cmd.env("XDG_STATE_HOME", dir.join("state"));
    cmd.envs(env.iter().copied());
    cmd.output().expect("run press")
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

const REBRAND: [&str; 5] = ["rebrand", "--target", "repo", "--config", "answers.toml"];

fn with<'a>(base: &[&'a str], extra: &[&'a str]) -> Vec<&'a str> {
    [base, extra].concat()
}

#[test]
fn sample_commands_and_options_are_gone() {
    let dir = TempDir::new().expect("tempdir");
    let help = out(&press(dir.path(), &["--help"]));
    for name in ["project", "config", "diagnostics"] {
        assert!(
            !help
                .lines()
                .any(|l| l.trim_start().starts_with(&format!("{name} "))),
            "{help}"
        );
        assert_eq!(press(dir.path(), &[name]).status.code(), Some(2), "{name}");
    }
    for option in [
        "--token-file=x",
        "--output-file=x",
        "--no-clobber",
        "--copy",
        "--no-pager",
        "--no-input",
    ] {
        let o = press(dir.path(), &["version", option]);
        assert_eq!(o.status.code(), Some(2), "{option}");
        assert!(err(&o).contains("unexpected argument"), "{}", err(&o));
    }
}

#[test]
fn options_are_rejected_on_commands_that_cannot_use_them() {
    let dir = template();
    for args in [
        with(&REBRAND, &["--json"]),
        vec!["clean", "--target", "repo", "--json"],
        vec!["check-tools", "--target", "repo", "-o", "json"],
        vec!["verify", "--target", "repo", "--config", "answers.toml"],
        vec!["--version", "--json"],
    ] {
        let o = press(dir.path(), &args);
        assert_eq!(o.status.code(), Some(2), "{args:?}");
        assert!(err(&o).contains("unexpected argument"), "{}", err(&o));
    }
}

#[test]
fn verify_and_version_print_json() {
    let dir = template();
    for flags in [&["--json"][..], &["--output", "json"][..]] {
        let o = press(dir.path(), &with(&["verify", "--target", "repo"], flags));
        assert_eq!(o.status.code(), Some(0), "{}", err(&o));
        let v: serde_json::Value = serde_json::from_slice(&o.stdout).expect("json");
        assert_eq!(v["verified"], true);

        let o = press(dir.path(), &with(&["version"], flags));
        let v: serde_json::Value = serde_json::from_slice(&o.stdout).expect("json");
        assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
    }
}

#[test]
fn quiet_hides_everything_on_success() {
    let dir = template();
    for args in [
        vec!["verify", "--target", "repo", "--quiet"],
        with(&REBRAND, &["-q"]),
    ] {
        let o = press(dir.path(), &args);
        assert_eq!(o.status.code(), Some(0), "{}", err(&o));
        assert_eq!((out(&o), err(&o)), (String::new(), String::new()));
    }
    assert!(dir.path().join("repo/press/press-receipt.toml").exists());
}

#[test]
fn quiet_still_shows_requested_results() {
    let dir = template();
    let o = press(dir.path(), &["verify", "--target", "repo", "--json", "-q"]);
    assert!(out(&o).contains("\"verified\":true"), "{}", out(&o));
    let o = press(dir.path(), &with(&REBRAND, &["--dry-run", "-q"]));
    assert!(out(&o).contains("src/acme_tool"), "{}", out(&o));
}

#[test]
fn quiet_still_shows_failures() {
    let dir = template();
    fs::write(dir.path().join("repo/dirty.txt"), "x").expect("write");
    let o = press(dir.path(), &with(&REBRAND, &["--quiet"]));
    assert_eq!(o.status.code(), Some(2));
    assert!(err(&o).contains("working tree is dirty"), "{}", err(&o));
}

#[test]
fn quiet_still_shows_warnings() {
    let dir = template();
    fs::write(
        dir.path().join("repo/press/press-rules.toml"),
        "[rules]\nkeep_names = [\"never-used\"]\n",
    )
    .expect("write");
    git(&dir.path().join("repo"), &["add", "-A"]);
    git(&dir.path().join("repo"), &["commit", "-q", "-m", "rules"]);
    let o = press(dir.path(), &with(&REBRAND, &["--quiet"]));
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert_eq!(out(&o), "");
    assert!(err(&o).contains("never-used"), "{}", err(&o));
}

#[test]
fn quiet_moves_plan_warnings_to_stderr() {
    let dir = template();
    let repo = dir.path().join("repo");
    fs::create_dir(repo.join("notes")).expect("mkdir");
    fs::write(repo.join("notes/history.md"), "About demo_widget.\n").expect("write");
    fs::write(repo.join("owners.txt"), "demo-org-2\ndemo-org-2\n").expect("write");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "history"]);
    git(
        &repo,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/someone/else.git",
        ],
    );
    let warnings = [
        "proceeding on --accept-origin-mismatch",
        "tracked files under notes/",
        "occurs only as a prefix of 'demo-org-2'",
    ];

    let args = with(&REBRAND, &["--accept-origin-mismatch"]);
    let preview = press(dir.path(), &with(&args, &["--dry-run"]));
    assert_eq!(preview.status.code(), Some(0), "{}", err(&preview));
    for warning in warnings {
        assert!(out(&preview).contains(warning), "{}", out(&preview));
    }

    let quiet = press(dir.path(), &with(&args, &["--quiet"]));
    assert_eq!(quiet.status.code(), Some(0), "{}", err(&quiet));
    assert_eq!(out(&quiet), "");
    for warning in warnings {
        assert!(err(&quiet).contains(warning), "{}", err(&quiet));
    }
}

#[test]
fn source_config_can_be_outside_the_target() {
    let dir = template();
    let repo = dir.path().join("repo");
    fs::rename(
        repo.join("press/press-source.toml"),
        dir.path().join("source.toml"),
    )
    .expect("move the source file");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "no source file"]);

    let without = press(dir.path(), &REBRAND);
    assert_eq!(without.status.code(), Some(2), "{}", err(&without));

    let with_source = with(&REBRAND, &["--source-config", "source.toml"]);
    let o = press(dir.path(), &with_source);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(repo.join("src/acme_tool/__init__.py").exists());
}

#[test]
fn missing_rule_command_fails_without_a_receipt() {
    let dir = template();
    let repo = dir.path().join("repo");
    fs::write(
        repo.join("press/press-rules.toml"),
        "[[edit]]\nfile = \"pyproject.toml\"\ncommand = [\"press-no-such-program\"]\nexpect = \"x\"\n",
    )
    .expect("write");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "rules"]);
    let o = press(dir.path(), &REBRAND);
    assert_ne!(o.status.code(), Some(0), "{}", out(&o));
    assert!(err(&o).contains("press-no-such-program"), "{}", err(&o));
    assert!(!repo.join("press/press-receipt.toml").exists());
}

#[test]
fn unusable_log_file_is_reported_without_stopping_the_command() {
    let dir = template();
    let o = press(
        dir.path(),
        &[
            "verify",
            "--target",
            "repo",
            "-q",
            "--log-file=answers.toml/x.log",
        ],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(
        err(&o).contains("could not open the log file"),
        "{}",
        err(&o)
    );
}

#[test]
fn default_output_has_no_log_lines() {
    let dir = template();
    let o = press(dir.path(), &["verify", "--target", "repo"]);
    assert_eq!(err(&o), "");
}

#[test]
fn log_level_and_format_reach_the_real_commands() {
    let dir = template();
    let verify = ["verify", "--target", "repo"];

    let o = press(
        dir.path(),
        &with(&verify, &["-v", "--log-format", "console"]),
    );
    assert!(err(&o).contains("INFO"), "{}", err(&o));
    assert!(!err(&o).contains("DEBUG"), "{}", err(&o));

    let o = press(
        dir.path(),
        &with(&verify, &["--log-level", "debug", "--log-format", "json"]),
    );
    let lines: Vec<serde_json::Value> = err(&o)
        .lines()
        .filter(|l| l.starts_with('{'))
        .map(|l| serde_json::from_str(l).expect("json log line"))
        .collect();
    assert!(lines.iter().any(|l| l["level"] == "DEBUG"), "{}", err(&o));

    let o = press(
        dir.path(),
        &with(&verify, &["--debug", "--log-format", "console"]),
    );
    assert!(err(&o).contains(".rs:"), "source lines: {}", err(&o));

    let o = press_env(
        dir.path(),
        &verify,
        &[("PRESS_LOG_LEVEL", "info"), ("PRESS_LOG_FORMAT", "console")],
    );
    assert!(err(&o).contains("INFO"), "{}", err(&o));
}

#[test]
fn log_file_records_a_rebrand() {
    let dir = template();
    let o = press(dir.path(), &with(&REBRAND, &["-q", "--log-file=run.log"]));
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    let log = fs::read_to_string(dir.path().join("run.log")).expect("log file");
    assert!(log.contains("rebrand"), "{log}");
    assert!(!log.contains("demo@example.com"), "{log}");
}

/// `XDG_STATE_HOME` keeps the default file inside the test directory; Windows ignores it.
#[cfg(unix)]
#[test]
fn log_file_has_a_default_path() {
    for (args, env) in [
        (
            &["check-tools", "--target", "repo", "--log-file"][..],
            &[][..],
        ),
        (&["verify", "--target", "repo"], &[("PRESS_LOG_FILE", "")]),
    ] {
        let dir = template();
        let o = press_env(dir.path(), args, env);
        assert_eq!(o.status.code(), Some(0), "{}", err(&o));
        assert!(dir.path().join("state/press/press.log").exists());
    }
}

#[test]
fn log_file_can_come_from_the_environment() {
    let dir = template();
    let verify = ["verify", "--target", "repo"];

    let o = press_env(dir.path(), &verify, &[("PRESS_LOG_FILE", "env.log")]);
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(dir.path().join("env.log").exists());

    let o = press_env(
        dir.path(),
        &with(&verify, &["--log-file=flag.log"]),
        &[("PRESS_LOG_FILE", "unused.log")],
    );
    assert_eq!(o.status.code(), Some(0), "{}", err(&o));
    assert!(dir.path().join("flag.log").exists());
    assert!(!dir.path().join("unused.log").exists());
}

#[test]
fn color_options_apply_to_errors_and_logs() {
    let dir = template();
    let o = press(dir.path(), &["--color", "always"]);
    assert!(err(&o).contains('\u{1b}'), "{}", err(&o));
    let o = press_env(dir.path(), &["--no-color"], &[("FORCE_COLOR", "1")]);
    assert!(!err(&o).contains('\u{1b}'), "{}", err(&o));

    let logs = [
        "verify",
        "--target",
        "repo",
        "-v",
        "--log-format",
        "console",
    ];
    let o = press(dir.path(), &with(&logs, &["--color", "always"]));
    assert!(err(&o).contains('\u{1b}'), "{}", err(&o));
    let o = press_env(
        dir.path(),
        &with(&logs, &["--no-color"]),
        &[("FORCE_COLOR", "1")],
    );
    assert!(!err(&o).contains('\u{1b}'), "{}", err(&o));
}

#[test]
fn color_options_apply_when_the_command_line_is_invalid() {
    let dir = template();
    for flags in [&["--color", "always"][..], &["--color=always"]] {
        let o = press(dir.path(), &with(&["verify", "--nope"], flags));
        assert_eq!(o.status.code(), Some(2), "{}", err(&o));
        assert!(err(&o).contains('\u{1b}'), "{}", err(&o));
    }
    for flags in [
        &["--no-color"][..],
        &["--color=never"],
        &["--color", "never"],
    ] {
        let args = with(&["verify", "--nope"], flags);
        let o = press_env(dir.path(), &args, &[("FORCE_COLOR", "1")]);
        assert_eq!(o.status.code(), Some(2), "{}", err(&o));
        assert!(!err(&o).contains('\u{1b}'), "{}", err(&o));
    }
}

#[test]
fn color_options_apply_to_errors_from_commands() {
    let dir = template();
    fs::create_dir(dir.path().join("empty")).expect("mkdir");
    for command in [
        &["verify", "--target", "empty"][..],
        &["clean", "--target", "empty"],
        &[
            "rebrand",
            "--target",
            "empty",
            "--config",
            "no-answers.toml",
        ],
        &["status", "--target", "empty"],
    ] {
        let plain = press(dir.path(), command);
        let colored = press(dir.path(), &with(&["--color", "always"], command));
        assert_ne!(plain.status.code(), Some(0), "{command:?}");
        assert_eq!(colored.status.code(), plain.status.code(), "{command:?}");
        assert!(err(&plain).contains("error:"), "{}", err(&plain));
        assert!(!err(&plain).contains('\u{1b}'), "{}", err(&plain));
        assert!(
            err(&colored).contains("\u{1b}[31merror:\u{1b}[0m"),
            "{}",
            err(&colored)
        );

        let args = with(&["--no-color"], command);
        let forced_off = press_env(dir.path(), &args, &[("FORCE_COLOR", "1")]);
        assert_eq!(err(&forced_off), err(&plain));
    }
}
