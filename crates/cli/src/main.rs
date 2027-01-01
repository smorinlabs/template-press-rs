//! CLI binary entrypoint (`press`) for `template-press` (`R58`, `R59`, `R67`, `OV-18`).
//!
//! Owns process-wide signal registration (`SIGINT` -> 130, `SIGTERM` -> 143), logging setup, the
//! `anyhow` error boundary, and best-effort `0600` crash record persistence.
//! Direct `println!`/`print!` macros are denied so every write uses fallible locked handles.

#![deny(clippy::print_stdout, clippy::print_stderr)]

use std::env;
use std::ffi::OsString;
use std::io::{self, IsTerminal};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use template_press_cli::{
    CliRuntime, CrashSink, FileCrashSink, NoopCrashSink, ProcessEnv, StateDir, execute_parsed,
    parse_cli, resolve_binary_boundary, start_logging,
};

fn main() -> ExitCode {
    let argv: Vec<OsString> = env::args_os().collect();

    // R67 P4: cooperative signal flags (distinct SIGINT 130 vs SIGTERM 143); binary-only!
    let sigint_flag = Arc::new(AtomicBool::new(false));
    let sigterm_flag = Arc::new(AtomicBool::new(false));
    #[cfg(unix)]
    {
        let _ = signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&sigint_flag));
        let _ =
            signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(&sigterm_flag));
    }

    let stderr_is_tty = io::stderr().is_terminal();
    let state = StateDir::from_process_env();
    let crash_sink: Box<dyn CrashSink> = match &state {
        Some(state) => Box::new(FileCrashSink::new(state.crash_log_file())),
        None => Box::new(NoopCrashSink),
    };

    let parsed = parse_cli(&argv);
    if let Ok(parsed) = &parsed {
        start_logging(parsed, &ProcessEnv, stderr_is_tty, state.as_ref());
    }

    let mut stdout = io::stdout().lock();
    let mut stderr = io::stderr().lock();
    let outcome = execute_parsed(
        &mut CliRuntime {
            env: &ProcessEnv,
            cwd: env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            stderr_is_tty,
            stdout: &mut stdout,
            stderr: &mut stderr,
        },
        parsed,
    )
    .map_err(anyhow::Error::new);

    resolve_binary_boundary(
        outcome,
        &sigint_flag,
        &sigterm_flag,
        crash_sink.as_ref(),
        &mut stdout,
        &mut stderr,
    )
    .into()
}
