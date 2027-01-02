//! CLI binary crate and terminal front end for `template-press` (`R60`–`R67`, `R85`,
//! `OV-18`).
//!
//! Depends on the standalone library crate `template-press`.
//! Direct `println!`/`print!` macros are lint-denied so every stdout/stderr write passes through
//! fallible locked handles (`R67`).
//!
//! ```compile_fail,E0603
//! use template_press_cli::app::execute_cli;
//! let _ = execute_cli;
//! ```
//!
//! ```compile_fail,E0603
//! use template_press_cli::telemetry::JsonEvent;
//! ```
//!
//! ```compile_fail,E0603
//! use template_press_cli::crash_sink::FileCrashSink;
//! ```

#![deny(clippy::print_stdout, clippy::print_stderr)]

mod app;
mod args;
mod check_tools_cmd;
mod clean_cmd;
mod color;
mod crash_sink;
mod exit;
mod generated_names;
mod old_names;
mod output;
mod paths;
mod rebrand_cmd;
mod rehearsal;
mod self_removal;
mod telemetry;
mod verify_cmd;

pub use app::{CliError, CliRuntime, emit_cli_error, execute_cli, execute_parsed, start_logging};
pub use args::{
    BuildInfo, CURATED_ENV_VARS, Cli, ColorArg, Command, GlobalArgs, OutputArgs, OutputFormat,
    ParseShortCircuit, ParsedCli, build_info, generate_completion, parse_cli, render_version_line,
};
pub use color::{EnvLookup, MapEnv, ProcessEnv, resolve_color, resolve_stream_color};
pub use crash_sink::{
    CrashRecord, CrashSink, FileCrashSink, NoopCrashSink, resolve_binary_boundary,
};
pub use exit::Exit;
pub use output::{render_error, render_version};
pub use paths::StateDir;
pub use telemetry::{
    CliTelemetryProfile, HumanFields, JsonEvent, JsonFields, LevelLadderInput, LogFormat, LogLevel,
    REDACTED, ROTATE_BACKUP_COUNT, ROTATE_MAX_BYTES, ResolvedLogFormat, RotatingFile,
    SENSITIVE_KEY_PARTS, TelemetryHandles, TelemetryInit, build_scoped_subscriber, init_telemetry,
    is_sensitive_key, level_to_env_filter, level_to_filter, resolve_console_level,
    resolve_log_file,
};
pub use verify_cmd::run_verify_with_sync;
