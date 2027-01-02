//! Command execution: dispatch, `--quiet`, logging setup, and error reporting.

use std::ffi::OsString;
use std::fmt;
use std::io::{self, Write};
use std::path::PathBuf;
use std::time::Instant;

use template_press::RuleCheckMode;

use crate::args::{
    ColorArg, Command, GlobalArgs, ParseShortCircuit, ParsedCli, generate_completion, parse_cli,
};
use crate::check_tools_cmd::{run_check_tools, run_reserved};
use crate::clean_cmd::run_clean;
use crate::color::{EnvLookup, resolve_color, resolve_stream_color};
use crate::exit::Exit;
use crate::output::{LabelColor, render_error, render_version};
use crate::paths::StateDir;
use crate::rebrand_cmd::{RebrandOptions, run_rebrand};
use crate::telemetry::{
    CliTelemetryProfile, LevelLadderInput, LogLevel, TelemetryInit, init_telemetry,
    resolve_console_level, resolve_log_file,
};
use crate::verify_cmd::run_verify;

/// Process state injected into [`execute_cli`], so tests can run `press` in process.
pub struct CliRuntime<'a> {
    /// Environment variable lookup.
    pub env: &'a dyn EnvLookup,
    /// Directory that relative paths resolve against.
    pub cwd: PathBuf,
    /// `true` when `stderr` is attached to a terminal.
    pub stderr_is_tty: bool,
    /// Primary results.
    pub stdout: &'a mut dyn Write,
    /// Notes, warnings, and errors.
    pub stderr: &'a mut dyn Write,
}

impl fmt::Debug for CliRuntime<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CliRuntime")
            .field("cwd", &self.cwd)
            .field("stderr_is_tty", &self.stderr_is_tty)
            .finish_non_exhaustive()
    }
}

/// Errors raised outside a command, which report their own failures.
#[derive(Debug)]
pub enum CliError {
    /// The reader of `stdout` closed it; exit `0` silently (`R67` AC5).
    BrokenPipe,
    /// Invalid command line; exit `2`.
    Usage {
        /// What was wrong.
        message: String,
        /// Report as JSON.
        json: bool,
        /// Report in color.
        color: bool,
    },
    /// Unexpected I/O failure; exit `1` and keep a crash record.
    Unexpected {
        /// What failed.
        message: String,
        /// Cause chain for the crash record (never `argv` or environment values).
        causes: Vec<String>,
    },
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BrokenPipe => f.write_str("broken pipe"),
            Self::Usage { message, .. } | Self::Unexpected { message, .. } => f.write_str(message),
        }
    }
}

impl std::error::Error for CliError {}

impl From<io::Error> for CliError {
    fn from(err: io::Error) -> Self {
        if err.kind() == io::ErrorKind::BrokenPipe {
            return Self::BrokenPipe;
        }
        Self::Unexpected {
            message: err.to_string(),
            causes: vec![err.to_string()],
        }
    }
}

/// Parse `argv` (including `argv[0]`) and execute it using `rt`.
pub fn execute_cli(rt: &mut CliRuntime<'_>, argv: &[OsString]) -> Result<Exit, CliError> {
    execute_parsed(rt, parse_cli(argv))
}

/// Execute an already parsed command line using `rt`.
pub fn execute_parsed(
    rt: &mut CliRuntime<'_>,
    parsed: Result<ParsedCli, ParseShortCircuit>,
) -> Result<Exit, CliError> {
    let cli = match parsed {
        Ok(parsed) => parsed.cli,
        Err(ParseShortCircuit::DisplayHelp(help)) => {
            rt.stdout.write_all(help.as_bytes())?;
            return Ok(Exit::Success);
        }
        Err(ParseShortCircuit::UsageError {
            message,
            json,
            color,
        }) => {
            return Err(CliError::Usage {
                message,
                json,
                color: stderr_color(color, rt.stderr_is_tty, rt.env),
            });
        }
    };
    if cli.global.version {
        render_version(false, rt.stdout)?;
        return Ok(Exit::Success);
    }
    let Some(command) = cli.command else {
        return Err(CliError::Usage {
            message: "a subcommand is required".to_owned(),
            json: false,
            color: stderr_color(cli.global.color_choice(), rt.stderr_is_tty, rt.env),
        });
    };

    let name = command_name(&command);
    let started = Instant::now();
    tracing::info!(command = name, "started");
    let exit = if stderr_color(cli.global.color_choice(), rt.stderr_is_tty, rt.env) {
        let mut stderr = LabelColor::new(&mut *rt.stderr);
        let exit = dispatch(
            &mut CliRuntime {
                env: rt.env,
                cwd: rt.cwd.clone(),
                stderr_is_tty: rt.stderr_is_tty,
                stdout: &mut *rt.stdout,
                stderr: &mut stderr,
            },
            &cli.global,
            command,
        );
        stderr.finish()?;
        exit?
    } else {
        dispatch(rt, &cli.global, command)?
    };
    tracing::info!(
        command = name,
        exit = exit.code(),
        elapsed_ms = elapsed_ms(started),
        "finished"
    );
    Ok(exit)
}

