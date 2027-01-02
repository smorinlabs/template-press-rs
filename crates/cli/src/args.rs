//! Single-source `clap` derive CLI grammar, global flags, and shell completion generator (`R60`).

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;

use clap::error::ErrorKind;
use clap::parser::ValueSource;
use clap::{ArgAction, Args, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use clap_complete::Shell;
use serde::Serialize;

use crate::telemetry::{LogFormat, LogLevel};

/// Static build metadata embedded at compile time by `build.rs` (`R60` F267).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct BuildInfo {
    /// Crate SemVer version without leading `v` (`R22`, `R60` AC2).
    pub version: &'static str,
    /// Cargo compilation target triple (`TARGET`).
    pub target: &'static str,
    /// Compiler release string from `$RUSTC -vV`.
    pub rustc: &'static str,
}

/// Return compile-time build metadata for this `press` binary.
#[must_use]
pub const fn build_info() -> BuildInfo {
    BuildInfo {
        version: env!("CARGO_PKG_VERSION"),
        target: env!("PRESS_BUILD_TARGET"),
        rustc: env!("PRESS_BUILD_RUSTC"),
    }
}

/// Curated list of `(arg_id, env_var)` pairs permitted on [`Cli::command`] (`R60` AC5 / R5.4).
pub const CURATED_ENV_VARS: &[(&str, &str)] = &[
    ("log_level", "PRESS_LOG_LEVEL"),
    ("log_format", "PRESS_LOG_FORMAT"),
];

/// CLI value enum for `-o` / `--output`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OutputFormat {
    /// Human-readable text.
    Text,
    /// Machine-readable JSON document.
    Json,
}

/// CLI value enum for `--color` (`R65`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ColorArg {
    /// Enable color automatically when the stream is a terminal.
    Auto,
    /// Force ANSI color sequences even when redirected.
    Always,
    /// Disable ANSI color sequences.
    Never,
}

/// Result format options, on the commands that can print JSON.
#[derive(Debug, Clone, Copy, Default, Args)]
pub struct OutputArgs {
    /// Output format [default: text].
    #[arg(short = 'o', long = "output", value_enum, value_name = "FORMAT")]
    pub output: Option<OutputFormat>,

    /// Shorthand for `--output json`.
    #[arg(long = "json", conflicts_with = "output")]
    pub json: bool,
}

impl OutputArgs {
    /// Return `true` when the result must be JSON.
    #[must_use]
    pub fn is_json(self) -> bool {
        self.json || self.output == Some(OutputFormat::Json)
    }
}

/// Global flags accepted before or after any subcommand (`R60` F270 / R4.5).
#[expect(
    clippy::struct_excessive_bools,
    reason = "clap derive models independent CLI boolean flags"
)]
#[derive(Debug, Clone, Default, Args)]
pub struct GlobalArgs {
    /// Print version information and exit.
    #[arg(short = 'V', long = "version", global = true)]
    pub version: bool,

    /// Print only warnings, errors, and results requested with `--json`, `--dry-run`, or `--show`.
    #[arg(short = 'q', long = "quiet", global = true)]
    pub quiet: bool,

    /// Show more detail on stderr (`-v` info, `-vv` debug, `-vvv` trace).
    #[arg(short = 'v', long = "verbose", action = ArgAction::Count, global = true)]
    pub verbose: u8,

    /// Log everything, with source file, line, and thread.
    #[arg(long = "debug", global = true)]
    pub debug: bool,

    /// Log level for stderr [default: warn].
    #[arg(long = "log-level", value_enum, env = "PRESS_LOG_LEVEL", global = true)]
    pub log_level: Option<LogLevel>,

    /// Log format for stderr [default: auto].
    #[arg(
        long = "log-format",
        value_enum,
        env = "PRESS_LOG_FORMAT",
        global = true
    )]
    pub log_format: Option<LogFormat>,

    /// Also write debug logs to a file (omit the value for the default state path).
    #[arg(
        long = "log-file",
        value_name = "PATH",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "",
        global = true
    )]
    pub log_file: Option<String>,

    /// Control color in errors and logs [default: auto].
    #[arg(long = "color", value_enum, global = true)]
    pub color: Option<ColorArg>,

    /// Disable color (alias for `--color never`).
    #[arg(long = "no-color", conflicts_with = "color", global = true)]
    pub no_color: bool,
}

