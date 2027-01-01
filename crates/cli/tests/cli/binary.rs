//! Built-binary CLI acceptance tests via `assert_cmd` (`R32`, `R60`, `R67`).

use std::io::Read;
use std::process::{Command, Stdio};
use std::time::Duration;

use assert_cmd::cargo::cargo_bin_cmd;
use predicates::str::contains;
use tempfile::TempDir;

const CMD_TIMEOUT: Duration = Duration::from_secs(10);

fn isolated_cmd(tmp: &TempDir) -> assert_cmd::Command {
    let mut cmd = cargo_bin_cmd!("press");
    cmd.timeout(CMD_TIMEOUT)
        .env_remove("PRESS_LOG_LEVEL")
        .env_remove("PRESS_LOG_FORMAT")
        .env_remove("PRESS_LOG_FILE")
        .env_remove("NO_COLOR")
        .env_remove("FORCE_COLOR")
        .env_remove("CLICOLOR")
        .env_remove("CLICOLOR_FORCE")
        .env("XDG_CONFIG_HOME", tmp.path().join("config"))
        .env("XDG_DATA_HOME", tmp.path().join("data"))
        .env("XDG_STATE_HOME", tmp.path().join("state"))
        .env("XDG_CACHE_HOME", tmp.path().join("cache"))
        .env("XDG_CONFIG_DIRS", tmp.path().join("sys"))
        .current_dir(tmp.path());
    cmd
}

#[test]
fn version_flags_are_byte_identical_single_line_and_json_emits_build_metadata() {
    let tmp = TempDir::new().expect("temp dir");

    let short = isolated_cmd(&tmp)
        .arg("-V")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let long = isolated_cmd(&tmp)
        .arg("--version")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    assert_eq!(
        short, long,
        "R60 AC2: -V and --version must be byte-identical"
    );
    let text = String::from_utf8(long).expect("utf-8 version");
    let expected = format!("press {}\n", template_press::VERSION);
    assert_eq!(
        text, expected,
        "R60 AC2: exact single-line `press <semver>`"
    );
    assert!(
        !template_press::VERSION.starts_with('v'),
        "R60 AC2: version must not carry leading v"
    );

    // R60 AC3: `version -o json` and `version --json` emit build JSON.
    let json_dash_o = isolated_cmd(&tmp)
        .args(["version", "-o", "json"])
        .assert()
        .success()
        .stderr("")
        .get_output()
        .stdout
        .clone();
    let json_alias = isolated_cmd(&tmp)
        .args(["version", "--json"])
        .assert()
        .success()
        .stderr("")
        .get_output()
        .stdout
        .clone();
    assert_eq!(json_dash_o, json_alias, "R66 AC2: --json == -o json");

    let val: serde_json::Value = serde_json::from_slice(&json_dash_o).expect("valid JSON");
    assert_eq!(val["version"], template_press::VERSION);
    assert!(
        !val["target"].as_str().unwrap_or("").is_empty(),
        "R60 AC3: target must be populated by build.rs"
    );
    assert!(
        !val["rustc"].as_str().unwrap_or("").is_empty(),
        "R60 AC3: rustc must be populated by build.rs"
    );
    assert!(
        val.get("commit").is_none() && val.get("built").is_none(),
        "R60 AC3: commit and built must be omitted when unknown: {val}"
    );
}

#[test]
fn completion_generates_non_empty_scripts_for_bash_zsh_fish() {
    let tmp = TempDir::new().expect("temp dir");
    for shell in ["bash", "zsh", "fish"] {
        let out = isolated_cmd(&tmp)
            .args(["completion", shell])
            .assert()
            .success()
            .get_output()
            .stdout
            .clone();
        let script = String::from_utf8(out).expect("utf-8 completion");
        assert!(
            !script.trim().is_empty() && script.contains("press"),
            "completion {shell} must emit non-empty press script"
        );
    }
}

#[test]
fn unknown_command_and_prefix_exit_2_with_suggestion_and_empty_stdout() {
    let tmp = TempDir::new().expect("temp dir");

    // R60 AC6: a mistyped command suggests the real one and exits 2.
    let misspelled = concat!("veri", "fi");
    isolated_cmd(&tmp)
        .arg(misspelled)
        .assert()
        .code(2)
        .stdout("")
        .stderr(contains("error: unrecognized subcommand"))
        .stderr(contains("verify"));

    // R60 AC6 / R3.10: a bare prefix must not silently resolve to the command.
    isolated_cmd(&tmp).arg("veri").assert().code(2).stdout("");

    // Errors are JSON when the command line asks for JSON.
    let err_out = isolated_cmd(&tmp)
        .args(["verify", "--json", "--nope"])
        .assert()
        .code(2)
        .stdout("")
        .get_output()
        .stderr
        .clone();
    let envelope: serde_json::Value =
        serde_json::from_slice(&err_out).expect("stderr must be single JSON envelope");
    assert!(
        envelope["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("--nope"))
    );
}

#[test]
fn broken_pipe_on_stdout_exits_0_silently() {
    let tmp = TempDir::new().expect("temp dir");
    let bin = env!("CARGO_BIN_EXE_press");

    let mut child = Command::new(bin)
        .args(["completion", "bash"])
        .env("XDG_CONFIG_HOME", tmp.path().join("config"))
        .env("XDG_STATE_HOME", tmp.path().join("state"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn press");

    // Close stdout reader immediately so writing the completion script hits EPIPE.
    drop(child.stdout.take());

    let mut stderr_bytes = Vec::new();
    if let Some(mut err) = child.stderr.take() {
        let _ = err.read_to_end(&mut stderr_bytes);
    }
    let status = child.wait().expect("wait child");
    assert_eq!(
        status.code(),
        Some(0),
        "R67 AC5: broken pipe on result stream must exit 0, got {status:?}, stderr={}",
        String::from_utf8_lossy(&stderr_bytes)
    );
    assert!(
        stderr_bytes.is_empty(),
        "R67 AC5: broken pipe must leave stderr empty, got: {}",
        String::from_utf8_lossy(&stderr_bytes)
    );
}
