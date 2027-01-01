//! Rendering for version output and error reports (`R66`, `R67`).

use std::io::{self, Write};

use anstyle::{AnsiColor, Color, Style};
use serde::Serialize;

use crate::args::{build_info, render_version_line};

#[derive(Serialize)]
struct ErrorEnvelope<'a> {
    error: ErrorBody<'a>,
}

#[derive(Serialize)]
struct ErrorBody<'a> {
    message: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    hint: Option<&'a str>,
}

/// Render version output (`R60` F267): one `press <semver>` line, or
/// `{"version","target","rustc"}` as JSON.
pub fn render_version(json: bool, out: &mut dyn Write) -> io::Result<()> {
    if json {
        serde_json::to_writer_pretty(&mut *out, &build_info())?;
        out.write_all(b"\n")
    } else {
        out.write_all(render_version_line().as_bytes())
    }
}

/// Report an error as `error: <message>` plus an optional `hint:` line, or as one line of JSON.
pub fn render_error(
    message: &str,
    hint: Option<&str>,
    json: bool,
    color: bool,
    err: &mut dyn Write,
) -> io::Result<()> {
    if json {
        let envelope = ErrorEnvelope {
            error: ErrorBody { message, hint },
        };
        serde_json::to_writer(&mut *err, &envelope)?;
        return err.write_all(b"\n");
    }
    let style = |ansi| {
        if color {
            Style::new().bold().fg_color(Some(Color::Ansi(ansi)))
        } else {
            Style::new()
        }
    };
    let (red, yellow) = (style(AnsiColor::Red), style(AnsiColor::Yellow));
    writeln!(err, "{red}error:{red:#} {message}")?;
    if let Some(hint) = hint {
        writeln!(err, "{yellow}hint:{yellow:#} {hint}")?;
    }
    Ok(())
}
