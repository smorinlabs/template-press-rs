//! `tpress check-tools` and reserved Provision-phase command handlers.
//!
//! Ported from `template_press.rebrand.check_tools` and `template_press.press_cli`.

use std::io::Write;
use std::path::Path;

use template_press_rs::{check_tools_report, resolve_target_path};

use crate::exit::Exit;

/// Execute `tpress check-tools --target <PATH>`.
pub(crate) fn run_check_tools(
    cwd: &Path,
    target: &Path,
    stdout: &mut dyn Write,
    stderr: &mut dyn Write,
) -> Exit {
    let resolved = resolve_target_path(cwd, target);
    let report = check_tools_report(&resolved, None);
    if let Some(ref err) = report.stderr_error {
        let _ = writeln!(stderr, "{err}");
        return Exit::Usage;
    }
    if !report.stdout_lines.is_empty() {
        let _ = writeln!(stdout, "{}", report.stdout_lines.join("\n"));
    }
    match report.exit_code {
        0 => Exit::Success,
        1 => Exit::Runtime,
        _ => Exit::Usage,
    }
}

/// Execute a reserved Provision-phase verb (`provision` or `status`).
pub(crate) fn run_reserved(verb: &str, stderr: &mut dyn Write) -> Exit {
    let _ = writeln!(
        stderr,
        "error: '{verb}' is part of the Provision phase and is not available yet (coming in M6)."
    );
    Exit::Usage
}