const fn command_name(command: &Command) -> &'static str {
    match command {
        Command::Rebrand { .. } => "rebrand",
        Command::Verify { .. } => "verify",
        Command::Clean { .. } => "clean",
        Command::CheckTools { .. } => "check-tools",
        Command::Provision { .. } => "provision",
        Command::Status { .. } => "status",
        Command::Version { .. } => "version",
        Command::Completion { .. } => "completion",
    }
}

/// Milliseconds since `started`, for log fields.
pub(crate) fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn dispatch(
    rt: &mut CliRuntime<'_>,
    global: &GlobalArgs,
    command: Command,
) -> Result<Exit, CliError> {
    let cwd = rt.cwd.clone();
    let exit = match command {
        Command::Rebrand {
            target,
            config,
            source_config,
            accept_discovery,
            accept_origin_mismatch,
            dry_run,
            force,
            allow_dirty,
            diagnostics_json,
            keep_press,
            remove_press,
        } => {
            let opts = RebrandOptions {
                target: &target,
                answers_config: config.as_deref(),
                source_config: source_config.as_deref(),
                accept_discovery,
                accept_origin_mismatch,
                dry_run,
                force,
                allow_dirty,
                diagnostics_json,
                keep_press,
                remove_press,
                verbose: global.verbose > 0,
                quiet: global.quiet,
                rule_mode: RuleCheckMode::Press,
            };
            run_command(rt, global.quiet, dry_run, |out, err| {
                run_rebrand(&cwd, &opts, out, err)
            })?
        }
        Command::Verify { target, output } => {
            let json = output.is_json();
            run_command(rt, global.quiet, json, |out, err| {
                run_verify(&cwd, &target, json, global.quiet, out, err)
            })?
        }
        Command::Clean { target, show } => run_command(rt, global.quiet, show, |out, err| {
            run_clean(&cwd, &target, show, out, err)
        })?,
        Command::CheckTools { target } => run_command(rt, global.quiet, true, |out, err| {
            run_check_tools(&cwd, &target, out, err)
        })?,
        Command::Provision { .. } => run_reserved("provision", rt.stderr),
        Command::Status { .. } => run_reserved("status", rt.stderr),
        Command::Version { output } => {
            render_version(output.is_json(), rt.stdout)?;
            Exit::Success
        }
        Command::Completion { shell } => {
            generate_completion(shell, rt.stdout)?;
            Exit::Success
        }
    };
    Ok(exit)
}

/// Run a command, holding its `stdout` back under `--quiet`.
///
/// Warnings and errors always reach `stderr`. A failed run also prints its `stdout`, so `--quiet`
/// never hides why it failed.
fn run_command(
    rt: &mut CliRuntime<'_>,
    quiet: bool,
    stdout_is_result: bool,
    run: impl FnOnce(&mut dyn Write, &mut dyn Write) -> Exit,
) -> Result<Exit, CliError> {
    if !quiet || stdout_is_result {
        return Ok(run(rt.stdout, rt.stderr));
    }
    let mut held = Vec::new();
    let exit = run(&mut held, rt.stderr);
    if exit != Exit::Success {
        rt.stdout.write_all(&held)?;
    }
    Ok(exit)
}

fn stderr_color(flag: Option<ColorArg>, stderr_is_tty: bool, env: &dyn EnvLookup) -> bool {
    let choice = resolve_color(flag, env);
    resolve_stream_color(choice, stderr_is_tty, env)
}

/// Install logging for this process, following the parsed flags and environment (`R58`, `R59`).
pub fn start_logging(
    parsed: &ParsedCli,
    env: &dyn EnvLookup,
    stderr_is_tty: bool,
    state: Option<&StateDir>,
) {
    let global = &parsed.cli.global;
    let (log_level_flag, env_log_level) = if parsed.log_level_flag_explicit {
        (global.log_level, None)
    } else {
        (None, global.log_level)
    };
    let init = init_telemetry(CliTelemetryProfile {
        format: global.log_format.unwrap_or_default(),
        level: resolve_console_level(&LevelLadderInput {
            debug: global.debug,
            log_level_flag,
            quiet: global.quiet,
            verbose: global.verbose,
            env_log_level,
        }),
        ansi: stderr_color(global.color_choice(), stderr_is_tty, env),
        debug: global.debug,
    });
    let TelemetryInit::Installed(handles) = init else {
        return;
    };
    let flag = global
        .log_file
        .as_deref()
        .map(|raw| (!raw.is_empty()).then(|| PathBuf::from(raw)));
    let log_file = resolve_log_file(flag, env.var_os("PRESS_LOG_FILE"), || {
        state.map(StateDir::log_file)
    });
    if let Some(path) = log_file
        && let Err(err) = handles.attach_file_sink(&path, LogLevel::Debug)
    {
        tracing::error!(path = %path.display(), error = %err, "could not open the log file");
    }
}

/// Report `error` on `stderr` and return the matching [`Exit`] (`R67`).
///
/// A failure to write the report keeps the original exit code.
#[must_use]
pub fn emit_cli_error(error: &CliError, stderr: &mut dyn Write) -> Exit {
    match error {
        CliError::BrokenPipe => Exit::Success,
        CliError::Usage {
            message,
            json,
            color,
        } => {
            let hint = Some("run `press --help` for usage");
            let _ = render_error(message, hint, *json, *color, stderr);
            Exit::Usage
        }
        CliError::Unexpected { message, .. } => {
            let _ = render_error(message, None, false, false, stderr);
            Exit::Runtime
        }
    }
}