impl GlobalArgs {
    /// Color choice from `--color` or `--no-color`.
    #[must_use]
    pub const fn color_choice(&self) -> Option<ColorArg> {
        if self.no_color {
            Some(ColorArg::Never)
        } else {
            self.color
        }
    }
}

/// Top-level `press` command-line interface (`R60`).
#[derive(Debug, Clone, Parser)]
#[command(
    name = "press",
    version = env!("CARGO_PKG_VERSION"),
    about = "Turn any working repository into a template.",
    long_about = "Turn any working repository into a template.\n\n`press rebrand` gives a copy of a repository a new identity, and `press verify` checks that a template can be rebranded cleanly.",
    disable_version_flag = true
)]
pub struct Cli {
    /// Global flags.
    #[command(flatten)]
    pub global: GlobalArgs,

    /// Subcommand to execute.
    #[command(subcommand)]
    pub command: Option<Command>,
}

/// Top-level `press` subcommands (`R60` AC8, AC9, AC10).
#[derive(Debug, Clone, Subcommand)]
pub enum Command {
    /// Press a new identity onto a target repository.
    Rebrand {
        /// Path to the target Git repository.
        #[arg(long, value_name = "PATH")]
        target: PathBuf,

        /// Answers TOML describing the new identity.
        #[arg(long, value_name = "PATH")]
        config: Option<PathBuf>,

        /// Explicit source-identity TOML overriding `press/press-source.toml`.
        #[arg(long = "source-config", value_name = "PATH")]
        source_config: Option<PathBuf>,

        /// Write and accept the discovered source-config when none is committed.
        #[arg(long = "accept-discovery")]
        accept_discovery: bool,

        /// Proceed when Git `origin` matches neither source nor destination identity.
        #[arg(long = "accept-origin-mismatch")]
        accept_origin_mismatch: bool,

        /// Render the full plan without mutating the target repository.
        #[arg(long = "dry-run")]
        dry_run: bool,

        /// Override safety guards such as an existing press receipt or non-atomic rename.
        #[arg(long)]
        force: bool,

        /// Permit pressing a repository with uncommitted working-tree changes.
        #[arg(long = "allow-dirty")]
        allow_dirty: bool,

        /// Emit a structured JSON diagnostic on rename-closure refusal instead of prose.
        #[arg(long = "diagnostics-json")]
        diagnostics_json: bool,

        /// Keep press in the new project.
        #[arg(long = "keep-press", conflicts_with = "remove_press")]
        keep_press: bool,

        /// Remove press from the new project, even if the template keeps it.
        #[arg(long = "remove-press")]
        remove_press: bool,
    },

    /// Verify that a template repository self-presses cleanly in an isolated sandbox.
    Verify {
        /// Path to the target Git repository.
        #[arg(long, value_name = "PATH", default_value = ".")]
        target: PathBuf,

        /// Result format.
        #[command(flatten)]
        output: OutputArgs,
    },

    /// Remove ignored entries under declared `[[clean]]` paths.
    Clean {
        /// Path to the target Git repository.
        #[arg(long, value_name = "PATH")]
        target: PathBuf,

        /// Preview exact files and directory cleanup commands without removing anything.
        #[arg(long)]
        show: bool,
    },

    /// Report whether commands declared in `press/press-rules.toml` resolve on PATH.
    #[command(name = "check-tools")]
    CheckTools {
        /// Path to the target Git repository.
        #[arg(long, value_name = "PATH")]
        target: PathBuf,
    },

    /// Configure a target repository's features (reserved for the Provision phase).
    Provision {
        /// Reserved arguments forwarded to the future Provision command.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, hide = true)]
        args: Vec<String>,
    },

