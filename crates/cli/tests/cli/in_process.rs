//! In-process tests of the `anyhow` error boundary (`R67`).

use std::fs;
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::AtomicBool;

use tempfile::TempDir;
use template_press_cli::{
    CliError, CliRuntime, CrashRecord, CrashSink, Exit, FileCrashSink, MapEnv, NoopCrashSink,
    StateDir, emit_cli_error, execute_cli, resolve_binary_boundary,
};

#[test]
fn r67_binary_boundary_precedence_and_crash_sink_0600_contract() {
    let tmp = TempDir::new().expect("temp dir");
    let crash_path = tmp.path().join("state").join("press_crash.jsonl");
    let sink = FileCrashSink::new(&crash_path);
    assert_eq!(sink.path(), crash_path);

    let f = AtomicBool::new(false);
    let t = AtomicBool::new(true);

    // 1. SIGINT beats BrokenPipe and Unexpected; crash sink untouched.
    let mut out = Vec::new();
    let mut err = Vec::new();
    let exit = resolve_binary_boundary(
        Err(anyhow::Error::new(CliError::BrokenPipe)),
        &t,
        &f,
        &sink,
        &mut out,
        &mut err,
    );
    assert_eq!(exit, Exit::SigInt);
    assert!(!crash_path.exists());

    // 2. SIGTERM beats errors -> Exit::SigTerm (143).
    let exit = resolve_binary_boundary(
        Err(anyhow::anyhow!("boom")),
        &f,
        &t,
        &sink,
        &mut out,
        &mut err,
    );
    assert_eq!(exit, Exit::SigTerm);
    assert!(!crash_path.exists());

    // 3. BrokenPipe (both CliError::BrokenPipe and raw io::ErrorKind::BrokenPipe) -> exit 0 silent.
    err.clear();
    let exit = resolve_binary_boundary(
        Err(anyhow::Error::new(CliError::BrokenPipe)),
        &f,
        &f,
        &sink,
        &mut out,
        &mut err,
    );
    assert_eq!(exit, Exit::Success);
    assert!(err.is_empty());

    let exit = resolve_binary_boundary(
        Err(anyhow::Error::new(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "epipe",
        ))),
        &f,
        &f,
        &sink,
        &mut out,
        &mut err,
    );
    assert_eq!(exit, Exit::Success);
    assert!(err.is_empty());

    // 4. Usage error -> exit 2, crash sink NOT called.
    err.clear();
    let exit = resolve_binary_boundary(
        Err(anyhow::Error::new(CliError::Usage {
            message: "bad flag".to_owned(),
            json: false,
            color: false,
        })),
        &f,
        &f,
        &sink,
        &mut out,
        &mut err,
    );
    assert_eq!(exit, Exit::Usage);
    assert_eq!(
        String::from_utf8_lossy(&err),
        "error: bad flag\nhint: run `press --help` for usage\n"
    );
    assert!(
        !crash_path.exists(),
        "usage errors must never write crash sink"
    );

    // 5. Unexpected error -> exit 1, 0600 NDJSON crash record written with sanitized causes.
    err.clear();
    let exit = resolve_binary_boundary(
        Err(anyhow::anyhow!("unexpected boom\x1b[31m")),
        &f,
        &f,
        &sink,
        &mut out,
        &mut err,
    );
    assert_eq!(exit, Exit::Runtime);
    assert!(String::from_utf8_lossy(&err).contains("error: "));
    assert!(crash_path.exists());
    #[cfg(unix)]
    {
        let mode = fs::metadata(&crash_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "R67: crash log must be 0600, got {mode:o}");
    }
    let line = fs::read_to_string(&crash_path).unwrap();
    let rec: CrashRecord = serde_json::from_str(line.trim()).expect("valid crash NDJSON");
    assert_eq!(rec.version, template_press::VERSION);
    assert!(!rec.causes[0].contains('\x1b'));

    // 6. CliError::Unexpected also records crash sink.
    let exit = resolve_binary_boundary(
        Err(anyhow::Error::new(CliError::Unexpected {
            message: "internal glitch".to_owned(),
            causes: vec!["cause-1".to_owned()],
        })),
        &f,
        &f,
        &sink,
        &mut out,
        &mut err,
    );
    assert_eq!(exit, Exit::Runtime);
    assert_eq!(fs::read_to_string(&crash_path).unwrap().lines().count(), 2);

    // 7. Unwritable crash sink swallows I/O error without changing exit code or stderr.
    let blocker = tmp.path().join("not-a-dir");
    fs::write(&blocker, b"file").unwrap();
    let broken_sink = FileCrashSink::new(blocker.join("crash.jsonl"));
    err.clear();
    let exit = resolve_binary_boundary(
        Err(anyhow::anyhow!("still handled")),
        &f,
        &f,
        &broken_sink,
        &mut out,
        &mut err,
    );
    assert_eq!(exit, Exit::Runtime);
    assert!(String::from_utf8_lossy(&err).contains("error: "));

    // NoopCrashSink & emit_cli_error helpers.
    NoopCrashSink.record(&CrashRecord::unexpected(vec!["x".to_owned()]));
    let mut ebuf = Vec::new();
    assert_eq!(
        emit_cli_error(&CliError::BrokenPipe, &mut ebuf),
        Exit::Success
    );
}

/// A `stdout` that always fails with the same kind of error.
struct FailingStdout(io::ErrorKind);

impl Write for FailingStdout {
    fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
        Err(io::Error::from(self.0))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn version_with_stdout(kind: io::ErrorKind) -> CliError {
    let env = MapEnv::new();
    let mut stdout = FailingStdout(kind);
    let mut stderr = Vec::new();
    let mut rt = CliRuntime {
        env: &env,
        cwd: "/work".into(),
        stderr_is_tty: false,
        stdout: &mut stdout,
        stderr: &mut stderr,
    };
    let debug = format!("{rt:?}");
    assert!(debug.contains("/work"), "{debug}");
    execute_cli(&mut rt, &["press".into(), "version".into()]).expect_err("stdout fails")
}

#[test]
fn stdout_failures_are_silent_only_for_a_closed_pipe() {
    let closed = version_with_stdout(io::ErrorKind::BrokenPipe);
    assert!(matches!(closed, CliError::BrokenPipe), "{closed:?}");
    assert_eq!(closed.to_string(), "broken pipe");

    let full = version_with_stdout(io::ErrorKind::StorageFull);
    let mut stderr = Vec::new();
    assert_eq!(emit_cli_error(&full, &mut stderr), Exit::Runtime);
    let report = String::from_utf8(stderr).expect("utf8");
    assert!(report.starts_with("error: "), "{report}");
    assert!(report.contains(&full.to_string()), "{report}");
}

#[test]
fn state_dir_names_the_log_and_crash_files() {
    let state = StateDir::new("/state/press");
    assert_eq!(state.path(), std::path::Path::new("/state/press"));
    assert_eq!(state.log_file(), state.path().join("press.log"));
    assert_eq!(
        state.crash_log_file(),
        state.path().join("press_crash.jsonl")
    );
}