    /// Report a target repository's provisioned state (reserved for the Provision phase).
    Status {
        /// Reserved arguments forwarded to the future Status command.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, hide = true)]
        args: Vec<String>,
    },

    /// Print version and build metadata.
    Version {
        /// Result format.
        #[command(flatten)]
        output: OutputArgs,
    },

    /// Print a shell completion script to stdout.
    Completion {
        /// Target shell (`bash`, `zsh`, `fish`, `elvish`, `powershell`).
        #[arg(value_enum)]
        shell: Shell,
    },
}

/// Result of parsing `argv`, tracking whether the log level came from a flag or the environment.
#[derive(Debug, Clone)]
pub struct ParsedCli {
    /// Parsed command-line arguments.
    pub cli: Cli,
    /// `true` when `--log-level` was supplied on the command line (not `PRESS_LOG_LEVEL`).
    pub log_level_flag_explicit: bool,
}

/// Non-command parse outcomes handled before command execution (`R60` AC7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseShortCircuit {
    /// `-h`/`--help` requested; print rendered help text to stdout and exit `0`.
    DisplayHelp(String),
    /// Parse or usage failure; report on stderr and exit `2`.
    UsageError {
        /// Rendered diagnostic message (without leading `error: ` duplication).
        message: String,
        /// `true` when the raw `argv` asked for JSON.
        json: bool,
        /// Color choice given on the command line.
        color: Option<ColorArg>,
    },
}

/// Parse `argv` (including `argv[0]`) with `clap::Command::try_get_matches_from` (`R60`).
pub fn parse_cli(argv: &[OsString]) -> Result<ParsedCli, ParseShortCircuit> {
    let parsed = Cli::command()
        .try_get_matches_from(argv)
        .and_then(|matches| {
            Ok(ParsedCli {
                log_level_flag_explicit: matches.value_source("log_level")
                    == Some(ValueSource::CommandLine),
                cli: Cli::from_arg_matches(&matches)?,
            })
        });
    parsed.map_err(|err| {
        let rendered = err.render().to_string();
        if err.kind() == ErrorKind::DisplayHelp {
            return ParseShortCircuit::DisplayHelp(rendered);
        }
        let message = rendered.trim();
        ParseShortCircuit::UsageError {
            message: message
                .strip_prefix("error: ")
                .unwrap_or(message)
                .to_owned(),
            json: argv_requests_json(argv),
            color: argv_color(argv),
        }
    })
}

/// Render the conformant single-line `press <semver>\n` version output via clap (`R60` F267).
#[must_use]
pub fn render_version_line() -> String {
    Cli::command().render_version()
}

/// Generate a shell completion script for `shell` into `out` (`R60` F268).
pub fn generate_completion(shell: Shell, out: &mut dyn Write) -> io::Result<()> {
    let mut cmd = Cli::command();
    let mut buf = Vec::new();
    clap_complete::aot::generate(shell, &mut cmd, "press", &mut buf);
    out.write_all(&buf)
}

/// Best-effort check of raw `argv`, used only when clap fails before matching.
fn argv_requests_json(argv: &[OsString]) -> bool {
    let args: Vec<_> = argv.iter().map(|s| s.to_string_lossy()).collect();
    args.iter().any(|a| {
        matches!(
            a.as_ref(),
            "--json" | "--output=json" | "-o=json" | "-ojson"
        )
    }) || args
        .windows(2)
        .any(|w| matches!(w[0].as_ref(), "-o" | "--output") && w[1] == "json")
}

/// Best-effort color choice from raw `argv`, used only when clap fails before matching.
fn argv_color(argv: &[OsString]) -> Option<ColorArg> {
    let args: Vec<_> = argv.iter().map(|s| s.to_string_lossy()).collect();
    args.iter().enumerate().rev().find_map(|(i, arg)| {
        if arg == "--no-color" {
            return Some(ColorArg::Never);
        }
        let value = match arg.strip_prefix("--color=") {
            Some(value) => value,
            None if arg == "--color" => args.get(i + 1)?,
            None => return None,
        };
        ColorArg::from_str(value, false).ok()
    })
}
